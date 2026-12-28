//! initconvert-linkwatch: unblocks s6-rc-update and s6-svlink when they wait
//! for a supervisor's start event that came before they listened.
//!
//! s6_supervise_link_names() (s6 2.15) first notes which service
//! directories already have a supervisor, then subscribes to the others'
//! event/ fifodirs, links them and waits for each one's "s". s6-svscan may
//! start a supervisor in between (respawning one that s6-rc-update just
//! stopped, through the link it just made): its "s" goes to nobody, and the
//! wait never ends (s6-rc-update has no timeout unless given -t), holding
//! s6-rc's lock. When such a wait has lasted --after seconds, this writes
//! the missed "s" into each fifo the waiting s6-ftrigrd holds, for the
//! directories whose supervisor runs (holds supervise/lock). Nothing else is
//! touched: a fifo whose event already came gets a duplicate, which the
//! waiter has stopped looking at.
//!
//! The same window has a second victim: a start. `s6-rc change` runs
//! `s6-svlisten -u|-U ... DIR s6-svc -u -- DIR`; when DIR's supervisor is
//! not running at that moment (s6-svscan is replacing it after an
//! s6-rc-update), s6-svc's command reaches nobody, and s6-svlisten waits for
//! an up event of a service nobody asked up, until its timeout, holding
//! s6-rc's lock. When such a wait has lasted --after seconds, the service's
//! supervisor runs, and `s6-svstat` says it was never started and isn't
//! wanted up, this sends the command again, the `u` that `s6-svc -u` writes
//! into supervise/control. A service that ran and went down is left alone.
//!
//! Only waiters that run entirely as our own user are considered (root on
//! the real system): a process's name is anyone's to choose. The event is
//! written through the waiter's own descriptor (/proc/PID/fd/N), never by
//! path, and only into a FIFO of our user that is the file the path names.
//!
//! The start command can only go by path, so a start's waiter must also be in
//! our own mount, PID and user namespaces: root in a container or a sandboxed
//! service has our uid too. The command goes only into the control FIFO of
//! the directory that holds the waiter's fifo, and no symlink is followed to
//! it.
//!
//! Standalone: reads no configuration. Polls /proc.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::Duration;

use rustix::fs::{open, openat2, statat, AtFlags, Mode, OFlags, ResolveFlags};
use rustix::process::{fcntl_getlk, Flock, FlockType};

