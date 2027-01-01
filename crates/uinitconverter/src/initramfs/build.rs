//! The builder: `initconvert mkinitramfs`.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStringExt;

use super::*;

const DI: &str = "/usr/lib/dracut/dracut-install";
const SHARE_TREE: &str = "/usr/share/uinitconverter/initramfs";

/// The build's work directory, removed however the build ends.
static WORK: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn die(msg: &str) -> ! {
    eprintln!("mkinitramfs: {msg}");
    if let Some(w) = WORK.get() {
        let _ = fs::remove_dir_all(w);
    }
    exit(1)
}

const MK_USAGE: &str = "\
Build the s6 initramfs (initconvert init --boot-only-s6=yes): s6-svscan is its
PID 1, mdevd loads the drivers, and initconvert opens LUKS, if any, and mounts
the root (the tree in /usr/share/uinitconverter/initramfs).

  mkinitramfs [options]
    -k KVER           kernel version (default: uname -r)
    -o FILE           output (default: /boot/initramfs-KVER-s6.img)
    --source DIR      the initramfs tree (default: /usr/share/uinitconverter/initramfs)
    --add-module M    another kernel module (or =DIR of them); repeatable
    --add FILE        another file or program (with its libraries); repeatable
    --no-microcode    no early CPU microcode

Extra modules are also read from /etc/uinitconverter/initramfs-modules (one name
or =DIR per line). cryptsetup goes in when it's installed. Without it the image
has no LUKS support, and building one is refused when /etc/crypttab has an
entry or the kernel command line has rd.luks.uuid= or rd.luks.name=.
Runs unprivileged when the output is writable.
";

struct Builder {
    root: PathBuf,
    path: String,
}

impl Builder {
    fn di(&self, args: &[&str]) -> bool {
        let mut a = vec!["-D", self.root.to_str().unwrap()];
        a.extend_from_slice(args);
        Command::new(DI)
            .args(&a)
            .env("PATH", &self.path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// The kernel modules and their firmware. dracut-install exits 0 also
    /// for one that it couldn't write, or only in part (a full /boot or
    /// /tmp), and only its "ERROR" line tells; a module that this kernel
    /// doesn't have is no error and has none.
    fn modules(&self, args: &[String]) -> Result<(), String> {
        let out = Command::new(DI)
            .arg("-D")
            .arg(&self.root)
            .args(args)
            .env("PATH", &self.path)
            .stdout(Stdio::inherit())
            .output()
            .map_err(|e| e.to_string())?;
        let said = String::from_utf8_lossy(&out.stderr);
        eprint!("{said}");
        copied(out.status.success(), &said)
    }

    /// One program or file with its libraries. A symlink to a multicall
    /// binary (execline's programs, kmod's modprobe) is copied as the link
    /// plus its target: dracut-install mixes such links up when given many.
    fn inst(&self, p: &str) {
        if let Ok(t) = fs::read_link(p) {
            let target = if t.is_absolute() {
                t.to_string_lossy().into_owned()
            } else {
                Path::new(p)
                    .parent()
                    .unwrap_or(Path::new("/"))
                    .join(&t)
                    .to_string_lossy()
                    .into_owned()
            };
            self.inst(&target);
            let dest = self.root.join(p.trim_start_matches('/'));
            if let Some(d) = dest.parent() {
                let _ = fs::create_dir_all(d);
            }
            if fs::symlink_metadata(&dest).is_err() {
                let _ = symlink(&t, &dest);
            }
        } else if !self.di(&["-l", p]) {
            die(&format!("dracut-install couldn't copy {p}"));
        }
    }

    fn which(&self, name: &str) -> Option<PathBuf> {
        std::env::split_paths(&self.path)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    }

    /// The program NAME as found in PATH (its directory resolved: /sbin/x is
    /// installed as /usr/bin/x on Fedora). One found outside /usr (a test's
    /// PATH) goes to /usr/bin.
    fn prog(&self, name: &str) {
        let Some(p) = self.which(name) else {
            die(&format!("{name} not found"))
        };
        let dir = fs::canonicalize(p.parent().unwrap()).unwrap_or_default();
        if dir.starts_with("/usr/") {
            self.inst(&dir.join(name).to_string_lossy());
        } else {
            let real = fs::canonicalize(&p).unwrap_or(p);
            if !self.di(&["-l", &real.to_string_lossy(), &format!("/usr/bin/{name}")]) {
                die(&format!("dracut-install couldn't copy {name}"));
            }
        }
    }
}

/// Whether dracut-install copied everything, by its exit and its stderr.
fn copied(success: bool, stderr: &str) -> Result<(), String> {
    match stderr.lines().find(|l| l.contains("ERROR")) {
        Some(l) => Err(l.trim().to_string()),
        None if !success => Err("dracut-install failed".into()),
        None => Ok(()),
    }
}

/// Whether there is a kernel module in `dir` or below it.
fn has_module(dir: &Path) -> bool {
    fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        match e.file_type() {
            Ok(t) if t.is_dir() => has_module(&e.path()),
            _ => n.ends_with(".ko") || n.contains(".ko."),
        }
    })
}

