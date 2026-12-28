//! The mount(2) and mount_setattr(2) calls the sandbox is built from.

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::*;

pub(super) fn mount(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> Result<(), String> {
    let (src, dst) = (src.as_ref(), dst.as_ref());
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
        Err(format!(
            "mount {} on {}: {}",
            src.display(),
            dst.display(),
            errno()
        ))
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
pub(super) fn set_readonly(path: impl AsRef<Path>, ro: bool) -> Result<(), String> {
    set_mount_attr(path, ro, AT_RECURSIVE as libc::c_uint, 0)
}

/// `at_flags`: for mount_setattr. `keep`: the flags the remount of the
/// fallback must repeat, as it replaces them.
pub(super) fn set_mount_attr(
    path: impl AsRef<Path>,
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
    let p = cstr(path.as_ref());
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

pub(super) fn bind(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<(), String> {
    mount(src, dst, None, libc::MS_BIND | libc::MS_REC, None)
}

/// Make `path` a mount of its own, so its flags can be set apart from its parent's.
///
/// Not for /: it's already one, the root of this mount namespace's own copy. A
/// bind on it would also be out of reach (this process's root stays on the mount
/// below, so paths never enter it) and makes the process count as chrooted, for
/// which unshare(CLONE_NEWUSER) gives EPERM (PrivateUsers=).
fn bind_self(path: &Path) -> Result<(), String> {
    if path.parent().is_none() {
        return Ok(());
    }
    bind(path, path)
}

pub(super) fn bind_ro(path: impl AsRef<Path>) -> Result<(), String> {
    bind_self(path.as_ref())?;
    set_readonly(path, true)
}

pub(super) fn bind_rw(path: &str) -> Result<(), String> {
    bind_self(path.as_ref())?;
    set_readonly(path, false)
}

/// Which of the host's mounts are read-only of their own.
pub(super) struct HostFlags(Vec<(PathBuf, bool)>);

impl HostFlags {
    pub(super) fn now() -> HostFlags {
        HostFlags(crate::mountunit::mounts_read_only())
    }

    /// After bind_rw(): what is writable there is what was writable on the
    /// host. As in systemd, where ReadWritePaths= lifts only the unit's own
    /// read-only settings.
    pub(super) fn restore(&self, path: &str) {
        let Ok(real) = fs::canonicalize(path) else {
            return;
        };
        // The mount `real` is on, as the last of the deepest ones.
        let on = self
            .0
            .iter()
            .filter(|(m, _)| real.starts_with(m))
            .max_by_key(|(m, _)| m.components().count())
            .filter(|(_, ro)| *ro)
            .map(|_| &real);
        let below = self
            .0
            .iter()
            .filter(|(m, ro)| *ro && *m != real && m.starts_with(&real))
            .map(|(m, _)| m);
        for m in on.into_iter().chain(below) {
            // One that another mount covers, or a user's FUSE mount that root
            // can't enter, is no way in either.
            if m.exists() {
                if let Err(e) = set_mount_attr(m, true, 0, 0) {
                    eprintln!("uinitconverter: {} stays writable: {e}", m.display());
                }
            }
        }
    }
}

/// A detached copy of the mounts at and below `path`, with the flags they have now.
fn copy_mounts(path: &Path) -> Result<OwnedFd, String> {
    let p = cstr(path);
    let flags = libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | AT_RECURSIVE as libc::c_uint;
    let fd = unsafe { libc::syscall(libc::SYS_open_tree, libc::AT_FDCWD, p.as_ptr(), flags) };
    if fd < 0 {
        return Err(format!("open_tree {}: {}", path.display(), errno()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Put the copy of copy_mounts() on `path`.
fn attach_mounts(tree: &OwnedFd, path: &Path) -> Result<(), String> {
    let p = cstr(path);
    let r = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_FDCWD,
            p.as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH,
        )
    };
    if r < 0 {
        return Err(format!("move_mount to {}: {}", path.display(), errno()));
    }
    Ok(())
}

/// Make the `ro` paths read-only with everything below them. A `keep` path
/// (resolved by the caller) below one of them keeps the flags it has. As systemd,
/// the deepest path counts, and `ro` for a path that is in both.
///
/// Nothing is made writable here: clearing the flag on a `keep` path would also
/// clear it on the protected mounts below that path.
pub(super) fn bind_ro_except(ro: &[&str], keep: &[PathBuf]) -> Result<(), String> {
    // Sorted by component, so a path comes before the ones below it.
    let mut paths: BTreeMap<PathBuf, Option<OwnedFd>> = BTreeMap::new();
    for p in ro {
        let real = fs::canonicalize(p).map_err(|e| format!("{p}: {e}"))?;
        paths.insert(real, None);
    }
    for p in keep {
        if !paths.contains_key(p) && p.ancestors().any(|q| paths.contains_key(q)) {
            paths.insert(p.clone(), Some(copy_mounts(p)?));
        }
    }
    for (p, kept) in &paths {
        match kept {
            Some(tree) => attach_mounts(tree, p)?,
            None => bind_ro(p)?,
        }
    }
    Ok(())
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

    /// ProtectHome=read-only holds for /run/user below the writable /run, and a
    /// mount that is read-only on the host stays so below a writable path.
    #[test]
    fn a_writable_path_opens_only_what_was_writable() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-sandbox-host-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/ro/rw")).unwrap();
        fs::create_dir_all(dir.join("a/ro/in")).unwrap();
        let t = dir.display().to_string();
        let unit = test_unit(&format!(
            "[Service]\nProtectSystem=strict\nProtectHome=read-only\nReadWritePaths={t}/a {t}/a/ro/in\n"
        ));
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
                // The host's: a/ro read-only, a/ro/rw on it writable.
                if bind_ro(format!("{t}/a/ro")).is_err()
                    || bind_rw(&format!("{t}/a/ro/rw")).is_err()
                {
                    return 3;
                }
                if let Err(e) = sandbox.apply() {
                    eprintln!("apply: {e}");
                    return 2;
                }
                for (p, want) in [
                    ("/run/user".to_string(), true),
                    ("/run".into(), false),
                    ("/home".into(), true),
                    (format!("{t}/a"), false),
                    (format!("{t}/a/ro"), true),
                    (format!("{t}/a/ro/in"), true),
                    (format!("{t}/a/ro/rw"), false),
                ] {
                    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
                    if unsafe { libc::statvfs(cstr(&p).as_ptr(), &mut st) } < 0 {
                        continue;
                    }
                    if (st.f_flag & libc::ST_RDONLY != 0) != want {
                        eprintln!("{p}: read-only {}, expected {want}", !want);
                        return 4;
                    }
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

    /// ReadWritePaths= and the writable paths of ProtectSystem=strict don't undo a
    /// read-only path below them, whichever setting it comes from.
    #[test]
    fn read_only_paths_undo_no_protection() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-sandbox-ro-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b/c/d")).unwrap();
        fs::create_dir_all(dir.join("disk")).unwrap();
        // Not UTF-8, and the name it would have as text.
        let bytes = OsStr::from_bytes(b"\xff");
        fs::create_dir(dir.join(bytes)).unwrap();
        fs::create_dir(dir.join("\u{fffd}")).unwrap();
        symlink(bytes, dir.join("bytes")).unwrap();
        for (link, target) in [
            ("sysctl", "/proc/sys/kernel"),
            ("devices", "/sys/devices"),
            ("slice", "/sys/fs/cgroup/system.slice"),
            ("up", "a"),
            ("nested", "a/b/c/d"),
            ("moved", "disk"),
        ] {
            symlink(target, dir.join(link)).unwrap();
        }
        let t = dir.display().to_string();
        let strict = "ProtectSystem=strict\nReadOnlyPaths=/\n";
        let tunables = "ProtectKernelTunables=yes\n";
        let cgroups = "ProtectControlGroups=yes\n";
        // The settings, then the paths that must be read-only and writable.
        let mut cases = vec![
            (
                format!("{strict}{tunables}"),
                format!("/ /usr /proc/sys /proc/sys/kernel /sys /sys/devices {t}/a"),
                format!("/proc /run /dev/shm /sys/fs/cgroup /sys/fs/selinux {t}/disk"),
            ),
            (
                format!("{strict}{cgroups}"),
                "/ /sys/fs/cgroup".into(),
                "/proc/sys /sys /sys/fs".into(),
            ),
            // irqbalance.service
            (
                format!("{strict}{cgroups}ProtectHome=yes\nReadWritePaths=/proc/irq\n"),
                "/ /home /run/user /sys/fs/cgroup".into(),
                "/proc/irq /run".into(),
            ),
            (
                format!("{strict}PrivateDevices=yes\nProtectKernelLogs=yes\nReadWritePaths=/proc/ /dev/\n"),
                "/ /dev /dev/kmsg /proc/kmsg".into(),
                "/dev/shm /dev/null /proc".into(),
            ),
            // ReadWritePaths= above a protected path, in any spelling.
            (
                format!("{strict}{cgroups}ReadWritePaths=/sys/fs\n"),
                "/ /sys/fs/cgroup".into(),
                "/sys/fs".into(),
            ),
            (
                format!("{strict}{tunables}{cgroups}ReadWritePaths=/proc/ /sys/ //sys//fs/../fs/\n"),
                "/ /proc/sys /proc/sys/kernel /proc/kcore /sys /sys/devices /sys/fs/cgroup".into(),
                "/proc /sys/fs".into(),
            ),
            // The same without ReadOnlyPaths=, and one below a protected path.
            (
                format!("{tunables}{cgroups}ReadWritePaths=/sys/fs /proc/sys/net /proc/\n"),
                "/sys /sys/fs/cgroup /proc/sys /proc/sys/kernel /proc/kcore".into(),
                "/sys/fs /sys/fs/selinux /proc /proc/sys/net".into(),
            ),
            (
                format!("{tunables}{cgroups}ReadWritePaths=/sys/devices\n"),
                "/sys /sys/kernel /sys/fs/cgroup".into(),
                "/sys/devices".into(),
            ),
            // The same path in both: read-only.
            (
                format!("{tunables}{cgroups}ReadWritePaths=/proc/sys /sys/fs/cgroup/\n"),
                "/proc/sys /sys /sys/fs/cgroup".into(),
                "/sys/fs/selinux".into(),
            ),
            // Only a symlink or ".." leads below a protected path.
            (
                format!("{tunables}{cgroups}ReadWritePaths={t}/sysctl {t}/devices -{t}/slice\n"),
                "/proc/sys/kernel /sys/devices /sys/fs/cgroup /sys/fs/cgroup/system.slice".into(),
                t.clone(),
            ),
            (
                format!("{strict}{tunables}{cgroups}ReadWritePaths={t}/devices -{t}/slice /sys/fs/../../proc/sys/kernel\n"),
                "/proc/sys/kernel /sys/devices /sys/fs/cgroup/system.slice".into(),
                format!("/proc {t}/disk"),
            ),
            // Nested, in any order.
            (
                format!("ReadOnlyPaths={t}/a/b/c {t}/a/\nReadWritePaths={t}/a/b/c/d {t}/a/b/\n"),
                format!("{t}/a {t}/a/b/c"),
                format!("{t} {t}/a/b {t}/a/b/c/d"),
            ),
            (
                format!("ReadOnlyPaths={t}/a/b/\nReadWritePaths={t}/a/b {t}/nested\n"),
                format!("{t}/a/b {t}/a/b/c/d"),
                format!("{t}/a"),
            ),
            // Below one entry as written, and below them all through a symlink.
            (
                format!("ReadOnlyPaths={t} {t}/a/b\nReadWritePaths={t}/nested\n"),
                format!("{t} {t}/a/b {t}/a/b/c"),
                format!("{t}/a/b/c/d"),
            ),
            (
                format!("{strict}ReadOnlyPaths={t}/a\nReadWritePaths={t}/nested\n"),
                format!("/ {t}/a {t}/a/b/c"),
                format!("{t}/a/b/c/d {t}/disk"),
            ),
            // As ReadOnlyPaths=/var/run with a RuntimeDirectory=.
            (
                format!("{strict}ReadOnlyPaths={t}/up\nReadWritePaths={t}/a/b\n"),
                format!("/ {t}/a"),
                format!("{t}/a/b {t}/a/b/c/d"),
            ),
            // The symlink leads to a read-only path, or above one.
            (
                format!("{strict}ReadOnlyPaths={t}/disk {t}/a/b/c\nReadWritePaths={t}/up\n"),
                format!("/ {t}/disk {t}/a/b/c {t}/a/b/c/d"),
                format!("{t}/a {t}/a/b"),
            ),
            (
                format!("ReadOnlyPaths={t}/bytes\n"),
                format!("{t}/bytes"),
                format!("{t} {t}/\u{fffd}"),
            ),
            (
                format!("ReadOnlyPaths={t}\nReadWritePaths={t}/bytes\n"),
                format!("{t} {t}/\u{fffd}"),
                format!("{t}/bytes"),
            ),
            // Missing from the start.
            (
                format!("{strict}ReadOnlyPaths=-{t}/no\nReadWritePaths=-{t}/no/x\n"),
                "/".into(),
                "/run".into(),
            ),
        ];
        // A writable path that another setting hides: "-" or not, a unit with
        // ReadOnlyPaths= above it doesn't start (no paths here).
        if Path::new("/dev/kmsg").exists() {
            for p in ["/dev/kmsg", "-/dev/kmsg"] {
                let hidden = format!("PrivateDevices=yes\nReadWritePaths={p}\n");
                let refused = format!("ReadOnlyPaths=/\n{hidden}");
                cases.push((refused, String::new(), String::new()));
                let starts = format!("{tunables}{hidden}");
                cases.push((starts, "/proc/sys".into(), "/dev/null".into()));
            }
        }
        // As StateDirectory=: one that the admin moved, one that leads to a sysctl.
        let state = vec![format!("{t}/moved"), format!("{t}/sysctl")];
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let mut failed = Vec::new();
        for (settings, ro, rw) in &cases {
            let unit = test_unit(&format!("[Service]\n{settings}"));
            let sandbox = Sandbox::from_unit(&unit, &dir, state.clone());
            sandbox.prepare().unwrap();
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
                    let mut code = 0;
                    for (list, expected) in [(ro, true), (rw, false)] {
                        for p in list.split(' ') {
                            let c = cstr(p);
                            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
                            // Not every kernel or machine has all of them.
                            if unsafe { libc::statvfs(c.as_ptr(), &mut st) } < 0 {
                                continue;
                            }
                            if (st.f_flag & libc::ST_RDONLY != 0) != expected {
                                eprintln!("{p}: read-only {}, expected {expected}", !expected);
                                code = 3;
                            }
                        }
                    }
                    code
                })();
                unsafe { libc::_exit(code) };
            }
            let mut status = 0;
            unsafe { libc::waitpid(pid, &mut status, 0) };
            let expected = if ro.is_empty() { 2 } else { 0 };
            match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
                (true, code) if code == expected => {}
                (true, 77) => eprintln!("no user namespaces, skipping"),
                (_, code) => failed.push((settings, code)),
            }
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{failed:?}");
    }
}
