//! The running system during a reload: what the update would stop, what it
//! stopped, and its supervised services.

use super::*;
use std::os::fd::IntoRawFd;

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
    Ok(stopped.into_iter().filter(|n| runs(n, &up)).collect())
}

/// Whether stopping `name` stops something that runs. A unit's logger
/// (JOURNAL=no) stays up when its unit stops: with the unit down nobody
/// writes to it. Counted, the logger of a service whose package is gone would
/// hold back every reload until the next boot.
pub(super) fn runs(name: &str, up: &BTreeSet<String>) -> bool {
    let idle = |unit: &str| unit.contains('.') && !up.contains(unit);
    up.contains(name) && !name.strip_suffix(".log").is_some_and(idle)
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
    let mut relinked = Vec::new();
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
            Ok(()) => relinked.push(name),
            Err(err) => eprintln!("uinitconverter: relinking {}: {err}", link.display()),
        }
    }
    if !relinked.is_empty() {
        eprintln!(
            "uinitconverter: relinked (their supervisors still run): {}",
            relinked.join(" ")
        );
    }
}

/// s6-rc-update to `db`, after detach_down() in the same process and under
/// the same lock. s6-rc's locks are fcntl's: they stay over an exec, and
/// s6-rc-update makes the shared one exclusive with nobody in between. With
/// a gap there, another `s6-rc change` (the boot's, one by hand) got the lock
/// and waited without end for a service that had no supervisor, and the
/// update for that change.
pub(super) fn update(cfg: &Config, db: &Path) -> Result<String, String> {
    let mut cmd = Command::new(tools::path("s6-rc-update"));
    // -v2 reaches the s6-rc of its down transition: "service NAME: stopping"
    // says what the update stopped (update_stops).
    cmd.args(["-b", "-e", "-v2", "-l"])
        .arg(&cfg.live_dir)
        .arg(db);
    let c = cfg.clone();
    // SAFETY: initconvert-gen has one thread, so the forked child may do
    // what any process may.
    unsafe {
        cmd.pre_exec(move || {
            if let Err(e) = detach_down(&c) {
                eprintln!("uinitconverter: taking the services that are down off s6-svscan: {e}");
            }
            Ok(())
        });
    }
    run(private(&mut cmd))
}

/// Take the services that are down off s6-svscan before s6-rc-update runs,
/// as s6-svunlink does it: their links, then one `an`, and wait until their
/// supervisors are gone.
///
/// s6-rc-update ends these supervisors itself, but it doesn't wait: it links
/// the new directories at once, while s6-svscan still has the names and
/// starts a supervisor again for each one that exits. One that finds its new
/// link reports its start while s6-rc-update still subscribes for the later
/// ones, and s6 2.15.1.1's s6-ftrigrd dies of that (work_history part 262).
/// If that comes with the last subscription, s6-rc-update sees it only after
/// its scan command and then ends every supervisor, the running services'
/// and initconvertd's too (part 311). With nothing to start again, no
/// supervisor starts before that scan command.
///
/// A service that s6-rc has up, or that has a process, stays as it is. The
/// links that s6-rc-update doesn't make (it failed before) come back with
/// relink_all(). The lock on the live state stays with the process, over an
/// exec too.
fn detach_down(cfg: &Config) -> Result<(), String> {
    use uinitconverter_base::util::{lock_held, lock_shared};
    let live = &cfg.live_dir;
    // No s6-rc change may start a service whose supervisor goes.
    let lock = live.join("lock");
    let held = lock_shared(&lock).map_err(|e| format!("{}: {e}", lock.display()))?;
    // SAFETY: a descriptor of our own, never closed from here on.
    unsafe { libc::fcntl(held.into_raw_fd(), libc::F_SETFD, 0) };
    let list = run(Command::new(tools::path("s6-rc"))
        .arg("-b")
        .arg("-l")
        .arg(live)
        .arg("-a")
        .arg("-c")
        .arg("list"))?;
    // The `an` ends the supervisors without a link: none of a running
    // service may lack its own.
    relink_supervised(live);
    let prefix = fs::read_to_string(live.join("prefix")).unwrap_or_default();
    let down = down_supervised(live, &up_services(&list));
    if down.is_empty() {
        return Ok(());
    }
    for name in &down {
        let link = live.join("scandir").join(format!("{prefix}{name}"));
        fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
    }
    run(Command::new(tools::path("s6-svscanctl"))
        .arg("-an")
        .arg(live.join("scandir")))?;
    let held = || {
        down.iter()
            .filter(|n| lock_held(&live.join("servicedirs").join(n).join("supervise/lock")))
            .count()
    };
    for _ in 0..500 {
        if held() == 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(format!("{} supervisors still run after 5 s", held()))
}

/// The live service directories with a supervisor and nothing for it to
/// do: not in `up` (what s6-rc has up), no process, and none wanted.
fn down_supervised(live: &Path, up: &BTreeSet<String>) -> Vec<String> {
    use uinitconverter_base::util::{svstatus, SvRead};
    let Ok(dir) = fs::read_dir(live.join("servicedirs")) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| matches!(svstatus(&e.path()), SvRead::Status(s) if s.pid == 0 && !s.wanted_up))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && !up.contains(n))
        .collect()
}

