//! What a private namespace needs filled in: /tmp and /var/tmp (PrivateTmp=),
//! /dev (PrivateDevices=), /sys and the loopback interface (PrivateNetwork=).

use super::*;

/// PrivateTmp=: a new directory on HOST (/tmp or /var/tmp), which LINK then
/// names for the unit's other processes. As systemd's, and not in RUN_DIR: a
/// service that fills its /tmp must not fill /run, where the whole system
/// keeps its state. The name is systemd's too, so its tmpfiles.d
/// (systemd-tmp.conf) doesn't age the directory and removes it at the next
/// boot if nobody did. The 1777 directory sits in a 0700 one, so only the unit
/// (through its bind mounts) reaches it.
///
/// Returns the directory and HOST, for label_as().
pub(super) fn make_private_tmp(
    host: &str,
    unit: &str,
    link: &Path,
) -> Result<(String, String), String> {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    // 199: what a file name (255) leaves for the unit's.
    let name = format!(
        "{host}/systemd-private-{}-{unit:.199}-XXXXXX",
        crate::util::boot_id()
    );
    let make = || {
        let mut t = cstr(&name).into_bytes_with_nul();
        // 0700 and new, whatever others put into HOST.
        if unsafe { libc::mkdtemp(t.as_mut_ptr() as *mut libc::c_char) }.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        t.pop();
        let parent = PathBuf::from(std::ffi::OsString::from_vec(t));
        let dir = parent.join("tmp");
        fs::create_dir(&dir)
            .and_then(|()| fs::set_permissions(&dir, fs::Permissions::from_mode(0o1777)))
            .and_then(|()| std::os::unix::fs::symlink(&dir, link))
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&parent);
            })?;
        Ok(dir)
    };
    let dir = match make() {
        Ok(dir) => dir,
        // As systemd: anyone can fill HOST, and the services must start all
        // the same. LINK is an empty directory then, mounted read-only.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EROFS | libc::ENOSPC | libc::EDQUOT)
            ) =>
        {
            eprintln!("uinitconverter: PrivateTmp=: {host} will be read-only: {name}: {e}");
            fs::create_dir(link)
                .and_then(|()| fs::set_permissions(link, fs::Permissions::from_mode(0o755)))
                .map_err(|e| format!("{}: {e}", link.display()))?;
            link.to_path_buf()
        }
        Err(e) => return Err(format!("{name}: {e}")),
    };
    Ok((dir.display().to_string(), host.to_string()))
}

/// Open the directory LINK names, and whether it is to be mounted read-only
/// (make_private_tmp()'s empty one).
pub(super) fn open_private_tmp(link: &Path) -> Result<(std::os::fd::OwnedFd, bool), String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // LINK is the directory itself when it is the empty one, and in a unit
    // that an older version started.
    let dir = fs::read_link(link).unwrap_or_else(|_| link.to_path_buf());
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    // If root emptied /tmp meanwhile, the name may be another user's by now.
    let parent = fs::symlink_metadata(dir.parent().unwrap_or(&dir)).map_err(fail)?;
    if !parent.is_dir() || parent.uid() != unsafe { libc::geteuid() } {
        return Err(format!("{}: not in a directory of ours", dir.display()));
    }
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&dir)
        .map_err(fail)?;
    let ro = f.metadata().map_err(fail)?.mode() & 0o002 == 0;
    Ok((f.into(), ro))
}

/// Forget the PrivateTmp= directories that BASE ("private" in the unit state
/// dir) names. Returns those on /tmp and /var/tmp, for the caller to remove.
pub fn take_private_tmp(base: &Path) -> Vec<PathBuf> {
    let dirs = ["tmp", "var-tmp"]
        .iter()
        .filter_map(|n| Some(fs::read_link(base.join(n)).ok()?.parent()?.to_path_buf()))
        .collect();
    let _ = fs::remove_dir_all(base);
    dirs
}

