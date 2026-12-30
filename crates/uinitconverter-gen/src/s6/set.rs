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

/// The set's services and their rx (always, active, usable, masked), as
/// s6-rc-set-status has them. For the steps of a reload only: it locks the
/// repository as a writer and waits for that, so whoever answers questions
/// uses install::set_rx() (see there).
fn status(cfg: &Config) -> Result<BTreeMap<String, String>, String> {
    let out = run(Command::new(tools::path("s6-rc-set-status"))
        .arg("-r")
        .arg(&cfg.repo_dir)
        .arg(&cfg.set_name))?;
    parse_status(&out)
}

/// s6-rc-set-status's lines, NAME/RX.
fn parse_status(out: &str) -> Result<BTreeMap<String, String>, String> {
    out.lines()
        .map(|l| match l.rsplit_once('/') {
            Some((name, rx)) => Ok((name.to_string(), rx.to_string())),
            None => Err(format!("s6-rc-set-status: not NAME/RX: {l}")),
        })
        .collect()
}

/// Move services to an rx, `opts` before the set's name. `why` is for the
/// reload's list of changes.
fn change(
    cfg: &Config,
    opts: &[&str],
    rx: &str,
    names: &[String],
    why: &str,
    changes: &mut Vec<String>,
) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    run(Command::new(tools::path("s6-rc-set-change"))
        .arg("-r")
        .arg(&cfg.repo_dir)
        .args(opts)
        .arg(&cfg.set_name)
        .arg(rx)
        .args(names))?;
    changes.push(format!("{} -> {rx} ({why})", names.join(" ")));
    Ok(())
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
    let members = sources
        .join(".bundles")
        .join(&cfg.sysinit_bundle)
        .join("contents.d");
    let (mut up, mut down) = (Vec::new(), Vec::new());
    for (name, rx) in status(cfg)? {
        let early = atomics.join(&name).join("flag-essential").exists()
            || fs::symlink_metadata(members.join(&name)).is_ok();
        match (early, rx == "always") {
            (true, false) => up.push(name),
            (false, true) => down.push(name),
            _ => {}
        }
    }
    let why = "early boot service";
    change(cfg, &["-e"], "always", &up, why, changes)?;
    change(cfg, &["-e"], "active", &down, why, changes)
}

/// A logger is `active` with its service (both were in the boot closure),
/// but `s6 set disable -p X` moves only X and what depends on it: the
/// logger is X's dependency, so it stays and boots with nothing to log.
/// Move a last consumer that is `active` while none of its producers is
/// active or always to `usable`. Starting the service still starts it (a
/// dependency), and set-fix -u makes it active again with the service.
pub(super) fn sync_loggers(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let atomics = cfg.repo_dir.join("sources").join(".atomics");
    let set = status(cfg)?;
    let boots = |p: &str| matches!(set.get(p).map(String::as_str), Some("active" | "always"));
    let idle: Vec<String> = set
        .iter()
        .filter(|(name, rx)| {
            let dir = atomics.join(name);
            *rx == "active"
                && !dir.join("producer-for").exists()
                && fs::read_to_string(dir.join("consumer-for"))
                    .is_ok_and(|producers| !producers.lines().any(boots))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let why = "logger of a service that is not active";
    change(cfg, &[], "usable", &idle, why, changes)
}

/// A longrun's `.stop` oneshot (see write_stop_atom) takes its service's
/// prescription (active for always). `s6 set disable X` without -p leaves
/// it active, and set-fix -u would then enable X again, as the oneshot
/// depends on it; `s6 set enable X` leaves it usable, out of the default
/// bundle, so `s6 live reset` would take it down alone and run X's
/// ExecStop= while X stays up.
pub(super) fn sync_stop_atoms(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let set = status(cfg)?;
    let mut moves: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (base, rx) in &set {
        let want = if rx == "always" { "active" } else { rx };
        let stop = stop_atom(base);
        if set.get(&stop).is_some_and(|rx| rx != want) {
            moves.entry(want).or_default().push(stop);
        }
    }
    for (rx, names) in moves {
        change(cfg, &[], rx, &names, "with its service", changes)?;
    }
    Ok(())
}

/// The holder (snapshot::HOLDER) stays `usable`: in the database, never
/// started. Masked or disabled in the set, the tools would lose the units
/// it carries, so the set's state is put back here.
pub(super) fn sync_holder(cfg: &Config, changes: &mut Vec<String>) -> Result<(), String> {
    let holder = snapshot::HOLDER.to_string();
    match status(cfg)?.get(&holder) {
        Some(rx) if rx != "usable" => {
            let why = format!("was {rx}; it holds the units");
            change(cfg, &[], "usable", &[holder], &why, changes)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let s = parse_status("a.service/always\nb@x.service.log/usable\n").unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s["a.service"], "always");
        assert_eq!(s["b@x.service.log"], "usable");
        assert!(parse_status("").unwrap().is_empty());
        assert!(parse_status("no rx\n").is_err());
    }
}
