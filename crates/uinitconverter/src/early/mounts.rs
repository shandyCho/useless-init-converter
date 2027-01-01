//! The API and local filesystems: mount-api, mount-fs, umount-fs.

use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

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

pub(super) fn mount_api() {
    // Usually already mounted by the initramfs; harmless otherwise.
    mnt("proc", "/proc", "nosuid,nodev,noexec", false);
    mnt("sysfs", "/sys", "nosuid,nodev,noexec", false);
    mnt("devtmpfs", "/dev", "nosuid,mode=0755", false);
    mnt("tmpfs", "/run", "nosuid,nodev,mode=0755", false);
    // memory_recursiveprot, as systemd: the protection uresourced gives
    // user.slice holds for what is below it.
    mnt(
        "cgroup2",
        "/sys/fs/cgroup",
        "nosuid,nodev,noexec,nsdelegate,memory_recursiveprot",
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
    tmpfiles(
        &["--create", &format!("{SHARE}/tmpfiles/api.conf")],
        "systemd-tmpfiles api.conf",
    );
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
    for (target, why) in network_lines(&fs::read("/etc/fstab").unwrap_or_default()) {
        if !mountunit::is_mounted(&target) {
            warn(&format!("{target} not mounted: {why}"));
        }
    }
    quiet("swapon", &["-a"]);
}

/// `mount -a`, a line of `fstab` at a time (alone in the file `one`): a mount
/// point may be below an earlier one (/home), and mount(8) follows every
/// symlink. One that a user left there would have the filesystem mounted
/// wherever they like, so only root's are followed, as in owndir. Users can
/// log in on tty9 by now: where one could change the path after the check,
/// mount(8) doesn't look it up again (mount_line_at()).
fn mount_fstab(fstab: &Path, one: &Path) -> bool {
    let mut ok = true;
    for line in fs::read(fstab).unwrap_or_default().split(|&b| b == b'\n') {
        let Some(target) = fstab_target(line) else {
            continue;
        };
        let mounted = if owndir::is_fixed(&target) {
            mount_line(line, one)
        } else {
            owndir::open_file(&target, libc::O_PATH).and_then(|at| mount_line_at(line, one, &at))
        };
        if let Err(e) = mounted {
            let why = match is_network_fs(line) {
                true => format!("{e}; {NETWORK_LINE}"),
                false => e.to_string(),
            };
            warn(&format!("{} not mounted: {why}", target.display()));
            ok = false;
        }
    }
    let _ = fs::remove_file(one);
    ok
}

fn mount_line(line: &[u8], one: &Path) -> io::Result<()> {
    fs::write(one, [line, b"\n"].concat())?;
    let one = one.to_string_lossy();
    match run("mount", &["-a", "-O", "no_netdev", "-T", &one]) {
        Some(0) => Ok(()),
        r => Err(io::Error::other(format!("mount exited {}", code(r)))),
    }
}

/// mount_line(), but at the open `at`, whatever the line's path leads to by
/// now: mounted at a place of root's beside `one`, and from there at `at`.
fn mount_line_at(line: &[u8], one: &Path, at: &OwnedFd) -> io::Result<()> {
    mountunit::mount_through(&one.with_extension("mnt"), at, |stage| {
        let mut fields: Vec<&[u8]> = fstab_fields(line).collect();
        fields[1] = stage.as_os_str().as_bytes();
        mount_line(&fields.join(&b' '), one)
    })
}

fn fstab_fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|b| b" \t".contains(b)).filter(|f| !f.is_empty())
}

/// This service runs before the network, and nothing mounts them later.
const NETWORK_LINE: &str =
    "fstab's network mounts aren't supported, write a .mount unit (docs/etc, \"fstab\")";

/// A network filesystem that the line may lack `_netdev` for (mount(8) knows
/// them by name too).
fn is_network_fs(line: &[u8]) -> bool {
    let fstype = fstab_fields(line).nth(2).unwrap_or_default();
    let names = ["nfs", "nfs4", "cifs", "smb3", "ceph", "glusterfs"];
    names.iter().any(|n| n.as_bytes() == fstype)
}

