//! The `finish` command: how the service ended, its cleanup and Restart=.

use super::*;

impl Runner {
    /// longrun `finish` script: cleanup and Restart= policy.
    pub fn cmd_finish(mut self, exit_code: i32, signum: i32) -> i32 {
        self.in_finish = true;
        let stopped = !supervisor::wanted_up();
        // Stopped: an on-demand service waits for activity again next time.
        if stopped {
            self.st.clear(keys::ACTIVATED);
        }
        if self.st.has(keys::SOCKET_WAIT) {
            // Ended while waiting for its sockets: the service wasn't running.
            let requested_restart = self.st.has(keys::RESTART_REQUESTED);
            self.st.clear(keys::RESTART_REQUESTED);
            if stopped || requested_restart {
                self.st.clear(keys::SOCKET_WAIT);
            }
            if stopped {
                self.close_sockets();
            }
            return 0;
        }
        // The main process ended before, cleanly: exec_main_ended().
        let remained = self.st.take(keys::EXITED);
        let status = if remained {
            Status::Exited(0)
        } else if exit_code == 256 || exit_code < 0 && signum > 0 {
            Status::Killed(signum)
        } else {
            Status::Exited(exit_code)
        };
        if !remained {
            self.exec_main_ended(status);
        }
        self.st.stamp(keys::ACTIVE_EXIT);

        let requested_restart = self.st.has(keys::RESTART_REQUESTED);
        self.st.clear(keys::RESTART_REQUESTED);
        let stopping = stopped || requested_restart;
        let kill_signal = self
            .unit
            .get("Service", "KillSignal")
            .and_then(|s| util::signal_number(&s))
            .unwrap_or(libc::SIGTERM);
        let clean_exit =
            self.is_clean(status) || (stopping && status == Status::Killed(kill_signal));
        let mut result = if clean_exit {
            result::SUCCESS
        } else {
            match status {
                Status::Killed(_) => result::SIGNAL,
                Status::Exited(_) => result::EXIT_CODE,
            }
        }
        .to_string();
        if let Some(r) = self.st.get(keys::RESULT) {
            if r != result::SUCCESS && !stopping {
                result = r;
            }
        }
        // A start timeout or failed ExecStartPost= ends in our own SIGTERM,
        // which on its own would count as clean.
        let clean = clean_exit && result == result::SUCCESS;

        // Told to stop during its start, it is restarted only to park.
        let ends = stopped || self.st.has(keys::PARK_REQUESTED);
        self.cleanup(&result, status, ends);
        // After the leftovers are gone, as systemd's service_enter_dead():
        // nobody holds the tty when it is hung up and deallocated.
        self.tty_finish(status);

        if stopping {
            self.st.set(keys::RESULT, &result);
            if !requested_restart {
                self.st.stamp(keys::INACTIVE_ENTER);
            }
            return 0;
        }
        if self.st.has(keys::ASSERT_FAILED) {
            self.st.set(keys::RESULT, result::EXIT_CODE);
            return 125;
        }

        let restart_mode = self
            .unit
            .get("Service", "Restart")
            .unwrap_or_else(|| "no".into());
        let mut restart = match restart_mode.as_str() {
            "always" => true,
            "on-success" => clean,
            "on-failure" => !clean,
            "on-abnormal" | "on-watchdog" => {
                result == result::TIMEOUT || matches!(status, Status::Killed(_)) && !clean_exit
            }
            "on-abort" => matches!(status, Status::Killed(_)) && !clean_exit,
            _ => false,
        };
        if status_in(
            &self.unit.get_words("Service", "RestartPreventExitStatus"),
            status,
        ) {
            restart = false;
        }
        if status_in(
            &self.unit.get_words("Service", "RestartForceExitStatus"),
            status,
        ) {
            restart = true;
        }

        if restart {
            let interval = self
                .unit
                .get("Unit", "StartLimitIntervalSec")
                .and_then(|v| crate::unit::parse_timespan_usec(&v, 1_000_000))
                .unwrap_or(10_000_000);
            let burst: usize = self
                .unit
                .get("Unit", "StartLimitBurst")
                .and_then(|v| v.parse().ok())
                .unwrap_or(5);
            // s6-supervise keeps the record (its death tally): more than
            // StartLimitBurst= deaths within the interval, this one
            // included, and the service is given up. `systemctl
            // reset-failed` clears the tally (s6-svdt-clear).
            let limited = interval > 0 && burst > 0;
            let deaths = if limited {
                uinitconverter_base::util::recent_deaths(interval).unwrap_or(0)
            } else {
                0
            };
            if limited && deaths > burst {
                log(self.id(), "start request repeated too quickly, giving up");
                self.st.set(keys::RESULT, result::START_LIMIT_HIT);
                self.st.stamp(keys::INACTIVE_ENTER);
                self.on_result(false);
                return 125;
            }
            // The result first: the count tells the daemon's start job that
            // this try is over.
            self.st.set(keys::RESULT, &result);
            let n = self.st.get_u64(keys::NRESTARTS) + 1;
            self.st.set(keys::NRESTARTS, &n.to_string());
            let delay = self
                .unit
                .get("Service", "RestartSec")
                .and_then(|v| crate::unit::parse_timespan_usec(&v, 1_000_000))
                .unwrap_or(100_000);
            // s6-supervise already waits ~1s between restarts.
            let delay = std::time::Duration::from_micros(delay.saturating_sub(1_000_000));
            if !self.wait_for_restart(delay) {
                // As systemd ends a stop in auto-restart: inactive, success.
                self.st.set(keys::RESULT, result::SUCCESS);
                self.st.clear(keys::START_FAILED);
                self.st.clear(keys::ACTIVATED);
                self.st.stamp(keys::INACTIVE_ENTER);
                self.close_sockets();
            }
            return 0;
        }
        self.st.set(keys::RESULT, &result);
        self.st.stamp(keys::INACTIVE_ENTER);
        self.on_result(result == result::SUCCESS);
        if result == result::SUCCESS && self.has_held_sockets() {
            // Stay up for s6: the next run waits for socket activity.
            self.st.set(keys::SOCKET_WAIT, "1");
            return 0;
        }
        // A start that came while this ran: 125 would undo its `s6-svc -u`.
        if self.st.has(keys::START_REQUESTED) {
            return 0;
        }
        125
    }

