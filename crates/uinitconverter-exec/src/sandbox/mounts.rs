//! The mounts the sandbox is built from: mount(2), and open_tree(2),
//! mount_setattr(2) and move_mount(2) on open places (Linux 5.12).

use std::collections::BTreeMap;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};

use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
use rustix::mount::{move_mount, open_tree, MoveMountFlags, OpenTreeFlags};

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

/// Set or clear read-only on the mount whose root `at` is open on;
/// `all`: with all below it.
pub(super) fn set_readonly_at(at: &OwnedFd, ro: bool, all: bool) -> Result<(), String> {
    let attr = MountAttr {
        attr_set: if ro { MOUNT_ATTR_RDONLY } else { 0 },
        attr_clr: if ro { 0 } else { MOUNT_ATTR_RDONLY },
        propagation: 0,
        userns_fd: 0,
    };
    let r = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            at.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | if all { AT_RECURSIVE } else { 0 },
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if r < 0 {
        return Err(format!("mount_setattr: {}", errno()));
    }
    Ok(())
}

/// The same with all below it. In a user namespace, a mount that came with it
/// read-only can't be made writable, and one of those below makes the whole
/// call fail: then only the mount itself is, and those below stay as they are.
fn set_all_at(at: &OwnedFd, ro: bool) -> Result<(), String> {
    match set_readonly_at(at, ro, true) {
        Err(_) if !ro => set_readonly_at(at, false, false),
        r => r,
    }
}

/// Recursively set or clear read-only on the mount at `path`.
pub(super) fn set_readonly(path: &str, ro: bool) -> Result<(), String> {
    set_readonly_at(&open_place(path.as_ref())?, ro, true).map_err(|e| format!("{path}: {e}"))
}

