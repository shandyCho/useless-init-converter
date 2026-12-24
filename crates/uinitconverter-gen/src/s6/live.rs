//! The running system during a reload: what the update would stop, what it
//! stopped, and its supervised services.

use super::*;

/// Point the live state at the database it runs rather than at the boot
/// link (rc.init before part 215 gave s6-rc-init the link), so that
/// switching the link for the next boot doesn't switch it under the live
/// state: an s6-rc-update to that same database, which restarts nothing.
pub(super) fn pin_live(cfg: &Config) -> Result<(), String> {
    let link = cfg.live_dir.join("compiled");
    let db = fs::canonicalize(&link).map_err(|e| format!("{}: {e}", link.display()))?;
    if fs::read_link(&link).ok().as_deref() == Some(db.as_path()) {
        return Ok(());
    }
    run(Command::new(tools::path("s6-rc-update"))
        .arg("-b")
        .arg("-l")
        .arg(&cfg.live_dir)
        .arg(&db))
    .map(|_| ())
}

pub(super) const USER_SESSIONS: &str = "systemd-user-sessions.service";

/// After an update that took systemd-user-sessions.service out of the
/// running database: logins open again (its stop wrote /run/nologin), unless
/// the system is going down.
pub(super) fn reopen_logins(cfg: &Config, changes: &mut Vec<String>) {
    if cfg.shutting_down() {
        return;
    }
    if fs::remove_file("/run/nologin").is_ok() {
        changes.push(format!(
            "{USER_SESSIONS} left the database; its stop wrote /run/nologin, removed (logins stay open)"
        ));
    }
}

/// The services that are up and that installing the set's compiled
/// database live would stop: s6-rc-update's dry run (its down transition,
/// as s6-rc-dryrun prints it) against s6-rc's list of the live services.
pub(super) fn running_restarts(cfg: &Config) -> Result<Vec<String>, String> {
    let compiled = fs::canonicalize(cfg.repo_dir.join("compiled").join(&cfg.set_name))
        .map_err(|e| format!("the set's compiled database: {e}"))?;
    let dry = run(Command::new(tools::path("s6-rc-update"))
        .arg("-b")
        .arg("-n")
        .arg("-v1")
        .arg("-l")
        .arg(&cfg.live_dir)
        .arg(&compiled))?;
    let stopped = dry_run_stops(&dry);
    if stopped.is_empty() {
        return Ok(Vec::new());
    }
    let list = run(Command::new(tools::path("s6-rc"))
        .arg("-b")
        .arg("-l")
        .arg(&cfg.live_dir)
        .arg("-a")
        .arg("-c")
        .arg("list"))?;
    let up = up_services(&list);
    Ok(stopped.into_iter().filter(|n| up.contains(n)).collect())
}

/// The services of s6-rc-update's down transition in its dry run's output
/// (`s6-rc-dryrun: s6-rc ... -D -- change NAME...`; `-d` without -e).
pub(super) fn dry_run_stops(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| l.starts_with("s6-rc-dryrun:"))
        .filter_map(|l| {
            l.split_once(" -D -- change ")
                .or_else(|| l.split_once(" -d -- change "))
        })
        .flat_map(|(_, names)| names.split_whitespace().map(str::to_string))
        .collect()
}

/// The services an update stopped, from the -v2 output of the s6-rc that
/// s6-rc-update runs (`s6-rc: info: service NAME: stopping`; a dry run's
/// lines say `dry run:` and are not these). A restart is a stop then a start.
pub(super) fn update_stops(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| {
            l.strip_prefix("s6-rc: info: service ")?
                .strip_suffix(": stopping")
                .map(str::to_string)
        })
        .collect()
}

/// The services that are up in `s6-rc -a -c list`
/// (`NAME/TYPE/FLAG/up/explicit`, FLAG essential, recommended or empty).
pub(super) fn up_services(out: &str) -> BTreeSet<String> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.split('/');
            let name = f.next()?;
            (f.nth(2) == Some("up")).then(|| name.to_string())
        })
        .collect()
}

/// Put back the scan directory links of live service directories that
/// still have a supervisor. "unable to manage new service directories"
/// comes after s6-rc-update's switch to the new live directory: its
/// s6-ftrigrd died (s6 2.15.1.1 crashes when a subscription follows one
/// that already fired), and s6_supervise_link_names() then unlinks every
/// name it had linked so far, those of running services too. The next scan
/// would kill their supervisors, and the services stay down while s6-rc
/// has them up. Directories with no supervisor stay unlinked: the retry's
/// s6-rc-update links them and refuses a link that exists.
pub(super) fn relink_supervised(live: &Path) {
    let prefix = fs::read_to_string(live.join("prefix")).unwrap_or_default();
    let Ok(dir) = fs::read_dir(live.join("servicedirs")) else {
        return;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let link = live.join("scandir").join(format!("{prefix}{name}"));
        if fs::symlink_metadata(&link).is_ok()
            || !uinitconverter_base::util::lock_held(&e.path().join("supervise/lock"))
        {
            continue;
        }
        // The target s6-rc gives it: LIVE/servicedirs/NAME as -l names LIVE.
        match std::os::unix::fs::symlink(live.join("servicedirs").join(&name), &link) {
            Ok(()) => eprintln!(
                "uinitconverter: relinked {} (its supervisor still runs)",
                link.display()
            ),
            Err(err) => eprintln!("uinitconverter: relinking {}: {err}", link.display()),
        }
    }
}

/// After an update of the live database: wait until every live service
/// directory has its supervisor. s6-rc-update returns while s6-svscan may
/// still be replacing supervisors; a start in that window sends its
/// `s6-svc -u` to nobody, and its `s6-rc change` then waits for an up event
/// that can't come, holding s6-rc's lock until the service's start timeout
/// (seen in the VM: PackageKit, bus-activated right after a reload, 105 s).
/// Starts wait for a reload, so waiting here closes the window. Bounded:
/// after 10 s it says which are missing and goes on.
pub(super) fn wait_supervised(live: &Path) {
    let missing = || -> Vec<String> {
        let Ok(dir) = fs::read_dir(live.join("servicedirs")) else {
            return Vec::new();
        };
        dir.flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter(|e| !uinitconverter_base::util::lock_held(&e.path().join("supervise/lock")))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let mut left = missing();
    if left.is_empty() {
        return;
    }
    // Have s6-svscan look now rather than at its next scan.
    if let Ok(scan) = fs::canonicalize(live.join("scandir")) {
        let _ = Command::new(tools::path("s6-svscanctl"))
            .arg("-a")
            .arg(scan)
            .status();
    }
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        left = missing();
        if left.is_empty() {
            return;
        }
    }
    eprintln!(
        "uinitconverter: no supervisor yet for {} (a start of them may wait for its timeout)",
        left.join(" ")
    );
}