/// The mount points of fstab's `_netdev` lines, each with what to say of it.
pub(crate) fn network_lines(fstab: &[u8]) -> Vec<(String, &'static str)> {
    fstab
        .split(|&b| b == b'\n')
        .filter_map(|l| fstab_mount(l).filter(|(_, o)| o.contains(&&b"_netdev"[..])))
        .filter(|(_, o)| !o.contains(&&b"noauto"[..]))
        .map(|(target, _)| (target.display().to_string(), NETWORK_LINE))
        .collect()
}

/// The mount point of a line of fstab that `mount -a -O no_netdev` mounts.
/// "/" is mounted already.
fn fstab_target(line: &[u8]) -> Option<PathBuf> {
    let (target, options) = fstab_mount(line)?;
    let skipped = |o: &&[u8]| *o == b"noauto" || *o == b"_netdev";
    (!options.iter().any(skipped)).then_some(target)
}

/// The mount point, not "/", and the options of a line of fstab.
fn fstab_mount(line: &[u8]) -> Option<(PathBuf, Vec<&[u8]>)> {
    let mut fields = fstab_fields(line);
    let (what, target) = (fields.next()?, fields.next()?);
    let options = fields.nth(1).unwrap_or_default();
    let target = PathBuf::from(OsString::from_vec(mountunit::decode_octal_bytes(target)));
    (!what.starts_with(b"#") && target.is_absolute() && target.parent().is_some())
        .then(|| (target, options.split(|&b| b == b',').collect()))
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

    #[test]
    fn network_lines_are_named() {
        let fstab = b"srv:/a /mnt/a\\040b nfs ro,_netdev 0 0\n\
            srv:/b /b nfs _netdev,noauto 0 0\n\
            # srv:/c /c nfs _netdev 0 0\n\
            srv:/d /d nfs defaults 0 0\n\
            /dev/sdb1 /e ext4 _netdev 0 0\n\
            /dev/sdb2 /f ext4 defaults 0 0\n\
            /dev/sdb3 none swap _netdev 0 0\n";
        let named: Vec<String> = network_lines(fstab).into_iter().map(|(t, _)| t).collect();
        assert_eq!(named, ["/mnt/a b", "/e"]);
        // Tried without _netdev: the initramfs may have set the network up.
        let network: Vec<bool> = fstab.split(|&b| b == b'\n').map(is_network_fs).collect();
        assert_eq!(
            network,
            [true, true, false, true, false, false, false, false]
        );
        assert!(fstab_target(b"srv:/d /d nfs defaults 0 0").is_some());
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
            assert!(!d.join("one.mnt").exists());

            // The user swaps the directory for a symlink after the check. A
            // bind mount at a file too.
            fs::create_dir(d.join("home/u/new")).unwrap();
            for (p, line) in [
                ("home/u/new", "none /x tmpfs defaults 0 0".to_string()),
                (
                    "home/u/f",
                    format!("{}/fstab /x none bind 0 0", d.display()),
                ),
            ] {
                let path = d.join(p);
                if !path.exists() {
                    fs::write(&path, "").unwrap();
                }
                let at = owndir::open_file(&path, libc::O_PATH).unwrap();
                let moved = path.with_extension("moved");
                fs::rename(&path, &moved).unwrap();
                symlink(d.join("etc"), &path).unwrap();
                for _ in 0..2 {
                    mount_line_at(line.as_bytes(), &one, &at).unwrap();
                }
                assert!(mountunit::is_mounted(&moved.display().to_string()));
                assert!(!mounted("etc") && !d.join("one.mnt").exists());
                assert!(quiet("umount", &[&moved.display().to_string()]));
                assert!(!mountunit::is_mounted(&moved.display().to_string()));
            }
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