/// PrivateDevices=: a /dev with only the pseudo devices, like systemd's. The
/// nodes are bind mounts of the real ones (keeps their SELinux labels).
pub(super) fn private_dev(staging: &str) -> Result<(), String> {
    mount(
        "tmpfs",
        staging,
        Some("tmpfs"),
        libc::MS_NOSUID | libc::MS_NOEXEC | libc::MS_STRICTATIME,
        Some("mode=0755"),
    )?;
    let at = |n: &str| format!("{staging}/{n}");
    for n in ["null", "zero", "full", "random", "urandom", "tty"] {
        let src = format!("/dev/{n}");
        if !Path::new(&src).exists() {
            continue;
        }
        fs::File::create(at(n)).map_err(|e| format!("{}: {e}", at(n)))?;
        bind(&src, &at(n))?;
    }
    let _ = fs::create_dir(at("pts"));
    let tty_gid = crate::util::lookup_group("tty").unwrap_or(5);
    let pts_flags = libc::MS_NOSUID | libc::MS_NOEXEC;
    let opts = "newinstance,ptmxmode=0666,mode=0620";
    // gid= fails where the tty group isn't mapped (a user namespace).
    mount(
        "devpts",
        &at("pts"),
        Some("devpts"),
        pts_flags,
        Some(&format!("{opts},gid={tty_gid}")),
    )
    .or_else(|_| mount("devpts", &at("pts"), Some("devpts"), pts_flags, Some(opts)))?;
    let _ = std::os::unix::fs::symlink("pts/ptmx", at("ptmx"));
    for d in ["shm", "mqueue", "hugepages"] {
        let src = format!("/dev/{d}");
        if Path::new(&src).is_dir() {
            let _ = fs::create_dir(at(d));
            bind(&src, &at(d))?;
        }
    }
    for (n, target) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        let _ = std::os::unix::fs::symlink(target, at(n));
    }
    // /dev/log: journald's syslog socket, a symlink on Fedora.
    if let Ok(target) = fs::read_link("/dev/log") {
        let _ = std::os::unix::fs::symlink(target, at("log"));
    } else if Path::new("/dev/log").exists() {
        let _ = fs::File::create(at("log"));
        let _ = bind("/dev/log", &at("log"));
    }
    // The tmpfs and the links would be tmpfs_t, which confined services may
    // not read through; label them as their /dev paths, as systemd does.
    // Bind-mounted nodes keep their own labels.
    let mut labels = vec![(staging.to_string(), "/dev".to_string())];
    for n in ["ptmx", "fd", "stdin", "stdout", "stderr", "log"] {
        if fs::symlink_metadata(at(n)).is_ok_and(|m| m.file_type().is_symlink()) {
            labels.push((at(n), format!("/dev/{n}")));
        }
    }
    crate::selinux::label_as(&labels);
    mount(staging, "/dev", None, libc::MS_MOVE, None)?;
    // As systemd: read-only, but not recursively, or /dev/null, /dev/shm and
    // /dev/pts would be too.
    set_readonly_at(&open_place("/dev".as_ref())?, true, false)
}

/// The top mounts below /sys in a /proc/self/mountinfo.
fn sys_submounts(mountinfo: &str) -> Vec<String> {
    let mut all: Vec<&str> = mountinfo
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .filter(|p| p.starts_with("/sys/"))
        .collect();
    all.sort_unstable();
    all.dedup();
    let mut top: Vec<String> = Vec::new();
    for p in all {
        if !top.iter().any(|t| Path::new(p).starts_with(t)) {
            top.push(p.to_string());
        }
    }
    top
}

/// PrivateNetwork=: a new sysfs instance on /sys, because one shows the network
/// devices of the namespace it was mounted in. The mounts below /sys (cgroup,
/// selinuxfs and so on) are kept: an SELinux-aware service needs selinuxfs. On an
/// error /sys is left as it was.
pub(super) fn remount_sysfs() -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let info = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("/proc/self/mountinfo: {e}"))?;
    // Opened first: the new instance covers their paths.
    let mut held = Vec::new();
    for p in sys_submounts(&info) {
        let f = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(&p)
            .map_err(|e| format!("{p}: {e}"))?;
        held.push((p, f));
    }
    mount(
        "sysfs",
        "/sys",
        Some("sysfs"),
        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        None,
    )?;
    for (p, f) in &held {
        let src = format!("/proc/self/fd/{}", f.as_raw_fd());
        if let Err(e) = bind(&src, p) {
            let c = cstr("/sys");
            unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
            return Err(e);
        }
    }
    Ok(())
}

