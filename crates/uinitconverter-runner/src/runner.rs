//! The service runner: what systemd's PID 1 does between fork() and exec().
//!
//! Called from generated s6-rc scripts:
//!   run      longrun `run` script; ends by exec()ing the main process
//!   finish   longrun `finish` script; cleanup and Restart= policy
//!   up/down  oneshot scripts
//! and by the daemon:
//!   stop-exec / reload   ExecStop= / ExecReload= with $MAINPID

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::cgroup;
use crate::conditions;
use crate::config::Config;
use crate::execcmd::{self, ExecCommand};
use crate::install;
use crate::loader::{LoadState, Loader, Unit};
use crate::sandbox::{self, Sandbox};
use crate::socket;
use crate::state::{keys, result, UnitState};
use crate::supervisor;
use crate::tools;
use crate::util::{self, errno, UserInfo};

mod connection;
mod environment;
mod exec;
mod forking;
mod notify;
mod sockets;
mod status;
mod stdio;
mod tty;

pub use connection::{accept_finish, accept_main, connection_main};
use environment::*;
use exec::*;
pub use notify::notify_helper_main;
use notify::*;
use status::*;

mod control;
mod finish;
mod oneshot;

fn cstr(s: &str) -> CString {
    CString::new(
        s.as_bytes()
            .iter()
            .copied()
            .filter(|&b| b != 0)
            .collect::<Vec<u8>>(),
    )
    .unwrap()
}

pub struct Runner {
    pub cfg: Config,
    pub unit: Unit,
    /// The unit's link directories' entries, as its database recorded them.
    dir_deps: std::collections::BTreeMap<String, Vec<String>>,
    pub st: UnitState,
    user: Option<UserInfo>,
    gid: Option<u32>,
    groups: Vec<u32>,
    /// Why User=/Group= didn't resolve, for a command other than a start:
    /// the exit code and message for any process spawned.
    cred_error: Option<(i32, String)>,
    pub env: Vec<(String, String)>,
    writable_dirs: Vec<String>,
    sandbox: Sandbox,
    notify_fd: Option<i32>,
    is_root: bool,
    /// This is the `finish` command, whose time s6 limits.
    in_finish: bool,
    /// Start timeout for commands run by the runner itself (oneshots, forking).
    deadline: std::cell::Cell<Option<std::time::Instant>>,
    /// What `deadline` limits, for the log: "start", or "stop" for ExecStop=.
    deadline_what: std::cell::Cell<&'static str>,
    timed_out: std::cell::Cell<bool>,
    /// `run --on-demand` (initconvert-gen): bind the sockets and wait for
    /// activity before the first start, as systemd's socket activation.
    pub on_demand: bool,
    /// Until when bind_sockets() waits for the interfaces of BindToDevice=.
    device_deadline: std::time::Instant,
    /// `connection` (Accept=yes): the client's socket, and whether the
    /// command being started gets it (ExecStart= only).
    conn: Option<i32>,
    conn_main: std::cell::Cell<bool>,
    /// The connection's fd name (LISTEN_FDNAMES): the socket's
    /// FileDescriptorName=, "connection" without one, as systemd.
    conn_name: String,
}

