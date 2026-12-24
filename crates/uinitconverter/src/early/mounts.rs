//! The API and local filesystems: mount-api, mount-fs, umount-fs.

use super::*;

/// mount -t FSTYPE -o OPTIONS FSTYPE TARGET, unless TARGET is a mount point.
fn mnt(fstype: &str, target: &str, opts: &str, silent: bool) {
    if quiet("mountpoint", &["-q", target]) {
        return;
    }
    let _ = fs::create_dir_all(target);
    let ok = if silent {
        quiet("mount", &["-t", fstype, "-o", opts, fstype, target])
    } else {
        run("mount", &["-t", fstype, "-o", opts, fstype, target]) == Some(0)
    };
    if !ok && !silent {
        warn(&format!("mount {fstype} on {target} failed"));
    }
}

fn mknod(path: &str, mode: libc::mode_t) -> bool {
    let c = std::ffi::CString::new(path).unwrap();
    // SAFETY: a valid C string; mknod doesn't keep the pointer.
    unsafe { libc::mknod(c.as_ptr(), mode, 0) == 0 }
}

fn mkdir_mode(path: &str, mode: u32) {
    let _ = fs::DirBuilder::new().mode(mode).create(path);
    // The umask may have taken bits off.
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

pub(super) fn mount_api() {
    // Usually already mounted by the initramfs; harmless otherwise.
    mnt("proc", "/proc", "nosuid,nodev,noexec", false);
    mnt("sysfs", "/sys", "nosuid,nodev,noexec", false);
    mnt("devtmpfs", "/dev", "nosuid,mode=0755", false);
    mnt("tmpfs", "/run", "nosuid,nodev,mode=0755", false);
    mnt(
        "cgroup2",
        "/sys/fs/cgroup",
        "nosuid,nodev,noexec,nsdelegate",
        false,
    );
    mnt(
        "devpts",
        "/dev/pts",
        "nosuid,noexec,gid=5,mode=0620,ptmxmode=000",
        false,
    );
    mnt("tmpfs", "/dev/shm", "nosuid,nodev,mode=1777", false);
    mnt(
        "securityfs",
        "/sys/kernel/security",
        "nosuid,nodev,noexec",
        true,
    );
    mnt("bpf", "/sys/fs/bpf", "nosuid,nodev,noexec,mode=0700", true);
    mnt("pstore", "/sys/fs/pstore", "nosuid,nodev,noexec", true);
    // PID 1's too: the kernel default is private, and units, flatpak and
    // containers make / a slave in their own namespaces, so a slave of a
    // private tree never sees later mounts (a USB stick under /run/media).
    // Filesystems mounted later (mount-fs) are shared as their parent is.
    if run("mount", &["--make-rshared", "/"]) != Some(0) {
        warn("mount --make-rshared / failed");
    }
    // systemd (PID 1) creates userdb for the services that serve user records
    // there (gdm's org.gnome.DisplayManager); it needs its own label, not
    // /run/systemd's.
    let _ = fs::create_dir_all("/run/systemd/userdb");
    // Also PID 1's: systemd-executor bind-mounts a unit's new root on
    // mount-rootfs and can't create it itself in a user manager's user
    // namespace, so every PrivateTmp/ProtectSystem/... user unit fails with
    // 226/NAMESPACE without it (oo7-daemon). inaccessible/chr and blk are
    // its fallback for nodes it can't mknod there.
    if !Path::new("/run/systemd/mount-rootfs").is_dir() {
        mkdir_mode("/run/systemd/mount-rootfs", 0o555);
    }
    let ina = "/run/systemd/inaccessible";
    if !Path::new(ina).is_dir() {
        mkdir_mode(ina, 0o755);
        let reg = format!("{ina}/reg");
        if fs::write(&reg, "").is_ok() {
            let _ = fs::set_permissions(&reg, fs::Permissions::from_mode(0));
        }
        mkdir_mode(&format!("{ina}/dir"), 0);
        mknod(&format!("{ina}/fifo"), libc::S_IFIFO);
        mknod(&format!("{ina}/chr"), libc::S_IFCHR);
        mknod(&format!("{ina}/blk"), libc::S_IFBLK);
    }
    // Also PID 1's (systemd's mount-setup): devtmpfs has no /dev/fd and
    // stdio links. A systemd initramfs leaves them in the /dev it hands
    // over; the s6 one (--boot-only-s6) doesn't, and without /dev/fd every
    // bash process substitution fails ("/dev/fd/63: No such file").
    for (l, t) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        let p = format!("/dev/{l}");
        if fs::symlink_metadata(&p).is_err() && symlink(t, &p).is_err() {
            warn(&format!("can't create {p}"));
        }
    }
    if Path::new("/proc/kcore").exists() && fs::symlink_metadata("/dev/core").is_err() {
        let _ = symlink("/proc/kcore", "/dev/core");
    }
    // kmod-static-nodes and systemd-tmpfiles-setup-dev-early, which EXCLUDE
    // drops: the nodes of modules that load when their node is first opened
    // (/dev/net/tun for podman and VPNs, /dev/uinput, /dev/vhost-net). The
    // initramfs made only those of its own modules; without these, opening
    // one fails with ENOENT and the module never loads.
    let kver = kernel_release();
    let devname = format!("/lib/modules/{kver}/modules.devname");
    if fs::metadata(&devname).map(|m| m.len() > 0).unwrap_or(false)
        && Path::new("/usr/bin/kmod").exists()
    {
        let _ = fs::create_dir_all("/run/tmpfiles.d");
        let r = run(
            "/usr/bin/kmod",
            &[
                "static-nodes",
                "--format=tmpfiles",
                "--output=/run/tmpfiles.d/static-nodes.conf",
            ],
        );
        if r != Some(0) {
            warn(&format!("kmod static-nodes exited {}", code(r)));
        }
    }
    tmpfiles(
        &["--prefix=/dev", "--create", "--boot", "--graceful"],
        "systemd-tmpfiles --prefix=/dev",
    );
    if Path::new("/sys/fs/selinux/enforce").exists() && has("restorecon") {
        // /run, but not what s6-linux-init and s6-rc-init made there before
        // us: init_t's type transitions gave them init_var_run_t, and
        // resetting them to the file_contexts default (var_run_t without a
        // filecon) is what kept needing fixes (s6-rc-update denied its
        // renames, the catch-all fifo, the scan directory).
        restorecon(&["-R", "/dev"]);
        restorecon(&["/run"]);
        if let Ok(rd) = fs::read_dir("/run") {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if keep_run_label(&n) {
                    continue;
                }
                restorecon(&["-R", &e.path().to_string_lossy()]);
            }
        }
    }
    machine_id();
}

