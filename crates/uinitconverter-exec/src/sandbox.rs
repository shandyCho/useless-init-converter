//! Best-effort subset of systemd's sandboxing: PrivateTmp, ProtectSystem,
//! ProtectHome, ReadOnly/ReadWrite/InaccessiblePaths, the ProtectKernel*,
//! ProtectControlGroups, ProtectProc/ProcSubset, PrivateDevices,
//! PrivateNetwork, PrivateIPC, ProtectHostname, PrivateMounts and PrivateUsers
//! namespaces and mounts, NoNewPrivileges and capability sets. The syscall filters of
//! these settings are in seccomp.rs. Everything here runs in the forked child
//! (or right before the final exec), as root.

use std::collections::BTreeSet;
use std::ffi::{CString, OsStr};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::loader::Unit;
#[cfg(test)]
use crate::test_unit;
use crate::util::errno;

mod caps;
mod mounts;
mod private;
mod userns;

pub use caps::*;
use mounts::*;
pub use private::take_private_tmp;
use private::*;
pub use userns::*;

fn cstr(p: impl AsRef<OsStr>) -> CString {
    CString::new(p.as_ref().as_bytes()).unwrap_or_default()
}

/// Split "-/path" (ignore missing) and "+/path" prefixes.
fn path_entries(unit: &Unit, key: &str) -> Vec<(String, bool)> {
    unit.get_words("Service", key)
        .into_iter()
        .map(|w| {
            let mut s = w.as_str();
            let mut optional = false;
            loop {
                if let Some(r) = s.strip_prefix('-') {
                    optional = true;
                    s = r;
                } else if let Some(r) = s.strip_prefix('+') {
                    s = r;
                } else {
                    break;
                }
            }
            (s.to_string(), optional)
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectHostname {
    No,
    /// A namespace of its own, and the name can't be changed.
    Yes,
    /// Only the namespace (systemd 256).
    Private,
}

/// ProtectHostname=, without the name that may follow after a colon.
pub fn protect_hostname(unit: &Unit) -> ProtectHostname {
    let v = unit.get("Service", "ProtectHostname").unwrap_or_default();
    match v.split(':').next().unwrap_or_default() {
        "private" => ProtectHostname::Private,
        m if crate::unit::parse_bool(m) == Some(true) => ProtectHostname::Yes,
        _ => ProtectHostname::No,
    }
}

fn hostname(unit: &Unit) -> Option<String> {
    let v = unit.get("Service", "ProtectHostname")?;
    let (_, name) = v.split_once(':')?;
    (!name.is_empty() && protect_hostname(unit) != ProtectHostname::No).then(|| name.to_string())
}

pub struct Sandbox {
    /// The unit's name, for the names of its PrivateTmp= directories.
    unit: String,
    /// In the unit state dir: symlinks to the private /tmp and /var/tmp (see
    /// make_private_tmp()).
    pub private_tmp: Option<(PathBuf, PathBuf)>,
    /// Mount point for building the PrivateDevices= /dev (unit state dir).
    pub private_dev: Option<PathBuf>,
    pub private_network: bool,
    pub private_ipc: bool,
    pub private_mounts: bool,
    pub protect_hostname: bool,
    /// The name ProtectHostname=yes:NAME gives the namespace.
    hostname: Option<String>,
    pub protect_kernel_tunables: bool,
    pub protect_kernel_modules: bool,
    pub protect_kernel_logs: bool,
    pub protect_control_groups: bool,
    /// ProtectProc= as a hidepid= value ("" = default).
    pub protect_proc: String,
    /// ProcSubset=pid.
    pub proc_subset_pid: bool,
    pub protect_system: String,
    pub protect_home: String,
    pub read_write: Vec<(String, bool)>,
    pub read_only: Vec<(String, bool)>,
    pub inaccessible: Vec<(String, bool)>,
    /// Service directories that must stay writable (StateDirectory= etc).
    pub writable_dirs: Vec<String>,
    /// An empty mode-0000 file bound over inaccessible files (systemd's
    /// /run/systemd/inaccessible/reg).
    pub inaccessible_file: PathBuf,
}

impl Sandbox {
    pub fn from_unit(unit: &Unit, run_dir: &Path, writable_dirs: Vec<String>) -> Sandbox {
        let private_tmp = unit.private_tmp().then(|| {
            let base = run_dir.join("private");
            (base.join("tmp"), base.join("var-tmp"))
        });
        let ps = unit.get("Service", "ProtectSystem").unwrap_or_default();
        let ph = unit.get("Service", "ProtectHome").unwrap_or_default();
        let norm = |v: String| match crate::unit::parse_bool(&v) {
            Some(true) => "yes".to_string(),
            Some(false) => String::new(),
            None => v,
        };
        let on = |key: &str| unit.get_bool("Service", key, false);
        // "private"/"strict" also want a cgroup namespace; read-only is the
        // part both share with "yes".
        let cgroups = unit
            .get("Service", "ProtectControlGroups")
            .unwrap_or_default();
        let protect_proc = match unit.get("Service", "ProtectProc").as_deref() {
            Some(v @ ("noaccess" | "invisible" | "ptraceable")) => v.to_string(),
            _ => String::new(),
        };
        let private_network = on("PrivateNetwork");
        Sandbox {
            unit: unit.id.clone(),
            private_tmp,
            private_dev: on("PrivateDevices").then(|| run_dir.join("private-dev")),
            private_network,
            private_ipc: on("PrivateIPC"),
            // As systemd: PrivateNetwork= implies it unless it is turned off.
            private_mounts: unit.get_bool("Service", "PrivateMounts", private_network),
            protect_hostname: protect_hostname(unit) != ProtectHostname::No,
            hostname: hostname(unit),
            protect_kernel_tunables: on("ProtectKernelTunables"),
            protect_kernel_modules: on("ProtectKernelModules"),
            protect_kernel_logs: on("ProtectKernelLogs"),
            protect_control_groups: crate::unit::parse_bool(&cgroups)
                .unwrap_or(matches!(cgroups.as_str(), "private" | "strict")),
            protect_proc,
            proc_subset_pid: unit.get("Service", "ProcSubset").as_deref() == Some("pid"),
            protect_system: norm(ps),
            protect_home: norm(ph),
            read_write: path_entries(unit, "ReadWritePaths"),
            read_only: path_entries(unit, "ReadOnlyPaths"),
            inaccessible: path_entries(unit, "InaccessiblePaths"),
            writable_dirs,
            inaccessible_file: run_dir.join("inaccessible"),
        }
    }

    /// A mount namespace is needed (the other namespaces are separate).
    pub fn needed(&self) -> bool {
        self.private_tmp.is_some()
            || self.private_dev.is_some()
            || self.private_ipc
            || self.private_mounts
            || self.protect_kernel_tunables
            || self.protect_kernel_modules
            || self.protect_kernel_logs
            || self.protect_control_groups
            || !self.protect_proc.is_empty()
            || self.proc_subset_pid
            || !self.protect_system.is_empty()
            || !self.protect_home.is_empty()
            || !self.read_only.is_empty()
            || !self.inaccessible.is_empty()
    }

    /// Hide a path: an empty read-only directory, or an empty mode-0000
    /// read-only file over anything else (not /dev/null: that would read as
    /// an empty file and take writes).
    fn make_inaccessible(&self, p: &str) -> Result<(), String> {
        let at = open_place(p.as_ref())?;
        let hide = || -> Result<(), String> {
            let st = rustix::fs::fstat(&at).map_err(|e| e.to_string())?;
            if rustix::fs::FileType::from_raw_mode(st.st_mode).is_dir() {
                return attach_mounts(&empty_dir().map_err(|e| format!("tmpfs: {e}"))?, &at);
            }
            cover(&open_place(&self.inaccessible_file)?, &at, true).map(drop)
        };
        hide().map_err(|e| format!("{p}: {e}"))
    }

    /// Prepare persistent per-unit directories (PrivateTmp is shared by all
    /// processes of one unit invocation).
    pub fn prepare(&self) -> Result<(), String> {
        if let Some((tmp, vtmp)) = &self.private_tmp {
            if let Some(base) = tmp.parent() {
                use std::os::unix::fs::PermissionsExt;
                // Left by a run that had no finish.
                for d in take_private_tmp(base) {
                    let _ = fs::remove_dir_all(d);
                }
                fs::create_dir_all(base).map_err(|e| format!("{}: {e}", base.display()))?;
                fs::set_permissions(base, fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("{}: {e}", base.display()))?;
            }
            let mut labels = vec![make_private_tmp("/tmp", &self.unit, tmp)?];
            if Path::new("/var/tmp").is_dir() {
                labels.push(make_private_tmp("/var/tmp", &self.unit, vtmp)?);
            }
            // As systemd: /tmp's own label, not the one init's files get there.
            crate::selinux::label_as(&labels);
        }
        if let Some(d) = &self.private_dev {
            fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        if self.needed() && !self.inaccessible_file.exists() {
            let f = &self.inaccessible_file;
            fs::write(f, b"").map_err(|e| format!("{}: {e}", f.display()))?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(f, fs::Permissions::from_mode(0))
                .map_err(|e| format!("{}: {e}", f.display()))?;
        }
        Ok(())
    }

    /// Enter the namespaces and apply the settings. Must run as root.
    pub fn apply(&self) -> Result<(), String> {
        let mut flags = 0;
        if self.private_network {
            flags |= libc::CLONE_NEWNET;
        }
        if self.private_ipc {
            flags |= libc::CLONE_NEWIPC;
        }
        if self.protect_hostname {
            flags |= libc::CLONE_NEWUTS;
        }
        // Each process of the unit gets its own: systemd shares one per unit.
        if flags != 0 && unsafe { libc::unshare(flags) } < 0 {
            return Err(format!(
                "unshare(PrivateNetwork/PrivateIPC/ProtectHostname): {}",
                errno()
            ));
        }
        if let Some(h) = &self.hostname {
            if unsafe { libc::sethostname(h.as_ptr() as *const libc::c_char, h.len()) } < 0 {
                return Err(format!("ProtectHostname=: hostname {h}: {}", errno()));
            }
        }
        if self.private_network {
            loopback_up()?;
        }
        if !self.needed() {
            return Ok(());
        }
        if unsafe { libc::unshare(libc::CLONE_NEWNS) } < 0 {
            return Err(format!("unshare(CLONE_NEWNS): {}", errno()));
        }
        mount("none", "/", None, libc::MS_REC | libc::MS_SLAVE, None)?;
        // Before anything binds or flags /sys. The network namespace still holds
        // without this, so it doesn't stop the unit from starting.
        if self.private_network {
            if let Err(e) = remount_sysfs() {
                eprintln!("uinitconverter: PrivateNetwork=: /sys not remounted: {e}");
            }
        }

        // Before anything is made read-only here.
        let host = HostFlags::now();
        let mut rw: BTreeSet<String> = BTreeSet::new();
        let mut system = Vec::new();
        match self.protect_system.as_str() {
            "" => {}
            "yes" | "full" => {
                let mut dirs = vec!["/usr", "/boot", "/efi"];
                if self.protect_system == "full" {
                    dirs.push("/etc");
                }
                for d in dirs {
                    if Path::new(d).is_dir() {
                        system.push(bind_ro(d)?);
                    }
                }
            }
            "strict" => {
                bind_ro("/")?;
                for d in ["/dev", "/proc", "/sys", "/run"] {
                    rw.insert(d.to_string());
                }
                // As systemd, /home, /root and /run/user stay writable; they
                // are ProtectHome='s (accounts-daemon creates home dirs).
                if self.protect_home.is_empty() {
                    for d in ["/home", "/root", "/run/user"] {
                        if Path::new(d).is_dir() {
                            rw.insert(d.to_string());
                        }
                    }
                }
            }
            other => return Err(format!("unsupported ProtectSystem={other}")),
        }

        let mut hidden_home = Vec::new();
        let mut read_only_home = Vec::new();
        match self.protect_home.as_str() {
            "" => {}
            mode @ ("yes" | "read-only" | "tmpfs") => {
                for d in ["/home", "/root", "/run/user"] {
                    if !Path::new(d).is_dir() {
                        continue;
                    }
                    if mode == "read-only" {
                        bind_ro(d)?;
                        read_only_home.push(d);
                    } else {
                        let opts = if mode == "yes" {
                            "mode=0000"
                        } else {
                            "mode=0755"
                        };
                        mount(
                            "tmpfs",
                            d,
                            Some("tmpfs"),
                            libc::MS_NOSUID | libc::MS_NODEV,
                            Some(opts),
                        )?;
                        // As systemd's mount_tmpfs: the label of the path it covers
                        // (admin_home_t for /root), not tmpfs_t.
                        crate::selinux::label_as(&[(d.to_string(), d.to_string())]);
                        hidden_home.push(d);
                    }
                }
            }
            other => return Err(format!("unsupported ProtectHome={other}")),
        }

        for (p, optional) in &self.read_write {
            if Path::new(p).exists() {
                rw.insert(p.clone());
            } else if !optional {
                return Err(format!("ReadWritePaths: {p} does not exist"));
            }
        }
        if self.protect_system == "strict" {
            for d in &self.writable_dirs {
                rw.insert(d.clone());
            }
        }
        // Sorted: a path comes before the ones below it.
        for p in &rw {
            bind_rw(p, &system, &host)?;
            // /run is writable under ProtectSystem=strict, /run/user is not.
            // Nor is /home by ReadWritePaths=/home, as systemd (but it is by a
            // symlink's path there, and /run/user by /var/run).
            for d in &read_only_home {
                if Path::new(d).starts_with(p) {
                    set_readonly(d, true)?;
                }
            }
        }
        // Read-only as systemd's. Only now: labelling needs them writable, and
        // the recursive bind of /run above cleared the flag on /run/user.
        for d in hidden_home {
            set_readonly(d, true)?;
        }

        // Writable even under ProtectSystem=strict, which made the file
        // systems the private dirs live on read-only: a bind keeps that flag.
        if let Some((tmp, vtmp)) = &self.private_tmp {
            // Both opened first: the bind on /tmp covers the paths below it.
            let mut dirs = vec![("/tmp", open_private_tmp(tmp)?)];
            if Path::new("/var/tmp").is_dir() {
                dirs.push(("/var/tmp", open_private_tmp(vtmp)?));
            }
            for (at, (dir, ro)) in &dirs {
                cover(dir, &open_place(at.as_ref())?, *ro).map_err(|e| format!("{at}: {e}"))?;
            }
        }

        // A new procfs instance first: it would hide the binds below.
        if !self.protect_proc.is_empty() || self.proc_subset_pid {
            let mut opts = Vec::new();
            if !self.protect_proc.is_empty() {
                opts.push(format!("hidepid={}", self.protect_proc));
            }
            if self.proc_subset_pid {
                opts.push("subset=pid".to_string());
            }
            let fl = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
            // Older kernels lack per-instance options: go on without, as systemd.
            if let Err(e) = mount("proc", "/proc", Some("proc"), fl, Some(&opts.join(","))) {
                eprintln!("uinitconverter: ProtectProc=/ProcSubset= skipped: {e}");
            }
        }
        if let Some(staging) = &self.private_dev {
            private_dev(&staging.display().to_string())?;
        }
        if self.private_ipc && Path::new("/dev/mqueue").is_dir() {
            // The mqueue mount shows the namespace it was mounted in.
            let _ = mount(
                "mqueue",
                "/dev/mqueue",
                Some("mqueue"),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                None,
            );
        }
        let mut ro = Vec::new();
        if self.protect_kernel_tunables {
            for (p, inaccessible) in [
                ("/proc/acpi", false),
                ("/proc/apm", false),
                ("/proc/asound", false),
                ("/proc/bus", false),
                ("/proc/fs", false),
                ("/proc/irq", false),
                ("/proc/kallsyms", true),
                ("/proc/kcore", true),
                ("/proc/latency_stats", false),
                ("/proc/mtrr", false),
                ("/proc/scsi", false),
                ("/proc/sys", false),
                ("/proc/sysrq-trigger", false),
                ("/proc/timer_list", false),
                ("/sys", false),
            ] {
                if !Path::new(p).exists() {
                    continue;
                }
                if inaccessible {
                    self.make_inaccessible(p)?;
                } else {
                    ro.push(p);
                }
            }
        }
        if self.protect_control_groups && Path::new("/sys/fs/cgroup").is_dir() {
            ro.push("/sys/fs/cgroup");
        }
        // As systemd, the deepest path counts: a ReadWritePaths= entry below one of
        // these stays writable (efivars under /sys), one above (/sys/fs) undoes none.
        // /sys goes read-only with all its submounts: these two stay as they were.
        let own = ["/sys/fs/cgroup", "/sys/fs/selinux"];
        let mut keep = Vec::new();
        for p in rw.iter().map(String::as_str).chain(own) {
            // Missing: another setting hides it (PrivateDevices=, ProcSubset=).
            let Ok(real) = fs::canonicalize(p) else {
                continue;
            };
            // Below it as written too: /var/lib/x, a symlink to /proc/sys/kernel,
            // opens nothing there.
            let written = |q: &&str| !real.starts_with(q) || Path::new(p).starts_with(q);
            if ro.iter().all(written) {
                keep.push(real);
            }
        }
        bind_ro_except(&ro, &keep)?;
        if self.protect_kernel_modules {
            for p in ["/usr/lib/modules", "/lib/modules"] {
                if Path::new(p).is_dir() {
                    self.make_inaccessible(p)?;
                }
            }
        }
        if self.protect_kernel_logs {
            for p in ["/proc/kmsg", "/dev/kmsg"] {
                if Path::new(p).exists() {
                    self.make_inaccessible(p)?;
                }
            }
        }

        let mut ro = Vec::new();
        for (p, optional) in &self.read_only {
            if Path::new(p).exists() {
                ro.push(p.as_str());
            } else if !optional {
                return Err(format!("ReadOnlyPaths: {p} does not exist"));
            }
        }
        // systemd applies the mounts shortest path first: a writable path
        // below a ReadOnlyPaths= entry stays writable.
        let below_ro = |p: &str| {
            self.read_only
                .iter()
                .any(|(q, _)| p != q && Path::new(p).starts_with(q))
        };
        let mut keep = Vec::new();
        for p in rw.iter().filter(|p| below_ro(p)) {
            // Missing: hidden as above, but here the unit doesn't start.
            let real = fs::canonicalize(p);
            keep.push(real.map_err(|e| format!("{p}, below ReadOnlyPaths=: {e}"))?);
        }
        bind_ro_except(&ro, &keep)?;
        for (p, optional) in &self.inaccessible {
            if Path::new(p).exists() {
                self.make_inaccessible(p)?;
            } else if !optional {
                return Err(format!("InaccessiblePaths: {p} does not exist"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PrivateTmp=: the 1777 directories are reachable only through 0700
    /// parents, also when an older run left "private" 0755.
    #[test]
    fn private_tmp_parent_is_closed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("uinitconverter-ptmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("private")).unwrap();
        fs::set_permissions(dir.join("private"), fs::Permissions::from_mode(0o755)).unwrap();
        let sb = Sandbox::from_unit(&test_unit("[Service]\nPrivateTmp=yes\n"), &dir, Vec::new());
        sb.prepare().unwrap();
        let mode = |p: &str| fs::metadata(dir.join(p)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode("private"), 0o700);
        let mut names = vec!["tmp"];
        if Path::new("/var/tmp").is_dir() {
            names.push("var-tmp");
        }
        for n in &names {
            assert_eq!(mode(&format!("private/{n}")), 0o1777);
        }
        let made = take_private_tmp(&dir.join("private"));
        assert_eq!(made.len(), names.len());
        for d in &made {
            let m = fs::symlink_metadata(d).unwrap();
            assert!(m.is_dir() && m.permissions().mode() & 0o7777 == 0o700);
            fs::remove_dir_all(d).unwrap();
        }
        assert!(!dir.join("private").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn values_beside_yes_and_no() {
        let dir = Path::new("/nonexistent");
        let sandbox = |text: &str| Sandbox::from_unit(&test_unit(text), dir, Vec::new());
        for (v, on) in [
            ("disconnected", true),
            ("yes", true),
            ("no", false),
            ("x", false),
        ] {
            let sb = sandbox(&format!("[Service]\nPrivateTmp={v}\n"));
            assert_eq!(sb.private_tmp.is_some(), on, "{v}");
        }
        use ProtectHostname::*;
        for (v, mode, name) in [
            ("yes:box", Yes, Some("box")),
            ("private:box", Private, Some("box")),
            ("on", Yes, None),
            ("private", Private, None),
            ("yes:", Yes, None),
            ("no", No, None),
            ("", No, None),
        ] {
            let u = test_unit(&format!("[Service]\nProtectHostname={v}\n"));
            assert_eq!(protect_hostname(&u), mode, "{v}");
            assert_eq!(hostname(&u).as_deref(), name, "{v}");
        }
    }

    #[test]
    fn private_network_implies_private_mounts() {
        let dir = Path::new("/nonexistent");
        let sandbox = |text: &str| Sandbox::from_unit(&test_unit(text), dir, Vec::new());
        assert!(sandbox("[Service]\nPrivateNetwork=yes\n").needed());
        assert!(!sandbox("[Service]\nPrivateNetwork=yes\nPrivateMounts=no\n").needed());
        assert!(!sandbox("[Service]\nPrivateNetwork=no\n").needed());
        assert!(sandbox("[Service]\nPrivateMounts=yes\n").needed());
    }
}
