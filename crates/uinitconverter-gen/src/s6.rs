//! The s6 backend of the generator: the plan as an s6-rc source tree
//! (longruns, oneshots, bundles, s6-log consumers, ExecStop= atoms), and the
//! s6-rc repository steps that make it the boot and live database
//! (repo-sync, set-fix/-change/-commit/-install, s6-rc-update).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use uinitconverter_base::config::{self, runner_cmd};
use uinitconverter_base::servicedir::{command_line, refs, script, tool_words};
use uinitconverter_base::snapshot::{self, Snapshot};

use super::*;
use uinitconverter_base::automask;

mod live;
mod set;
mod source;

use live::*;
pub use set::*;
pub use source::*;

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr))
    } else {
        Err(format!(
            "{:?} failed: {}{}",
            cmd,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        ))
    }
}

/// For what installs a database or makes a live directory: its files for
/// root only. A lock on the live directory's `lock` file needs no more than
/// reading it, and stops every change for as long as it is held.
fn private(cmd: &mut Command) -> &mut Command {
    // SAFETY: umask() is async-signal-safe and can't fail.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        })
    }
}

/// Replace the symlink `link` with one to `target`, atomically.
fn swap_symlink(target: &Path, link: &Path) -> Result<(), String> {
    let name = link
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = link.with_file_name(format!(".{name}.tmp"));
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, link).map_err(|e| format!("{}: {e}", link.display()))
}

/// Commit the set and install it: as the boot database, and (with a live
/// state) as the live one. s6-rc-set-fix -u first enables what active
/// services depend on: a new package's service may need one the set has
/// as usable, and the commit refuses an inconsistent set.
fn commit_and_install(
    cfg: &Config,
    update_live: bool,
    changes: &mut Vec<String>,
) -> Result<bool, String> {
    let repo = cfg.repo_dir.as_os_str();
    let out = run(Command::new(tools::path("s6-rc-set-fix"))
        .arg("-r")
        .arg(repo)
        .arg("-v2")
        .arg("-u")
        .arg(&cfg.set_name))?;
    changes.extend(
        out.lines()
            .filter_map(|l| l.split_once("moving service ").map(|(_, r)| r.to_string())),
    );
    // Again for the services set-fix just enabled.
    sync_stop_atoms(cfg, changes)?;
    // --no-snapshot for both: s6-rc 0.8.0.2's s6rc_repo_setuptodate()
    // terminates the snapshot's path one byte too late (an uninitialized
    // byte is left in it), so with snapshots set-install randomly finds a
    // just-committed set "not up-to-date".
    run(Command::new(tools::path("s6-rc-set-commit"))
        .arg("-r")
        .arg(repo)
        .arg("--no-snapshot")
        .arg("-f")
        .arg("-D")
        .arg(&cfg.default_bundle)
        .arg(&cfg.set_name))?;

    let live = update_live && fs::symlink_metadata(cfg.live_dir.join("compiled")).is_ok();
    let install = |extra: &[&str]| -> Result<String, String> {
        run(private(&mut Command::new(tools::path("s6-rc-set-install")))
            .arg("-r")
            .arg(repo)
            .arg("-c")
            .arg(cfg.boot_db())
            .arg("-l")
            .arg(&cfg.live_dir)
            // -b: wait for s6-rc's lock (a change in progress, a status
            // query) instead of failing the reload.
            .arg("-b")
            // -K: the replaced database stays, as compiled.previous.
            .arg("-K")
            .arg("--no-snapshot")
            // -v2 reaches the s6-rc of s6-rc-update's down transition:
            // its "service NAME: stopping" lines say what the update
            // stopped (update_stops).
            .arg("-v2")
            .args(extra)
            .arg(&cfg.set_name))
    };
    if !live {
        return install(&["--no-update"]).map(|_| false);
    }
    // An update that would restart a service that is up is left for the
    // next boot, as systemd's daemon-reload restarts nothing (work_history
    // part 238). s6-rc-update restarts every service that gains a
    // dependency on a new one: turning journald on restarted ~250 services,
    // logind and gdm among them (part 231). For the essential ones it is
    // worse: initconvertd runs this update, and s6-rc-update stopping it (or
    // dbus, which it needs) left it waiting on its own stop, off the bus
    // (parts 214-215); -E doesn't help, s6-rc-update still unlinks such a
    // service's old directory, which kills it.
    match running_restarts(cfg) {
        Ok(up) if !up.is_empty() => {
            pin_live(cfg)?;
            install(&["--no-update"])?;
            changes.push(format!(
                "not applied to the running system: the update would restart {}; \
                 the new database runs from the next boot",
                up.join(" ")
            ));
            return Ok(false);
        }
        Ok(_) => {}
        Err(e) => eprintln!("uinitconverter: checking what the update would restart: {e}"),
    }
    // s6-rc-update can fail after its switch ("unable to manage new service
    // directories": relink_supervised) or race s6-svscan's rescan; repair
    // or rescan, and retry.
    // Report the first error: later attempts may only fail because of
    // what the first one left behind.
    //
    // When s6-rc-update fails, set-install has copied the database beside
    // the boot link but not switched the link. With the copy there, running
    // set-install again says "already installed" and exits 0 without
    // updating anything. So: if the live state already runs on the copy
    // (s6-rc-update failed after its switch, starting the new
    // supervisors), run s6-rc-update on it again and switch the boot link
    // here; otherwise remove the copy and run set-install again.
    let copy = fs::read_link(cfg.repo_dir.join("compiled").join(&cfg.set_name))
        .ok()
        .zip(cfg.boot_db().parent().map(Path::to_path_buf))
        .map(|(name, dir)| (name.clone(), dir.join(name)));
    let mut attempt = 0;
    let mut first: Option<String> = None;
    let mut res = install(&[]);
    loop {
        let e = match res {
            Ok(out) => {
                let stopped = update_stops(&out);
                if !stopped.is_empty() {
                    changes.push(format!("stopped by the update: {}", stopped.join(" ")));
                }
                return Ok(true);
            }
            Err(e) => e,
        };
        // A failed rollback leaves a running service's directory in the
        // new live directory: every retry fails on the rename.
        if attempt >= 3 || e.contains("unable to rollback") {
            // No retry to repair what the last attempt left: the running
            // services must not stay without their links.
            if e.contains("manage new service directories") {
                finish_linking(&cfg.live_dir);
            }
            return Err(match first {
                Some(f) if f != e => format!("{}\n(last attempt: {})", f.trim(), e.trim()),
                _ => e,
            });
        }
        attempt += 1;
        eprintln!(
            "uinitconverter: installing the set failed, retrying: {}",
            e.trim()
        );
        let linking = e.contains("manage new service directories");
        first.get_or_insert(e);
        if linking {
            // No rescan here: it would kill the supervisors whose links the
            // failed update removed (see relink_supervised).
            finish_linking(&cfg.live_dir);
        } else if let Ok(scan) = fs::canonicalize(cfg.live_dir.join("scandir")) {
            let _ = Command::new(tools::path("s6-svscanctl"))
                .arg("-an")
                .arg(scan)
                .status();
        }
        std::thread::sleep(std::time::Duration::from_millis(500 * attempt));
        let live_db = fs::canonicalize(cfg.live_dir.join("compiled")).ok();
        res = match &copy {
            Some((name, path)) if live_db.is_some() && live_db == fs::canonicalize(path).ok() => {
                run(private(&mut Command::new(tools::path("s6-rc-update")))
                    .arg("-b")
                    .arg("-e")
                    .arg("-v2")
                    .arg("-l")
                    .arg(&cfg.live_dir)
                    .arg(path))
                .and_then(|out| swap_symlink(name, &cfg.boot_db()).map(|_| out))
            }
            Some((_, path)) => {
                if fs::canonicalize(cfg.boot_db()).ok() != fs::canonicalize(path).ok() {
                    let _ = fs::remove_dir_all(path);
                }
                install(&[])
            }
            None => install(&[]),
        };
    }
}