    /// RestartSec=, cut short by a start of the unit (START_REQUESTED, or
    /// PARK_REQUESTED: the next run parks) or by a stop, which s6-supervise
    /// carries out once this script has ended. False: stopped.
    fn wait_for_restart(&self, delay: std::time::Duration) -> bool {
        let end = std::time::Instant::now() + delay;
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return true;
            }
            if !supervisor::wanted_up() {
                return false;
            }
            if self.st.has(keys::START_REQUESTED) || self.st.has(keys::PARK_REQUESTED) {
                return true;
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(100)));
        }
    }

    pub(super) fn exec_main_ended(&self, status: Status) {
        self.st.stamp(keys::EXEC_MAIN_EXIT);
        let (code, val) = match status {
            Status::Exited(c) => (1, c),
            Status::Killed(s) => (2, s),
        };
        self.st.set(keys::EXEC_MAIN_CODE, &code.to_string());
        self.st.set(keys::EXEC_MAIN_STATUS, &val.to_string());
    }

    pub(super) fn is_clean(&self, status: Status) -> bool {
        if status_in(&self.unit.get_words("Service", "SuccessExitStatus"), status) {
            return true;
        }
        match status {
            Status::Exited(0) => true,
            Status::Killed(s) => {
                [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGPIPE].contains(&s)
            }
            _ => false,
        }
    }

    pub(super) fn cleanup(&self, result: &str, status: Status, stopped: bool) {
        let (code, st) = match status {
            Status::Exited(c) => ("exited", c.to_string()),
            Status::Killed(s) => ("killed", util::signal_name(s)),
        };
        let env = [
            ("SERVICE_RESULT".to_string(), result.to_string()),
            ("EXIT_CODE".to_string(), code.to_string()),
            ("EXIT_STATUS".to_string(), st),
        ];
        // KillMode=control-group / mixed: leftover processes go too, before
        // ExecStopPost= and again after it (systemd's stop-sigterm,
        // stop-post and final-sigterm states).
        let kill_leftovers = || {
            let Some(dir) = self.cgroup_dir() else { return };
            // An ExecStop= still running ends on its own (run_stop_list()).
            let stopping = self.st.process(keys::STOP_RUNNER);
            let spare = stopping.filter(|&p| p != std::process::id());
            let spare: Vec<PathBuf> = spare.iter().map(|_| dir.join(cgroup::CONTROL)).collect();
            self.kill_leftovers(&dir, &spare);
        };
        kill_leftovers();
        if !self.never_started() {
            self.limit_stop();
            let _ = self.run_list("ExecStopPost", &env);
            self.deadline.set(None);
        }
        kill_leftovers();
        if let Some(sock) = self.st.get(keys::NOTIFY_SOCKET) {
            remove_notify_socket(&sock);
            self.st.clear(keys::NOTIFY_SOCKET);
        }
        // Listening sockets stay in the fd store across restarts, also those
        // a job asked for.
        if stopped {
            self.close_sockets();
        }
        self.remove_runtime_dirs();
        self.remove_private_tmp();
    }

    /// Without KillMode=process or none: end the processes in the unit's
    /// cgroup, or in the part `dir` of it, but this one and those in `spare`.
    pub(super) fn kill_leftovers(&self, dir: &Path, spare: &[PathBuf]) {
        let mode = self.unit.get("Service", "KillMode");
        if !matches!(mode.as_deref(), None | Some("control-group" | "mixed")) {
            return;
        }
        let me = std::process::id();
        if cgroup::kill_all(dir, libc::SIGTERM, me, spare) == 0 {
            return;
        }
        // Helpers left behind (ibus-daemon's, gvfsd's) usually exit within
        // milliseconds; a first look after a full 100 ms made such a finish
        // take 0.1 s instead of ~10 ms.
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut step = std::time::Duration::from_millis(5);
        while cgroup::kill_all(dir, 0, me, spare) > 0 && std::time::Instant::now() < limit {
            std::thread::sleep(step);
            step = (step * 2).min(std::time::Duration::from_millis(100));
        }
        if self.unit.get_bool("Service", "SendSIGKILL", true) {
            cgroup::kill_all(dir, libc::SIGKILL, me, spare);
        }
    }

    /// The PrivateTmp= directories. In the finish script by a process of its
    /// own, as systemd: /var/tmp is on disk, and s6 would kill a finish that
    /// takes long over a large tree before it recorded the result.
    pub(super) fn remove_private_tmp(&self) {
        let dirs = sandbox::take_private_tmp(&self.st.dir.join("private"));
        if dirs.is_empty() {
            return;
        }
        let remove = || {
            for d in &dirs {
                let _ = fs::remove_dir_all(d);
            }
        };
        if self.in_finish {
            let _ = double_fork(remove);
        } else {
            remove();
        }
    }
}
