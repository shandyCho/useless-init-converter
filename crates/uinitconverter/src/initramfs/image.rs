//! The steps inside the image: find, unlock and mount the root filesystem,
//! then switch to it.

use super::*;

const SYSROOT: &str = "/sysroot";

fn say(msg: &str) {
    println!("initramfs: {msg}");
}

pub(super) fn shell() {
    let _ = Command::new("setsid").args(["-c", "bash", "-i"]).status();
}

/// A rescue shell on the console; when it exits, s6-supervise runs the
/// rootfs service again.
pub(super) fn rescue(msg: &str) -> ! {
    say(msg);
    say(&format!(
        "rescue shell: fix it and exit to try again (the root goes to {SYSROOT})"
    ));
    shell();
    exit(1)
}

/// The kernel options the root step reads.
#[derive(Debug, PartialEq)]
struct RootArgs {
    root: Option<String>,
    fstype: String,
    flags: String,
    mode: String,
    init: String,
    timeout: u64,
    brk: bool,
    luks: bool,
    /// LUKS UUID -> mapping name.
    luks_name: BTreeMap<String, String>,
}

/// root= (UUID=, LABEL=, PARTUUID=, PARTLABEL=, /dev/...), rootfstype=,
/// rootflags=, ro/rw, init=, rd.luks.uuid= (luks-UUID or UUID),
/// rd.luks.name=UUID=NAME, rd.luks=0, rd.break (shell before switching),
/// uinitconverter.initrd.timeout=SECONDS (wait for disks, default 30).
fn root_args(cmdline: &str) -> RootArgs {
    let mut a = RootArgs {
        root: None,
        fstype: "auto".into(),
        flags: String::new(),
        mode: "ro".into(),
        init: "/sbin/init".into(),
        timeout: 30,
        brk: false,
        luks: true,
        luks_name: BTreeMap::new(),
    };
    for w in cmdline.split_whitespace() {
        if let Some(v) = w.strip_prefix("root=") {
            a.root = Some(v.into());
        } else if let Some(v) = w.strip_prefix("rootfstype=") {
            a.fstype = v.into();
        } else if let Some(v) = w.strip_prefix("rootflags=") {
            if !a.flags.is_empty() {
                a.flags.push(',');
            }
            a.flags.push_str(v);
        } else if w == "ro" || w == "rw" {
            a.mode = w.into();
        } else if let Some(v) = w.strip_prefix("init=") {
            a.init = v.into();
        } else if w == "rd.luks=0" {
            a.luks = false;
        } else if let Some(v) = w.strip_prefix("rd.luks.uuid=") {
            let u = v.strip_prefix("luks-").unwrap_or(v);
            a.luks_name.insert(u.into(), format!("luks-{u}"));
        } else if let Some((u, n)) = w
            .strip_prefix("rd.luks.name=")
            .and_then(|v| v.split_once('='))
        {
            a.luks_name.insert(u.into(), n.into());
        } else if w == "rd.break" {
            a.brk = true;
        } else if let Some(v) = w.strip_prefix("uinitconverter.initrd.timeout=") {
            a.timeout = v.parse().unwrap_or(30);
        }
    }
    a
}

/// No udev here makes no /dev/disk links: those are looked up as blkid tags.
pub(super) fn blkid_spec(spec: &str) -> String {
    for (pre, tag) in [
        ("/dev/disk/by-uuid/", "UUID"),
        ("/dev/disk/by-label/", "LABEL"),
        ("/dev/disk/by-partuuid/", "PARTUUID"),
        ("/dev/disk/by-partlabel/", "PARTLABEL"),
    ] {
        if let Some(v) = spec.strip_prefix(pre) {
            return format!("{tag}={v}");
        }
    }
    spec.to_string()
}

