//! On-demand template instances (user@1000.service, user-runtime-dir@1000.service,
//! getty@tty3.service, ...) that are not in the compiled s6-rc database.
//!
//! Longruns get a service directory under RUN_DIR/dyn linked into the s6
//! scan directory (s6-svlink), with a log/ subdirectory for s6-log. Oneshots
//! are run directly. Their dependencies are started first, and units that
//! require a stopped unit are stopped with it.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::process::Command;

use super::{held, Daemon};
use crate::config::runner_cmd;
use crate::index::Kind;
use crate::loader::{self, Unit};
use crate::servicedir::Timings;
use crate::tools;

pub struct Dynamic {
    pub kind: Kind,
    /// Oneshot with RemainAfterExit=yes that is currently up.
    pub active: bool,
}

fn write(path: PathBuf, content: &str, exec: bool) -> std::io::Result<()> {
    fs::write(&path, content)?;
    if exec {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

impl Daemon {
    /// Instances of templates and transient units are created on demand;
    /// other units come from the compiled database.
    pub(super) fn can_be_dynamic(&self, id: &str, unit: &Unit) -> bool {
        if !unit.is_loaded() || self.kind_of(id).is_some() {
            return false;
        }
        // Transient units from systemd-run.
        if self.is_transient_file(unit) {
            return matches!(unit.utype(), "service" | "timer" | "path");
        }
        unit.utype() == "service"
            && loader::parse_name(id)
                .map(|n| n.instance.is_some())
                .unwrap_or(false)
            && !self.cfg.is_excluded(id)
    }

    /// A unit started outside the database: its runner reads the unit as
    /// loaded here (snapshot::runtime_file), as for the database's units.
    pub(super) fn write_runtime_snapshot(&self, unit: &Unit) {
        let snap = self.load_snapshot_of(unit);
        if let Err(e) = crate::snapshot::write_runtime(&self.cfg, &snap) {
            eprintln!("initconvertd: {}: snapshot: {e}", unit.id);
        }
    }

    pub(super) fn dynamic_kind(&self, id: &str) -> Option<Kind> {
        self.dynamic.lock().unwrap().get(id).map(|d| d.kind)
    }

    /// Active oneshot instances (RemainAfterExit=yes) are recorded here, so a
    /// restarted daemon still reports them active and runs their ExecStop=
    /// at shutdown (systemd-backlight@ saves the brightness then). RUN_DIR
    /// is fresh at boot.
    fn oneshot_marker(&self, id: &str) -> PathBuf {
        self.cfg.run_dir.join("dyn-oneshot").join(id)
    }

    fn set_oneshot_active(&self, id: &str, active: bool) {
        let path = self.oneshot_marker(id);
        let r = if active {
            path.parent()
                .map(fs::create_dir_all)
                .unwrap_or(Ok(()))
                .and_then(|_| fs::write(&path, ""))
        } else {
            match fs::remove_file(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            }
        };
        if let Err(e) = r {
            eprintln!("initconvertd: {}: {e}", path.display());
        }
    }

    /// Startup: take over the on-demand units of a previous daemon. Active
    /// oneshots come from their markers. Longruns (user@UID, systemd-run
    /// services, timers, paths) kept running under s6: their service
    /// directory in RUN_DIR/dyn is linked into the scan directory from
    /// dyn_start until dyn_stop removes both.
    pub(super) fn load_dynamic(&self) {
        let mut dynamic = self.dynamic.lock().unwrap();
        if let Ok(rd) = fs::read_dir(self.cfg.run_dir.join("dyn-oneshot")) {
            for e in rd.flatten() {
                let id = e.file_name().to_string_lossy().into_owned();
                dynamic.insert(
                    id,
                    Dynamic {
                        kind: Kind::Oneshot,
                        active: true,
                    },
                );
            }
        }
        if let Ok(rd) = fs::read_dir(self.cfg.run_dir.join("dyn")) {
            for e in rd.flatten() {
                let id = e.file_name().to_string_lossy().into_owned();
                // Not linked: a start that failed half-way; dyn_start redoes it.
                if fs::symlink_metadata(self.scandir(&id)).is_ok() {
                    dynamic.entry(id).or_insert(Dynamic {
                        kind: Kind::Longrun,
                        active: false,
                    });
                }
            }
        }
    }

    fn dyn_dir(&self, id: &str) -> PathBuf {
        self.cfg.run_dir.join("dyn").join(id)
    }

    fn write_servicedir(&self, id: &str, unit: &Unit) -> Result<PathBuf, String> {
        let dir = self.dyn_dir(id);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let e = |e: std::io::Error| e.to_string();
        // The same scripts and timings as the database's longruns (gen);
        // `down`: s6-svlink -d links it down, dyn_start brings it up.
        for (name, text, exec) in
            crate::servicedir::longrun_files(&self.cfg, id, &Timings::of(unit), false)
        {
            write(dir.join(name), &text, exec).map_err(e)?;
        }
        write(dir.join("down"), "", false).map_err(e)?;
        if matches!(unit.utype(), "timer" | "path") {
            return Ok(dir);
        }
        if let Some(log_dir) = self.cfg.log_dir.as_ref().filter(|_| !self.cfg.journal) {
            let ldir = dir.join("log");
            fs::create_dir_all(&ldir).map_err(e)?;
            write(
                ldir.join("run"),
                &crate::servicedir::logger_run(log_dir, self.cfg.logger_user(), id, false),
                true,
            )
            .map_err(e)?;
        }
        Ok(dir)
    }

    /// Dependencies to start before a unit: (name, required). Also the
    /// .requires/.wants links. A target starts everything it wants; a
    /// service only what it wants and is ordered after.
    fn start_deps(&self, unit: &Unit) -> Vec<(String, bool)> {
        let after: BTreeSet<String> = unit.get_words("Unit", "After").into_iter().collect();
        let mut out = Vec::new();
        for key in ["Requires", "Requisite", "BindsTo"] {
            for d in unit.get_words("Unit", key) {
                out.push((d, true));
            }
        }
        for d in self.dir_deps(unit, "requires") {
            out.push((d, true));
        }
        for d in crate::mountunit::required_for(unit) {
            if self.kind_of(&d).is_some() {
                out.push((d, true));
            }
        }
        let mut wants = unit.get_words("Unit", "Wants");
        wants.extend(self.dir_deps(unit, "wants"));
        for d in wants {
            if unit.utype() == "target" || after.contains(&d) {
                out.push((d, false));
            }
        }
        out
    }

    /// Start any unit: database, dynamic instance, or transient.
    ///
    /// Takes the unit's job lock: a dependency start must not run beside a
    /// D-Bus job on the same unit. logind starts user-runtime-dir@UID and
    /// user@UID (BindsTo= it) back to back, and without the lock both ran
    /// `systemd-user-runtime-dir start`, mounting /run/user/UID twice.
    pub(super) async fn start_any(&self, name: &str) -> &'static str {
        let (id, unit) = self.load_unit(name);
        if self.transient.lock().unwrap().contains_key(&id) {
            return "done";
        }
        // Units that need each other: this job, or the one that waits for
        // it, is starting it.
        if held::is_held(&id) {
            return "done";
        }
        let Some(_guard) = self.waits.lock(&id, self.unit_lock(&id)).await else {
            return "done";
        };
        held::holding(&id, self.start_locked(&id, &unit)).await
    }

    async fn start_locked(&self, id: &str, unit: &Unit) -> &'static str {
        if self.kind_of(id).is_some() {
            let active = self.active_atoms().await;
            if self.unit_status(id, &active, unit).await.active == "active" {
                return "done";
            }
            return self.do_start(id, unit, false).await;
        }
        if self.can_be_dynamic(id, unit) {
            return Box::pin(self.dyn_start(id, unit)).await;
        }
        // Not loadable, excluded, or a type we do not run: treat as satisfied,
        // as the generator does for dropped dependencies.
        "done"
    }

    /// Start a dynamic unit: the on-demand instances start their
    /// dependencies first, one by one.
    pub(super) async fn dyn_start(&self, id: &str, unit: &Unit) -> &'static str {
        for (dep, required) in self.start_deps(unit) {
            if dep == id {
                continue;
            }
            let r = Box::pin(self.start_any(&dep)).await;
            if required && r != "done" {
                eprintln!("initconvertd: {id}: dependency {dep} failed ({r})");
                return "dependency";
            }
        }
        self.dyn_start_one(id, unit).await
    }

    /// A unit's own start, its dependencies already handled.
    pub(super) async fn dyn_start_one(&self, id: &str, unit: &Unit) -> &'static str {
        self.stop_conflicts(id, unit).await;
        self.write_runtime_snapshot(unit);

        let oneshot = unit.utype() == "service"
            && (unit.get("Service", "Type").as_deref() == Some("oneshot")
                || unit.file.get("Service", "ExecStart").is_none());
        if oneshot {
            if self
                .dynamic
                .lock()
                .unwrap()
                .get(id)
                .map(|d| d.active)
                .unwrap_or(false)
            {
                return "done";
            }
            let started_at = crate::util::now_realtime_usec();
            let ok = self.run_runner(runner_cmd::UP, id, None).await
                && self.job_outcome(id, started_at, "done") == "done";
            // Skipped by a condition: done, but inactive, as under systemd.
            let up = ok
                && unit.get_bool("Service", "RemainAfterExit", false)
                && !crate::state::for_unit(&self.cfg.run_dir, id)
                    .has(crate::state::keys::CONDITION_FAILED);
            self.set_oneshot_active(id, up);
            self.dynamic.lock().unwrap().insert(
                id.to_string(),
                Dynamic {
                    kind: Kind::Oneshot,
                    active: up,
                },
            );
            return if ok { "done" } else { "failed" };
        }

        self.dyn_start_longrun(id, unit).await
    }

    async fn dyn_start_longrun(&self, id: &str, unit: &Unit) -> &'static str {
        let already = self.dynamic.lock().unwrap().contains_key(id);
        if !already {
            let dir = match self.write_servicedir(id, unit) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("initconvertd: {id}: {e}");
                    return "failed";
                }
            };
            let Ok(scan) = fs::canonicalize(self.cfg.live_dir.join("scandir")) else {
                eprintln!("initconvertd: {id}: no s6 scan directory");
                return "failed";
            };
            let turn = self.s6.scan.read().await;
            let st = Command::new(tools::path("s6-svlink"))
                .args(["-d", "-t", "5000"])
                .arg(&scan)
                .arg(&dir)
                .arg(id)
                .status()
                .await;
            drop(turn);
            if !st.map(|s| s.success()).unwrap_or(false) {
                eprintln!("initconvertd: {id}: s6-svlink failed");
                // Never an instance, so no stop would remove the directory.
                // Kept if the link is still there: a dangling entry makes
                // s6-svscan abort every scan.
                if fs::symlink_metadata(scan.join(id)).is_err() {
                    let _ = fs::remove_dir_all(&dir);
                }
                return "failed";
            }
            self.dynamic.lock().unwrap().insert(
                id.to_string(),
                Dynamic {
                    kind: Kind::Longrun,
                    active: false,
                },
            );
        }
        if already {
            // As do_start for the database's longruns: skipped or failed
            // earlier but still up for s6, so restart it and the runner
            // checks conditions and requirements again.
            let st = crate::state::for_unit(&self.cfg.run_dir, id);
            let parked = st.has(crate::state::keys::CONDITION_FAILED)
                || st.has(crate::state::keys::DEPENDENCY_FAILED)
                || st.has(crate::state::keys::START_FAILED)
                || st.has(crate::state::keys::PARKED);
            let mut sv = self.svstat(id).await.unwrap_or_default();
            // A stop gave it up, or is still at it: the process that is
            // ending isn't this start's.
            if sv.up && !sv.wanted_up {
                let ms = Timings::of(unit).down_ms;
                let _ = Command::new(tools::path("s6-svwait"))
                    .args(["-D", "-t", &ms.to_string()])
                    .arg(self.scandir(id))
                    .status()
                    .await;
                sv = self.svstat(id).await.unwrap_or_default();
                if sv.up && !sv.wanted_up {
                    eprintln!("initconvertd: start {id}: its last run hasn't ended");
                    return "timeout";
                }
            }
            if sv.up && parked {
                let started_at = crate::util::now_realtime_usec();
                let r = self.restart_longrun(id, unit, sv.pid).await;
                return self.job_outcome(id, started_at, r);
            }
            // Waiting for its socket's first client: start it now.
            if sv.up && st.take(crate::state::keys::SOCKET_WAIT) {
                let began = self.began(id);
                self.wake_socket_wait(id).await;
                let r = self.wait_woken(id, unit, began).await;
                return self.job_outcome(id, began.at, r);
            }
            // Between two tries of Restart=: now, not after RestartSec=.
            if !sv.up && sv.wanted_up {
                st.set(crate::state::keys::START_REQUESTED, "1");
            }
        }
        // `s6-svlink -d` also writes log/down: the s6-log of a JOURNAL=no
        // install would never run, and the service would write into a pipe
        // nobody reads.
        let log = self.scandir(id).join("log");
        if log.is_dir() {
            let _ = Command::new(tools::path("s6-svc"))
                .arg("-u")
                .arg(&log)
                .status()
                .await;
        }
        let began = self.began(id);
        self.svc_up(&self.scandir(id)).await;
        let r = self.wait_ready(id, unit, began, None).await;
        self.job_outcome(id, began.at, r)
    }

    /// Dynamic units that require (Requires/BindsTo) `id`.
    fn dyn_dependents(&self, id: &str) -> Vec<String> {
        let names: Vec<String> = self.dynamic.lock().unwrap().keys().cloned().collect();
        names
            .into_iter()
            .filter(|n| n != id)
            .filter(|n| {
                let (_, u) = self.load_unit(n);
                ["Requires", "BindsTo", "Requisite"]
                    .iter()
                    .any(|k| u.deps(k).iter().any(|d| self.load_unit(d).0 == id))
            })
            .collect()
    }

    pub(super) async fn dyn_stop(&self, id: &str, unit: &Unit) -> &'static str {
        Box::pin(self.dyn_stop_seen(id, unit, &mut BTreeSet::new())).await
    }

    /// dyn_stop(), dependents first. `seen`: the units this stop has taken
    /// on; units that need each other (gnome-session-pre.target and
    /// gnome-session-initialized.target, Requires= one way and Requisite=
    /// the other) recursed without it until the stack overflowed.
    async fn dyn_stop_seen(
        &self,
        id: &str,
        unit: &Unit,
        seen: &mut BTreeSet<String>,
    ) -> &'static str {
        seen.insert(id.to_string());
        for dep in self.dyn_dependents(id) {
            if seen.contains(&dep) {
                continue;
            }
            let (_, du) = self.load_unit(&dep);
            let r = Box::pin(self.dyn_stop_seen(&dep, &du, seen)).await;
            if r != "done" {
                eprintln!("initconvertd: stopping {id}: {dep} is still up ({r})");
            }
        }
        // Each unit's own time: user@UID's was logged as user-runtime-dir@UID's.
        let t = std::time::Instant::now();
        let r = self.dyn_stop_alone(id, unit).await;
        if t.elapsed() >= Duration::from_secs(1) {
            let took = t.elapsed().as_secs_f64();
            eprintln!("initconvertd: stopping {id} took {took:.1} s");
        }
        r
    }

    /// Stop `id` itself: its dependents are the caller's.
    pub(super) async fn dyn_stop_alone(&self, id: &str, unit: &Unit) -> &'static str {
        self.dyn_remove(id, unit).await
    }

    /// dyn_stop() of `id` alone: its dependents stay. "timeout": it is still
    /// up, and stays an instance, which another stop finds.
    async fn dyn_remove(&self, id: &str, unit: &Unit) -> &'static str {
        let Some(kind) = self.dynamic_kind(id) else {
            return "done";
        };
        if kind == Kind::Oneshot {
            let active = self
                .dynamic
                .lock()
                .unwrap()
                .get(id)
                .map(|d| d.active)
                .unwrap_or(false);
            if active {
                self.run_runner(runner_cmd::DOWN, id, None).await;
            }
            self.set_oneshot_active(id, false);
            self.dynamic.lock().unwrap().remove(id);
            return "done";
        }
        let sv = self.svstat(id).await.unwrap_or_default();
        if sv.up && !unit.get_all("Service", "ExecStop").is_empty() {
            self.run_runner(runner_cmd::STOP_EXEC, id, Some(sv.pid))
                .await;
        }
        let ms = Timings::of(unit).down_ms;
        let stop = Command::new(tools::path("s6-svc"))
            .args(["-wD", "-d", "-T", &ms.to_string()])
            .arg(self.scandir(id))
            .status();
        let (stop, _) = tokio::join!(stop, self.signal_rest_at_stop(id, unit, true));
        // s6-svc's exit code for -T. Any other failure: nothing supervises it.
        if stop.is_ok_and(|s| s.code() == Some(99)) {
            eprintln!("initconvertd: stop {id}: still up after {ms} ms");
            return "timeout";
        }
        if let Ok(scan) = fs::canonicalize(self.cfg.live_dir.join("scandir")) {
            // With a limit: s6-svscan doesn't end the supervisors while an
            // entry of the scan directory can't be stat'ed, and this stop,
            // and every job behind it, hung. It exits 0 then, too.
            let turn = self.s6.scan.read().await;
            let _ = Command::new(tools::path("s6-svunlink"))
                .args(["-t", "5000"])
                .arg(&scan)
                .arg(id)
                .status()
                .await;
            drop(turn);
            // It failed before it removed the link. The directory has to
            // stay then: a dangling entry makes s6-svscan abort every scan.
            if fs::symlink_metadata(scan.join(id)).is_ok() {
                eprintln!("initconvertd: {id}: s6-svunlink failed; keeping its service directory");
                self.drop_stored_fds(id).await;
                return "done";
            }
        }
        self.drop_stored_fds(id).await;
        // s6-supervise (and its logger's) says that it exits just before it
        // does: a moment more before its directory goes.
        let dir = self.dyn_dir(id);
        for _ in 0..20 {
            if !super::s6::lock_held(&dir.join("supervise/lock"))
                && !super::s6::lock_held(&dir.join("log/supervise/lock"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if super::s6::lock_held(&dir.join("supervise/lock")) {
            eprintln!("initconvertd: {id}: s6-svscan did not release its supervisor (look for its warnings)");
        } else if super::s6::lock_held(&dir.join("log/supervise/lock")) {
            eprintln!("initconvertd: {id}: its logger is still running (a leftover process may hold its output)");
        }
        let _ = fs::remove_dir_all(&dir);
        self.dynamic.lock().unwrap().remove(id);
        "done"
    }

    /// A longrun instance whose service ended on its own (Restart= done
    /// with it) leaves its s6-supervise, and its logger's, behind until a
    /// stop: remove them once it has been down for `after` µs. Its
    /// dependents stay, as systemd keeps Requires= dependents of a unit
    /// that exited, and the state files keep its result for `status`; the
    /// next start creates it again. Skipped while a job holds the unit.
    pub(super) async fn collect_exited(&self, id: &str, unit: &Unit, after: u64) -> bool {
        let down_since = |sv: &super::s6::SvStat| {
            let since = crate::state::for_unit(&self.cfg.run_dir, id)
                .get_u64(crate::state::keys::INACTIVE_ENTER);
            !sv.up
                && !sv.wanted_up
                && since > 0
                && crate::util::now_realtime_usec().saturating_sub(since) > after
        };
        if unit.utype() != "service" || self.dynamic_kind(id) != Some(Kind::Longrun) {
            return false;
        }
        if !self.svstat(id).await.is_some_and(|sv| down_since(&sv)) {
            return false;
        }
        let Ok(_guard) = self.unit_lock(id).try_lock_owned() else {
            return false;
        };
        // Again under the lock: a start may have run in between.
        if !self.svstat(id).await.is_some_and(|sv| down_since(&sv)) {
            return false;
        }
        self.dyn_remove(id, unit).await == "done"
    }

    /// Shutdown: s6-rc doesn't know the on-demand instances, so stop them
    /// here, as systemd stops every unit (systemd-backlight@ saves the
    /// brightness then). rc.shutdown asks for this first (StopInstances),
    /// while logind and the bus still run; the SIGTERM from s6-rc runs it
    /// again for what is left, which has had its time. Instances started by
    /// an earlier daemon come from load_dynamic(). rc.shutdown waits 120 s
    /// for the first, and gives s6-rc 180 s for all it stops.
    pub(super) async fn stop_dynamic_at_shutdown(&self) {
        let again = self.instances_told.swap(true, Ordering::SeqCst);
        let limit = Duration::from_secs(if again { 10 } else { 110 });
        let stop = async {
            self.stop_scopes_at_shutdown().await;
            self.stop_instances_at_shutdown().await;
        };
        if tokio::time::timeout(limit, stop).await.is_err() {
            eprintln!("initconvertd: shutdown: instances are still stopping after {limit:?}");
        }
    }

    /// Active oneshots, and longruns but those that systemd leaves to its
    /// final kill: mdmon@ (DefaultDependencies=no, no Conflicts= with
    /// shutdown.target) has to outlive whatever still writes to its array.
    async fn stop_instances_at_shutdown(&self) {
        let ids: Vec<String> = self
            .dynamic
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, d)| d.kind == Kind::Longrun || d.active)
            .map(|(n, d)| (n.clone(), d.kind))
            .filter(|(n, kind)| *kind != Kind::Longrun || stops_at_shutdown(&self.load_unit(n).1))
            .map(|(n, _)| n)
            .collect();
        // Groups that share no dependent stop at once, as systemd stops every
        // user at once (one at a time, each user@ waited for the one before:
        // three users took 8-11 s at a reboot, work_history part 154). Within
        // a group one at a time as before: dyn_stop stops the dependents
        // first, and two stops of one dependent side by side would run its
        // ExecStop= twice.
        let groups = shutdown_groups(ids, |id| self.dyn_dependents_closure(id));
        futures_util::future::join_all(groups.iter().map(|g| async move {
            for id in g {
                let (_, unit) = self.load_unit(id);
                // The bus is still served: a StopUnit for the same unit must
                // not run its ExecStop= a second time beside us.
                let lock = self.unit_lock(id);
                let _guard = lock.lock().await;
                // Logs a slow stop, of a dependent like user@ too.
                self.dyn_stop(id, &unit).await;
            }
        }))
        .await;
    }

    /// `id` and the dynamic units that require it, directly or not.
    fn dyn_dependents_closure(&self, id: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::from([id.to_string()]);
        let mut todo = vec![id.to_string()];
        while let Some(n) = todo.pop() {
            for d in self.dyn_dependents(&n) {
                if seen.insert(d.clone()) {
                    todo.push(d);
                }
            }
        }
        seen
    }

    pub(super) async fn dyn_restart(&self, id: &str, unit: &Unit) -> &'static str {
        self.stop_conflicts(id, unit).await;
        match self.dynamic_kind(id) {
            Some(Kind::Longrun) => {
                let sv = self.svstat(id).await.unwrap_or_default();
                if !sv.up {
                    return self.dyn_start(id, unit).await;
                }
                if !unit.get_all("Service", "ExecStop").is_empty() {
                    self.run_runner(runner_cmd::STOP_EXEC, id, Some(sv.pid))
                        .await;
                }
                let started_at = crate::util::now_realtime_usec();
                let r = self.restart_longrun(id, unit, sv.pid).await;
                self.job_outcome(id, started_at, r)
            }
            Some(_) => {
                self.dyn_stop(id, unit).await;
                self.dyn_start(id, unit).await
            }
            None => self.dyn_start(id, unit).await,
        }
    }

    /// Stop units listed in Conflicts= before starting `id`, and those that
    /// list `id` in theirs (systemd's ConflictedBy=).
    pub(super) async fn stop_conflicts(&self, id: &str, unit: &Unit) {
        let mut names = unit.get_words("Unit", "Conflicts");
        names.extend(self.reverse(id, "Conflicts").into_iter().map(|(n, _)| n));
        for c in names {
            let (cid, cu) = self.load_unit(&c);
            if cid == id {
                continue;
            }
            let active = self.active_atoms().await;
            let st = self.unit_status(&cid, &active, &cu).await;
            if matches!(st.active, "active" | "activating" | "reloading") {
                eprintln!("initconvertd: stopping {cid} (conflicts with {id})");
                let r = if self.dynamic_kind(&cid).is_some() {
                    Box::pin(self.dyn_stop(&cid, &cu)).await
                } else {
                    Box::pin(self.do_stop(&cid, &cu)).await
                };
                if r != "done" {
                    eprintln!("initconvertd: start {id}: {cid} is still up ({r})");
                }
                // A stop like any other: PartOf=/BindsTo= units follow (the
                // GNOME session's logout is exactly this).
                if r == "done" {
                    Box::pin(self.propagate(
                        &cid,
                        "stop",
                        &mut std::collections::BTreeSet::from([cid.clone(), id.to_string()]),
                    ))
                    .await;
                }
            }
        }
    }
}

