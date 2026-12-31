//! s6-supervise's files: the lock and the status file.

use super::*;

/// Whether another process holds a lock on `path`, as skalibs' fd_islocked()
/// asks (s6-rc's change lock, s6-supervise's supervise/lock).
pub fn lock_held(path: &Path) -> bool {
    lock_holder(path).is_some()
}

/// The process that holds a write lock on `path`. skalibs locks with
/// fcntl(); F_GETLK only looks, and names the holder.
pub fn lock_holder(path: &Path) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(path).ok()?;
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_RDLCK as libc::c_short;
    fl.l_whence = libc::SEEK_SET as libc::c_short;
    let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETLK, &mut fl) };
    (r == 0 && fl.l_type != libc::F_UNLCK as libc::c_short).then_some(fl.l_pid)
}

/// A read lock on `path`, as skalibs' fd_lock() takes it, held until the
/// file is dropped: with it on s6-rc's live `lock`, no change starts, and
/// `s6-rc list` still answers. Waits for a change that runs, as `s6-rc -b`
/// does. fcntl()'s locks go when this process closes any descriptor of the
/// file: don't ask lock_held() about it meanwhile.
pub fn lock_shared(path: &Path) -> std::io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let f = fs::File::open(path)?;
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_RDLCK as libc::c_short;
    fl.l_whence = libc::SEEK_SET as libc::c_short;
    while unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLKW, &fl) } == -1 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(f)
}

/// The oneshots that s6-rc is starting: `initconvert-runner up` below its
/// oneshot runner (s6-ipcserverd, s6-sudod, the runner), with their
/// arguments. Without mounts and swap: ending mount(8) half way gains
/// nothing.
pub fn starting_oneshots(live: &Path) -> Vec<(u32, Vec<String>)> {
    let SvRead::Status(s) = svstatus(&live.join("servicedirs/s6rc-oneshot-runner")) else {
        return Vec::new();
    };
    proc_children(s.pid)
        .into_iter()
        .flat_map(|p| [vec![p], proc_children(p)].concat())
        .map(|p| (p, proc_argv(p)))
        .filter(|(_, a)| {
            a.first().is_some_and(|a| a.ends_with("initconvert-runner"))
                && a.iter().any(|a| a == crate::config::runner_cmd::UP)
                && !a
                    .last()
                    .is_some_and(|u| u.ends_with(".mount") || u.ends_with(".swap"))
        })
        .collect()
}

/// A service's state as s6-supervise records it in `DIR/supervise/status`
/// (s6's s6_svstatus_t: two TAI64N stamps, the pid as 8 bytes big-endian
/// at 24, the wait status at 32, flags at 34: 2 finishing, 4 want up,
/// 8 ready), read as s6-svstat reads it, without starting a process (a
/// shutdown started ~100 s6-svstat a second, work_history part 186).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SvStatus {
    /// s6-svstat's `up`: a pid, not finishing.
    pub up: bool,
    pub wanted_up: bool,
    /// s6-svstat's `ready`: a pid and the ready flag.
    pub ready: bool,
    pub pid: u32,
}

pub const S6_SVSTATUS_SIZE: usize = 35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvRead {
    /// No s6-supervise holds DIR/supervise/lock (s6-svstat fails then).
    NotSupervised,
    Status(SvStatus),
    /// A status file of another size (another s6 version): ask s6-svstat.
    Unknown,
}

pub fn svstatus(dir: &Path) -> SvRead {
    if !lock_held(&dir.join("supervise/lock")) {
        return SvRead::NotSupervised;
    }
    match fs::read(dir.join("supervise/status")) {
        Ok(b) if b.len() == S6_SVSTATUS_SIZE => SvRead::Status(svstatus_unpack(&b)),
        _ => SvRead::Unknown,
    }
}

pub fn svstatus_unpack(b: &[u8]) -> SvStatus {
    let pid = u64::from_be_bytes(b[24..32].try_into().unwrap());
    let flags = b[34];
    let pid = u32::try_from(pid).unwrap_or(0);
    let up = pid != 0 && flags & 2 == 0;
    SvStatus {
        up,
        wanted_up: flags & 4 != 0,
        ready: pid != 0 && flags & 8 != 0,
        pid,
    }
}

/// s6-svstat on the current directory (finish runs in the service dir):
/// false once the service was told to stay down (s6-svc -d).
pub fn wanted_up() -> bool {
    match svstatus(std::path::Path::new(".")) {
        SvRead::Status(s) => return s.wanted_up,
        SvRead::NotSupervised => return true,
        SvRead::Unknown => {}
    }
    std::process::Command::new(crate::tools::path("s6-svstat"))
        .args(["-o", "wantedup", "."])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() != "false")
        .unwrap_or(true)
}

