//! The commands for a running service: ExecStop= (by the daemon or the
//! UNIT.stop atom) and ExecReload=.

use super::*;

impl Runner {
    /// ExecStop= of a longrun (called by the daemon before s6-rc -d).
    pub fn cmd_stop_exec(self, main_pid: Option<u32>) -> i32 {
        let env: Vec<(String, String)> = main_pid
            .map(|p| vec![("MAINPID".to_string(), p.to_string())])
            .unwrap_or_default();
        match self.run_list("ExecStop", &env) {
            Ok(()) => 0,
            Err(st) => exit_code_for(st),
        }
    }

    /// `down` of the longrun's UNIT.stop oneshot (initconvert-gen), which s6-rc
    /// takes down before the longrun: ExecStop= with $MAINPID, as systemd
    /// runs it before the KillSignal=, if the service runs. Skipped, as
    /// systemd's stop of an inactive unit, when it was not started or waits
    /// for socket activity. Always 0: s6-rc would keep a service whose
    /// ExecStop= failed up.
    pub fn cmd_stop_atom(self) -> i32 {
        let skipped = [
            keys::SOCKET_WAIT,
            keys::CONDITION_FAILED,
            keys::DEPENDENCY_FAILED,
            keys::START_FAILED,
            keys::PARKED,
        ]
        .into_iter()
        .any(|k| self.st.has(k));
        if skipped {
            return 0;
        }
        let Some(sv_pid) = supervisor::up_pid(&self.cfg, self.id()) else {
            return 0;
        };
        // The service's own PID: under PAMName= or Type=forking the
        // supervised process is the runner around it.
        let main_pid = self
            .st
            .get(keys::MAIN_PID)
            .and_then(|p| p.parse::<u32>().ok())
            .filter(|&p| p > 0 && unsafe { libc::kill(p as i32, 0) } == 0)
            .or(sv_pid);
        let env: Vec<(String, String)> = main_pid
            .map(|p| vec![("MAINPID".to_string(), p.to_string())])
            .unwrap_or_default();
        let t = self.unit.stop_timeout_usec();
        if t != u64::MAX {
            self.deadline.set(Some(
                std::time::Instant::now() + std::time::Duration::from_micros(t),
            ));
            self.deadline_what.set("stop");
        }
        let _ = self.run_list("ExecStop", &env);
        0
    }

    /// ExecReload=, or ReloadSignal for Type=notify-reload.
    pub fn cmd_reload(self, main_pid: Option<u32>) -> i32 {
        if self.unit.get_all("Service", "ExecReload").is_empty() {
            if self.service_type() == "notify-reload" {
                if let Some(p) = main_pid {
                    let sig = self
                        .unit
                        .get("Service", "ReloadSignal")
                        .and_then(|s| util::signal_number(&s))
                        .unwrap_or(libc::SIGHUP);
                    let before = self
                        .st
                        .get(keys::RELOADS_DONE)
                        .map(|_| self.st.get_u64(keys::RELOADS_DONE));
                    if unsafe { libc::kill(p as i32, sig) } < 0 {
                        return 1;
                    }
                    // Like systemd: done once the service has sent RELOADING=1
                    // and then READY=1, within TimeoutStartSec=.
                    let Some(before) = before else { return 0 };
                    let deadline = self.start_timeout().map(|t| std::time::Instant::now() + t);
                    while self.st.get_u64(keys::RELOADS_DONE) == before {
                        if unsafe { libc::kill(p as i32, 0) } < 0 {
                            log(self.id(), "exited while reloading");
                            return 1;
                        }
                        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                            log(self.id(), "reload timed out");
                            return 1;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    return 0;
                }
            }
            log(self.id(), "no ExecReload= configured");
            return 1;
        }
        let env: Vec<(String, String)> = main_pid
            .map(|p| vec![("MAINPID".to_string(), p.to_string())])
            .unwrap_or_default();
        match self.run_list("ExecReload", &env) {
            Ok(()) => 0,
            Err(st) => exit_code_for(st),
        }
    }
}