/// fs::copy(), which has to work.
fn copy(from: &Path, to: &Path) {
    if let Err(e) = fs::copy(from, to) {
        die(&format!("copying {} failed: {e}", from.display()));
    }
}

/// Start writing a newc cpio archive of DIR (owned by root whoever builds it)
/// to OUT. Sorted: every directory before what it holds.
fn cpio(dir: &Path, out: Stdio) -> std::io::Result<Child> {
    let list = dir.with_extension("list");
    let found = Command::new("find")
        .args([".", "-print0"])
        .current_dir(dir)
        .stdout(fs::File::create(&list)?)
        .status()?;
    let sorted = Command::new("sort")
        .args(["-z", "-o"])
        .args([&list, &list])
        .env("LC_ALL", "C")
        .status()?;
    if !found.success() || !sorted.success() {
        return Err(std::io::Error::other("no list of its files"));
    }
    Command::new("cpio")
        .args(["--null", "-o", "-H", "newc", "-R", "0:0", "--quiet"])
        .current_dir(dir)
        .stdin(fs::File::open(&list)?)
        .stdout(out)
        .spawn()
}

/// Write the image to OUT: EARLY, uncompressed as the kernel wants it, then
/// ROOT.
fn archive(early: Option<&Path>, root: &Path, out: &fs::File) -> std::io::Result<()> {
    let ended = |mut c: Child, what: &str| match c.wait()?.success() {
        true => Ok(()),
        false => Err(std::io::Error::other(format!("{what} failed"))),
    };
    if let Some(early) = early {
        ended(cpio(early, out.try_clone()?.into())?, "cpio")?;
    }
    let mut packed = cpio(root, Stdio::piped())?;
    let zstd = Command::new("zstd")
        .args(["-q", "-15", "-T0", "-c"])
        .stdin(packed.stdout.take().unwrap())
        .stdout(out.try_clone()?)
        .spawn()?;
    ended(zstd, "zstd")?;
    ended(packed, "cpio")
}