/// What s6-linux-init and s6-rc-init made in /run before mount-api runs.
fn keep_run_label(name: &str) -> bool {
    matches!(name, "service" | "uncaught-logs" | "s6-rc")
        || name.starts_with("s6-rc:")
        || name.starts_with("s6-linux-init")
}

pub(super) fn mount_fs() {
    // fsck of the root filesystem is not done here; the initramfs normally
    // handles it (rd.fsck / fsck.mode kernel options).
    // As systemd-remount-fs: the options fstab gives the root filesystem
    // (rw unless it says ro); "remount" with no device reads them from
    // fstab. Without an fstab line, read-write as before.
    if quiet("findmnt", &["--fstab", "-n", "/"]) {
        if !quiet("mount", &["-o", "remount", "/"]) {
            warn("remount of / with its fstab options failed");
        }
    } else {
        quiet("mount", &["-o", "remount,rw", "/"]);
    }
    if run("mount", &["-a", "-O", "no_netdev"]) != Some(0) {
        warn("mount -a: some filesystems did not mount");
    }
    quiet("swapon", &["-a"]);
}

pub(super) fn umount_fs() {
    quiet("swapoff", &["-a"]);
    // SAFETY: sync takes no arguments.
    unsafe { libc::sync() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_labels_kept() {
        for n in [
            "service",
            "uncaught-logs",
            "s6-rc",
            "s6-rc:x",
            "s6-linux-init-shutdownd",
        ] {
            assert!(keep_run_label(n), "{n}");
        }
        assert!(!keep_run_label("NetworkManager"));
    }
}
