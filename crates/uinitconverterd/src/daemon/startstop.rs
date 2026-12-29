//! What a job does to a unit: start, stop, restart and reload, and waiting
//! for the unit to be ready.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::{held, Daemon};
use crate::config::runner_cmd;
use crate::index::{stop_atom, Kind};
use crate::loader::Unit;
use crate::state::{self, keys};
use crate::tools;
use crate::util;

impl Daemon {
    /// Past the start deadline, counting EXTEND_TIMEOUT_USEC= too: the
    /// notify helper records how far the service pushed it.
    fn start_timed_out(st: &state::UnitState, deadline: Instant) -> bool {
        Instant::now() > deadline && st.get_u64(keys::EXTEND_UNTIL) <= util::now_monotonic_usec()
    }

    pub(super) fn start_timeout(unit: &Unit) -> Duration {
        let usec = unit.start_timeout_usec();
        if usec == u64::MAX {
            Duration::from_secs(86400 * 365)
        } else {
            Duration::from_micros(usec) + Duration::from_secs(1)
        }
    }

    /// Start a service whose runner waits for socket activity, now: the caller
    /// removed SOCKET_WAIT, and SIGUSR1 ends the runner's wait. s6 signals
    /// whatever process runs, so not one that started under a second ago
    /// (it may not block SIGUSR1 yet). Down (s6 restarting it): the next run
    /// sees no SOCKET_WAIT and starts the service.
    pub(super) async fn wake_socket_wait(&self, id: &str) {
        for _ in 0..20 {
            let out = Command::new(tools::path("s6-svstat"))
                .args(["-o", "up,updownfor"])
                .arg(self.scandir(id))
                .output()
                .await;
            let Ok(out) = out else { return };
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let f: Vec<&str> = text.split_whitespace().collect();
            match f.as_slice() {
                ["true", secs] if secs.parse::<u64>().unwrap_or(0) >= 1 => {
                    let _ = Command::new(tools::path("s6-svc"))
                        .arg("-1")
                        .arg(self.scandir(id))
                        .status()
                        .await;
                    return;
                }
                ["true", _] => tokio::time::sleep(Duration::from_millis(200)).await,
                _ => return,
            }
        }
    }

