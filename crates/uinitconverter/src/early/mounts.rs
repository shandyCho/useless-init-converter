//! The API and local filesystems: mount-api, mount-fs, umount-fs.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

use uinitconverter_base::{mountunit, owndir};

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
    if !mount_fstab(
        Path::new("/etc/fstab"),
        Path::new("/run/uinitconverter-fstab"),
    ) {
        warn("mount -a: some filesystems did not mount");
    }
    quiet("swapon", &["-a"]);
}

/// `mount -a`, a line of `fstab` at a time (alone in the file `one`): a mount
/// point may be below an earlier one (/home), and mount(8) follows every
/// symlink. One that a user left there would have the filesystem mounted
/// wherever they like, so only root's are followed, as in owndir. No user's
/// process runs yet that could change the path after the check.
fn mount_fstab(fstab: &Path, one: &Path) -> bool {
    let mut ok = true;
    for line in fs::read(fstab).unwrap_or_default().split(|&b| b == b'\n') {
        let Some(target) = fstab_target(line) else {
            continue;
        };
        let refused = owndir::open_file(&target, libc::O_PATH)
            .err()
            .filter(|e| e.raw_os_error().is_none());
        if let Some(e) = refused {
            warn(&format!("{} not mounted: {e}", target.display()));
            ok = false;
            continue;
        }
        if let Err(e) = fs::write(one, [line, b"\n"].concat()) {
            warn(&format!("{}: {e}", one.display()));
            ok = false;
            continue;
        }
        let one = one.to_string_lossy();
        ok &= run("mount", &["-a", "-O", "no_netdev", "-T", &one]) == Some(0);
    }
    let _ = fs::remove_file(one);
    ok
}

/// The mount point of a line of fstab that `mount -a -O no_netdev` mounts.
/// "/" is mounted already.
fn fstab_target(line: &[u8]) -> Option<PathBuf> {
    let mut fields = line.split(|b| b" \t".contains(b)).filter(|f| !f.is_empty());
    let (what, target) = (fields.next()?, fields.next()?);
    let options = fields.nth(1).unwrap_or_default();
    let skipped = |o: &[u8]| o == b"noauto" || o == b"_netdev";
    let target = PathBuf::from(OsString::from_vec(mountunit::decode_octal_bytes(target)));
    (!what.starts_with(b"#")
        && target.is_absolute()
        && target.parent().is_some()
        && !options.split(|&b| b == b',').any(skipped))
    .then_some(target)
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
    fn fstab_lines_that_are_mounted() {
        let t = |l: &str| fstab_target(l.as_bytes()).map(|p| p.display().to_string());
        for (line, target) in [
            (
                "UUID=a /home btrfs subvol=home,compress=zstd:1 0 0",
                "/home",
            ),
            ("\tLABEL=b \t /mnt/a\\040b/  ext4", "/mnt/a b/"),
            ("/dev/sdb1 /mnt/x auto defaults,noautox 0 0", "/mnt/x"),
        ] {
            assert_eq!(t(line).as_deref(), Some(target), "{line}");
        }
        for line in [
            "",
            "   ",
            "# /dev/sda1 /x ext4 defaults 0 0",
            "#/dev/sda1 /x ext4 defaults 0 0",
            "/dev/sda1",
            "UUID=a / btrfs subvol=root 0 0",
            "UUID=c none swap defaults 0 0",
            "/dev/sda1 /x ext4 ro,noauto 0 0",
            "srv:/x /x nfs _netdev 0 0",
        ] {
            assert_eq!(t(line), None, "{line}");
        }
    }

    /// Needs root with a second user and a mount namespace of its own:
    /// unshare --map-root-user --map-auto -m cargo test a_users_symlink
    #[test]
    fn fstab_is_not_mounted_through_a_users_symlink() {
        use std::os::unix::fs::{lchown, symlink};
        let own_ns =
            fs::read_link("/proc/self/ns/user").ok() != fs::read_link("/proc/1/ns/user").ok();
        let tmp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let d = tmp.join(format!("uinitconverter-fstab-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("etc")).unwrap();
        fs::create_dir_all(d.join("home")).unwrap();
        fs::create_dir_all(d.join("disk")).unwrap();
        // What an earlier line mounts, with the user's symlink in it.
        fs::create_dir_all(d.join("homefs/u/dir")).unwrap();
        symlink(d.join("etc"), d.join("homefs/u/data")).unwrap();
        symlink("disk", d.join("ours")).unwrap();
        let user = |p: &str| lchown(d.join(p), Some(1), Some(1)).is_ok();
        if own_ns && user("homefs/u") && user("homefs/u/data") && user("homefs/u/dir") {
            let fstab = format!(
                "{0}/homefs {0}/home none bind 0 0\n\
                 none {0}/home/u/data tmpfs defaults 0 0\n\
                 none {0}/home/u/dir tmpfs defaults 0 0\n\
                 none {0}/ours tmpfs defaults 0 0\n\
                 none {0}/etc tmpfs noauto 0 0\n",
                d.display()
            );
            fs::write(d.join("fstab"), fstab).unwrap();
            let one = d.join("one");
            assert!(!mount_fstab(&d.join("fstab"), &one));
            assert!(!one.exists());
            let mounted = |p: &str| mountunit::is_mounted(&d.join(p).display().to_string());
            assert!(mounted("home") && mounted("home/u/dir") && mounted("disk"));
            assert!(!mounted("etc"));
            for p in ["home/u/dir", "home", "disk"] {
                assert!(quiet("umount", &[&d.join(p).display().to_string()]));
            }
        } else {
            eprintln!("can't mount, skipping");
        }
        fs::remove_dir_all(&d).unwrap();
    }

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