/// After s6-rc-update's failed linking: the running services' links back,
/// and the pipes it would have changed next.
fn finish_linking(live: &Path) {
    relink_supervised(live);
    if let Err(e) = repair_pipes(live) {
        eprintln!("uinitconverter: s6rc-fdholder's pipes after the failed update: {e}");
    }
}

/// Plan and write the generated store, sync the repository with it, then
/// commit the set and install it (as the live database too when
/// `update_live` and a live s6-rc state exists).
pub fn regenerate(cfg: &Config, plan: Plan, update_live: bool) -> Result<GenResult, String> {
    let stamp = format!("{}-{}", util::now_realtime_usec(), std::process::id());
    let db_root = cfg.state_dir.join("db");
    let db_dir = db_root.join(&stamp);
    let source = db_dir.join("source");
    write_source(cfg, &plan, &source).map_err(|e| format!("{}: {e}", source.display()))?;
    let source_abs = fs::canonicalize(&source).map_err(|e| e.to_string())?;

    // The repository links the store by STORE_DIR, a symlink to the newest
    // source. If anything below fails, it goes back to the old one.
    let store = cfg.store_dir();
    let old_store = fs::read_link(&store).ok();
    let old_boot = fs::canonicalize(cfg.boot_db()).ok();
    swap_symlink(&source_abs, &store)?;
    let mut set_changes = Vec::new();
    // systemd-user-sessions.service in the live database (0.3.0 included it;
    // it is replaced since, rule 2): an update that removes it stops it, and
    // its ExecStop= writes /run/nologin, which shuts out every non-root
    // login until the next boot.
    // Asked of the live s6-rc itself: the index files can be newer than
    // the live database after an install for the next boot only.
    let user_sessions_live = update_live
        && run(Command::new(tools::path("s6-rc"))
            .arg("-b")
            .arg("-l")
            .arg(&cfg.live_dir)
            .arg("-a")
            .arg("list"))
        .is_ok_and(|out| out.lines().any(|l| l.trim() == USER_SESSIONS));
    let res = repo_sync(cfg)
        .and_then(|_| sync_essentials(cfg, &mut set_changes))
        .and_then(|_| sync_loggers(cfg, &mut set_changes))
        .and_then(|_| undo_auto_mask(cfg, &plan, &mut set_changes))
        .and_then(|_| sync_stop_atoms(cfg, &mut set_changes))
        .and_then(|_| sync_holder(cfg, &mut set_changes))
        .and_then(|_| commit_and_install(cfg, update_live, &mut set_changes));
    let updated_live = match res {
        Ok(r) => {
            if r {
                wait_supervised(&cfg.live_dir);
            }
            if r && user_sessions_live && !plan.units.contains_key(USER_SESSIONS) {
                reopen_logins(cfg, &mut set_changes);
            }
            r
        }
        Err(e) => {
            match &old_store {
                Some(old) => {
                    let _ = swap_symlink(old, &store);
                    let _ = repo_sync(cfg);
                }
                None => {
                    let _ = fs::remove_file(&store);
                }
            }
            let _ = fs::remove_dir_all(&db_dir);
            return Err(e);
        }
    };

    // The database installed before is the one to roll back to
    // (uinitconverter.db=previous on the kernel command line); the one before
    // that goes. After a rollback boot the live database is the previous
    // one: it stays "previous" rather than the database the user fled from.
    let previous = cfg.state_dir.join("compiled.previous");
    let old_previous = fs::canonicalize(&previous).ok();
    let booted_previous = old_previous.is_some()
        && fs::canonicalize(cfg.live_dir.join("compiled")).ok() == old_previous;
    let state_abs = fs::canonicalize(&cfg.state_dir).unwrap_or_else(|_| cfg.state_dir.clone());
    let replaced = old_boot.filter(|o| fs::canonicalize(cfg.boot_db()).ok().as_ref() != Some(o));
    match replaced {
        Some(old) if booted_previous => {
            if old.starts_with(&state_abs) && Some(&old) != old_previous.as_ref() {
                let _ = fs::remove_dir_all(old);
            }
        }
        Some(old) => {
            swap_symlink(&old, &previous)?;
            if let Some(p) = old_previous.filter(|p| *p != old && p.starts_with(&state_abs)) {
                let _ = fs::remove_dir_all(p);
            }
        }
        None => {}
    }

    // "current" (index and report for the daemon) and "previous" (the
    // index of the database to roll back to).
    if let Ok(cur) = fs::read_link(cfg.state_dir.join("current")) {
        if !booted_previous {
            swap_symlink(&cur, &cfg.state_dir.join("previous"))?;
        }
    }
    swap_symlink(
        &PathBuf::from("db").join(&stamp),
        &cfg.state_dir.join("current"),
    )?;

    // Garbage-collect generated sources that are neither current nor
    // previous, keeping any that still hold a database in use (databases
    // compiled before the repository existed lived in db/<stamp>/compiled).
    let keep: Vec<PathBuf> = ["current", "previous", "compiled", "compiled.previous"]
        .iter()
        .filter_map(|l| fs::canonicalize(cfg.state_dir.join(l)).ok())
        .chain(fs::canonicalize(cfg.live_dir.join("compiled")).ok())
        .collect();
    if let Ok(rd) = fs::read_dir(&db_root) {
        for e in rd.flatten() {
            let p = fs::canonicalize(e.path()).unwrap_or_else(|_| e.path());
            if !keep.iter().any(|k| k.starts_with(&p)) {
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
    // ... and the copies s6-rc-set-install made (STATE_DIR/.SET:...) that
    // are no longer the boot, previous or live database.
    let copy_prefix = format!(".{}:", cfg.set_name);
    if let Ok(rd) = fs::read_dir(&state_abs) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(&copy_prefix)
                && !keep.contains(&e.path())
            {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }

    Ok(GenResult {
        db_dir,
        plan,
        updated_live,
        set_changes,
    })
}

#[cfg(test)]
mod tests {

    /// What s6-rc-update -n prints: its down transition, not the up
    /// transition; and the services s6-rc lists as up, whatever their flag.
    #[test]
    fn running_restarts_from_the_dry_run() {
        let dry = "s6-rc-dryrun: s6-rc -v 1 -t 0 -l /run/s6-rc -D -- change gdm.service uinitconverterd dbus\n\
                   s6-rc-dryrun: s6-rc -v 1 -t 0 -l /run/s6-rc -u -- change syslog dbus uinitconverterd gdm.service\n";
        assert_eq!(
            dry_run_stops(dry),
            ["gdm.service", "uinitconverterd", "dbus"]
        );
        assert!(
            dry_run_stops("s6-rc-dryrun: s6-rc -v 1 -t 0 -l /run/s6-rc -u -- change a\n")
                .is_empty()
        );
        let list = "dbus/longrun/essential/up/explicit\n\
                    uinitconverterd/longrun/essential/up/pulled\n\
                    gdm.service/longrun//up/explicit\n\
                    sshd.service/longrun/recommended/up/explicit\n\
                    colord.service/longrun//down/\n\
                    rbtest.service/oneshot/recommended/down/\n";
        let up = up_services(list);
        assert_eq!(
            up.iter().map(String::as_str).collect::<Vec<_>>(),
            ["dbus", "gdm.service", "sshd.service", "uinitconverterd"]
        );
    }

    use super::*;

    /// What a live update's -v2 output says it stopped: s6-rc's own
    /// "stopping" lines, not its starts, its "successfully" lines, a dry
    /// run's lines or s6-rc-update's.
    #[test]
    fn update_stops_from_s6rc_lines() {
        let out = "s6-rc-update: info: computing state adjustments\n\
                   s6-rc: info: service colord.service: stopping\n\
                   s6-rc: info: service colord.service successfully stopped\n\
                   s6-rc: info: service colord.service: starting\n\
                   s6-rc: info: dry run: service gdm.service: stopping\n\
                   s6-rc: info: service colord.service.log: stopping\n\
                   s6-rc-update: info: successfully switched to new database\n";
        assert_eq!(update_stops(out), ["colord.service", "colord.service.log"]);
        assert!(update_stops("s6-rc-update: info: computing state adjustments\n").is_empty());
    }

    /// The new loggers get pipes, the removed ones' and half a pair go,
    /// what is whole or not s6-rc's stays.
    #[test]
    fn pipe_repairs_new_and_leftover() {
        let list = "pipe:s6rc-r-kept.service.log\npipe:s6rc-w-kept.service.log\n\
                    pipe:s6rc-r-a\\\\x2db.service.log\npipe:s6rc-w-a\\\\x2db.service.log\n\
                    pipe:s6rc-w-half.service.log\n\
                    pipe:s6rc-r-gone.service.log\npipe:s6rc-w-gone.service.log\n\
                    pipe:s6-rc-r/s6-svscan-log\nunix:/run/x\n";
        let autofilled =
            "kept.service.log\na\\x2db.service.log\nhalf.service.log\nnew.service.log\n";
        let (missing, extra) = pipe_repairs(autofilled, list);
        assert_eq!(missing, ["half.service.log", "new.service.log"]);
        assert_eq!(
            extra,
            [
                "pipe:s6rc-r-gone.service.log",
                "pipe:s6rc-w-gone.service.log",
                "pipe:s6rc-w-half.service.log"
            ]
        );
        assert_eq!(pipe_repairs("", ""), (vec![], vec![]));
    }

    /// After s6-rc-update's failed linking, only directories that still
    /// have a supervisor get their link back.
    #[test]
    fn relink_supervised_only_locked() {
        use std::io::{BufRead, Write};
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-relink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let live = tmp.join("live");
        for n in ["run.service", "new.service", "kept.service"] {
            fs::create_dir_all(live.join("servicedirs").join(n).join("supervise")).unwrap();
            fs::write(live.join("servicedirs").join(n).join("supervise/lock"), "").unwrap();
        }
        fs::create_dir_all(live.join("scandir")).unwrap();
        fs::write(live.join("prefix"), "").unwrap();
        std::os::unix::fs::symlink("elsewhere", live.join("scandir/kept.service")).unwrap();
        // A supervisor's fcntl lock, held by another process.
        let mut child = Command::new("python3")
            .args(["-c", "import fcntl,sys; f=open(sys.argv[1],'w'); fcntl.lockf(f, fcntl.LOCK_EX); print('locked', flush=True); sys.stdin.read()"])
            .arg(live.join("servicedirs/run.service/supervise/lock"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "locked");

        relink_supervised(&live);
        assert_eq!(
            fs::read_link(live.join("scandir/run.service")).unwrap(),
            live.join("servicedirs/run.service")
        );
        assert!(fs::symlink_metadata(live.join("scandir/new.service")).is_err());
        assert_eq!(
            fs::read_link(live.join("scandir/kept.service")).unwrap(),
            Path::new("elsewhere")
        );
        let _ = child.stdin.take().unwrap().write_all(b"");
        let _ = child.wait();
        let _ = fs::remove_dir_all(&tmp);
    }
}