pub(super) fn bind(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<(), String> {
    mount(src, dst, None, libc::MS_BIND | libc::MS_REC, None)
}

/// The place `path` leads to now. What is mounted there goes through one of
/// these: looked up twice, a path that a service's user can change could be
/// two places. open_tree() and not O_PATH, which leaves an automount point
/// alone: the file system mounted there later would have its own flags.
pub(super) fn open_place(path: &Path) -> Result<OwnedFd, String> {
    open_tree(CWD, path, OpenTreeFlags::OPEN_TREE_CLOEXEC)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `path`, resolved already, from `dir`: no symlink is followed.
fn open_real(dir: BorrowedFd, path: &Path) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    openat2(dir, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)
}

/// The path of what `at` is open on.
fn real_path(at: &OwnedFd) -> Result<PathBuf, String> {
    let link = format!("/proc/self/fd/{}", at.as_raw_fd());
    fs::read_link(&link).map_err(|e| format!("{link}: {e}"))
}

/// An empty read-only directory, not attached anywhere yet.
pub(super) fn empty_dir() -> rustix::io::Result<OwnedFd> {
    use rustix::mount::*;
    let fs = fsopen("tmpfs", FsOpenFlags::FSOPEN_CLOEXEC)?;
    fsconfig_set_string(fs.as_fd(), "source", "tmpfs")?;
    fsconfig_set_string(fs.as_fd(), "mode", "0000")?;
    fsconfig_set_flag(fs.as_fd(), "ro")?;
    fsconfig_create(fs.as_fd())?;
    use MountAttrFlags as F;
    let attr =
        F::MOUNT_ATTR_RDONLY | F::MOUNT_ATTR_NOSUID | F::MOUNT_ATTR_NODEV | F::MOUNT_ATTR_NOEXEC;
    fsmount(fs.as_fd(), FsMountFlags::FSMOUNT_CLOEXEC, attr)
}

/// Make the place `at` a mount of its own, read-only or writable with all
/// below it, so its flags are apart from its parent's. The result is the
/// root of that mount.
///
/// / is one already, the root of this mount namespace's own copy. A
/// bind on it would also be out of reach (this process's root stays on the mount
/// below, so paths never enter it) and makes the process count as chrooted, for
/// which unshare(CLONE_NEWUSER) gives EPERM (PrivateUsers=).
fn remount(at: OwnedFd, real: &Path, ro: bool) -> Result<OwnedFd, String> {
    let fail = |e| format!("{}: {e}", real.display());
    if real.parent().is_none() {
        set_all_at(&at, ro).map_err(fail)?;
        return Ok(at);
    }
    cover(&at, &at, ro).map_err(fail)
}

/// Put a copy of the mounts at and below `src` on the place `at`, read-only
/// or writable. The result is the root of the new mount.
pub(super) fn cover(src: &OwnedFd, at: &OwnedFd, ro: bool) -> Result<OwnedFd, String> {
    let tree = copy_mounts(src)?;
    set_all_at(&tree, ro)?;
    attach_mounts(&tree, at)?;
    Ok(tree)
}

/// Make `path` read-only with all below it. The result is its real path.
pub(super) fn bind_ro(path: &str) -> Result<PathBuf, String> {
    let at = open_place(path.as_ref())?;
    let real = real_path(&at)?;
    remount(at, &real, true)?;
    Ok(real)
}

/// Make `path` writable with all below it, but not what was read-only on
/// the host. As in systemd, where ReadWritePaths= lifts only the unit's own
/// read-only settings, and of these not a `system` path (ProtectSystem='s)
/// itself, nor all of them at once by /.
pub(super) fn bind_rw(path: &str, system: &[PathBuf], host: &HostFlags) -> Result<(), String> {
    let at = open_place(path.as_ref())?;
    let real = real_path(&at)?;
    if real.parent().is_none() || system.contains(&real) {
        return Ok(());
    }
    let new = remount(at, &real, false)?;
    // The mount `real` is on, as the last of the deepest ones.
    let on = host
        .0
        .iter()
        .filter(|(m, _)| real.starts_with(m))
        .max_by_key(|(m, _)| m.components().count());
    if on.is_some_and(|(_, ro)| *ro) {
        warn_writable(&real, set_readonly_at(&new, true, false));
    }
    for (m, ro) in &host.0 {
        let Some(below) = m
            .strip_prefix(&real)
            .ok()
            .filter(|b| *ro && *b != Path::new(""))
        else {
            continue;
        };
        // One that another mount covers, or a user's FUSE mount that root
        // can't enter, is no way in either.
        if let Ok(at) = open_real(new.as_fd(), below) {
            warn_writable(m, set_readonly_at(&at, true, false));
        }
    }
    Ok(())
}

fn warn_writable(path: &Path, r: Result<(), String>) {
    if let Err(e) = r {
        eprintln!("uinitconverter: {} stays writable: {e}", path.display());
    }
}

/// Which of the host's mounts are read-only of their own.
pub(super) struct HostFlags(Vec<(PathBuf, bool)>);

impl HostFlags {
    pub(super) fn now() -> HostFlags {
        HostFlags(crate::mountunit::mounts_read_only())
    }
}

/// A detached copy of the mounts at and below the place `at`, with the flags
/// they have now.
fn copy_mounts(at: &OwnedFd) -> Result<OwnedFd, String> {
    use OpenTreeFlags as F;
    let flags = F::OPEN_TREE_CLONE | F::OPEN_TREE_CLOEXEC | F::AT_RECURSIVE | F::AT_EMPTY_PATH;
    open_tree(at, c"", flags).map_err(|e| format!("open_tree: {e}"))
}

/// Put the detached mounts `tree` on the place `at`.
pub(super) fn attach_mounts(tree: &OwnedFd, at: &OwnedFd) -> Result<(), String> {
    use MoveMountFlags as F;
    let flags = F::MOVE_MOUNT_F_EMPTY_PATH | F::MOVE_MOUNT_T_EMPTY_PATH;
    move_mount(tree, c"", at, c"", flags).map_err(|e| format!("move_mount: {e}"))
}

/// Make the `ro` paths read-only with everything below them. A `keep` path
/// (resolved by the caller) below one of them keeps the flags it has. As systemd,
/// the deepest path counts, and `ro` for a path that is in both.
///
/// Nothing is made writable here: clearing the flag on a `keep` path would also
/// clear it on the protected mounts below that path.
pub(super) fn bind_ro_except(ro: &[&str], keep: &[PathBuf]) -> Result<(), String> {
    // Again from the root for each: the mounts made here cover what is below.
    let place = |p: &Path| open_real(CWD, p).map_err(|e| format!("{}: {e}", p.display()));
    // Sorted by component, so a path comes before the ones below it.
    let mut paths: BTreeMap<PathBuf, Option<OwnedFd>> = BTreeMap::new();
    for p in ro {
        let real = real_path(&open_place(p.as_ref())?)?;
        paths.insert(real, None);
    }
    for p in keep {
        if !paths.contains_key(p) && p.ancestors().any(|q| paths.contains_key(q)) {
            let tree = copy_mounts(&place(p)?).map_err(|e| format!("{}: {e}", p.display()))?;
            paths.insert(p.clone(), Some(tree));
        }
    }
    for (p, kept) in &paths {
        let at = place(p)?;
        match kept {
            Some(tree) => {
                attach_mounts(tree, &at).map_err(|e| format!("{}: {e}", p.display()))?;
            }
            None => drop(remount(at, p, true)?),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path swapped for a symlink after it was opened: the mount is where
    /// it was opened, and the symlink's target stays as it was.
    #[test]
    fn a_swapped_path_is_mounted_where_it_was_opened() {
        let d = std::env::temp_dir().join(format!("uinitconverter-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for p in ["svc/dir", "svc/sub", "other/sub"] {
            fs::create_dir_all(d.join(p)).unwrap();
        }
        for p in ["svc/file", "other/file", "empty"] {
            fs::write(d.join(p), p).unwrap();
        }
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let run = || -> Result<i32, String> {
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0
                    || fs::write("/proc/self/setgroups", "deny").is_err()
                    || fs::write("/proc/self/uid_map", format!("0 {uid} 1")).is_err()
                    || fs::write("/proc/self/gid_map", format!("0 {gid} 1")).is_err()
                {
                    return Ok(77);
                }
                let swap = |name: &str| {
                    let (at, old) = (d.join("svc").join(name), d.join("svc/old").join(name));
                    fs::create_dir_all(d.join("svc/old"))
                        .and_then(|()| fs::rename(&at, old))
                        .and_then(|()| std::os::unix::fs::symlink(d.join("other"), &at))
                        .map_err(|e| e.to_string())
                };
                let writable = |p: &str| fs::write(d.join(p).join("new"), "").is_ok();

                let at = open_place(&d.join("svc/dir"))?;
                let real = real_path(&at)?;
                swap("dir")?;
                remount(at, &real, true)?;
                if writable("svc/old/dir") || !writable("other") {
                    return Ok(2);
                }
                let at = open_place(&d.join("svc/file"))?;
                swap("file")?;
                cover(&open_place(&d.join("empty"))?, &at, true)?;
                let read = |p: &str| fs::read_to_string(d.join(p)).unwrap_or_default();
                if read("svc/old/file") != "empty" || read("other/file") != "other/file" {
                    return Ok(3);
                }
                // A resolved path leads through no symlink put there since.
                swap("sub")?;
                if open_real(CWD, &d.join("svc/sub/sub")).is_ok() {
                    return Ok(4);
                }
                Ok(0)
            };
            let code = run().unwrap_or_else(|e| {
                eprintln!("{e}");
                5
            });
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let _ = fs::remove_dir_all(&d);
        match libc::WEXITSTATUS(status) {
            77 => eprintln!("no user namespaces, skipping"),
            code => assert_eq!(code, 0),
        }
    }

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
        opens_only_what_was_writable(false);
    }

    /// In a user namespace that came with read-only mounts, which are locked.
    #[test]
    fn a_locked_read_only_mount_stops_no_sandbox() {
        opens_only_what_was_writable(true);
    }

    fn opens_only_what_was_writable(locked: bool) {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-sandbox-host-test-{locked}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/ro/rw")).unwrap();
        fs::create_dir_all(dir.join("a/ro/in")).unwrap();
        fs::create_dir_all(dir.join("b/ro/rw")).unwrap();
        let t = dir.display().to_string();
        // What is locked itself can't be opened by any setting (EPERM).
        let more = format!("{t}/a/ro/in {t}/b/ro");
        let more = if locked { "" } else { &more };
        let unit = test_unit(&format!(
            "[Service]\nProtectSystem=strict\nProtectHome=read-only\nReadWritePaths={t}/a {more}\n"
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
                // The host's: a/ro and b/ro read-only, rw on them writable.
                for d in ["a", "b"] {
                    if bind_ro(&format!("{t}/{d}/ro")).is_err()
                        || bind_rw(&format!("{t}/{d}/ro/rw"), &[], &HostFlags(Vec::new())).is_err()
                    {
                        return 3;
                    }
                }
                if locked
                    && (unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0
                        || fs::write("/proc/self/uid_map", "0 0 1").is_err()
                        || fs::write("/proc/self/gid_map", "0 0 1").is_err())
                {
                    return 5;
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
                    // Locked, the unit's own settings stay on those below.
                    (format!("{t}/a/ro/rw"), locked),
                    (format!("{t}/b/ro"), true),
                    (format!("{t}/b/ro/rw"), locked),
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
        fs::write(dir.join("file"), "").unwrap();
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
            ("usr", "/usr"),
            ("root", "/"),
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
        // As measured on systemd 262: ReadWritePaths= doesn't open what
        // ProtectSystem= and ProtectHome= protect, given itself, but what is below.
        let system = "ProtectSystem=strict\n";
        let home = "ProtectHome=read-only\n";
        cases.extend([
            (
                format!("{system}{home}ReadWritePaths=/ {t}/root {t}/a /home /run/user\n"),
                "/ /usr /home /run/user".into(),
                format!("/run {t}/a"),
            ),
            (
                format!("ProtectSystem=full\n{home}ReadWritePaths=/ {t}/root /usr {t}/usr /etc /home /usr/lib\n"),
                "/usr /etc /home".into(),
                format!("/usr/lib {t}"),
            ),
            (
                format!("{system}{home}ReadWritePaths=/usr\n"),
                "/ /etc".into(),
                "/usr".into(),
            ),
            // Hidden: directories stay directories, also without /proc.
            (
                format!("InaccessiblePaths=/proc {t}/a {t}/file\n"),
                format!("/proc {t}/a {t}/file"),
                t.clone(),
            ),
        ]);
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