/// After an update that failed for good: every live service directory has
/// its link again (wait_supervised() then has s6-svscan start the
/// supervisors). Without a supervisor no start of the service would end.
/// `down` first, as s6-rc makes it: the supervisor must not start the
/// service itself.
pub(super) fn relink_all(live: &Path) {
    let prefix = fs::read_to_string(live.join("prefix")).unwrap_or_default();
    let Ok(dir) = fs::read_dir(live.join("servicedirs")) else {
        return;
    };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let link = live.join("scandir").join(format!("{prefix}{name}"));
        if name.starts_with('.') || fs::symlink_metadata(&link).is_ok() {
            continue;
        }
        let made = fs::write(e.path().join("down"), "")
            .and_then(|()| std::os::unix::fs::symlink(live.join("servicedirs").join(&name), &link));
        if let Err(err) = made {
            eprintln!("uinitconverter: relinking {}: {err}", link.display());
        }
    }
}

/// What s6rc-fdholder's pipes lack or have too many of: the loggers in
/// AUTOFILLED (s6rc-fdholder's data/autofilled, a name per line) without
/// their pair of pipes, and the ids in LIST (s6-fdholder-list's output) of
/// loggers the database doesn't have, or of half a pair. Other ids are not
/// s6-rc's pipes and stay.
pub(super) fn pipe_repairs(autofilled: &str, list: &str) -> (Vec<String>, Vec<String>) {
    // s6-fdholder-list quotes: a backslash (unit names' \x2d) is doubled.
    let held: BTreeSet<String> = list.lines().map(|l| l.replace("\\\\", "\\")).collect();
    let id = |end: char, name: &str| format!("pipe:s6rc-{end}-{name}");
    let (whole, missing): (Vec<&str>, Vec<&str>) = autofilled
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .partition(|n| held.contains(&id('r', n)) && held.contains(&id('w', n)));
    let keep: BTreeSet<String> = whole
        .iter()
        .flat_map(|n| [id('r', n), id('w', n)])
        .collect();
    let extra = held
        .iter()
        .filter(|h| h.starts_with("pipe:s6rc-r-") || h.starts_with("pipe:s6rc-w-"))
        .filter(|h| !keep.contains(*h))
        .cloned()
        .collect();
    (missing.into_iter().map(str::to_string).collect(), extra)
}

/// The step s6-rc-update skipped when its linking failed: after its switch
/// to the new database it links the service directories, and only then
/// makes the new loggers' pipes in s6rc-fdholder and drops the removed
/// ones'. The retry finds the live state on the new database already and
/// changes no pipe, so a new service's logger never got its pipe, and a
/// start of the service waited for it without end; a removed logger's pipe
/// would make a later update that adds it again restart s6rc-fdholder.
/// s6-rc's own s6-rc-fdholder-filler makes the pipes, as in
/// s6rc-fdholder's run script, for the missing loggers only: the others'
/// pipes are in use.
pub(super) fn repair_pipes(live: &Path) -> Result<(), String> {
    const TIMEOUT_MS: &str = "10000";
    let dir = live.join("servicedirs/s6rc-fdholder");
    // No such file: a database without loggers.
    let Ok(autofilled) = fs::read_to_string(dir.join("data/autofilled")) else {
        return Ok(());
    };
    let socket = dir.join("s");
    let list = run(Command::new(tools::path("s6-fdholder-list"))
        .args(["-t", TIMEOUT_MS])
        .arg(&socket))?;
    let (missing, extra) = pipe_repairs(&autofilled, &list);
    for id in &extra {
        run(Command::new(tools::path("s6-fdholder-delete"))
            .args(["-t", TIMEOUT_MS])
            .arg(&socket)
            .arg(id))?;
        eprintln!("uinitconverter: removed s6rc-fdholder's leftover {id}");
    }
    if missing.is_empty() {
        return Ok(());
    }
    // Not in PATH: where s6rc-fdholder's own run script has it.
    let script = dir.join("run");
    let filler = fs::read_to_string(&script)
        .map_err(|e| format!("{}: {e}", script.display()))?
        .split_whitespace()
        .find(|w| w.ends_with("/s6-rc-fdholder-filler"))
        .map(str::to_string)
        .ok_or_else(|| format!("{}: no s6-rc-fdholder-filler", script.display()))?;
    let mut child = Command::new(tools::path("s6-ipcclient"))
        .args(["-l0", "--"])
        .arg(&socket)
        .args([&filler, "-t", TIMEOUT_MS])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("s6-ipcclient: {e}"))?;
    let names = missing.join("\n") + "\n";
    let sent = std::io::Write::write_all(&mut child.stdin.take().unwrap(), names.as_bytes());
    let status = child.wait().map_err(|e| format!("s6-ipcclient: {e}"))?;
    sent.map_err(|e| format!("{filler}: {e}"))?;
    if !status.success() {
        return Err(format!("{filler}: {status}"));
    }
    eprintln!(
        "uinitconverter: made the logger pipes the failed update left out: {}",
        missing.join(" ")
    );
    Ok(())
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