/// The early microcode file for this CPU (/proc/cpuinfo's first entry).
fn microcode_file(cpuinfo: &str) -> Option<(String, String)> {
    let field = |k: &str| {
        cpuinfo.lines().find_map(|l| {
            let (a, b) = l.split_once(':')?;
            (a.trim() == k).then(|| b.trim().to_string())
        })
    };
    let vendor = field("vendor_id")?;
    let num = |k: &str| field(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let (fam, model, step) = (num("cpu family"), num("model"), num("stepping"));
    let path = match vendor.as_str() {
        "AuthenticAMD" if fam >= 21 => {
            format!("/usr/lib/firmware/amd-ucode/microcode_amd_fam{fam:02x}h.bin")
        }
        "AuthenticAMD" => "/usr/lib/firmware/amd-ucode/microcode_amd.bin".to_string(),
        "GenuineIntel" => format!("/usr/lib/firmware/intel-ucode/{fam:02x}-{model:02x}-{step:02x}"),
        _ => return None,
    };
    Some((vendor, path))
}

/// Whether CRYPTTAB has an entry or CMDLINE names LUKS volumes.
pub(super) fn wants_luks(crypttab: &str, cmdline: &str) -> bool {
    crypttab
        .lines()
        .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        || cmdline
            .split_whitespace()
            .any(|w| w.starts_with("rd.luks.uuid=") || w.starts_with("rd.luks.name="))
}

/// A new directory in BASE (the world-writable /tmp) for one build: mkdtemp
/// makes it 0700 under a random name and never takes one that exists, so no
/// other user can own it and change what root packs into the image.
fn work_dir(base: &Path) -> std::io::Result<PathBuf> {
    let name = base.join("uinitconverter-initramfs.XXXXXX");
    let mut name = CString::new(name.into_os_string().into_vec())?.into_bytes_with_nul();
    // SAFETY: a NUL-terminated buffer of ours; mkdtemp only replaces the Xs.
    if unsafe { libc::mkdtemp(name.as_mut_ptr().cast()) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    name.pop();
    Ok(PathBuf::from(OsString::from_vec(name)))
}

pub fn mkinitramfs(args: &[String]) -> ! {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    // Programs come from the system, not from the caller's PATH (tests set
    // UINITCONVERTER_INITRAMFS_PATH to use tools that are not installed).
    let path = env("UINITCONVERTER_INITRAMFS_PATH", "/usr/bin:/usr/sbin");
    let modules_file = env(
        "UINITCONVERTER_INITRAMFS_MODULES",
        "/etc/uinitconverter/initramfs-modules",
    );
    let crypttab = env("UINITCONVERTER_INITRAMFS_CRYPTTAB", "/etc/crypttab");
    let cmdline_file = env("UINITCONVERTER_INITRAMFS_CMDLINE", "/proc/cmdline");
    let mut kver = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let (mut out, mut src) = (None, None);
    let mut microcode = true;
    let (mut extra_modules, mut extra_files) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .unwrap_or_else(|| die(&format!("{a} needs a value")))
        };
        match a.as_str() {
            "-k" => kver = val(),
            "-o" => out = Some(val()),
            "--source" => src = Some(val()),
            "--add-module" => extra_modules.push(val()),
            "--add" => extra_files.push(val()),
            "--no-microcode" => microcode = false,
            "-h" | "--help" => {
                print!("{MK_USAGE}");
                exit(0)
            }
            o => die(&format!("unknown option: {o}")),
        }
    }
    let out = out.unwrap_or_else(|| format!("/boot/initramfs-{kver}-s6.img"));
    let src =
        PathBuf::from(src.unwrap_or_else(|| env("UINITCONVERTER_INITRAMFS_SOURCE", SHARE_TREE)));
    let kdir = PathBuf::from(format!("/lib/modules/{kver}"));
    if !src.is_dir() {
        die(&format!("{}: no initramfs tree", src.display()));
    }
    if !kdir.is_dir() {
        die(&format!("{}: no modules for kernel {kver}", kdir.display()));
    }
    if !Path::new(DI).exists() {
        die(&format!("{DI} missing (dnf install dracut)"));
    }
    let tmp = std::env::temp_dir();
    let work = work_dir(&tmp)
        .unwrap_or_else(|e| die(&format!("no work directory in {}: {e}", tmp.display())));
    let _ = WORK.set(work.clone());
    let b = Builder {
        root: work.join("root"),
        path: path.clone(),
    };
    for p in ["cpio", "zstd", "depmod", "mdevd", "s6-svscan", "execlineb"] {
        if b.which(p).is_none() {
            die(&format!("{p} not found"));
        }
    }
    // An image that couldn't open the root must fail here, not at the next boot.
    let have_crypt = b.which("cryptsetup").is_some();
    if !have_crypt {
        if wants_luks(
            &fs::read_to_string(&crypttab).unwrap_or_default(),
            &fs::read_to_string(&cmdline_file).unwrap_or_default(),
        ) {
            die(&format!(
                "cryptsetup not found, and {crypttab} or the kernel command line names encrypted volumes"
            ));
        }
        eprintln!("mkinitramfs: cryptsetup not found: this image can't open LUKS volumes");
    }
    build(
        &b,
        &BuildArgs {
            src: &src,
            kver: &kver,
            kdir: &kdir,
            out: &out,
            microcode,
            extra_modules: &extra_modules,
            extra_files: &extra_files,
            modules_file: &modules_file,
            crypttab: &crypttab,
            have_crypt,
        },
    );
    let _ = fs::remove_dir_all(&work);
    exit(0)
}

struct BuildArgs<'a> {
    src: &'a Path,
    kver: &'a str,
    kdir: &'a Path,
    out: &'a str,
    microcode: bool,
    extra_modules: &'a [String],
    extra_files: &'a [String],
    modules_file: &'a str,
    crypttab: &'a str,
    have_crypt: bool,
}

