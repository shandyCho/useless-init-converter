//! The service's environment variables and its RuntimeDirectory= family.

use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd};
use std::path::Component;

use uinitconverter_base::loader::expand_specifiers;
use uinitconverter_base::owndir;

use super::*;

/// An EnvironmentFile= before the command's sandbox, chroot and user switch.
pub(super) struct EarlyFile {
    /// Its variables if only root controls it: the command itself may be
    /// unable to read it. Of any other file, why they weren't read.
    vars: io::Result<Vec<(String, String)>>,
    missing: bool,
}

impl EarlyFile {
    /// What to log when the command goes without the optional `path`: nothing
    /// if it is only missing. In a directory closed to the service's user that
    /// is EACCES too, but in a RootDirectory= (`chroot`) the file may exist.
    fn skipped(&self, path: &str, e: &io::Error, chroot: bool) -> Option<String> {
        let closed = e.kind() == ErrorKind::PermissionDenied && !chroot;
        if self.missing && (closed || e.kind() == ErrorKind::NotFound) {
            return None;
        }
        let early = self.vars.as_ref().err()?;
        Some(format!(
            "EnvironmentFile=-{path} skipped: {e} (before the user switch: {early})"
        ))
    }
}

/// RuntimeDirectory= and its family: (setting, base, variable).
pub(super) fn dirs() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("RuntimeDirectory", "/run".into(), "RUNTIME_DIRECTORY"),
        ("StateDirectory", "/var/lib".into(), "STATE_DIRECTORY"),
        ("CacheDirectory", "/var/cache".into(), "CACHE_DIRECTORY"),
        ("LogsDirectory", "/var/log".into(), "LOGS_DIRECTORY"),
        (
            "ConfigurationDirectory",
            "/etc".into(),
            "CONFIGURATION_DIRECTORY",
        ),
    ]
}

/// The setting `key` of dirs(): each directory and the symlink to it that
/// NAME:LINK asks for (malcontent-webd.service), or what is wrong with a word,
/// which systemd leaves out as a whole too. Split before the specifiers are
/// expanded: an instance's name can have a `:`.
fn directories(unit: &Unit, key: &str) -> Vec<Result<(String, Option<String>), String>> {
    let below = |p: &str| {
        let mut parts = Path::new(p).components().peekable();
        parts.peek().is_some() && parts.all(|c| matches!(c, Component::Normal(_)))
    };
    let mut out = Vec::new();
    for word in unit.file.get_words("Service", key) {
        let mut parts = word.split(':').map(|p| expand_specifiers(p, unit));
        let name = parts.next().unwrap_or_default();
        let link = parts.next().filter(|l| !l.is_empty());
        if name.is_empty() && link.is_none() {
            continue;
        }
        let fits = below(&name) && link.as_ref().is_none_or(|l| below(l));
        out.push(
            if fits && (link.is_none() || key != "ConfigurationDirectory") {
                Ok((name, link))
            } else {
                Err(format!("{key}={word} ignored"))
            },
        );
    }
    out
}

pub(super) fn env_set(env: &mut Vec<(String, String)>, k: &str, v: &str) {
    if let Some(e) = env.iter_mut().find(|(ek, _)| ek == k) {
        e.1 = v.to_string();
    } else {
        env.push((k.to_string(), v.to_string()));
    }
}

