//! The s6-rc repository and its working set: which services the set starts,
//! and what a reload puts right in it.

use super::*;

/// The stores the repository links, in s6-rc's order (a later store's
/// service overrides an earlier one's): the generated one, then the
/// hand-written ones that exist.
pub fn stores(cfg: &Config) -> Vec<PathBuf> {
    let mut v = vec![cfg.store_dir()];
    v.extend(cfg.extra_source.iter().filter(|d| d.is_dir()).cloned());
    v
}

/// The stores an existing repository links (REPO/stores/NNNN), or None
/// when there is no repository.
fn repo_stores(cfg: &Config) -> Option<Vec<PathBuf>> {
    let dir = cfg.repo_dir.join("stores");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Some(
        names
            .iter()
            .filter_map(|n| fs::read_link(dir.join(n)).ok())
            .collect(),
    )
}

/// Create the repository, change its stores, or sync it with them.
pub(super) fn repo_sync(cfg: &Config) -> Result<(), String> {
    let want = stores(cfg);
    // s6-rc-set-commit makes this bundle itself and refuses a store that
    // defines one (uinitconverter shipped /etc/uinitconverter/s6/default before).
    if let Some(d) = want
        .iter()
        .map(|s| s.join(&cfg.default_bundle))
        .find(|d| d.exists())
    {
        return Err(format!(
            "{}: s6-rc-set-commit makes the {} bundle from the set; remove this one",
            d.display(),
            cfg.default_bundle
        ));
    }
    let repo = cfg.repo_dir.as_os_str();
    match repo_stores(cfg) {
        None => {
            if let Some(parent) = cfg.repo_dir.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            run(Command::new(tools::path("s6-rc-repo-init"))
                .arg("-r")
                .arg(repo)
                .args(&want))?;
        }
        Some(have) if have != want => {
            run(Command::new(tools::path("s6-rc-repo-init"))
                .arg("-r")
                .arg(repo)
                .arg("-U")
                .args(&want))?;
        }
        Some(_) => {
            run(Command::new(tools::path("s6-rc-repo-sync"))
                .arg("-r")
                .arg(repo))?;
        }
    }
    // s6-rc-repo-init makes it 0666; whoever can open it can hold up every
    // s6-rc-set-* command.
    let lock = cfg.repo_dir.join("lock");
    close_lock(&lock).map_err(|e| format!("{}: {e}", lock.display()))?;
    if !cfg.repo_dir.join("sources").join(&cfg.set_name).is_dir() {
        run(Command::new(tools::path("s6-rc-set-new"))
            .arg("-r")
            .arg(repo)
            .arg(&cfg.set_name))?;
    }
    Ok(())
}

/// A lock file for its owner only. One that others could open is replaced,
/// as they may have done so.
fn close_lock(lock: &Path) -> std::io::Result<()> {
    if fs::metadata(lock)?.permissions().mode() & 0o077 == 0 {
        return Ok(());
    }
    util::write_atomic_mode(lock, b"", 0o600)
}

/// The early services are `always`: those with flag-essential, and the
/// members of SYSINIT_BUNDLE (initconvert init adds or removes syslog,
/// journal-relay and resolv there, so they carry no flag of their own).
/// A repository sync reads flags only for services it hasn't seen before,
/// so this keeps the set in step when they change; a service that is no
/// longer either goes back to `active`.
pub(super) fn sync_essentials(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let sources = cfg.repo_dir.join("sources");
    let atomics = sources.join(".atomics");
    let Ok(rd) = fs::read_dir(&atomics) else {
        return Ok(());
    };
    let members: BTreeSet<String> = fs::read_dir(
        sources
            .join(".bundles")
            .join(&cfg.sysinit_bundle)
            .join("contents.d"),
    )
    .map(|rd| {
        rd.flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    })
    .unwrap_or_default();
    let mut up = Vec::new();
    let mut down = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let flagged =
            atomics.join(&name).join("flag-essential").exists() || members.contains(&name);
        match (flagged, install::set_rx(cfg, &name)) {
            (true, Some(rx)) if rx != "always" => up.push(name),
            (false, Some("always")) => down.push(name),
            _ => {}
        }
    }
    for (rx, names) in [("always", up), ("active", down)] {
        if names.is_empty() {
            continue;
        }
        run(Command::new(tools::path("s6-rc-set-change"))
            .arg("-r")
            .arg(&cfg.repo_dir)
            .arg("-e")
            .arg(&cfg.set_name)
            .arg(rx)
            .args(&names))?;
        changes.push(format!("{} -> {rx} (early boot service)", names.join(" ")));
    }
    Ok(())
}

/// A logger is `active` with its service (both were in the boot closure),
/// but `s6 set disable -p X` moves only X and what depends on it: the
/// logger is X's dependency, so it stays and boots with nothing to log.
/// Move a last consumer that is `active` while none of its producers is
/// active or always to `usable`. Starting the service still starts it (a
/// dependency), and set-fix -u makes it active again with the service.
pub(super) fn sync_loggers(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let atomics = cfg.repo_dir.join("sources").join(".atomics");
    let Ok(rd) = fs::read_dir(&atomics) else {
        return Ok(());
    };
    let mut idle = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let dir = atomics.join(&name);
        if name.starts_with('.') || dir.join("producer-for").exists() {
            continue;
        }
        let Ok(producers) = fs::read_to_string(dir.join("consumer-for")) else {
            continue;
        };
        if install::set_rx(cfg, &name) == Some("active")
            && !producers
                .lines()
                .filter(|l| !l.is_empty())
                .any(|p| matches!(install::set_rx(cfg, p), Some("active" | "always")))
        {
            idle.push(name);
        }
    }
    if idle.is_empty() {
        return Ok(());
    }
    idle.sort();
    run(Command::new(tools::path("s6-rc-set-change"))
        .arg("-r")
        .arg(&cfg.repo_dir)
        .arg(&cfg.set_name)
        .arg("usable")
        .args(&idle))?;
    changes.push(format!(
        "{} -> usable (logger of a service that is not active)",
        idle.join(" ")
    ));
    Ok(())
}

