//! Small helpers shared by all subcommands.

use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

mod names;
mod privs;
mod process;
mod quote;
mod supervise;
mod syslog;
mod users;

pub use names::*;
pub use privs::*;
pub use process::*;
pub use quote::*;
pub use supervise::*;
pub use syslog::*;
pub use users::*;

/// The last OS error (errno) as text.
pub fn errno() -> String {
    std::io::Error::last_os_error().to_string()
}

pub fn fnmatch(pattern: &str, s: &str) -> bool {
    let (Ok(p), Ok(s)) = (CString::new(pattern), CString::new(s)) else {
        return false;
    };
    unsafe { libc::fnmatch(p.as_ptr(), s.as_ptr(), 0) == 0 }
}

pub fn now_realtime_usec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

pub fn now_monotonic_usec() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// Write a file atomically (tmp + rename).
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_mode(path, data, 0o666)
}

pub fn write_atomic_mode(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    {
        // One left by a process that was killed keeps its mode otherwise.
        let _ = fs::remove_file(&tmp);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
    }
    fs::rename(&tmp, path)
}

/// Take a file's access away from everybody but its owner.
pub fn close_to_others(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(mode) = fs::metadata(path).map(|m| m.permissions().mode()) else {
        return;
    };
    if mode & 0o077 != 0 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700));
    }
}

/// The text of the regular file `path` (or /dev/null), an error above `max`
/// bytes. Where a service's user can put something else, a FIFO would block
/// root, a device could do anything, and /dev/zero has no end.
pub fn read_regular(path: &Path, max: u64) -> io::Result<String> {
    text(read_regular_bytes(path, max)?)
}

fn text(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-8"))
}

/// read_regular() for a file that needn't be UTF-8 throughout.
pub fn read_regular_bytes(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let open = |p: &Path, flags| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(p)
    };
    let found = open(path, libc::O_PATH)?;
    let m = found.metadata()?;
    let null = m.file_type().is_char_device() && m.rdev() == libc::makedev(1, 3);
    if !m.is_file() && !null {
        return Err(io::Error::other("not a regular file"));
    }
    let own = format!("/proc/self/fd/{}", found.as_raw_fd());
    let file = match open(Path::new(&own), libc::O_NONBLOCK) {
        // A RootDirectory= without /proc.
        Err(e) if e.kind() == io::ErrorKind::NotFound => open(path, libc::O_NONBLOCK)?,
        r => r?,
    };
    read_limited_bytes(file, max)
}

/// The text of `file`, an error above `max` bytes.
pub fn read_limited(file: fs::File, max: u64) -> io::Result<String> {
    text(read_limited_bytes(file, max)?)
}

pub fn read_limited_bytes(file: fs::File, max: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::other("too large"));
    }
    Ok(bytes)
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn hostname() -> String {
    read_trimmed(Path::new("/proc/sys/kernel/hostname")).unwrap_or_default()
}

pub fn machine_id() -> String {
    read_trimmed(Path::new("/etc/machine-id")).unwrap_or_default()
}

pub fn boot_id() -> String {
    read_trimmed(Path::new("/proc/sys/kernel/random/boot_id"))
        .unwrap_or_default()
        .replace('-', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_regular_file_is_read() {
        let dir = std::env::temp_dir().join(format!("uinitconverter-reg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f");
        fs::write(&f, "12345").unwrap();
        assert_eq!(read_regular(&f, 5).unwrap(), "12345");
        assert!(read_regular(&f, 4).is_err());
        let link = |to: &str| {
            let l = dir.join("l");
            let _ = fs::remove_file(&l);
            std::os::unix::fs::symlink(to, &l).unwrap();
            read_regular(&l, 5)
        };
        assert_eq!(link("f").unwrap(), "12345");
        assert_eq!(link("/dev/null").unwrap(), "");
        assert!(link("/dev/zero").is_err());
        assert!(link(".").is_err());
        assert_eq!(link("none").unwrap_err().kind(), io::ErrorKind::NotFound);
        // It would wait for a writer.
        let fifo = std::ffi::CString::new(dir.join("p").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read_regular(&dir.join("p"), 5).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