    /// wait_ready() for a service woken from its socket wait: its run process
    /// told s6 it was ready when the wait began, so go by the unit state.
    pub(super) async fn wait_woken(&self, id: &str, unit: &Unit, started_at: u64) -> &'static str {
        let deadline = Instant::now() + Self::start_timeout(unit);
        let st = state::for_unit(&self.cfg.run_dir, id);
        loop {
            // Started (and maybe exited and waiting again), or skipped or
            // failed to start (job_outcome() tells these apart).
            if st.get_u64(keys::ACTIVE_ENTER) >= started_at
                || st.has(keys::CONDITION_FAILED)
                || st.has(keys::DEPENDENCY_FAILED)
                || st.has(keys::START_FAILED)
            {
                return "done";
            }
            match self.svstat(id).await {
                Some(sv) if !sv.up && !sv.wanted_up => return "failed",
                Some(_) => {}
                None => return "failed",
            }
            if Self::start_timed_out(&st, deadline) {
                return "timeout";
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Wait until a longrun is up and ready (and, if `old_pid` is given, has a new PID).
    pub(super) async fn wait_ready(
        &self,
        id: &str,
        unit: &Unit,
        old_pid: Option<u32>,
    ) -> &'static str {
        let started_at = util::now_realtime_usec();
        let deadline = Instant::now() + Self::start_timeout(unit);
        let st = state::for_unit(&self.cfg.run_dir, id);
        loop {
            // Ran and exited already, now waiting for socket activity again.
            if st.has(keys::SOCKET_WAIT) && st.get_u64(keys::ACTIVE_ENTER) >= started_at {
                return "done";
            }
            if let Some(sv) = self.svstat(id).await {
                if sv.up && sv.ready && old_pid.map(|o| o != sv.pid).unwrap_or(true) {
                    return "done";
                }
                if !sv.up && !sv.wanted_up {
                    // Like systemd: a service that became active during this
                    // job and died afterwards still completed its start job.
                    let became_active = st.get_u64(keys::ACTIVE_ENTER) >= started_at;
                    return if st.has(keys::CONDITION_FAILED)
                        || became_active
                        || Self::exited_cleanly_during(&st, unit, started_at)
                    {
                        "done"
                    } else {
                        "failed"
                    };
                }
            } else {
                return "failed";
            }
            if Self::start_timed_out(&st, deadline) {
                return "timeout";
            }
            // The shutdown's stop of the unit needs the lock this job holds.
            if self.cfg.shutting_down() {
                return "canceled";
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// A service whose main process exited 0 during this job, before the
    /// job saw it ready: a Type=dbus one before it took its name
    /// (evolution-alarm-notify --autostart with nothing to do), a
    /// Type=simple/exec one before the runner's exec helper stamped it
    /// active (user-dirs-update-gtk). systemd ends these inactive with
    /// result success and the start job done (dbus: SERVICE_START through
    /// service_enter_running(); simple/exec are active once forked or
    /// exec'd). Type=notify stays failed (systemd: protocol), and a
    /// non-zero exit fails in job_outcome().
    fn exited_cleanly_during(st: &state::UnitState, unit: &Unit, started_at: u64) -> bool {
        unit.utype() == "service"
            && matches!(unit.service_type().as_str(), "simple" | "exec" | "dbus")
            && st.get(keys::RESULT).as_deref() == Some(state::result::SUCCESS)
            && st.get_u64(keys::INACTIVE_ENTER) >= started_at
    }

    pub(super) async fn do_start(&self, id: &str, unit: &Unit, isolate: bool) -> &'static str {
        let started_at = util::now_realtime_usec();
        let base = self.do_start_inner(id, unit, isolate, started_at).await;
        self.forget_unit_state(id);
        self.job_outcome(id, started_at, base)
    }

    async fn do_start_inner(
        &self,
        id: &str,
        unit: &Unit,
        isolate: bool,
        started_at: u64,
    ) -> &'static str {
        self.stop_conflicts(id, unit).await;
        self.unmark_stopped_targets(id);
        self.repair_requirements(id, unit).await;
        let kind = self.kind_of(id);
        let active = self.active_atoms().await;
        match kind {
            None => "failed",
            Some(Kind::Bundle) => {
                self.started_targets.lock().unwrap().insert(id.to_string());
                self.stopped_targets.lock().unwrap().remove(id);
                if !isolate && self.start_bundle_beside(id).await {
                    self.emit_state(id).await;
                    return "done";
                }
                let mut names = vec![id.to_string()];
                let mut args = vec!["-u", "change"];
                if isolate {
                    args = vec!["-p", "-u", "change"];
                    let extra = self.cfg.sysinit_bundle.clone();
                    if self
                        .bundle_atoms(&extra)
                        .await
                        .is_some_and(|a| !a.is_empty())
                        || active.contains(&extra)
                    {
                        names.push(extra);
                    }
                    if active.contains("uinitconverterd") {
                        names.push("uinitconverterd".into());
                    }
                    // IgnoreOnIsolate=yes units that are up stay up: in the
                    // selection, -p keeps them and what they depend on.
                    for n in self.ignored_on_isolate().await {
                        eprintln!("initconvertd: isolate {id}: keeping {n} (IgnoreOnIsolate=yes)");
                        names.push(n);
                    }
                    // -p stops what is outside the selection: also the .stop
                    // oneshot of a longrun that stays, running its ExecStop=.
                    let order = self.atom_order().await;
                    let mut keep = BTreeSet::new();
                    for n in &names {
                        keep.extend(self.bundle_atoms(n).await.unwrap_or_default());
                        keep.extend(self.all_dependencies(n).await.unwrap_or_default());
                    }
                    for a in keep {
                        let stop = stop_atom(&a);
                        if order.contains(&stop) {
                            names.push(stop);
                        }
                    }
                }
                let res = if isolate {
                    // -p stops only what s6-rc knows is up: record the
                    // longruns started beside a change first.
                    let _guard = self.s6.lock.lock().await;
                    self.reconcile_beside_locked().await;
                    self.s6rc_locked(&args, &names).await
                } else {
                    self.s6rc(&args, &names).await
                };
                if let Err(e) = res {
                    eprintln!("initconvertd: start {id}: {e}");
                    // Wanted units failing does not fail a target.
                }
                if !isolate {
                    self.start_inactive_members(id, unit, &active).await;
                }
                self.emit_state(id).await;
                "done"
            }
            Some(Kind::Oneshot) => {
                if active.contains(id) {
                    if matches!(unit.utype(), "mount" | "swap") {
                        let st = self.unit_status(id, &active, unit).await;
                        if st.active == "active" {
                            return "done";
                        }
                        return if self.run_runner(runner_cmd::UP, id, None).await {
                            "done"
                        } else {
                            "failed"
                        };
                    }
                    let st = self.unit_status(id, &active, unit).await;
                    if unit.get_bool("Service", "RemainAfterExit", false) && st.active == "active" {
                        return "done";
                    }
                    // Not active, failed, or skipped for a dependency: run it again.
                    return if self.run_runner(runner_cmd::UP, id, None).await {
                        "done"
                    } else {
                        "failed"
                    };
                }
                match self.s6rc(&["-u", "change"], &[id.to_string()]).await {
                    Ok(()) => "done",
                    Err(e) => {
                        eprintln!("initconvertd: start {id}: {e}");
                        self.dependency_or_failed(id, started_at)
                    }
                }
            }
            Some(Kind::Longrun) => {
                // Waiting for socket activity, also when started beside a
                // change and not yet recorded in s6-rc.
                if state::for_unit(&self.cfg.run_dir, id).take(keys::SOCKET_WAIT) {
                    self.wake_socket_wait(id).await;
                    return self.wait_woken(id, unit, started_at).await;
                }
                // A job's start: an on-demand runner starts the service now
                // instead of waiting for socket activity.
                state::for_unit(&self.cfg.run_dir, id).set(keys::START_REQUESTED, "1");
                if active.contains(id) {
                    let sv = self.svstat(id).await.unwrap_or_default();
                    let st = state::for_unit(&self.cfg.run_dir, id);
                    let parked = st.has(keys::CONDITION_FAILED)
                        || st.has(keys::DEPENDENCY_FAILED)
                        || st.has(keys::START_FAILED)
                        || st.has(keys::PARKED);
                    if sv.up && parked {
                        // Skipped or failed earlier but still "up" for s6:
                        // restart so conditions and requirements are re-checked.
                        return self.restart_longrun(id, unit, sv.pid).await;
                    }
                    if sv.up {
                        return self.wait_ready(id, unit, None).await;
                    }
                    self.svc_up(&self.scandir(id)).await;
                    return self.wait_ready(id, unit, None).await;
                }
                if let Some(r) = self.start_beside(id, unit).await {
                    return r;
                }
                match self.s6rc(&["-u", "change"], &[id.to_string()]).await {
                    Ok(()) => {
                        let st = state::for_unit(&self.cfg.run_dir, id);
                        let became_active = st.get_u64(keys::ACTIVE_ENTER) >= started_at;
                        match self.svstat(id).await {
                            Some(sv)
                                if !sv.up
                                    && !sv.wanted_up
                                    && !st.has(keys::CONDITION_FAILED)
                                    && !became_active =>
                            {
                                "failed"
                            }
                            _ => "done",
                        }
                    }
                    Err(e) => {
                        eprintln!("initconvertd: start {id}: {e}");
                        self.dependency_or_failed(id, started_at)
                    }
                }
            }
        }
    }

    /// s6-rc reports every start as successful (soft failures); the real
    /// result comes from the runner's state files.
    pub(super) fn job_outcome(
        &self,
        id: &str,
        started_at: u64,
        base: &'static str,
    ) -> &'static str {
        if base != "done" {
            return base;
        }
        let st = state::for_unit(&self.cfg.run_dir, id);
        if st.has(keys::DEPENDENCY_FAILED) {
            return "dependency";
        }
        if st.has(keys::START_FAILED) {
            return "failed";
        }
        let failed = st
            .get(keys::RESULT)
            .map(|r| state::result::is_failure(&r))
            .unwrap_or(false);
        if failed
            && st.get_u64(keys::INACTIVE_EXIT) >= started_at
            && st.get_u64(keys::INACTIVE_ENTER) >= st.get_u64(keys::INACTIVE_EXIT)
        {
            return if st.get(keys::RESULT).as_deref() == Some(state::result::TIMEOUT) {
                "timeout"
            } else {
                "failed"
            };
        }
        base
    }

    /// Before starting a unit, retry required units that failed earlier or
    /// were stopped during their start: s6-rc still considers them "up", so
    /// it would not run them again.
    pub(super) async fn repair_requirements(&self, id: &str, unit: &Unit) {
        if held::depth() > 8 {
            return;
        }
        let mut deps = unit.get_words("Unit", "Requires");
        deps.extend(unit.get_words("Unit", "BindsTo"));
        deps.extend(crate::mountunit::required_for(unit));
        for d in deps {
            let (did, du) = self.load_unit(&d);
            // Also one that this job is starting: units that need each other.
            if did == id || held::is_held(&did) || self.kind_of(&did).is_none() {
                continue;
            }
            let active = self.active_atoms().await;
            let st = self.unit_status(&did, &active, &du).await;
            let dep_state = state::for_unit(&self.cfg.run_dir, &did);
            if st.active == "failed"
                || dep_state.has(keys::DEPENDENCY_FAILED)
                || dep_state.has(keys::PARKED)
            {
                // Its own requirements first (do_start).
                Box::pin(held::holding(&did, self.do_start(&did, &du, false))).await;
            }
        }
    }

    /// After a failed s6-rc start: did the unit itself run and fail, or did
    /// a dependency fail before it was attempted?
    fn dependency_or_failed(&self, id: &str, started_at: u64) -> &'static str {
        let st = state::for_unit(&self.cfg.run_dir, id);
        if st.get_u64(keys::INACTIVE_EXIT) >= started_at {
            "failed"
        } else {
            "dependency"
        }
    }