impl Runner {
    /// The manager's and the runner's own variables (systemd's our_env);
    /// the unit's settings go on top in unit_env().
    pub(super) fn build_env(&mut self, starting: bool) -> Result<(), String> {
        self.setenv("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin");
        if let Ok(vars) = crate::envfile::load(Path::new("/etc/locale.conf")) {
            for (k, v) in vars {
                self.setenv(&k, &v);
            }
        }
        if let Ok(vars) = crate::envfile::load(&self.cfg.run_dir.join("manager.env")) {
            for (k, v) in vars {
                self.setenv(&k, &v);
            }
        }
        if let Some(inv) = self.st.get(keys::INVOCATION) {
            self.setenv("INVOCATION_ID", &inv);
        }
        self.memory_pressure_env();
        if let Some(u) = &self.user {
            let (name, home, shell) = (u.name.clone(), u.home.clone(), u.shell.clone());
            self.setenv("USER", &name);
            self.setenv("LOGNAME", &name);
            self.setenv("HOME", &home);
            self.setenv("SHELL", &shell);
        }
        for (key, base, var) in dirs() {
            let mut dirs: Vec<String> = Vec::new();
            for (name, _) in directories(&self.unit, key).into_iter().flatten() {
                let dir = format!("{base}/{name}");
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
            if !dirs.is_empty() {
                self.setenv(var, &dirs.join(":"));
            }
        }
        if self.uses_tty() && !self.env.iter().any(|(k, _)| k == "TERM") {
            let tty = self.tty_path();
            let term = if tty.starts_with("/dev/ttyS") || tty.starts_with("/dev/ttyAMA") {
                "vt220"
            } else {
                "linux"
            };
            self.setenv("TERM", term);
        }
        // A missing EnvironmentFile= fails the start here already. The other
        // commands have their cleanup to do all the same.
        if starting {
            self.unit_env(&[], &[])?;
        }
        Ok(())
    }

    /// For unit_env(), each EnvironmentFile= in order.
    pub(super) fn early_env_files(&self) -> Vec<EarlyFile> {
        let read = |f: &String| {
            let path = Path::new(f.strip_prefix('-').map_or(f.as_str(), str::trim));
            EarlyFile {
                vars: owndir::open_own(path)
                    .and_then(|f| util::read_limited_bytes(f, crate::envfile::MAX))
                    .and_then(|text| crate::envfile::parse(&text)),
                missing: fs::metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound),
            }
        };
        let files = self.unit.get_all("Service", "EnvironmentFile");
        files.iter().map(read).collect()
    }

    /// The environment of a command, in systemd's order (exec_invoke()):
    /// our_env, PassEnvironment=, Environment=, EnvironmentFile=, each
    /// overriding the ones before, then UnsetEnvironment=. The files are
    /// read for every command, as systemd does: an ExecStartPre= may write
    /// the file ExecStart= reads. What `early` has the variables of isn't read
    /// again; any other file is read here, as the command would. Also returns
    /// what to log about optional files (nothing without `early`).
    pub(super) fn unit_env(
        &self,
        extra_env: &[(String, String)],
        early: &[EarlyFile],
    ) -> Result<(Vec<(String, String)>, Vec<String>), String> {
        let mut skipped = Vec::new();
        let mut env = self.env.clone();
        for (k, v) in extra_env {
            env_set(&mut env, k, v);
        }
        for k in self.unit.get_words("Service", "PassEnvironment") {
            if let Ok(v) = std::env::var(&k) {
                env_set(&mut env, &k, &v);
            }
        }
        for w in self.unit.get_words("Service", "Environment") {
            if let Some((k, v)) = w.split_once('=') {
                env_set(&mut env, k, v);
            }
        }
        let files = self.unit.get_all("Service", "EnvironmentFile");
        for (i, f) in files.into_iter().enumerate() {
            let (optional, path) = match f.strip_prefix('-') {
                Some(p) => (true, p.trim().to_string()),
                None => (false, f.clone()),
            };
            let early = early.get(i);
            let vars = match early {
                Some(EarlyFile { vars: Ok(v), .. }) => Ok(v.clone()),
                _ => crate::envfile::load(Path::new(&path)),
            };
            match vars {
                Ok(vars) => {
                    for (k, v) in vars {
                        env_set(&mut env, &k, &v);
                    }
                }
                Err(e) if optional => {
                    let chroot = self.unit.get("Service", "RootDirectory").is_some();
                    skipped.extend(early.and_then(|f| f.skipped(&path, &e, chroot)));
                }
                Err(e) => return Err(format!("EnvironmentFile {path}: {e}")),
            }
        }
        for k in self.unit.get_words("Service", "UnsetEnvironment") {
            match k.split_once('=') {
                Some(_) => env.retain(|(ek, ev)| format!("{ek}={ev}") != k),
                None => env.retain(|(ek, _)| *ek != k),
            }
        }
        Ok((env, skipped))
    }

