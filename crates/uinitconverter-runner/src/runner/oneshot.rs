//! The `up` and `down` commands: Type=oneshot services and mount units.

use super::*;

impl Runner {
    /// .mount/.swap: mount(8) or swapon(8), with the usual state bookkeeping.
    fn mount_job(&self, up: bool) -> i32 {
        use crate::mountunit;
        let code = match (self.unit.utype(), up) {
            ("mount", true) => mountunit::mount_up(&self.unit, &self.cfg.run_dir),
            ("mount", false) => mountunit::mount_down(&self.unit),
            ("swap", true) => mountunit::swap_up(&self.unit),
            _ => mountunit::swap_down(&self.unit),
        };
        if up {
            self.st.stamp(keys::INACTIVE_EXIT);
            self.st.set(
                keys::RESULT,
                if code == 0 {
                    result::SUCCESS
                } else {
                    result::EXIT_CODE
                },
            );
            self.st.set(keys::EXEC_MAIN_STATUS, &code.to_string());
            if code == 0 {
                self.st.stamp(keys::ACTIVE_ENTER);
            } else {
                self.st.stamp(keys::INACTIVE_ENTER);
            }
        } else {
            self.st.stamp(keys::ACTIVE_EXIT);
            self.st.stamp(keys::INACTIVE_ENTER);
        }
        code
    }

    /// SIGTERM ends a oneshot's start as systemd's stop does: the running
    /// command gets it (SIGKILL 5 s later), no further one is run, and the
    /// start fails with its cleanup done. Without this only the runner died
    /// and its command ran on. Sent by a shutdown (`initconvert rc
    /// stop-starts`, initconvertd) and by s6-sudod when its client is gone.
    fn stop_on_sigterm() {
        // SAFETY: a handler that only stores an atomic and calls kill().
        // No SA_RESTART: spawn_wait()'s waitpid() must return.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = super::notify::stop_up as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
    }

    /// oneshot `up` script.
    pub fn cmd_up(mut self) -> i32 {
        // Every outcome is reported to s6-rc as success: a failing oneshot
        // must not block units that only want it. The result is recorded and
        // dependents with Requires= check it (see failed_requirement()).
        if let Some(dep) = self.failed_requirement() {
            log(
                self.id(),
                &format!("not starting: required unit {dep} failed"),
            );
            self.st.set(keys::DEPENDENCY_FAILED, &dep);
            return 0;
        }
        if matches!(self.unit.utype(), "mount" | "swap") {
            self.st.clear_failed_start();
            match self.evaluate() {
                ev if !ev.conditions_ok => {
                    self.st
                        .set(keys::CONDITION_FAILED, &ev.failure.unwrap_or_default());
                    return 0;
                }
                _ => self.st.clear(keys::CONDITION_FAILED),
            }
            let code = self.mount_job(true);
            if code != 0 {
                self.on_result(false);
            }
            return 0;
        }
        Self::stop_on_sigterm();
        if let Err(e) = self.enter_cgroup().and_then(|_| self.prepare_start()) {
            self.remove_private_tmp();
            log(self.id(), &e);
            self.st.set(keys::RESULT, result::RESOURCES);
            self.st.stamp(keys::INACTIVE_ENTER);
            return 0;
        }
        let checked = self.check_conditions();
        if checked != Ok(true) {
            self.remove_private_tmp();
        }
        match checked {
            Ok(true) => {}
            Ok(false) => {
                log(self.id(), "condition check failed, skipped");
                self.st.set(keys::RESULT, result::SUCCESS);
                return 0;
            }
            Err(e) => {
                log(self.id(), &e);
                self.st.set(keys::RESULT, result::EXIT_CODE);
                self.st.stamp(keys::INACTIVE_ENTER);
                self.on_result(false);
                return 0;
            }
        }
        self.st.set(keys::RESULT, result::RUNNING);
        self.st.stamp(keys::EXEC_MAIN_START);
        self.deadline
            .set(self.start_timeout().map(|t| std::time::Instant::now() + t));
        let mut failed: Option<Status> = None;
        for key in ["ExecStartPre", "ExecStart", "ExecStartPost"] {
            if let Err(st) = self.run_list(key, &[]) {
                failed = Some(st);
                break;
            }
        }
        self.deadline.set(None);
        // The start is over: what follows (ExecStopPost=, the cleanup) runs
        // to its end, also after a SIGTERM.
        // SAFETY: setting a disposition; exec_command() resets it.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
        super::notify::UP_STOPPED.store(false, std::sync::atomic::Ordering::SeqCst);
        self.st.stamp(keys::EXEC_MAIN_EXIT);
        if let Some(st) = failed {
            let (code, val) = match st {
                Status::Exited(c) => (1, c),
                Status::Killed(s) => (2, s),
            };
            let result = if self.timed_out.get() {
                "timeout"
            } else {
                result_for(st)
            };
            self.st.set(keys::EXEC_MAIN_CODE, &code.to_string());
            self.st.set(keys::EXEC_MAIN_STATUS, &val.to_string());
            self.st.set(keys::RESULT, result);
            self.cleanup(result, st, true);
            self.st.stamp(keys::INACTIVE_ENTER);
            self.on_result(false);
            return 0;
        }
        self.st.set(keys::EXEC_MAIN_CODE, "1");
        self.st.set(keys::EXEC_MAIN_STATUS, "0");
        self.st.set(keys::RESULT, result::SUCCESS);
        self.st.stamp(keys::ACTIVE_ENTER);
        if !self.unit.get_bool("Service", "RemainAfterExit", false) {
            // systemd stops a oneshot right after it finished.
            let _ = self.run_stop_list(None);
            self.cleanup(result::SUCCESS, Status::Exited(0), true);
            self.st.stamp(keys::INACTIVE_ENTER);
        }
        self.on_result(true);
        0
    }

    /// oneshot `down` script.
    pub fn cmd_down(self) -> i32 {
        if matches!(self.unit.utype(), "mount" | "swap") {
            return self.mount_job(false);
        }
        // A start that failed was cleaned up then, ExecStopPost= included.
        let failed = self
            .st
            .get(keys::RESULT)
            .is_some_and(|r| result::is_failure(&r));
        if self.unit.get_bool("Service", "RemainAfterExit", false)
            && self.stop_runs_exec_stop()
            && !failed
        {
            let _ = self.run_stop_list(None);
            self.cleanup(result::SUCCESS, Status::Exited(0), true);
        }
        self.st.stamp(keys::ACTIVE_EXIT);
        self.st.stamp(keys::INACTIVE_ENTER);
        0
    }
}