fn blkid_device(tag: &str) -> Option<String> {
    let o = Command::new("blkid")
        .args(["-l", "-o", "device", "-t", tag])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn is_block(p: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    fs::metadata(p)
        .map(|m| m.file_type().is_block_device())
        .unwrap_or(false)
}

/// The device for a root=-style SPEC, waiting up to TIMEOUT seconds.
fn find_dev(spec: &str, timeout: u64) -> Option<String> {
    let spec = blkid_spec(spec);
    let mut n = 0;
    loop {
        let dev = if ["UUID=", "LABEL=", "PARTUUID=", "PARTLABEL="]
            .iter()
            .any(|p| spec.starts_with(p))
        {
            blkid_device(&spec)
        } else if spec.starts_with("/dev/") {
            is_block(&spec).then(|| spec.clone())
        } else {
            blkid_device(&format!("UUID={spec}"))
        };
        if dev.is_some() {
            return dev;
        }
        if n >= timeout * 4 {
            return None;
        }
        if n == 8 {
            eprintln!("initramfs: waiting for {spec} ...");
        }
        n += 1;
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Options from /etc/crypttab (copied from the host): only discard matters.
pub(super) fn crypt_opts(crypttab: &str, uuid: &str, name: &str) -> Vec<String> {
    for l in crypttab.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        let Some(n) = f.first() else { continue };
        if n.starts_with('#') {
            continue;
        }
        let dev = f.get(1).copied().unwrap_or("");
        if dev != format!("UUID={uuid}") && *n != name {
            continue;
        }
        if f.get(3)
            .is_some_and(|o| o.split(',').any(|x| x == "discard"))
        {
            return vec!["--allow-discards".into()];
        }
    }
    Vec::new()
}

/// Whether NAME is a program in PATH (the image's /usr/bin:/usr/sbin).
fn in_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

pub(super) fn ok(prog: &str, args: &[&str]) -> bool {
    Command::new(prog)
        .args(args)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The rootfs service: open the LUKS volumes named on the kernel command
/// line, if any, mount the root on /sysroot, then stop s6-svscan, whose
/// finish (`initramfs switch`) switches to it. On any failure: a rescue
/// shell on the console.
pub(super) fn root() -> ! {
    std::env::set_var("DM_DISABLE_UDEV", "1");
    // SAFETY: dup2 of this process's own descriptors (stderr to stdout).
    unsafe { libc::dup2(1, 2) };
    let a = root_args(&fs::read_to_string("/proc/cmdline").unwrap_or_default());
    let Some(rootspec) = a.root.clone() else {
        rescue("no root= on the kernel command line")
    };
    // mdevd loads the drivers; the coldplug replays what came before it.
    if !ok("s6-svwait", &["-U", "-t", "10000", "/service/mdevd"]) {
        say("mdevd is not ready; trying anyway");
    }
    ok("mdevd-coldplug", &[]);
    if a.luks && !a.luks_name.is_empty() {
        if !in_path("cryptsetup") {
            rescue("rd.luks.* is on the kernel command line, but this initramfs has no cryptsetup");
        }
        ok("modprobe", &["-q", "dm_crypt"]);
        let _ = fs::create_dir_all("/run/cryptsetup");
        let crypttab = fs::read_to_string("/etc/crypttab").unwrap_or_default();
        for (u, name) in &a.luks_name {
            if is_block(&format!("/dev/mapper/{name}")) {
                continue;
            }
            let Some(dev) = find_dev(&format!("UUID={u}"), a.timeout) else {
                rescue(&format!("LUKS device UUID={u} not found"))
            };
            let mut args = vec![
                "open".to_string(),
                "--type".into(),
                "luks".into(),
                "--tries".into(),
                "3".into(),
            ];
            args.extend(crypt_opts(&crypttab, u, name));
            args.push(dev.clone());
            args.push(name.clone());
            let av: Vec<&str> = args.iter().map(String::as_str).collect();
            if !ok("cryptsetup", &av) {
                rescue(&format!("could not open {dev}"));
            }
        }
    }
    // Fedora's 10-dm.rules ignore a coldplug "add" event for a dm device
    // unless the udev database says it was activated
    // (DM_UDEV_PRIMARY_SOURCE_FLAG): the real system's coldplug would give
    // the LUKS mapping no /dev/disk/by-* links. A systemd initramfs leaves
    // its udev database in /run; this leaves the record udev would have
    // made when the device was activated.
    let _ = fs::create_dir_all("/run/udev/data");
    if let Ok(rd) = fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            if !e.file_name().to_string_lossy().starts_with("dm-") {
                continue;
            }
            if let Ok(d) = fs::read_to_string(e.path().join("dev")) {
                let _ = fs::write(
                    format!("/run/udev/data/b{}", d.trim()),
                    "E:DM_UDEV_PRIMARY_SOURCE_FLAG=1\nE:DM_UDEV_RULES_VSN=2\n",
                );
            }
        }
    }
    let Some(dev) = find_dev(&rootspec, a.timeout) else {
        rescue(&format!("root device {rootspec} not found"))
    };
    // A btrfs root may span devices: register them all before mounting.
    if in_path("btrfs") {
        let ty = Command::new("blkid")
            .args(["-o", "value", "-s", "TYPE", &dev])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if a.fstype == "btrfs" || ty == "btrfs" {
            let _ = Command::new("btrfs")
                .args(["device", "scan"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = fs::create_dir_all(SYSROOT);
    if !ok("mountpoint", &["-q", SYSROOT]) {
        let opts = if a.flags.is_empty() {
            a.mode.clone()
        } else {
            format!("{},{}", a.mode, a.flags)
        };
        if !ok("mount", &["-t", &a.fstype, "-o", &opts, &dev, SYSROOT]) {
            rescue(&format!("could not mount {dev} on {SYSROOT}"));
        }
    }
    let target = format!("{SYSROOT}{}", a.init);
    if fs::symlink_metadata(&target).is_err() {
        rescue(&format!("no {} on the root", a.init));
    }
    if a.brk {
        say("rd.break: shell before switching to the root");
        shell();
    }
    // finish (s6-svscan's last act, as PID 1) execs the real init.
    let _ = fs::write("/init-target", format!("{}\n", a.init));
    ok("s6-svc", &["-O", "/service/rootfs"]);
    let e = Command::new("s6-svscanctl").args(["-t", "/service"]).exec();
    rescue(&format!("s6-svscanctl: {e}"))
}

/// The kernel's arguments for init, as /init kept them (one per line).
pub(super) fn init_args(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// s6-svscan's finish, as PID 1 when it stops: normally after the root
/// step mounted the root, then switch to it. Without a root (s6-svscan was
/// stopped some other way) there is nothing to switch to: a shell, as PID 1
/// must not exit.
pub(super) fn switch() -> ! {
    if let Ok(f) = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/console")
    {
        use std::os::unix::io::AsRawFd;
        let fd = f.as_raw_fd();
        // SAFETY: dup2 onto the standard descriptors.
        unsafe {
            libc::dup2(fd, 0);
            libc::dup2(fd, 1);
            libc::dup2(fd, 2);
        }
    }
    let init = fs::read_to_string("/init-target")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if init.is_empty() || !ok("mountpoint", &["-q", SYSROOT]) {
        println!("initramfs: s6-svscan stopped without a root to switch to");
        loop {
            let _ = Command::new("bash").arg("-i").status();
        }
    }
    let args = init_args(&fs::read_to_string("/init-args").unwrap_or_default());
    for m in ["dev", "proc", "sys", "run"] {
        ok(
            "mount",
            &["--move", &format!("/{m}"), &format!("{SYSROOT}/{m}")],
        );
    }
    let e = Command::new("switch_root")
        .arg(SYSROOT)
        .arg(&init)
        .args(&args)
        .exec();
    println!("initramfs: switch_root: {e}");
    loop {
        let _ = Command::new("bash").arg("-i").status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_options() {
        let a = root_args(
            "BOOT_IMAGE=x root=UUID=r rootflags=subvol=root rootflags=compress=zstd rw init=/usr/sbin/init-selinux \
             rd.luks.uuid=luks-aaa rd.luks.name=bbb=data rd.break uinitconverter.initrd.timeout=5",
        );
        assert_eq!(a.root.as_deref(), Some("UUID=r"));
        assert_eq!(a.flags, "subvol=root,compress=zstd");
        assert_eq!(a.mode, "rw");
        assert_eq!(a.init, "/usr/sbin/init-selinux");
        assert_eq!(a.timeout, 5);
        assert!(a.brk && a.luks);
        assert_eq!(a.luks_name.get("aaa").map(String::as_str), Some("luks-aaa"));
        assert_eq!(a.luks_name.get("bbb").map(String::as_str), Some("data"));
        let d = root_args("ro rd.luks=0");
        assert_eq!(
            (d.root, d.fstype.as_str(), d.init.as_str(), d.luks),
            (None, "auto", "/sbin/init", false)
        );
    }
}