fn build(b: &Builder, a: &BuildArgs) {
    let r = &b.root;
    // The host's /usr layout (Fedora: /bin, /sbin, /lib, /lib64 and
    // /usr/sbin are symlinks), so paths in scripts and libraries resolve the
    // same way.
    for d in ["usr/bin", "usr/lib", "usr/lib64"] {
        let _ = fs::create_dir_all(r.join(d));
    }
    for d in ["usr/sbin", "bin", "sbin", "lib", "lib64"] {
        match fs::read_link(Path::new("/").join(d)) {
            Ok(t) => {
                let _ = symlink(t, r.join(d));
            }
            Err(_) => {
                let _ = fs::create_dir_all(r.join(d));
            }
        }
    }
    for d in [
        "dev",
        "proc",
        "sys",
        "run",
        "sysroot",
        "tmp",
        "etc",
        "usr/lib/firmware",
    ] {
        let _ = fs::create_dir_all(r.join(d));
    }
    let ok = Command::new("cp")
        .arg("-a")
        .arg(a.src.join("."))
        .arg(r)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        die(&format!("copying {} failed", a.src.display()));
    }
    // What /init, the services, mdev.conf and the rescue shell run.
    for p in [
        "execlineb",
        "export",
        "foreground",
        "redirfd",
        "fdmove",
        "importas",
        "s6-svscan",
        "s6-supervise",
        "s6-svscanctl",
        "s6-svc",
        "s6-svwait",
        "mdevd",
        "mdevd-coldplug",
        "bash",
        "mount",
        "umount",
        "mountpoint",
        "switch_root",
        "setsid",
        "blkid",
        "modprobe",
        "insmod",
        "lsmod",
        "depmod",
        "printf",
        "cat",
        "sleep",
        "mkdir",
        "ls",
        "ln",
        "rm",
        "dmesg",
    ] {
        b.prog(p);
    }
    if b.which("btrfs").is_some() {
        b.prog("btrfs");
    }
    if a.have_crypt {
        b.prog("cryptsetup");
    }
    // The rootfs service and s6-svscan's finish: this program.
    let me = std::env::current_exe().unwrap_or_else(|e| die(&format!("this program: {e}")));
    if !b.di(&["-l", &me.to_string_lossy(), "/usr/bin/initconvert"]) {
        die("dracut-install couldn't copy initconvert");
    }
    // s6-svwait (rootfs waits for mdevd) starts s6's ftrigrd helper.
    let ftrigrd = "/usr/libexec/s6/s6-ftrigrd";
    if !Path::new(ftrigrd).exists() {
        die(&format!("{ftrigrd} missing (s6's helper for s6-svwait)"));
    }
    b.inst(ftrigrd);
    let sh = r.join("usr/bin/sh");
    let _ = fs::remove_file(&sh);
    let _ = symlink("bash", &sh);
    // glibc loads libgcc_s for thread cancellation (cryptsetup's argon2 threads).
    if Path::new("/usr/lib64/libgcc_s.so.1").exists() {
        b.inst("/usr/lib64/libgcc_s.so.1");
    }
    for f in a.extra_files {
        b.inst(f);
    }
    if Path::new(a.crypttab).exists() {
        match fs::copy(a.crypttab, r.join("etc/crypttab")) {
            // Root's alone: an image that someone else builds is a test's.
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    && unsafe { libc::geteuid() } != 0 =>
            {
                eprintln!("mkinitramfs: {} left out: {e}", a.crypttab)
            }
            Err(e) => die(&format!("copying {} failed: {e}", a.crypttab)),
            Ok(_) => {}
        }
    }
    // Kernel modules: what can sit between the CPU and the root filesystem
    // or the keyboard. mdevd loads only those the hardware asks for.
    let mut modules: Vec<String> = [
        "=drivers/nvme",
        "=drivers/ata",
        "=drivers/scsi",
        "=drivers/md",
        "=drivers/block",
        "=drivers/mmc",
        "=drivers/virtio",
        "=drivers/pci/controller",
        "=drivers/usb/host",
        "=drivers/usb/storage",
        "=drivers/hid",
        "=drivers/input/keyboard",
        "=drivers/input/serio",
        "=crypto",
        "=arch/x86/crypto",
        "=lib/crypto",
        "dm_mod",
        "dm_crypt",
        "btrfs",
        "ext4",
        "xfs",
        "vfat",
        "nls_cp437",
        "nls_iso8859-1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for l in fs::read_to_string(a.modules_file)
        .unwrap_or_default()
        .lines()
    {
        if let Some(m) = l.split_whitespace().next().filter(|m| !m.starts_with('#')) {
            modules.push(m.to_string());
        }
    }
    modules.extend(a.extra_modules.iter().cloned());
    let kv = a.kver;
    let fw = format!(
        "/usr/lib/firmware/updates/{kv}:/usr/lib/firmware/updates:/usr/lib/firmware/{kv}:/usr/lib/firmware"
    );
    let mut di = vec![
        "--kerneldir".to_string(),
        a.kdir.to_string_lossy().into_owned(),
        "--firmwaredirs".into(),
        fw,
        "-o".into(),
        "-m".into(),
    ];
    di.extend(modules);
    if let Err(e) = b.modules(&di) {
        die(&format!("copying the kernel modules failed: {e}"));
    }
    let mdir = r.join(format!("usr/lib/modules/{kv}"));
    if has_module(a.kdir) && !has_module(&mdir) {
        die("no kernel module was copied");
    }
    let _ = fs::create_dir_all(&mdir);
    for f in [
        "modules.builtin",
        "modules.builtin.modinfo",
        "modules.order",
    ] {
        let s = a.kdir.join(f);
        if s.exists() {
            copy(&s, &mdir.join(f));
        }
    }
    let depmod = Command::new("depmod")
        .args(["-b", &r.to_string_lossy(), kv])
        .env("PATH", &b.path)
        .status();
    if !depmod.is_ok_and(|s| s.success()) {
        die("depmod failed");
    }
    // Early microcode.
    let mut early = None;
    if a.microcode {
        if let Some((vendor, uc)) =
            microcode_file(&fs::read_to_string("/proc/cpuinfo").unwrap_or_default())
        {
            if Path::new(&uc).exists() {
                let e = r.parent().unwrap().join("early");
                let d = e.join("kernel/x86/microcode");
                let _ = fs::create_dir_all(&d);
                copy(Path::new(&uc), &d.join(format!("{vendor}.bin")));
                early = Some(e);
            }
        }
    }
    // Owned by root in the archive whoever builds it; 0600.
    let tmp = format!("{}.tmp.{}", a.out, std::process::id());
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|f| {
            archive(early.as_deref(), r, &f)?;
            f.metadata()
        })
        .and_then(|m| fs::rename(&tmp, a.out).map(|()| m.len()));
    match written {
        Ok(size) => println!(
            "mkinitramfs: {} ({}M, kernel {kv})",
            a.out,
            size.div_ceil(1 << 20)
        ),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            die(&format!("writing {} failed: {e}", a.out));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines are dracut-install 111's.
    #[test]
    fn a_module_that_was_not_copied() {
        assert_eq!(copied(true, ""), Ok(()));
        let said = "cp: cannot create regular file '/r/xfs.ko.xz': Permission denied\n\
            dracut-install: ERROR: 'cp --reflink=auto -fLp /m/xfs.ko.xz /r/xfs.ko.xz' failed with 1\n";
        let e = copied(true, said).unwrap_err();
        assert!(e.starts_with("dracut-install: ERROR: 'cp"), "{e}");
        assert!(copied(false, "").is_err());
        let d = std::env::temp_dir().join(format!("uinitconverter-hasmod-{}", std::process::id()));
        fs::create_dir_all(d.join("kernel/fs")).unwrap();
        fs::write(d.join("modules.order"), "").unwrap();
        let none = has_module(&d);
        fs::write(d.join("kernel/fs/xfs.ko.xz"), "").unwrap();
        let one = has_module(&d);
        fs::remove_dir_all(&d).unwrap();
        assert!(!none && one);
    }

    #[test]
    fn microcode_names() {
        let amd = "vendor_id\t: AuthenticAMD\ncpu family\t: 25\nmodel\t\t: 33\nstepping\t: 0\n";
        assert_eq!(
            microcode_file(amd).unwrap().1,
            "/usr/lib/firmware/amd-ucode/microcode_amd_fam19h.bin"
        );
        let intel = "vendor_id\t: GenuineIntel\ncpu family\t: 6\nmodel\t\t: 151\nstepping\t: 2\n";
        assert_eq!(
            microcode_file(intel).unwrap().1,
            "/usr/lib/firmware/intel-ucode/06-97-02"
        );
    }

    #[test]
    fn work_dir_is_new_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let t = std::env::temp_dir().join(format!("uinitconverter-workdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        // What another user could have made beforehand: the name with the PID.
        let planted = t.join(format!("uinitconverter-initramfs.{}", std::process::id()));
        fs::create_dir_all(planted.join("root/usr/bin")).unwrap();
        let (a, b) = (work_dir(&t).unwrap(), work_dir(&t).unwrap());
        assert!(a != b && a != planted && b != planted);
        for d in [&a, &b] {
            assert_eq!(d.parent(), Some(t.as_path()));
            let m = fs::symlink_metadata(d).unwrap();
            assert!(m.is_dir());
            assert_eq!(m.permissions().mode() & 0o7777, 0o700);
            assert_eq!(fs::read_dir(d).unwrap().count(), 0);
        }
        assert!(planted.join("root/usr/bin").is_dir());
        // No directory to make it in: an error, not a build elsewhere.
        assert!(work_dir(&t.join("missing")).is_err());
        let _ = fs::remove_dir_all(&t);
    }
}