/// Ready for s6 on fd 3 (if it gave one) without a service, and wait: the
/// caller recorded a failed start, which s6 must not restart every second.
pub fn ready_and_wait() -> ! {
    unsafe {
        if libc::fcntl(3, libc::F_GETFD) >= 0 {
            libc::write(3, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(3);
        }
        loop {
            libc::pause();
        }
    }
}

fn log(unit: &str, msg: &str) {
    eprintln!("uinitconverter[{unit}]: {msg}");
    util::syslog_line(libc::LOG_ERR, &format!("{unit}: {msg}"));
}

impl Runner {
    /// `starting`: the command starts the unit (`run`, `up`), so a User=,
    /// Group= or SupplementaryGroups= that doesn't resolve fails it.
    pub fn new(cfg: Config, name: &str, starting: bool) -> Result<Runner, String> {
        let snap = crate::snapshot::Units::get_settled(&cfg, name).1;
        Self::from_snapshot(cfg, name, snap, starting, false)
    }

    /// new() to start `name`, the instance for one client of an Accept=yes
    /// socket.
    pub(super) fn for_connection(cfg: Config, name: &str) -> Result<Runner, String> {
        let snap = crate::snapshot::Units::get_settled(&cfg, name).1;
        Self::from_snapshot(cfg, name, snap, true, true)
    }

    /// `confine`: a hand-written s6 service (dist/s6) gets the sandbox of a
    /// distribution unit that is not in the database, so its unit file is
    /// read as it is now.
    pub fn new_from_disk(cfg: Config, name: &str, starting: bool) -> Result<Runner, String> {
        let ld = Loader::new(&cfg);
        let snap = crate::snapshot::Snapshot::take(&ld, ld.load(name));
        Self::from_snapshot(cfg, name, snap, starting, false)
    }

    fn from_snapshot(
        cfg: Config,
        name: &str,
        snap: crate::snapshot::Snapshot,
        starting: bool,
        connection: bool,
    ) -> Result<Runner, String> {
        let crate::snapshot::Snapshot { unit, dir_deps, .. } = snap;
        if unit.load_state != LoadState::Loaded {
            let why = unit
                .load_error
                .as_deref()
                .unwrap_or(unit.load_state.as_str());
            return Err(format!("unit {name}: {why}"));
        }
        let st = crate::state::for_unit(&cfg.run_dir, &unit.id);
        st.ensure();
        let is_root = unsafe { libc::geteuid() } == 0;

        // Only a start needs the credentials. For the other commands a user
        // that is gone by now (GDM's greeter user, dropped from userdb before
        // its user@ stops) must not skip the stop's bookkeeping; as systemd,
        // only a process spawned with them fails (217/USER, 216/GROUP).
        let (user, gid, groups, cred_error) = match resolve_credentials(&unit, connection) {
            Ok((user, gid, groups)) => (user, gid, groups, None),
            Err((_, e)) if starting => return Err(e),
            Err(e) => (None, None, Vec::new(), Some(e)),
        };

        let mut r = Runner {
            on_demand: false,
            device_deadline: socket::device_deadline(&unit),
            sandbox: Sandbox::from_unit(&unit, &st.dir, Vec::new()),
            cfg,
            unit,
            dir_deps,
            st,
            user,
            gid,
            groups,
            cred_error,
            env: Vec::new(),
            writable_dirs: Vec::new(),
            notify_fd: None,
            is_root,
            in_finish: false,
            deadline: std::cell::Cell::new(None),
            deadline_what: std::cell::Cell::new("start"),
            timed_out: std::cell::Cell::new(false),
            conn: None,
            conn_main: std::cell::Cell::new(false),
            conn_name: "connection".into(),
        };
        r.build_env(starting)?;
        Ok(r)
    }

    fn id(&self) -> &str {
        &self.unit.id
    }

    /// The entries of the unit's NAME.KIND/ directories.
    pub(super) fn dir_deps(&self, kind: &str) -> Vec<String> {
        self.dir_deps.get(kind).cloned().unwrap_or_default()
    }

    pub fn setenv(&mut self, k: &str, v: &str) {
        env_set(&mut self.env, k, v);
    }

    // ---- directories ----

    // ---- process setup ----

    fn start_timeout(&self) -> Option<std::time::Duration> {
        let u = self.unit.start_timeout_usec();
        (u != u64::MAX).then(|| std::time::Duration::from_micros(u))
    }

    /// A required unit (Requires=/Requisite=/BindsTo=, or a mount unit of
    /// RequiresMountsFor=) that failed or was
    /// stopped during its start. s6-rc only orders units; requirement
    /// failures are enforced here.
    fn failed_requirement(&self) -> Option<String> {
        let idx = crate::index::Index::load(&self.cfg);
        let mut deps = self.unit.get_words("Unit", "Requires");
        deps.extend(self.unit.get_words("Unit", "Requisite"));
        deps.extend(self.unit.get_words("Unit", "BindsTo"));
        deps.extend(self.dir_deps("requires"));
        // Without them the service would write below the mount point.
        deps.extend(crate::mountunit::required_for(&self.unit));
        // Mounted since, by whomever.
        let mounted = |d: &str| {
            d.ends_with(".mount") && crate::mountunit::is_mounted(&crate::mountunit::path_of(d))
        };
        for d in deps {
            let d = idx.resolve(&d).to_string();
            if d == self.unit.id {
                continue;
            }
            let st = crate::state::for_unit(&self.cfg.run_dir, &d);
            if [keys::START_FAILED, keys::DEPENDENCY_FAILED, keys::PARKED]
                .into_iter()
                .any(|k| st.has(k))
                && !mounted(&d)
            {
                return Some(d);
            }
            let failed = st
                .get(keys::RESULT)
                .map(|r| result::is_failure(&r))
                .unwrap_or(false);
            if failed
                && st.get_u64(keys::INACTIVE_ENTER) >= st.get_u64(keys::INACTIVE_EXIT)
                && !mounted(&d)
            {
                return Some(d);
            }
        }
        None
    }

    /// Start failed: record it, but still tell s6-rc "ready" so units that
    /// merely want this one are not blocked (systemd semantics).
    fn soft_fail(&mut self, reason: &str) {
        log(self.id(), reason);
        self.st.set(keys::START_FAILED, reason);
        self.signal_ready();
    }

    fn signal_ready(&mut self) {
        if let Some(fd) = self.notify_fd.take() {
            unsafe {
                libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1);
                libc::close(fd);
            }
        }
    }

    /// s6 hands us the notification pipe on fd 3; move it out of the way so
    /// fds 3.. are free for LISTEN_FDS.
    fn take_notify_fd(&mut self) {
        unsafe {
            if libc::fcntl(3, libc::F_GETFD) >= 0 {
                let fd = libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 64);
                libc::close(3);
                if fd >= 0 {
                    self.notify_fd = Some(fd);
                }
            }
        }
    }

    fn prepare_start(&mut self) -> Result<(), String> {
        for k in [
            keys::CONDITION_FAILED,
            keys::ASSERT_FAILED,
            keys::STATUS_TEXT,
            keys::MAIN_PID,
            keys::START_FAILED,
            keys::DEPENDENCY_FAILED,
            keys::PARKED,
            keys::EXTEND_UNTIL,
            keys::EXITED,
            // A new run starts with a clean result, as systemd's
            // service_start() does; otherwise the exit handler keeps a
            // previous run's failure.
            keys::RESULT,
        ] {
            self.st.clear(k);
        }
        let inv = util::read_trimmed(Path::new("/proc/sys/kernel/random/uuid"))
            .unwrap_or_default()
            .replace('-', "");
        self.st.set(keys::INVOCATION, &inv);
        // journald reads the invocation ID from this xattr on the unit's cgroup
        // (systemctl status uses it to pick the current run's log lines).
        if let Some(dir) = self.cgroup_dir() {
            let bytes: Vec<u8> = (0..inv.len() / 2)
                .filter_map(|i| u8::from_str_radix(&inv[i * 2..i * 2 + 2], 16).ok())
                .collect();
            let p = cstr(&dir.display().to_string());
            unsafe {
                libc::setxattr(
                    p.as_ptr(),
                    c"trusted.invocation_id".as_ptr(),
                    bytes.as_ptr() as *const libc::c_void,
                    bytes.len(),
                    0,
                );
            }
        }
        self.setenv("INVOCATION_ID", &inv);
        self.memory_pressure_env();
        self.st.stamp(keys::INACTIVE_EXIT);
        self.create_directories()?;
        self.sandbox.prepare()?;
        Ok(())
    }

    /// The last start never got to the service's commands: a condition, an
    /// assertion or a required unit was in the way, or the run process only
    /// waits (PARKED). systemd's stop runs neither ExecStop= nor
    /// ExecStopPost= then.
    fn never_started(&self) -> bool {
        [
            keys::CONDITION_FAILED,
            keys::ASSERT_FAILED,
            keys::DEPENDENCY_FAILED,
            keys::PARKED,
        ]
        .into_iter()
        .any(|k| self.st.has(k))
    }

    /// Whether a stop runs ExecStop=: only for a service whose start
    /// succeeded, as systemd's.
    fn stop_runs_exec_stop(&self) -> bool {
        !self.never_started()
            && ![keys::START_FAILED, keys::SOCKET_WAIT]
                .into_iter()
                .any(|k| self.st.has(k))
    }

    /// Condition*= and Assert*=, recorded for the daemon to show.
    fn evaluate(&self) -> conditions::Evaluation {
        let ev = conditions::evaluate(&self.unit);
        match ev.record() {
            r if r.is_empty() => self.st.clear(keys::CONDITIONS),
            r => self.st.set(keys::CONDITIONS, &r),
        }
        ev
    }

    /// Conditions and ExecCondition=. Ok(false) means "skip".
    fn check_conditions(&self) -> Result<bool, String> {
        let ev = self.evaluate();
        if !ev.asserts_ok {
            let why = ev.failure.unwrap_or_default();
            self.st.set(keys::ASSERT_FAILED, &why);
            return Err(format!("assertion failed: {why}"));
        }
        if !ev.conditions_ok {
            self.st
                .set(keys::CONDITION_FAILED, &ev.failure.unwrap_or_default());
            return Ok(false);
        }
        for line in self.unit.file.get_all("Service", "ExecCondition") {
            for cmd in execcmd::parse(line, &self.unit)? {
                match self.spawn_wait(&cmd, &[]) {
                    Status::Exited(0) => {}
                    st @ Status::Exited(c) if (1..255).contains(&c) => {
                        // Unlike a failed Condition*=, systemd ends this
                        // one as a service that ran: ExecStopPost= now, not
                        // at the stop (cleanup() skips it by the key). Not
                        // a stop: its sockets keep their paths.
                        self.cleanup("exec-condition", st, false);
                        self.st.set(
                            keys::CONDITION_FAILED,
                            &format!("ExecCondition={} exited {c}", cmd.path),
                        );
                        return Ok(false);
                    }
                    other => return Err(format!("ExecCondition failed: {}", describe(other))),
                }
            }
        }
        Ok(true)
    }

    fn service_type(&self) -> String {
        self.unit.service_type()
    }

    fn main_command(&self) -> Result<ExecCommand, String> {
        let lines = self.unit.file.get_all("Service", "ExecStart");
        if lines.len() != 1 {
            return Err(format!(
                "expected exactly one ExecStart= for a long-running service, found {}",
                lines.len()
            ));
        }
        let cmd = execcmd::parse(lines[0], &self.unit)?
            .into_iter()
            .next()
            .ok_or_else(|| "empty ExecStart=".to_string())?;
        Ok(cmd)
    }

    // ---- subcommands ----

    /// Stopped during its start (`systemctl stop` while the boot's change
    /// waits for it): s6-rc hears "ready" and goes on with the units that
    /// are only ordered after this one; those that require it don't start.
    fn park(mut self) -> ! {
        log(self.id(), "stopped before it was ready");
        self.st.set(keys::PARKED, "1");
        for k in [keys::START_FAILED, keys::MAIN_PID, keys::ACTIVATED] {
            self.st.clear(k);
        }
        self.st.set(keys::RESULT, result::SUCCESS);
        self.st.stamp(keys::INACTIVE_ENTER);
        self.signal_ready();
        loop {
            unsafe { libc::pause() };
        }
    }

    /// longrun `run` script.
    pub fn cmd_run(mut self) -> i32 {
        self.take_notify_fd();
        if self.st.take(keys::PARK_REQUESTED) {
            self.park();
        }
        if self.should_wait_on_demand() {
            self.st.set(keys::SOCKET_WAIT, "1");
        }
        if self.st.has(keys::SOCKET_WAIT) {
            // Ready for s6 while waiting, like a listening socket unit: an
            // `s6-rc -u change` recording a unit started beside the boot's
            // change would otherwise wait for readiness until its timeout,
            // then bring it down. The daemon's start waits on the unit state.
            self.signal_ready();
            self.wait_for_sockets();
            self.start_waiting_requirements();
        }
        self.st.set(keys::ACTIVATED, "1");
        self.st.clear(keys::START_REQUESTED);
        if let Err(e) = self.enter_cgroup() {
            self.st.set(keys::RESULT, result::RESOURCES);
            self.soft_fail(&e);
            return EXIT_CGROUP;
        }
        if let Err(e) = self.prepare_start() {
            self.soft_fail(&e);
            return 1;
        }
        if let Some(dep) = self.failed_requirement() {
            // Like systemd's "dependency" job result: not started, not failed.
            log(
                self.id(),
                &format!("not starting: required unit {dep} failed"),
            );
            self.st.set(keys::DEPENDENCY_FAILED, &dep);
            self.signal_ready();
            loop {
                unsafe { libc::pause() };
            }
        }
        match self.check_conditions() {
            Ok(true) => {}
            Ok(false) => {
                // Stay "up" for s6 but report the unit as skipped.
                log(self.id(), "condition check failed, not starting");
                self.signal_ready();
                loop {
                    unsafe { libc::pause() };
                }
            }
            Err(e) => {
                self.st.set(keys::RESULT, result::EXIT_CODE);
                self.soft_fail(&e);
                return 1;
            }
        }
        self.deadline
            .set(self.start_timeout().map(|t| std::time::Instant::now() + t));
        if let Err(st) = self.run_list("ExecStartPre", &[]) {
            self.st.set(
                keys::RESULT,
                if self.timed_out.get() {
                    result::TIMEOUT
                } else {
                    result_for(st)
                },
            );
            self.soft_fail("ExecStartPre= failed");
            return exit_code_for(st);
        }
        let main = match self.main_command() {
            Ok(c) => c,
            Err(e) => {
                self.soft_fail(&e);
                return EXIT_EXEC;
            }
        };
        let ty = self.service_type();
        if ty == "forking" {
            return self.run_forking(&main);
        }

        if let Err(e) = self.setup_listen_fds() {
            self.st.set(
                keys::RESULT,
                if self.is_late() {
                    result::TIMEOUT
                } else {
                    result::RESOURCES
                },
            );
            self.soft_fail(&e);
            return 1;
        }
        self.deadline.set(None);

        let pid = std::process::id();
        self.st.set_process(keys::MAIN_PID, pid);
        self.st.stamp(keys::EXEC_MAIN_START);

        match ty.as_str() {
            "notify" | "notify-reload" => match self.start_notify_helper(pid) {
                Ok(sock) => self.setenv("NOTIFY_SOCKET", &sock),
                Err(e) => {
                    self.soft_fail(&e);
                    return 1;
                }
            },
            "dbus" => self.start_dbus_helper(pid),
            _ => {
                if let Err(e) = self.start_exec_helper() {
                    self.soft_fail(&e);
                    return 1;
                }
            }
        }
        // The notify fd now belongs to the helper.
        if let Some(fd) = self.notify_fd.take() {
            unsafe { libc::close(fd) };
        }
        self.tty_start(pid);
        if let (Some(service), true) = (self.unit.get("Service", "PAMName"), self.is_root) {
            return self.exec_with_pam(&service, &main);
        }
        if self.remains()
            || matches!(ty.as_str(), "notify" | "notify-reload")
                && self.unit.get("Service", "NotifyAccess").as_deref() == Some("all")
        {
            return self.run_guarded(&main);
        }
        let (code, msg) = self.exec_command(&main, &[]);
        log(self.id(), &msg);
        if let Some(fd) = EXEC_FAIL_PIPE.with(|c| c.get()) {
            let b = (code as u32).to_ne_bytes();
            unsafe { libc::write(fd, b.as_ptr() as *const libc::c_void, 4) };
        }
        code
    }

    /// OnSuccess=/OnFailure= and SuccessAction=/FailureAction= after the unit finished.
    /// StartUnit for each of `units` through the daemon, detached: the
    /// daemon may be busy with the very job that ran us.
    fn start_units_detached(&self, why: &str, units: Vec<String>, mode: &str) {
        if units.is_empty() {
            return;
        }
        let cfg = self.cfg.clone();
        let id = self.unit.id.clone();
        let mode = mode.to_string();
        let run = || -> Result<(), String> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(async {
                let conn = crate::client::connect(&cfg).await?;
                for u in &units {
                    if let Err(e) = crate::client::manager_call(
                        &conn,
                        "StartUnit",
                        &(u.as_str(), mode.as_str()),
                    )
                    .await
                    {
                        eprintln!("uinitconverter[{id}]: {why}={u}: {e}");
                    }
                }
                Ok(())
            })
        };
        let _ = double_fork(|| {
            if let Err(e) = run() {
                log(self.id(), &format!("{why}: {e}"));
            }
        });
    }

    /// Leaving the socket wait: as systemd's activation is a start job for
    /// the service, its Requires=, BindsTo= and Wants= (and .wants/,
    /// .requires/) start with it: pipewire.service's .wants/wireplumber
    /// (without it no stream reaches a sink, and gnome-shell waited for an
    /// unplayed sound at exit), iscsiuio's Requires=iscsid. Those that are
    /// on demand too have their sockets listening already, so this one
    /// need not wait; for the others StartUnit is a no-op when they run.
    fn start_waiting_requirements(&self) {
        let units = crate::snapshot::Units::new(&self.cfg);
        let mut names = Vec::new();
        for key in ["Requires", "BindsTo", "Wants"] {
            names.extend(self.unit.get_words("Unit", key));
        }
        names.extend(self.dir_deps("requires"));
        names.extend(self.dir_deps("wants"));
        let mut ids: Vec<String> = Vec::new();
        for n in names {
            let id = units.id(&n);
            if id != self.unit.id && !ids.contains(&id) {
                ids.push(id);
            }
        }
        self.start_units_detached("on demand", ids, "replace");
    }

    fn on_result(&self, success: bool) {
        let (units_key, action_key) = if success {
            ("OnSuccess", "SuccessAction")
        } else {
            ("OnFailure", "FailureAction")
        };
        let units: Vec<String> = self
            .unit
            .get_words("Unit", units_key)
            .into_iter()
            .map(|u| u.replace("%n", &self.unit.id))
            .collect();
        // OnFailureJobMode= (OnSuccessJobMode= for OnSuccess=), as
        // systemd: GNOME's units start gnome-session-shutdown.target
        // replace-irreversibly, so nothing undoes the logout.
        let mode_key = if success {
            "OnSuccessJobMode"
        } else {
            "OnFailureJobMode"
        };
        let mode = self
            .unit
            .get("Unit", mode_key)
            .unwrap_or_else(|| "replace".into());
        self.start_units_detached(units_key, units, &mode);
        if let Some(action) = self.unit.get("Unit", action_key) {
            let cmd = match action.as_str() {
                "none" => None,
                a if a.starts_with("reboot") || a == "soft-reboot" || a == "kexec" => {
                    Some(self.cfg.reboot_cmd.clone())
                }
                a if a.starts_with("poweroff") || a.starts_with("exit") => {
                    Some(self.cfg.poweroff_cmd.clone())
                }
                a if a.starts_with("halt") => Some(self.cfg.halt_cmd.clone()),
                other => {
                    log(self.id(), &format!("{action_key}={other} is not supported"));
                    None
                }
            };
            if let Some(cmd) = cmd {
                log(self.id(), &format!("{action_key}={action}: running {cmd}"));
                let _ = std::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(cmd)
                    .spawn();
            }
        }
    }

    fn after_ready(&self, main_pid: u32) {
        self.st.stamp(keys::ACTIVE_ENTER);
        if let Err(st) = self.run_list("ExecStartPost", &[("MAINPID".into(), main_pid.to_string())])
        {
            self.st.set(keys::RESULT, result_for(st));
            unsafe { libc::kill(main_pid as i32, libc::SIGTERM) };
        }
    }
}