    pub(super) fn create_directories(&mut self) -> Result<(), String> {
        for (key, base, _) in dirs() {
            // systemd has these three of a DynamicUser= service below a
            // directory "private", which only root can enter.
            let private = ["StateDirectory", "CacheDirectory", "LogsDirectory"].contains(&key)
                && self.unit.get_bool("Service", "DynamicUser", false);
            let mode = self
                .unit
                .get("Service", &format!("{key}Mode"))
                .and_then(|m| u32::from_str_radix(&m, 8).ok())
                .unwrap_or(if private { 0o700 } else { 0o755 });
            for d in directories(&self.unit, key) {
                let (d, link) = match d {
                    Ok(d) => d,
                    Err(e) => {
                        log(&self.unit.id, &e);
                        continue;
                    }
                };
                let path = PathBuf::from(&base).join(&d);
                // Everything below on the open directory, not on its path:
                // its parent may belong to the service's user.
                let (dir, made) = owndir::make(Path::new(&base), Path::new(&d))?;
                crate::selinux::restorecon_dir(dir.as_fd(), &path.display().to_string());
                // As systemd: one in /etc that exists is the admin's.
                if made || key != "ConfigurationDirectory" {
                    unsafe { libc::fchmod(dir.as_raw_fd(), mode) };
                }
                unsafe {
                    if let Some(u) = self
                        .user
                        .as_ref()
                        .filter(|_| key != "ConfigurationDirectory")
                    {
                        libc::fchown(dir.as_raw_fd(), u.uid, self.gid.unwrap_or(u.gid));
                    }
                }
                self.writable_dirs.push(path.display().to_string());
                match link {
                    // Under Fedora's policy systemd can't make one in /run.
                    Some(link) if key == "RuntimeDirectory" => {
                        log(
                            &self.unit.id,
                            &format!("{key}={d}:{link}: the link isn't made"),
                        );
                    }
                    Some(link) => {
                        owndir::make_link(Path::new(&base), Path::new(&d), Path::new(&link))?;
                    }
                    None => {}
                }
            }
        }
        self.sandbox.writable_dirs = self.writable_dirs.clone();
        Ok(())
    }

    pub(super) fn remove_runtime_dirs(&self) {
        let preserve = self
            .unit
            .get("Service", "RuntimeDirectoryPreserve")
            .unwrap_or_default();
        if preserve == "yes" || preserve == "restart" {
            return;
        }
        for (d, _) in directories(&self.unit, "RuntimeDirectory")
            .into_iter()
            .flatten()
        {
            let _ = owndir::remove(Path::new(&dirs()[0].1), Path::new(&d));
        }
    }

