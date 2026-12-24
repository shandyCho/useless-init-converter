//! The mount(2) and mount_setattr(2) calls the sandbox is built from.

use super::*;

pub(super) fn mount(
    src: &str,
    dst: &str,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> Result<(), String> {
    let s = cstr(src);
    let d = cstr(dst);
    let t = fstype.map(cstr);
    let o = data.map(cstr);
    let r = unsafe {
        libc::mount(
            s.as_ptr(),
            d.as_ptr(),
            t.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()),
            flags,
            o.as_ref()
                .map(|c| c.as_ptr() as *const libc::c_void)
                .unwrap_or(std::ptr::null()),
        )
    };
    if r < 0 {
        Err(format!("mount {src} on {dst}: {}", errno()))
    } else {
        Ok(())
    }
}

#[repr(C)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}
const MOUNT_ATTR_RDONLY: u64 = 0x1;
const AT_RECURSIVE: i32 = 0x8000;

/// Recursively set or clear read-only on the mount at `path`.
pub(super) fn set_readonly(path: &str, ro: bool) -> Result<(), String> {
    set_mount_attr(path, ro, AT_RECURSIVE as libc::c_uint, 0)
}

/// `at_flags`: for mount_setattr. `keep`: the flags the remount of the
/// fallback must repeat, as it replaces them.
pub(super) fn set_mount_attr(
    path: &str,
    ro: bool,
    at_flags: libc::c_uint,
    keep: libc::c_ulong,
) -> Result<(), String> {
    let attr = MountAttr {
        attr_set: if ro { MOUNT_ATTR_RDONLY } else { 0 },
        attr_clr: if ro { 0 } else { MOUNT_ATTR_RDONLY },
        propagation: 0,
        userns_fd: 0,
    };
    let p = cstr(path);
    let r = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            libc::AT_FDCWD,
            p.as_ptr(),
            at_flags,
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if r == 0 {
        return Ok(());
    }
    // Fallback for old kernels: non-recursive remount.
    let flags = libc::MS_BIND | libc::MS_REMOUNT | keep | if ro { libc::MS_RDONLY } else { 0 };
    mount("none", path, None, flags, None)
}

pub(super) fn bind(src: &str, dst: &str) -> Result<(), String> {
    mount(src, dst, None, libc::MS_BIND | libc::MS_REC, None)
}

/// Make `path` a mount of its own, so its flags can be set apart from its parent's.
///
/// Not for /: it's already one, the root of this mount namespace's own copy. A
/// bind on it would also be out of reach (this process's root stays on the mount
/// below, so paths never enter it) and makes the process count as chrooted, for
/// which unshare(CLONE_NEWUSER) gives EPERM (PrivateUsers=).
fn bind_self(path: &str) -> Result<(), String> {
    if Path::new(path).parent().is_none() {
        return Ok(());
    }
    bind(path, path)
}

pub(super) fn bind_ro(path: &str) -> Result<(), String> {
    bind_self(path)?;
    set_readonly(path, true)
}

pub(super) fn bind_rw(path: &str) -> Result<(), String> {
    bind_self(path)?;
    set_readonly(path, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a user namespace, where this process counts as root for mounts.
    #[test]
    fn read_only_mounts_as_systemd() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-sandbox-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let unit =
            test_unit("[Service]\nProtectSystem=strict\nProtectHome=yes\nPrivateDevices=yes\n");
        let sandbox = Sandbox::from_unit(&unit, &dir, Vec::new());
        sandbox.prepare().unwrap();
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = (|| {
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0
                    || fs::write("/proc/self/setgroups", "deny").is_err()
                    || fs::write("/proc/self/uid_map", format!("0 {uid} 1")).is_err()
                    || fs::write("/proc/self/gid_map", format!("0 {gid} 1")).is_err()
                {
                    return 77;
                }
                if let Err(e) = sandbox.apply() {
                    eprintln!("apply: {e}");
                    return 2;
                }
                let info = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                // The last mount at a path is the one on top.
                let ro = |p: &str| {
                    info.lines()
                        .rev()
                        .map(|l| l.split(' ').collect::<Vec<_>>())
                        .find(|f| f[4] == p)
                        .map(|f| f[5].split(',').any(|o| o == "ro"))
                };
                let want = [
                    ("/dev", true),
                    ("/dev/shm", false),
                    ("/home", true),
                    ("/run/user", true),
                    ("/run", false),
                    ("/usr", true),
                ];
                for (i, (p, expected)) in want.iter().enumerate() {
                    if ro(p).is_some_and(|r| r != *expected) {
                        eprintln!("{p}: read-only {:?}, expected {expected}", ro(p));
                        return 10 + i as i32;
                    }
                }
                if fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/null")
                    .is_err()
                {
                    return 3;
                }
                if fs::write("/usr/.uinitconverter-sandbox-test", "").is_ok() {
                    return 4;
                }
                // A mount stacked on / would count as a chroot here (EPERM).
                if unsafe { libc::unshare(libc::CLONE_NEWUSER) } < 0 {
                    eprintln!("nested user namespace: {}", errno());
                    return 5;
                }
                0
            })();
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let _ = fs::remove_dir_all(&dir);
        match libc::WEXITSTATUS(status) {
            77 => eprintln!("no user namespaces, skipping"),
            code => assert_eq!(code, 0),
        }
    }
}