/// How many times the service died in the `interval_usec` before its latest
/// death, that one included: s6-supervise's death tally of the current
/// directory, as `s6-svdt` prints it (finish runs in the service dir, after
/// s6-supervise has recorded the death; so does run). None when there is no
/// tally.
pub fn recent_deaths(interval_usec: u64) -> Option<usize> {
    let out = std::process::Command::new(crate::tools::path("s6-svdt"))
        .arg(".")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| count_recent(&String::from_utf8_lossy(&out.stdout), interval_usec))
}

/// s6-svdt's lines are `TAI64N signal NAME` or `TAI64N exitcode N`. The
/// stamps are compared with each other, so no clock is converted.
fn count_recent(tally: &str, interval_usec: u64) -> usize {
    let stamps: Vec<u64> = tally
        .lines()
        .filter_map(|l| tai64n_usec(l.split_whitespace().next()?))
        .collect();
    let Some(&last) = stamps.iter().max() else {
        return 0;
    };
    stamps.iter().filter(|&&t| last - t < interval_usec).count()
}

/// A TAI64N label (`@`, 16 hex digits of seconds, 8 of nanoseconds) in µs.
fn tai64n_usec(label: &str) -> Option<u64> {
    let hex = label.strip_prefix('@')?;
    if hex.len() != 24 || !hex.is_ascii() {
        return None;
    }
    let secs = u64::from_str_radix(&hex[..16], 16).ok()? & ((1 << 62) - 1);
    let nanos = u64::from_str_radix(&hex[16..], 16).ok()?;
    secs.checked_mul(1_000_000)?.checked_add(nanos / 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(pid: u64, flags: u8) -> Vec<u8> {
        let mut b = vec![0u8; S6_SVSTATUS_SIZE];
        b[24..32].copy_from_slice(&pid.to_be_bytes());
        b[34] = flags;
        b
    }

    #[test]
    fn svstatus_unpack_matches_s6_svstat() {
        // up, want up, ready
        assert_eq!(
            svstatus_unpack(&pack(1234, 4 | 8)),
            SvStatus {
                up: true,
                wanted_up: true,
                ready: true,
                pid: 1234,
            }
        );
        // finishing: not up (s6-svstat's isup), still a pid
        let s = svstatus_unpack(&pack(99, 2));
        assert!(!s.up && !s.wanted_up && !s.ready);
        // down, want up (a restart pending)
        let s = svstatus_unpack(&pack(0, 4 | 8));
        assert!(!s.up && s.wanted_up && !s.ready && s.pid == 0);
    }

    #[test]
    fn svstatus_without_supervisor_or_with_another_format() {
        let d = std::env::temp_dir().join(format!("svstatus-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("supervise")).unwrap();
        fs::write(d.join("supervise/status"), pack(1, 4)).unwrap();
        // No one holds the lock.
        assert_eq!(svstatus(&d), SvRead::NotSupervised);
        // Hold it as s6-supervise does (a write lock on supervise/lock).
        let f = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(d.join("supervise/lock"))
            .unwrap();
        use std::os::fd::AsRawFd;
        let mut fl: libc::flock = unsafe { std::mem::zeroed() };
        fl.l_type = libc::F_WRLCK as libc::c_short;
        fl.l_whence = libc::SEEK_SET as libc::c_short;
        assert_eq!(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLK, &fl) }, 0);
        // The lock must be held by another process for F_GETLK to see it.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let holder = lock_holder(&d.join("supervise/lock"));
            let r = match svstatus(&d) {
                _ if holder != Some(unsafe { libc::getppid() }) => 3,
                SvRead::Status(s) if s.up && s.wanted_up && s.pid == 1 => {
                    fs::write(d.join("supervise/status"), [0u8; 20]).unwrap();
                    if svstatus(&d) == SvRead::Unknown {
                        0
                    } else {
                        2
                    }
                }
                _ => 1,
            };
            unsafe { libc::_exit(r) };
        }
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, 0) };
        assert_eq!(libc::WEXITSTATUS(st), 0);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn deaths_in_the_interval_before_the_last_one() {
        // 0 s, 3 s, 9.5 s and 12 s after 4000000069136c00.
        let tally = "@4000000069136c0000000000 exitcode 1\n\
                     @4000000069136c0300000000 signal SIGSEGV\n\
                     @4000000069136c091dcd6500 exitcode 0\n\
                     @4000000069136c0c00000000 exitcode 1\n";
        assert_eq!(count_recent(tally, 10_000_000), 3);
        assert_eq!(count_recent(tally, 1_000_000), 1);
        assert_eq!(count_recent(tally, 13_000_000), 4);
        assert_eq!(count_recent("", 10_000_000), 0);
        assert_eq!(count_recent("garbage line\n", 10_000_000), 0);
        assert_eq!(tai64n_usec("@400000000000000100000000"), Some(1_000_000));
        assert_eq!(tai64n_usec("4000000000000001"), None);
    }
}