/// PrivateNetwork=: bring up "lo" in the new network namespace.
pub(super) fn loopback_up() -> Result<(), String> {
    #[repr(C)]
    struct IfReq {
        name: [u8; 16],
        flags: libc::c_short,
        pad: [u8; 22],
    }
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(format!("PrivateNetwork: socket: {}", errno()));
    }
    let mut ifr = IfReq {
        name: [0; 16],
        flags: 0,
        pad: [0; 22],
    };
    ifr.name[..2].copy_from_slice(b"lo");
    let r = unsafe {
        if libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut ifr) < 0 {
            -1
        } else {
            ifr.flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            libc::ioctl(fd, libc::SIOCSIFFLAGS, &ifr)
        }
    };
    let e = errno();
    unsafe { libc::close(fd) };
    if r < 0 {
        return Err(format!("PrivateNetwork: bringing up lo: {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_submounts_are_the_top_ones() {
        let line = |p: &str| format!("1 2 0:1 / {p} rw - x x rw\n");
        let info: String = [
            "/",
            "/sys",
            "/sys/fs/cgroup",
            "/sys/fs/cgroup/inner",
            "/sys/kernel/debug",
            "/sys/kernel/debug",
            "/system",
        ]
        .iter()
        .map(|p| line(p))
        .collect();
        assert_eq!(
            sys_submounts(&info),
            vec!["/sys/fs/cgroup", "/sys/kernel/debug"]
        );
    }

    /// PrivateTmp= in a user namespace with its own /run, /tmp and /var/tmp:
    /// what the unit writes is not on /run, where RUN_DIR is, its processes
    /// share it, and on a full /tmp it gets an empty read-only one.
    #[test]
    fn private_tmp_is_not_on_run() {
        use std::os::unix::fs::MetadataExt;
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        // Run F in a child; its exit code.
        fn child(f: impl FnOnce() -> i32) -> i32 {
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                let code = f();
                unsafe { libc::_exit(code) };
            }
            let mut status = 0;
            unsafe { libc::waitpid(pid, &mut status, 0) };
            libc::WEXITSTATUS(status)
        }
        let tmpfs = |at: &str, opts: &str| mount("tmpfs", at, Some("tmpfs"), 0, Some(opts));
        let code = child(|| {
            if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0
                || fs::write("/proc/self/setgroups", "deny").is_err()
                || fs::write("/proc/self/uid_map", format!("0 {uid} 1")).is_err()
                || fs::write("/proc/self/gid_map", format!("0 {gid} 1")).is_err()
                || ["/run", "/tmp", "/var/tmp"]
                    .iter()
                    .any(|d| tmpfs(d, "mode=1777").is_err())
            {
                return 77;
            }
            let state = Path::new("/run/state");
            let unit = test_unit("[Service]\nPrivateTmp=yes\nProtectSystem=strict\n");
            let sandbox = Sandbox::from_unit(&unit, state, Vec::new());
            let dev = |p: &str| fs::metadata(p).map(|m| m.dev()).unwrap_or(0);
            let run = dev("/run");
            // Runs CHECK as a process of the unit.
            let process = |check: &dyn Fn() -> i32| {
                child(|| match sandbox.apply() {
                    Ok(()) => check(),
                    Err(e) => {
                        eprintln!("apply: {e}");
                        2
                    }
                })
            };
            if let Err(e) = sandbox.prepare() {
                eprintln!("prepare: {e}");
                return 3;
            }
            let first = process(&|| {
                let wrote = fs::write("/tmp/f", "1").and_then(|()| fs::write("/var/tmp/f", "2"));
                if wrote.is_err() || dev("/tmp") == run || dev("/var/tmp") == run {
                    return 4;
                }
                0
            });
            let second = process(&|| {
                let read = |p| fs::read_to_string(p).unwrap_or_default();
                i32::from(read("/tmp/f") != "1" || read("/var/tmp/f") != "2") * 5
            });
            if first != 0 || second != 0 {
                return first.max(second);
            }
            // The next start's prepare() removes what this one left.
            let entries = |p: &str| fs::read_dir(p).map(|d| d.count()).unwrap_or(99);
            if sandbox.prepare().is_err() || entries("/tmp") != 1 || entries("/var/tmp") != 1 {
                return 6;
            }
            for d in take_private_tmp(&state.join("private")) {
                let _ = fs::remove_dir_all(d);
            }
            if entries("/tmp") != 0 || entries("/var/tmp") != 0 || state.join("private").exists() {
                return 7;
            }
            // Inodes for the root and one directory: the second one fails.
            if tmpfs("/tmp", "mode=1777,nr_inodes=2").is_err()
                || sandbox.prepare().is_err()
                || entries("/tmp") != 0
            {
                return 8;
            }
            process(&|| {
                let full = fs::write("/tmp/f", "").map_err(|e| e.raw_os_error());
                if full != Err(Some(libc::EROFS)) || fs::write("/var/tmp/f", "").is_err() {
                    return 9;
                }
                0
            })
        });
        match code {
            77 => eprintln!("no user namespaces, skipping"),
            code => assert_eq!(code, 0),
        }
    }

    /// A real remount, in a user namespace: /sys shows only this namespace's lo,
    /// and the mounts below it are still there.
    #[test]
    fn private_network_remounts_sys() {
        let unit = test_unit("[Service]\nPrivateNetwork=yes\n");
        let sandbox = Sandbox::from_unit(&unit, Path::new("/nonexistent"), Vec::new());
        let before = sys_submounts(&fs::read_to_string("/proc/self/mountinfo").unwrap());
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
                let devs: Vec<String> = fs::read_dir("/sys/class/net")
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect()
                    })
                    .unwrap_or_default();
                if devs != ["lo"] {
                    eprintln!("/sys/class/net: {devs:?}");
                    return 3;
                }
                let info = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                let after = sys_submounts(&info);
                if after != before {
                    eprintln!("mounts below /sys: {before:?} became {after:?}");
                    return 4;
                }
                0
            })();
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        match libc::WEXITSTATUS(status) {
            77 => eprintln!("no user namespaces, skipping"),
            code => assert_eq!(code, 0),
        }
    }
}