    /// Stop a unit that an s6-rc change (the boot's) is starting, as
    /// systemd's stop job ends a start: no ExecStop=, but ExecStopPost=.
    /// s6-rc has it down, so `s6-rc -d change` would wait for the change and
    /// then find nothing to do, and the unit came up after the stop. Ending
    /// the change's own s6-svc would fail the start for s6-rc, which then
    /// skips every dependent, also those that only want the unit. So the
    /// unit is ended and s6-rc told "ready", as for a start that failed: a
    /// longrun's next run parks (PARK_REQUESTED), a oneshot's runner ends its
    /// command (Result=signal, `failed`, as under systemd).
    /// None: no such start, or it finished; the stop goes on as usual.
    async fn end_start(&self, id: &str, unit: &Unit, kind: Kind) -> Option<&'static str> {
        if unit.utype() != "service" || self.cfg.shutting_down() {
            return None;
        }
        let begun = Instant::now();
        let recorded = |limit: Duration| async move {
            // Until s6-rc has it up: a start before that would find the
            // parked process ready and take it for the service.
            let t = Instant::now();
            while t.elapsed() < limit {
                let active = self.active_atoms().await;
                if active.contains(id) || !self.s6rc_lock_held() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        self.forget_unit_state(id);
        if !self.started_by_change(id, &self.active_atoms().await).await {
            return None;
        }
        let st = state::for_unit(&self.cfg.run_dir, id);
        if kind == Kind::Oneshot {
            let arg = crate::index::unit_arg(id);
            let arg: Vec<&str> = arg.split(' ').collect();
            let limit = Duration::from_micros(unit.stop_timeout_usec().min(86_400_000_000))
                + Duration::from_secs(10);
            let mut told = Vec::new();
            loop {
                let run: Vec<u32> = util::starting_oneshots(&self.cfg.live_dir)
                    .into_iter()
                    .filter(|(_, a)| a.len() > arg.len() && a[a.len() - arg.len()..] == arg[..])
                    .map(|(p, _)| p)
                    .collect();
                if run.is_empty() {
                    break;
                }
                if begun.elapsed() > limit {
                    return Some("timeout");
                }
                for p in run {
                    if !told.contains(&p) {
                        eprintln!("initconvertd: stop {id}: ending its start");
                        // SAFETY: a signal to a process just looked up.
                        unsafe { libc::kill(p as i32, libc::SIGTERM) };
                        told.push(p);
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if told.is_empty() {
                return None;
            }
            recorded(Duration::from_secs(5)).await;
            return Some("done");
        }
        // Skipped, failed or waiting for its socket: not running.
        if [
            keys::CONDITION_FAILED,
            keys::DEPENDENCY_FAILED,
            keys::START_FAILED,
            keys::PARKED,
            keys::SOCKET_WAIT,
        ]
        .into_iter()
        .any(|k| st.has(k))
        {
            return None;
        }
        let sv = self.svstat(id).await?;
        if sv.up && sv.ready {
            // Started: s6-rc is about to record it.
            recorded(Duration::from_secs(2)).await;
            return None;
        }
        eprintln!("initconvertd: stop {id}: ending its start");
        st.set(keys::PARK_REQUESTED, "1");
        let r = if sv.up {
            self.restart_longrun(id, unit, sv.pid).await
        } else {
            // Between two tries of Restart=: the next one parks.
            self.wait_ready(id, unit, None).await
        };
        st.clear(keys::PARK_REQUESTED);
        self.drop_stored_fds(id).await;
        recorded(Duration::from_secs(5)).await;
        self.forget_unit_state(id);
        Some(r)
    }

    pub(super) async fn do_stop(&self, id: &str, unit: &Unit) -> &'static str {
        match self.kind_of(id) {
            None => "done",
            Some(Kind::Bundle) => {
                self.started_targets.lock().unwrap().remove(id);
                self.stopped_targets.lock().unwrap().insert(id.to_string());
                self.emit_state(id).await;
                "done"
            }
            Some(kind) => {
                let mut active = self.active_atoms().await;
                if !active.contains(id) {
                    if let Some(r) = self.end_start(id, unit, kind).await {
                        return r;
                    }
                    active = self.active_atoms().await;
                }
                if !active.contains(id) {
                    // Mounted outside s6-rc (fstab, by hand): still unmount it.
                    if matches!(unit.utype(), "mount" | "swap") {
                        return if self.run_runner(runner_cmd::DOWN, id, None).await {
                            "done"
                        } else {
                            "failed"
                        };
                    }
                    return "done";
                }
                let waiting = state::for_unit(&self.cfg.run_dir, id).has(keys::SOCKET_WAIT);
                // With its .stop oneshot up, s6-rc runs ExecStop= (the
                // oneshot goes down first).
                if kind == Kind::Longrun
                    && !waiting
                    && !active.contains(&stop_atom(id))
                    && !unit.get_all("Service", "ExecStop").is_empty()
                {
                    let pid = self.svstat(id).await.map(|s| s.pid).filter(|&p| p > 0);
                    self.run_runner(runner_cmd::STOP_EXEC, id, pid).await;
                }
                let r = if kind == Kind::Longrun && self.stop_beside(id, unit).await {
                    "done"
                } else {
                    let names = [id.to_string()];
                    let stop = self.s6rc(&["-d", "change"], &names);
                    let rest = async {
                        if kind == Kind::Longrun && !waiting {
                            self.signal_rest_at_stop(id, unit, true).await;
                        }
                    };
                    match tokio::join!(stop, rest).0 {
                        Ok(()) => "done",
                        Err(e) => {
                            eprintln!("initconvertd: stop {id}: {e}");
                            "failed"
                        }
                    }
                };
                // FileDescriptorStorePreserve=restart: a real stop discards
                // stored fds and the held listening sockets.
                self.drop_stored_fds(id).await;
                self.forget_unit_state(id);
                r
            }
        }
    }

    pub(super) async fn do_restart(
        &self,
        id: &str,
        unit: &Unit,
        only_if_active: bool,
    ) -> &'static str {
        // The new run's result, as do_start() reports it: the runner tells
        // s6 "ready" (and exits 0 for a oneshot) even when the start failed.
        let started_at = util::now_realtime_usec();
        let active = self.active_atoms().await;
        if !only_if_active || active.contains(id) {
            self.stop_conflicts(id, unit).await;
        }
        match self.kind_of(id) {
            Some(Kind::Longrun) if active.contains(id) => {
                let sv = self.svstat(id).await.unwrap_or_default();
                // Waiting for socket activity: inactive, so nothing to stop.
                let waiting = state::for_unit(&self.cfg.run_dir, id).has(keys::SOCKET_WAIT);
                if !sv.up || waiting {
                    if only_if_active {
                        return "done";
                    }
                    return self.do_start(id, unit, false).await;
                }
                if !unit.get_all("Service", "ExecStop").is_empty() {
                    self.run_runner(runner_cmd::STOP_EXEC, id, Some(sv.pid))
                        .await;
                }
                let r = self.restart_longrun(id, unit, sv.pid).await;
                self.job_outcome(id, started_at, r)
            }
            Some(Kind::Oneshot) if active.contains(id) => {
                self.run_runner(runner_cmd::DOWN, id, None).await;
                let r = if self.run_runner(runner_cmd::UP, id, None).await {
                    "done"
                } else {
                    "failed"
                };
                self.job_outcome(id, started_at, r)
            }
            _ if only_if_active => "done",
            _ => self.do_start(id, unit, false).await,
        }
    }

    pub(super) async fn do_reload(&self, id: &str) -> &'static str {
        let pid = self.svstat(id).await.map(|s| s.pid).filter(|&p| p > 0);
        if self.run_runner(runner_cmd::RELOAD_EXEC, id, pid).await {
            "done"
        } else {
            "failed"
        }
    }

    pub(super) fn can_reload(unit: &Unit) -> bool {
        !unit.get_all("Service", "ExecReload").is_empty()
            || unit.get("Service", "Type").as_deref() == Some("notify-reload")
    }
}