/// Whether the shutdown stops an on-demand longrun: see
/// stop_instances_at_shutdown(). One with an ExecStop= in any case.
fn stops_at_shutdown(unit: &Unit) -> bool {
    unit.get_bool("Unit", "DefaultDependencies", true)
        || unit
            .get_words("Unit", "Conflicts")
            .iter()
            .any(|c| c == "shutdown.target")
        || !unit.get_all("Service", "ExecStop").is_empty()
}

/// Split `ids` into groups whose units (by `closure`: a unit and its
/// dependents) don't overlap; the order of `ids` is kept within a group.
fn shutdown_groups(
    ids: Vec<String>,
    closure: impl Fn(&str) -> BTreeSet<String>,
) -> Vec<Vec<String>> {
    let mut groups: Vec<(BTreeSet<String>, Vec<String>)> = Vec::new();
    for id in ids {
        let mut units = closure(&id);
        let mut members = vec![id];
        // Every group this one touches joins it.
        let mut k = 0;
        while k < groups.len() {
            if groups[k].0.is_disjoint(&units) {
                k += 1;
            } else {
                let (u, m) = groups.remove(k);
                units.extend(u);
                members.splice(0..0, m);
            }
        }
        groups.push((units, members));
    }
    groups.into_iter().map(|(_, m)| m).collect()
}

#[cfg(test)]
mod shutdown_tests {
    use super::shutdown_groups;
    use std::collections::BTreeSet;

    fn closure(id: &str) -> BTreeSet<String> {
        // user-runtime-dir@UID is required by user@UID; a.service and
        // b.service share dep.service.
        let mut s = BTreeSet::from([id.to_string()]);
        if let Some(uid) = id.strip_prefix("user-runtime-dir@") {
            s.insert(format!("user@{uid}"));
        }
        if id == "a.service" || id == "b.service" {
            s.insert("dep.service".into());
        }
        s
    }

    #[test]
    fn users_stop_apart_and_shared_dependents_together() {
        let ids = [
            "user-runtime-dir@1000.service",
            "a.service",
            "user-runtime-dir@1001.service",
            "b.service",
        ]
        .map(String::from)
        .to_vec();
        let g = shutdown_groups(ids, closure);
        assert_eq!(
            g,
            vec![
                vec!["user-runtime-dir@1000.service".to_string()],
                vec!["user-runtime-dir@1001.service".to_string()],
                vec!["a.service".to_string(), "b.service".to_string()],
            ]
        );
    }
}