const USAGE: &str = "\
usage: initconvert-linkwatch [--after SECONDS] [--interval SECONDS] [--under DIR] [--once]

  --after SECONDS     how long a wait lasts before it is unblocked (default 10)
  --interval SECONDS  how often to look (default 2)
  --under DIR         only service directories below DIR (a test's own s6 tree)
  --once              look once and exit
";

/// The programs whose s6-ftrigrd waits in s6_supervise_link_names().
const WAITERS: [&str; 2] = ["s6-rc-update", "s6-svlink"];
/// The program whose s6-ftrigrd waits for a service to come up.
const START_WAITER: &str = "s6-svlisten";

/// Whether a command line (NUL-separated, /proc/PID/cmdline) is an
/// s6-svlisten that sent `s6-svc -u`: `... -- DIR s6-svc -u -- DIR`.
fn sends_up(cmdline: &[u8]) -> bool {
    let args: Vec<&[u8]> = cmdline.split(|&b| b == 0).collect();
    args.windows(2)
        .any(|w| w[1] == b"-u" && (w[0] == b"s6-svc" || w[0].ends_with(b"/s6-svc")))
}

/// Whether `s6-svstat`'s line is that of a service that was never started
/// and isn't wanted up: "down (not started yet) N seconds", with no
/// "want up".
fn never_asked_up(svstat: &str) -> bool {
    svstat.starts_with("down (not started yet)") && !svstat.contains("want up")
}

/// Send the start command the waiter's s6-svc lost, if s6-svstat still says
/// nobody asked `svc` up. `fd_link` and `fifo`: as for send_event().
fn send_up(svc: &Path, fd_link: &Path, fifo: &Path, uid: u32) -> Result<bool, String> {
    let out = std::process::Command::new("s6-svstat")
        .arg("--")
        .arg(svc)
        .output()
        .map_err(|e| format!("s6-svstat: {e}"))?;
    if !out.status.success() || !never_asked_up(&String::from_utf8_lossy(&out.stdout)) {
        return Ok(false);
    }
    open_control(svc, fd_link, fifo, uid)
        .and_then(|mut control| control.write_all(b"u"))
        .map_err(|e| format!("supervise/control: {e}"))?;
    Ok(true)
}

/// Open the service directory's supervise/control for writing. Not left to
/// s6-svc: it takes a path and follows symlinks, and `svc` is only the text
/// of the waiter's descriptor `fd_link`. The directory opened must hold the
/// waiter's own fifo, and control must be a FIFO reached without a symlink.
fn open_control(svc: &Path, fd_link: &Path, fifo: &Path, uid: u32) -> std::io::Result<fs::File> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let dir = open(
        svc,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let got = fs::metadata(fd_link)?;
    let name = Path::new("event").join(fifo.file_name().unwrap_or_default());
    let named = statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW)?;
    if !got.file_type().is_fifo()
        || got.uid() != uid
        || (got.dev(), got.ino()) != (named.st_dev, named.st_ino)
    {
        return Err(std::io::Error::other("not the waiter's fifo, left alone"));
    }
    let control = fs::File::from(openat2(
        &dir,
        "supervise/control",
        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    if !control.metadata()?.file_type().is_fifo() {
        return Err(std::io::Error::other("not a fifo, left alone"));
    }
    Ok(control)
}

fn die(msg: &str) -> ! {
    eprintln!("initconvert-linkwatch: {msg}");
    exit(1)
}

/// The parent PID and start time (clock ticks after boot) in a
/// /proc/PID/stat line.
fn parse_stat(s: &str) -> Option<(u32, u64)> {
    // comm (field 2) may hold spaces and parentheses: fields after the last ')'.
    let rest = &s[s.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some((f.get(1)?.parse().ok()?, f.get(19)?.parse().ok()?))
}

/// Whether every uid of the process (real, effective, saved, fs) is `uid`.
fn runs_as(proc_dir: &Path, pid: u32, uid: u32) -> bool {
    let Ok(s) = fs::read_to_string(proc_dir.join(pid.to_string()).join("status")) else {
        return false;
    };
    let Some(line) = s.lines().find_map(|l| l.strip_prefix("Uid:")) else {
        return false;
    };
    let ids: Vec<&str> = line.split_whitespace().collect();
    ids.len() == 4 && ids.iter().all(|i| i.parse() == Ok(uid))
}

/// Whether the process is in our own mount, PID and user namespaces. One in
/// others (a container, a sandboxed service) may be confined though its uid is
/// ours, and its descriptors' paths are those of its own mounts.
fn in_our_namespaces(proc_dir: &Path, pid: u32) -> bool {
    ["mnt", "pid", "user"].iter().all(|kind| {
        let ns = |who: &str| fs::read_link(proc_dir.join(who).join("ns").join(kind));
        match ns("self") {
            Ok(ours) => ns(&pid.to_string()).is_ok_and(|theirs| theirs == ours),
            // A kernel built without this kind has no such file for anyone.
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    })
}

/// Write the start event through the waiter's descriptor `fd_link`
/// (/proc/PID/fd/N): only if it is a FIFO owned by `uid` and the same file
/// as `fifo`, the path it was selected by.
fn send_event(fd_link: &Path, fifo: &Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let mut f = fs::OpenOptions::new()
        .write(true)
        .custom_flags(OFlags::NONBLOCK.bits() as i32)
        .open(fd_link)?;
    let got = f.metadata()?;
    let named = fs::metadata(fifo)?;
    if !got.file_type().is_fifo()
        || got.uid() != uid
        || (got.dev(), got.ino()) != (named.dev(), named.ino())
    {
        return Err(std::io::Error::other("not the waiter's fifo, left alone"));
    }
    f.write_all(b"s")
}

fn comm(proc_dir: &Path, pid: u32) -> Option<String> {
    fs::read_to_string(proc_dir.join(pid.to_string()).join("comm"))
        .ok()
        .map(|s| s.trim_end().to_string())
}

/// Whether another process holds a lock on `path`, as skalibs'
/// fd_islocked() asks (s6-supervise's supervise/lock, fcntl locks).
fn lock_held(path: &Path) -> bool {
    // The directory is what a waiter's descriptor names: a FIFO there would
    // block the open.
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32)
        .open(path);
    let Ok(f) = f else { return false };
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    matches!(
        fcntl_getlk(&f, &Flock::from(FlockType::ReadLock)),
        Ok(Some(_))
    )
}

/// The service directory of an s6-ftrigrd fifo: DIR/event/ftrig1:...
fn servicedir_of(fifo: &Path) -> Option<&Path> {
    let name = fifo.file_name()?.to_str()?;
    let event = fifo.parent()?;
    (name.starts_with("ftrig1:") && event.file_name()? == "event").then(|| event.parent())?
}

struct Watch {
    proc_dir: PathBuf,
    after: f64,
    hz: f64,
    under: Option<PathBuf>,
    /// Our uid: waiters (and their parents) must run as it.
    uid: u32,
    /// (s6-ftrigrd PID, fifo) already sent to.
    sent: HashSet<(u32, PathBuf)>,
    /// PIDs that were something else than s6-ftrigrd, and how often: after
    /// two looks (one may fall between a fork and its exec) their name isn't
    /// read again. Reading every process's name each time was two thirds of
    /// uinitconverter's CPU use at idle.
    others: HashMap<u32, u8>,
}

impl Watch {
    /// Look once; returns the fifos written to.
    fn scan(&mut self) -> Vec<PathBuf> {
        let mut done = Vec::new();
        let Some(uptime) = fs::read_to_string(self.proc_dir.join("uptime"))
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        else {
            return done;
        };
        let mut alive = HashSet::new();
        let mut others = HashMap::new();
        let Ok(dir) = fs::read_dir(&self.proc_dir) else {
            return done;
        };
        for e in dir.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let seen = self.others.get(&pid).copied().unwrap_or(0);
            if seen >= 2 {
                others.insert(pid, seen);
                continue;
            }
            if comm(&self.proc_dir, pid).as_deref() != Some("s6-ftrigrd") {
                others.insert(pid, seen + 1);
                continue;
            }
            let Some((ppid, start)) = fs::read_to_string(e.path().join("stat"))
                .ok()
                .as_deref()
                .and_then(parse_stat)
            else {
                continue;
            };
            let Some(parent) = comm(&self.proc_dir, ppid)
                .filter(|c| WAITERS.contains(&c.as_str()) || c == START_WAITER)
            else {
                continue;
            };
            let start_waiter = parent == START_WAITER;
            if start_waiter
                && !fs::read(self.proc_dir.join(ppid.to_string()).join("cmdline"))
                    .is_ok_and(|c| sends_up(&c))
            {
                continue;
            }
            if !runs_as(&self.proc_dir, pid, self.uid) || !runs_as(&self.proc_dir, ppid, self.uid) {
                continue;
            }
            // Only for a start: the event goes through the waiter's own
            // descriptor, and s6-rc-update's wait has no timeout.
            if start_waiter
                && !(in_our_namespaces(&self.proc_dir, pid)
                    && in_our_namespaces(&self.proc_dir, ppid))
            {
                continue;
            }
            alive.insert(pid);
            let waited = uptime - start as f64 / self.hz;
            if waited < self.after {
                continue;
            }
            // (fifo, descriptor): each fifo is open twice (read end and
            // s6-ftrigrd's own writer); one descriptor is enough.
            let mut fifos: Vec<(PathBuf, PathBuf)> = fs::read_dir(e.path().join("fd"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|fd| Some((fs::read_link(fd.path()).ok()?, fd.path())))
                .filter(|(p, _)| {
                    !p.to_string_lossy().ends_with(" (deleted)") && servicedir_of(p).is_some()
                })
                .filter(|(p, _)| self.under.as_ref().is_none_or(|u| p.starts_with(u)))
                .collect();
            fifos.sort();
            fifos.dedup_by(|a, b| a.0 == b.0);
            for (fifo, fd_link) in fifos {
                let svc = servicedir_of(&fifo).unwrap();
                if self.sent.contains(&(pid, fifo.clone()))
                    || !lock_held(&svc.join("supervise/lock"))
                {
                    continue;
                }
                self.sent.insert((pid, fifo.clone()));
                if start_waiter {
                    match send_up(svc, &fd_link, &fifo, self.uid) {
                        Ok(true) => {
                            eprintln!(
                                "initconvert-linkwatch: {parent} (pid {ppid}) waited {waited:.0} s for {} to come up, but nobody asked it up (its supervisor started after the command): sent s6-svc -u",
                                svc.display()
                            );
                            done.push(fifo);
                        }
                        Ok(false) => {}
                        Err(err) => eprintln!("initconvert-linkwatch: {}: {err}", svc.display()),
                    }
                    continue;
                }
                match send_event(&fd_link, &fifo, self.uid) {
                    Ok(()) => {
                        eprintln!(
                            "initconvert-linkwatch: {parent} (pid {ppid}) waited {waited:.0} s for {}, whose supervisor runs: sent its start event",
                            svc.display()
                        );
                        done.push(fifo);
                    }
                    Err(err) => eprintln!("initconvert-linkwatch: {}: {err}", fifo.display()),
                }
            }
        }
        self.sent.retain(|(pid, _)| alive.contains(pid));
        // Only those still there: a PID used again is looked at afresh.
        self.others = others;
        done
    }
}

/// The unit of the start time in /proc/PID/stat.
fn clock_ticks() -> f64 {
    rustix::param::clock_ticks_per_second() as f64
}

fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn main() {
    let mut after = 10.0;
    let mut interval = 2.0;
    let mut once = false;
    let mut under = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut secs = || {
            it.next()
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| *v > 0.0)
                .unwrap_or_else(|| die(&format!("{a} needs a number of seconds")))
        };
        match a.as_str() {
            "--after" => after = secs(),
            "--interval" => interval = secs(),
            "--under" => {
                let d = it
                    .next()
                    .unwrap_or_else(|| die("--under needs a directory"));
                under = Some(fs::canonicalize(&d).unwrap_or_else(|e| die(&format!("{d}: {e}"))));
            }
            "--once" => once = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            o => die(&format!("unknown option {o}")),
        }
    }
    let mut w = Watch {
        proc_dir: PathBuf::from("/proc"),
        after,
        hz: clock_ticks(),
        under,
        uid: effective_uid(),
        sent: HashSet::new(),
        others: HashMap::new(),
    };
    loop {
        w.scan();
        if once {
            break;
        }
        std::thread::sleep(Duration::from_secs_f64(interval));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read};
    use std::process::{Command, Stdio};

    fn make_fifo(p: &Path) {
        use rustix::fs::{mknodat, FileType, CWD};
        mknodat(CWD, p, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    }

    #[test]
    fn clock_and_uid() {
        // USER_HZ on every Linux this runs on.
        assert_eq!(clock_ticks(), 100.0);
        use std::os::unix::fs::MetadataExt;
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-lw-uid-{}", std::process::id()));
        fs::write(&tmp, "").unwrap();
        assert_eq!(fs::metadata(&tmp).unwrap().uid(), effective_uid());
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn a_lock_only_counts_if_someone_holds_it() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-lw-lock-{}", std::process::id()));
        fs::write(&tmp, "").unwrap();
        assert!(!lock_held(&tmp), "nobody holds it");
        assert!(!lock_held(&tmp.join("missing")), "no file");
        let _ = fs::remove_file(&tmp);
    }

    /// A fifo nobody reads: the event fails at once instead of blocking, which
    /// would stop the whole watch.
    #[test]
    fn writing_to_a_fifo_without_a_reader_doesnt_block() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-lw-fifo-{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        make_fifo(&tmp);
        let e = send_event(&tmp, &tmp, effective_uid()).unwrap_err();
        assert_eq!(
            e.raw_os_error(),
            Some(rustix::io::Errno::NXIO.raw_os_error())
        );
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn a_fifo_for_a_lock_doesnt_block() {
        let tmp = std::env::temp_dir().join(format!(
            "uinitconverter-lw-lock-fifo-{}",
            std::process::id()
        ));
        let _ = fs::remove_file(&tmp);
        make_fifo(&tmp);
        assert!(!lock_held(&tmp));
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn a_start_that_lost_its_command() {
        assert!(sends_up(
            b"s6-svlisten\0-U\0-t\0105000\0--\0/run/s6-rc/servicedirs/a\0\0s6-svc\0-u\0--\0/run/s6-rc/servicedirs/a\0"
        ));
        assert!(sends_up(
            b"s6-svlisten\0-u\0--\0/d\0\0/usr/bin/s6-svc\0-u\0--\0/d\0"
        ));
        // A stop, and a listener that sends nothing.
        assert!(!sends_up(
            b"s6-svlisten\0-D\0--\0/d\0\0s6-svc\0-d\0--\0/d\0"
        ));
        assert!(!sends_up(b"s6-svlisten\0-u\0--\0/d\0\0true\0"));
        assert!(never_asked_up("down (not started yet) 6 seconds\n"));
        // Asked up (it will come), or it ran and went down: not ours.
        assert!(!never_asked_up(
            "down (not started yet) 6 seconds, want up\n"
        ));
        assert!(!never_asked_up(
            "down (exitcode 1) 6 seconds, normally up, ready 6 seconds\n"
        ));
        assert!(!never_asked_up("up (pid 12 pgid 12) 6 seconds\n"));
    }

    /// The start command goes into the control fifo of the directory that
    /// holds the waiter's fifo, and nowhere a symlink or a name leads.
    #[test]
    fn a_start_command_goes_only_to_the_waiters_directory() {
        use std::os::unix::fs::symlink;
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-lw-control-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let me = effective_uid();
        let name = "event/ftrig1:@40000000:abc";
        let service = |svc: &str| {
            let d = tmp.join(svc);
            fs::create_dir_all(d.join("event")).unwrap();
            fs::create_dir_all(d.join("supervise")).unwrap();
            make_fifo(&d.join(name));
            make_fifo(&d.join("supervise/control"));
            // As s6-supervise: reads its control fifo and holds a writer.
            let reader = fs::OpenOptions::new()
                .read(true)
                .custom_flags(OFlags::NONBLOCK.bits() as i32)
                .open(d.join("supervise/control"))
                .unwrap();
            let writer = fs::OpenOptions::new()
                .write(true)
                .open(d.join("supervise/control"))
                .unwrap();
            (d, reader, writer)
        };
        let (a, mut a_reads, _a_writer) = service("a");
        let (b, mut b_reads, _b_writer) = service("b");
        let received = |r: &mut fs::File| {
            let mut buf = [0; 8];
            r.read(&mut buf).map_or(0, |n| n)
        };
        // The waiter's descriptor, as /proc/PID/fd/N leads to its fifo.
        let fd = tmp.join("fd");
        symlink(a.join(name), &fd).unwrap();
        let send = |svc: &Path, uid: u32| {
            open_control(svc, &fd, &svc.join(name), uid).and_then(|mut c| c.write_all(b"u"))
        };

        send(&a, me).unwrap();
        assert_eq!(received(&mut a_reads), 1);
        // Another directory than the one that holds the waiter's fifo, and
        // a fifo of another user.
        assert!(send(&b, me).is_err());
        assert!(send(&a, me.wrapping_add(1)).is_err());
        // The directory itself, supervise and control as symlinks to b's.
        let link = tmp.join("link");
        symlink(&a, &link).unwrap();
        assert!(send(&link, me).is_err());
        fs::rename(a.join("supervise"), a.join("real")).unwrap();
        symlink(b.join("supervise"), a.join("supervise")).unwrap();
        assert!(send(&a, me).is_err());
        fs::remove_file(a.join("supervise")).unwrap();
        fs::create_dir(a.join("supervise")).unwrap();
        symlink(b.join("supervise/control"), a.join("supervise/control")).unwrap();
        assert!(send(&a, me).is_err());
        // Control as a symlink to a file, and as a file.
        let file = tmp.join("file");
        fs::write(&file, "root:").unwrap();
        fs::remove_file(a.join("supervise/control")).unwrap();
        symlink(&file, a.join("supervise/control")).unwrap();
        assert!(send(&a, me).is_err());
        fs::remove_file(a.join("supervise/control")).unwrap();
        fs::rename(&file, a.join("supervise/control")).unwrap();
        assert!(send(&a, me).is_err());
        assert_eq!(fs::read(a.join("supervise/control")).unwrap(), b"root:");
        assert_eq!(received(&mut a_reads), 0);
        assert_eq!(received(&mut b_reads), 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stat_fields() {
        let s = "77 (s6 (x) y) S 42 77 77 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        assert_eq!(parse_stat(s), Some((42, 12345)));
        assert_eq!(parse_stat("1 (init) S"), None);
    }

    #[test]
    fn namespaces_other_than_ours() {
        let tmp = std::env::temp_dir().join(format!("uinitconverter-lw-ns-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let link = |who: &str, kind: &str, target: &str| {
            let d = tmp.join(who).join("ns");
            fs::create_dir_all(&d).unwrap();
            let _ = fs::remove_file(d.join(kind));
            std::os::unix::fs::symlink(target, d.join(kind)).unwrap();
        };
        for who in ["self", "7"] {
            for kind in ["mnt", "pid", "user"] {
                link(who, kind, &format!("{kind}:[1]"));
            }
        }
        assert!(in_our_namespaces(&tmp, 7));
        for kind in ["mnt", "pid", "user"] {
            link("7", kind, &format!("{kind}:[2]"));
            assert!(!in_our_namespaces(&tmp, 7), "another {kind} namespace");
            link("7", kind, &format!("{kind}:[1]"));
        }
        assert!(!in_our_namespaces(&tmp, 8), "gone");
        // A kernel without user namespaces.
        fs::remove_file(tmp.join("self/ns/user")).unwrap();
        fs::remove_file(tmp.join("7/ns/user")).unwrap();
        assert!(in_our_namespaces(&tmp, 7));
        let _ = fs::remove_dir_all(&tmp);
        // The real /proc: this process is in its own namespaces.
        assert!(in_our_namespaces(Path::new("/proc"), std::process::id()));
    }

    #[test]
    fn fifo_paths() {
        assert_eq!(
            servicedir_of(Path::new("/l/sd/a.service/event/ftrig1:@4000:xY")),
            Some(Path::new("/l/sd/a.service"))
        );
        assert_eq!(
            servicedir_of(Path::new("/l/sd/a.service/event/.ftrig1:@4000:xY")),
            None
        );
        assert_eq!(
            servicedir_of(Path::new("/l/sd/a.service/other/ftrig1:@4000:xY")),
            None
        );
    }

    /// A fake /proc: an s6-ftrigrd of an s6-rc-update, waiting long enough,
    /// with fifos in a supervised and an unsupervised service directory.
    #[test]
    fn sends_once_to_supervised_only() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-linkwatch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let proc_dir = tmp.join("proc");
        let fifo = |svc: &str| {
            let d = tmp.join(svc).join("event");
            fs::create_dir_all(&d).unwrap();
            fs::create_dir_all(tmp.join(svc).join("supervise")).unwrap();
            fs::write(tmp.join(svc).join("supervise/lock"), "").unwrap();
            let p = d.join("ftrig1:@40000000:abc");
            make_fifo(&p);
            p
        };
        let (up, down) = (fifo("up.service"), fifo("down.service"));
        let me = effective_uid();
        let namespaces = |who: &str, mnt: &str| {
            let d = proc_dir.join(who).join("ns");
            fs::create_dir_all(&d).unwrap();
            for (kind, target) in [("mnt", mnt), ("pid", "pid:[2]"), ("user", "user:[3]")] {
                let _ = fs::remove_file(d.join(kind));
                std::os::unix::fs::symlink(target, d.join(kind)).unwrap();
            }
        };
        namespaces("self", "mnt:[1]");
        let proc_as = |pid: u32, comm: &str, ppid: u32, start: u64, uid: u32| {
            namespaces(&pid.to_string(), "mnt:[1]");
            let d = proc_dir.join(pid.to_string());
            fs::create_dir_all(d.join("fd")).unwrap();
            fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
            fs::write(
                d.join("status"),
                format!("Name:\t{comm}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
            )
            .unwrap();
            fs::write(
                d.join("stat"),
                format!("{pid} ({comm}) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {start} 0 0"),
            )
            .unwrap();
            d
        };
        let proc_entry =
            |pid: u32, comm: &str, ppid: u32, start: u64| proc_as(pid, comm, ppid, start, me);
        proc_entry(50, "s6-rc-update", 1, 0);
        let d = proc_entry(100, "s6-ftrigrd", 50, 100);
        for (i, f) in [&up, &up, &down].iter().enumerate() {
            std::os::unix::fs::symlink(f, d.join("fd").join((3 + i).to_string())).unwrap();
        }
        // Another program's s6-ftrigrd (s6-rc waiting for a service) is left alone.
        proc_entry(60, "s6-rc", 1, 0);
        let d2 = proc_entry(101, "s6-ftrigrd", 60, 100);
        std::os::unix::fs::symlink(&up, d2.join("fd/3")).unwrap();
        // Anyone can call a process s6-ftrigrd: one running as another
        // user is left alone, though its parent is our s6-rc-update.
        let d3 = proc_as(102, "s6-ftrigrd", 50, 100, me.wrapping_add(1));
        std::os::unix::fs::symlink(&up, d3.join("fd/3")).unwrap();
        // An s6-rc-update in another mount namespace still gets its event.
        let elsewhere = tmp.join("up.service/event/ftrig1:@40000000:elsewhere");
        make_fifo(&elsewhere);
        proc_entry(51, "s6-rc-update", 1, 0);
        namespaces("51", "mnt:[9]");
        let d4 = proc_entry(103, "s6-ftrigrd", 51, 100);
        std::os::unix::fs::symlink(&elsewhere, d4.join("fd/3")).unwrap();
        namespaces("103", "mnt:[9]");
        // A start's waiter doesn't get its command if it (105) or its parent
        // (106) is in another mount namespace (a sandboxed service); 104 is in
        // ours.
        for (listener, mnt) in [(52, "mnt:[1]"), (53, "mnt:[9]")] {
            let d = proc_entry(listener, START_WAITER, 1, 0);
            fs::write(
                d.join("cmdline"),
                b"s6-svlisten\0-U\0--\0/d\0\0s6-svc\0-u\0--\0/d\0",
            )
            .unwrap();
            namespaces(&listener.to_string(), mnt);
        }
        for (pid, listener, mnt) in [
            (104, 52, "mnt:[1]"),
            (105, 52, "mnt:[9]"),
            (106, 53, "mnt:[1]"),
        ] {
            let d = proc_entry(pid, "s6-ftrigrd", listener, 100);
            std::os::unix::fs::symlink(&up, d.join("fd/3")).unwrap();
            namespaces(&pid.to_string(), mnt);
        }
        // A descriptor of the right name that is no fifo is not written to.
        let reg = tmp.join("up.service/event/ftrig1:@40000000:reg");
        fs::write(&reg, "").unwrap();
        std::os::unix::fs::symlink(&reg, d.join("fd/6")).unwrap();
        fs::write(proc_dir.join("uptime"), "20.5 1.0\n").unwrap();

        // The supervisor's lock, held by another process.
        let mut child = Command::new("python3")
            .args(["-c", "import fcntl,sys; f=open(sys.argv[1],'w'); fcntl.lockf(f, fcntl.LOCK_EX); print('locked', flush=True); sys.stdin.read()"])
            .arg(tmp.join("up.service/supervise/lock"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "locked");
        // The waiters' read ends.
        let read_end = |fifo: &Path| {
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(OFlags::NONBLOCK.bits() as i32)
                .open(fifo)
                .unwrap()
        };
        let (mut reader, mut elsewhere_reader) = (read_end(&up), read_end(&elsewhere));

        // Started at 100 ticks = 1 s, so waited 19.5 s: not yet with --after 30.
        let mut w = Watch {
            proc_dir: proc_dir.clone(),
            after: 30.0,
            hz: 100.0,
            under: None,
            uid: me,
            sent: HashSet::new(),
            others: HashMap::new(),
        };
        assert!(w.scan().is_empty());
        w.after = 10.0;
        w.under = Some(tmp.join("elsewhere"));
        assert!(w.scan().is_empty(), "not below --under");
        w.under = Some(tmp.clone());
        let mut sent_to = w.scan();
        sent_to.sort();
        assert_eq!(sent_to, vec![up.clone(), elsewhere.clone()]);
        for r in [&mut reader, &mut elsewhere_reader] {
            let mut got = Vec::new();
            let _ = r.read_to_end(&mut got);
            assert_eq!(got, b"s");
        }
        // Which start waiters got as far as send_up() (it sends nothing here:
        // no supervisor wrote this directory's supervise/status).
        let tried = |pid: u32| w.sent.contains(&(pid, up.clone()));
        assert!(tried(104), "a start's waiter in our namespaces");
        assert!(!tried(105), "a start's waiter in another namespace");
        assert!(!tried(106), "a start's waiter whose parent is in another");
        assert!(w.scan().is_empty(), "sent once only");
        // Others are read twice, then no more; gone, they are forgotten.
        assert_eq!(w.others.get(&50), Some(&2));
        assert!(!w.others.contains_key(&100), "a waiter is always looked at");
        fs::rename(proc_dir.join("60"), tmp.join("gone")).unwrap();
        w.scan();
        assert!(!w.others.contains_key(&60));
        proc_entry(60, "bash", 1, 0);
        w.scan();
        fs::write(proc_dir.join("60/comm"), "s6-ftrigrd\n").unwrap();
        w.scan();
        assert!(!w.others.contains_key(&60), "exec after the first look");
        assert_eq!(
            fs::read(&reg).unwrap(),
            b"",
            "a regular file is never written"
        );

        drop(child.stdin.take());
        let _ = child.wait();
        let _ = fs::remove_dir_all(&tmp);
    }
}
