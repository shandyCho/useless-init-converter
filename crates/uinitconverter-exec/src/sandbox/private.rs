//! What a private namespace needs filled in: /dev (PrivateDevices=), /sys and
//! the loopback interface (PrivateNetwork=).

use super::*;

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
    set_mount_attr("/dev", true, 0, libc::MS_NOSUID | libc::MS_NOEXEC)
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