    /// MEMORY_PRESSURE_WATCH=/WRITE= for the cgroup entered last. A User=
    /// service gets the file, so it can write its trigger, as under systemd.
    pub(super) fn memory_pressure_env(&mut self) {
        for (k, v) in cgroup::memory_pressure_env(&self.unit, self.cgroup_dir().as_deref()) {
            if k == "MEMORY_PRESSURE_WATCH" && v != "/dev/null" && self.is_root {
                if let Some(u) = self.user.as_ref().filter(|u| u.uid != 0) {
                    let p = cstr(&v);
                    unsafe { libc::chown(p.as_ptr(), u.uid, self.gid.unwrap_or(u.gid)) };
                }
            }
            self.setenv(&k, &v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A runner for `service`, with everything in `dir`.
    fn runner(dir: &Path, service: &str) -> Result<Runner, String> {
        let units = dir.join("units");
        fs::create_dir_all(&units).unwrap();
        fs::write(units.join("a.service"), service).unwrap();
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.run_dir = dir.join("run");
        cfg.live_dir = dir.join("live");
        cfg.state_dir = dir.join("state");
        Runner::new(cfg, "a.service", true)
    }

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("uinitconverter-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn var<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
        env.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn directories_and_their_links() {
        let d = test_dir("directories");
        let words = "a b:l b:m/n c::ro d:e:ro %%x ../e f:../g h:/i /j . : k:";
        let r = runner(
            &d,
            &format!(
                "[Service]\nStateDirectory={words}\nConfigurationDirectory=p q::ro r:s\n\
                 RuntimeDirectory=t-%i\n"
            ),
        )
        .unwrap();
        let mut unit = r.unit.clone();
        let of = |unit: &Unit, key: &str| -> Vec<String> {
            directories(unit, key)
                .into_iter()
                .map(|d| match d {
                    Ok((name, link)) => format!("{name}>{}", link.unwrap_or_default()),
                    Err(e) => e,
                })
                .collect()
        };
        assert_eq!(
            of(&unit, "StateDirectory"),
            [
                "a>",
                "b>l",
                "b>m/n",
                "c>",
                "d>e",
                "%x>",
                "StateDirectory=../e ignored",
                "StateDirectory=f:../g ignored",
                "StateDirectory=h:/i ignored",
                "StateDirectory=/j ignored",
                "StateDirectory=. ignored",
                "k>",
            ]
        );
        assert_eq!(
            of(&unit, "ConfigurationDirectory"),
            ["p>", "q>", "ConfigurationDirectory=r:s ignored"]
        );
        // The instance's `:` separates nothing.
        unit.id = "t@a:b.service".into();
        assert_eq!(of(&unit, "RuntimeDirectory"), ["t-a:b>"]);
        // A directory with two links is in the variable once.
        assert_eq!(
            var(&r.env, "STATE_DIRECTORY"),
            Some("/var/lib/a:/var/lib/b:/var/lib/c:/var/lib/d:/var/lib/%x:/var/lib/k")
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn env_files_from_before_the_switch() {
        let d = test_dir("env-files");
        let p = |name: &str| d.join(name).display().to_string();
        for (name, text) in [
            ("one", &b"A=1\nB=1\n"[..]),
            ("two", b"B=2\n"),
            ("bad", b"C=\xff\n"),
        ] {
            fs::write(d.join(name), text).unwrap();
        }
        let r = runner(
            &d,
            &format!(
                "[Service]\nEnvironment=A=0 Z=0\nEnvironmentFile={}\nEnvironmentFile=-{}\n\
                 EnvironmentFile=-{}\nEnvironmentFile=-{}\n",
                p("one"),
                p("two"),
                p("bad"),
                p("missing")
            ),
        )
        .unwrap();
        // The way to them leads through /tmp, so they are read as before.
        let mut early = r.early_env_files();
        assert!(early.iter().all(|f| f.vars.is_err()));
        let missing: Vec<bool> = early.iter().map(|f| f.missing).collect();
        assert_eq!(missing, [false, false, false, true]);
        let (env, skipped) = r.unit_env(&[], &early).unwrap();
        assert_eq!(
            ["A", "B", "C", "Z"].map(|k| var(&env, k)),
            [Some("1"), Some("2"), None, Some("0")]
        );
        // One line, for the file that is there: the unit is in log()'s part.
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(skipped[0].starts_with(&format!("EnvironmentFile=-{} skipped: ", p("bad"))));

        // What was read early counts, in the files' order, whatever the
        // command sees by now.
        for name in ["one", "bad"] {
            fs::remove_file(d.join(name)).unwrap();
        }
        let early_vars = |k: &str, v: &str| Ok(vec![(k.to_string(), v.to_string())]);
        early[0].vars = early_vars("B", "early");
        early[2].vars = early_vars("C", "early");
        let (env, skipped) = r.unit_env(&[], &early).unwrap();
        assert_eq!(
            ["A", "B", "C"].map(|k| var(&env, k)),
            [Some("0"), Some("2"), Some("early")]
        );
        assert!(skipped.is_empty(), "{skipped:?}");

        // A required file fails with the command's own error, early or not.
        early[0].vars = Err(io::Error::other("early"));
        let e = r.unit_env(&[], &early).unwrap_err();
        assert_eq!(Err(e.clone()), r.unit_env(&[], &[]));
        assert!(
            e.starts_with(&format!("EnvironmentFile {}: No such file", p("one"))),
            "{e}"
        );
        assert_eq!(
            runner(&d, &format!("[Service]\nEnvironmentFile={}\n", p("one"))).err(),
            Some(e)
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_a_missing_optional_file_is_silent() {
        use ErrorKind::{InvalidData, NotFound, PermissionDenied};
        // Missing on the host, the command's error, RootDirectory=, logged.
        for (missing, kind, chroot, logged) in [
            (true, NotFound, false, false),
            (true, NotFound, true, false),
            // In a directory closed to the user.
            (true, PermissionDenied, false, false),
            (true, PermissionDenied, true, true),
            (true, InvalidData, false, true),
            (false, PermissionDenied, false, true),
            // Hidden by the sandbox, or not in the root.
            (false, NotFound, false, true),
            (false, NotFound, true, true),
        ] {
            let vars = Err(io::Error::other("early"));
            let msg = EarlyFile { vars, missing }.skipped("/x", &kind.into(), chroot);
            assert_eq!(msg.is_some(), logged, "{missing} {kind:?} {chroot}");
        }
    }

    /// A connection of an Accept=yes socket: the client is on 0 to 3, and
    /// gets nothing of the line about a skipped file.
    #[test]
    fn a_skipped_file_is_logged_past_the_services_sockets() {
        use std::io::Read;
        let d = test_dir("env-socket");
        fs::write(d.join("bad"), b"C=\xff\n").unwrap();
        let mut r = runner(
            &d,
            &format!(
                "[Service]\nEnvironmentFile=-{}\nStandardInput=socket\nStandardError=socket\n",
                d.join("bad").display()
            ),
        )
        .unwrap();
        // Also for root: nothing for this machine's syslog.
        r.is_root = false;
        // The shell stays, so ls has no descriptor of its own in the list.
        let script = "echo $LISTEN_FDS; ls /proc/$$/fd; :";
        let cmd = ExecCommand {
            path: "/bin/sh".into(),
            argv: ["sh", "-c", script].map(String::from).to_vec(),
            no_env_expand: true,
            ..Default::default()
        };
        let (mut client, conn) = std::os::unix::net::UnixStream::pair().unwrap();
        let (mut stderr, w) = io::pipe().unwrap();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: this process's own descriptors.
            unsafe {
                r.conn = Some(libc::fcntl(conn.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 200));
                r.conn_main.set(true);
                libc::dup2(w.as_raw_fd(), 2);
                libc::close_range(3, 199, 0);
                // What a line logged earlier leaves behind as root: glibc
                // keeps its socket, here on fd 3.
                libc::openlog(c"test".as_ptr(), libc::LOG_NDELAY, libc::LOG_DAEMON);
                let (code, _) = r.exec_command(&cmd, &[]);
                libc::_exit(code);
            }
        }
        drop((conn, w));
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(status, 0);
        let (mut got, mut log) = (String::new(), String::new());
        client.read_to_string(&mut got).unwrap();
        stderr.read_to_string(&mut log).unwrap();
        assert_eq!(got, "1\n0\n1\n2\n3\n");
        let start = format!(
            "uinitconverter[a.service]: EnvironmentFile=-{} skipped: ",
            d.join("bad").display()
        );
        assert!(log.starts_with(&start) && log.lines().count() == 1, "{log}");
        fs::remove_dir_all(&d).unwrap();
    }
}