/// A service with its logger and ExecStop= oneshot, the ones the set has:
/// s6-rc masks a pipeline as a whole, and the oneshot depends on it.
fn with_companions(cfg: &Config, plan: &Plan, id: &str) -> Vec<String> {
    let mut v = vec![id.to_string()];
    if let Some(p) = plan.units.get(id) {
        v.extend(
            p.log_atom
                .iter()
                .chain(p.stop_atom.iter())
                .filter(|n| install::set_rx(cfg, n).is_some())
                .cloned(),
        );
    }
    v
}

/// s6-rc-set-change RX for groups of services: all at once, and if the
/// set refuses that, group by group, leaving out the groups it refuses.
/// Returns the ids of the groups that moved.
fn set_change_groups(cfg: &Config, rx: &str, groups: &[(String, Vec<String>)]) -> Vec<String> {
    // Unmasking to usable may leave an active service depending on a
    // usable one: set-fix -u before the commit makes it active.
    let fail = "-I";
    let change = |names: &[String]| {
        run(Command::new(tools::path("s6-rc-set-change"))
            .arg("-r")
            .arg(&cfg.repo_dir)
            .arg(fail)
            .arg(&cfg.set_name)
            .arg(rx)
            .args(names))
    };
    if groups.is_empty() {
        return Vec::new();
    }
    let all: Vec<String> = groups.iter().flat_map(|(_, g)| g.iter().cloned()).collect();
    if change(&all).is_ok() {
        return groups.iter().map(|(id, _)| id.clone()).collect();
    }
    let mut moved = Vec::new();
    for (id, g) in groups {
        match change(g) {
            Ok(_) => moved.push(id.clone()),
            Err(e) => eprintln!(
                "initconvert-gen: {id} stays {}: {}",
                install::set_rx(cfg, id).unwrap_or("?"),
                e.trim()
            ),
        }
    }
    moved
}

/// AUTO_MASK= used to mask unused services in the set and run them as
/// dynamic instances; it is gone, so put what it masked back to `usable`
/// (with their logger and ExecStop= oneshot), as AUTO_MASK=no did, and
/// remove its lists once nothing is left. One running as a dynamic
/// instance would get a second supervisor under the same name: run
/// without the daemon (which stops it first), this leaves it masked for a
/// later reload; s6-rc-set-fix -u still unmasks it if an active service
/// needs it.
pub(super) fn undo_auto_mask(
    cfg: &Config,
    plan: &Plan,
    changes: &mut Vec<String>,
) -> Result<(), String> {
    let mut ours = auto_masked(cfg);
    let unmask: Vec<(String, Vec<String>)> = ours
        .iter()
        .filter(|n| !automask::running_dynamic(cfg, n))
        .map(|n| (n.clone(), with_companions(cfg, plan, n)))
        .collect();
    let unmasked = set_change_groups(cfg, "usable", &unmask);
    for n in &unmasked {
        ours.remove(n);
    }
    if !unmasked.is_empty() {
        changes.push(format!(
            "{} -> usable (AUTO_MASK= is gone)",
            unmasked.join(" ")
        ));
    }
    automask::save(cfg, &ours)
}

/// A longrun's `.stop` oneshot (see write_stop_atom) takes its service's
/// prescription (active for always). `s6 set disable X` without -p leaves
/// it active, and set-fix -u would then enable X again, as the oneshot
/// depends on it; `s6 set enable X` leaves it usable, out of the default
/// bundle, so `s6 live reset` would take it down alone and run X's
/// ExecStop= while X stays up.
pub(super) fn sync_stop_atoms(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let atomics = cfg.repo_dir.join("sources").join(".atomics");
    let Ok(rd) = fs::read_dir(&atomics) else {
        return Ok(());
    };
    let mut moves: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(base) = name.strip_suffix(".stop") else {
            continue;
        };
        if stop_atom(base) != name || !atomics.join(base).exists() {
            continue;
        }
        let want = match install::set_rx(cfg, base) {
            Some("always" | "active") => "active",
            Some(rx) => rx,
            None => continue,
        };
        if install::set_rx(cfg, &name) != Some(want) {
            moves.entry(want).or_default().push(name);
        }
    }
    for (rx, mut names) in moves {
        names.sort();
        run(Command::new(tools::path("s6-rc-set-change"))
            .arg("-r")
            .arg(&cfg.repo_dir)
            .arg(&cfg.set_name)
            .arg(rx)
            .args(&names))?;
        changes.push(format!("{} -> {rx} (with its service)", names.join(" ")));
    }
    Ok(())
}

/// The holder (snapshot::HOLDER) stays `usable`: in the database, never
/// started. Masked or disabled in the set, the tools would lose the units
/// it carries, so the set's state is put back here.
pub(super) fn sync_holder(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    match install::set_rx(cfg, snapshot::HOLDER) {
        None | Some("usable") => Ok(()),
        Some(rx) => {
            run(Command::new(tools::path("s6-rc-set-change"))
                .arg("-r")
                .arg(&cfg.repo_dir)
                .arg(&cfg.set_name)
                .arg("usable")
                .arg(snapshot::HOLDER))?;
            changes.push(format!(
                "{} {rx} -> usable (it holds the units)",
                snapshot::HOLDER
            ));
            Ok(())
        }
    }
}
