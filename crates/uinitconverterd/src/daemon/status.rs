//! Unit states: which atoms are up (s6-rc's live state) and what a unit's
//! ActiveState=, SubState= and Result= are.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::Daemon;
use crate::index::Kind;
use crate::loader::Unit;
use crate::state::{self, keys};
use crate::tools;
use crate::util;

#[derive(Debug, Clone)]
pub struct Status {
    pub active: &'static str,
    pub sub: &'static str,
    pub main_pid: u32,
    pub result: String,
    pub condition_ok: bool,
}

impl Daemon {
    /// None if s6-rc-db couldn't run or failed: not the same as an empty list,
    /// and not to be kept.
    async fn s6rc_db(&self, args: [&str; 2]) -> Option<Vec<String>> {
        let out = Command::new(tools::path("s6-rc-db"))
            .arg("-l")
            .arg(&self.cfg.live_dir)
            .args(args)
            .output()
            .await
            .ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
    }

    /// Atom names in the order of the live `state` file, cached per compiled db.
    pub(super) async fn atom_order(&self) -> Vec<String> {
        let db = std::fs::canonicalize(self.cfg.live_dir.join("compiled")).unwrap_or_default();
        if let Some((cached_db, order)) = self.s6.atom_order.lock().unwrap().as_ref() {
            if *cached_db == db {
                return order.clone();
            }
        }
        let (Some(longruns), Some(oneshots), Some(all)) = (
            self.s6rc_db(["list", "longruns"]).await,
            self.s6rc_db(["list", "oneshots"]).await,
            self.s6rc_db(["list", "all"]).await,
        ) else {
            return Vec::new();
        };
        let atomic: BTreeSet<String> = longruns.into_iter().chain(oneshots).collect();
        // s6-rc-db lists services in descending index order.
        let mut order: Vec<String> = all.into_iter().filter(|n| atomic.contains(n)).collect();
        order.reverse();
        *self.s6.atom_order.lock().unwrap() = Some((db, order.clone()));
        order
    }

    fn active_from_state_file(&self, order: &[String]) -> Option<BTreeSet<String>> {
        let bytes = std::fs::read(self.cfg.live_dir.join("state")).ok()?;
        (bytes.len() == order.len() && !order.is_empty()).then(|| {
            order
                .iter()
                .zip(bytes.iter())
                .filter(|(_, b)| *b & 1 != 0)
                .map(|(n, _)| n.clone())
                .collect()
        })
    }

    /// Active atoms. Read from the live state file so queries never contend
    /// for the s6-rc lock while a job runs; that layout is not documented, so
    /// it is checked against `s6-rc -a list` for every database, and if they
    /// disagree twice in a row the slower `s6-rc -a list` is used instead.
    /// Atoms that are up: s6-rc's view plus the longruns started beside an
    /// s6-rc change that s6-rc has not been told about yet.
    pub(super) async fn active_atoms(&self) -> BTreeSet<String> {
        let mut active = self.active_atoms_live().await;
        active.extend(self.s6.beside.lock().unwrap().iter().cloned());
        active
    }

    pub(super) async fn active_atoms_live(&self) -> BTreeSet<String> {
        let order = self.atom_order().await;
        let from_file = self.active_from_state_file(&order);
        let (trusted, last) = *self.s6.state_reader.lock().unwrap();
        match trusted {
            Some(true) => {
                if let Some(f) = from_file {
                    return f;
                }
            }
            Some(false) => {}
            None => {
                let due = last
                    .map(|t| t.elapsed() > Duration::from_secs(5))
                    .unwrap_or(true);
                if due {
                    self.s6.state_reader.lock().unwrap().1 = Some(Instant::now());
                    if let (Some(f), Some(r)) = (&from_file, self.active_atoms_s6rc().await) {
                        let mut agree = *f == r;
                        if !agree {
                            // A transition may have happened in between: look again.
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            let f2 = self.active_from_state_file(&order);
                            agree = match (f2, self.active_atoms_s6rc().await) {
                                (Some(a), Some(b)) => a == b,
                                _ => true,
                            };
                        }
                        if !agree {
                            eprintln!("initconvertd: the s6-rc state file layout is not what uinitconverter expects; using `s6-rc -a list` (slower)");
                        }
                        self.s6.state_reader.lock().unwrap().0 = Some(agree);
                        return r;
                    }
                }
                if let Some(f) = from_file {
                    return f;
                }
            }
        }
        for _ in 0..30 {
            if let Some(r) = self.active_atoms_s6rc().await {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        from_file.unwrap_or_default()
    }

    pub(super) async fn active_atoms_s6rc(&self) -> Option<BTreeSet<String>> {
        let out = Command::new(tools::path("s6-rc"))
            .arg("-l")
            .arg(&self.cfg.live_dir)
            .args(["-a", "list"])
            .output()
            .await
            .ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
    }

    /// Startup: run the state-file check once.
    pub(super) async fn verify_state_reader(&self) {
        let _ = self.active_atoms().await;
    }

    /// Atoms contained in a bundle (flattened by s6-rc-db); None if unknown.
    pub(super) async fn bundle_atoms(&self, bundle: &str) -> Option<Vec<String>> {
        if let Some(v) = self.s6.bundle_cache.lock().unwrap().get(bundle) {
            return Some(v.clone());
        }
        // Not a bundle: s6-rc-db says so by failing, each time.
        let v = self.s6rc_db(["contents", bundle]).await?;
        self.s6
            .bundle_cache
            .lock()
            .unwrap()
            .insert(bundle.to_string(), v.clone());
        Some(v)
    }

    /// The database's units with IgnoreOnIsolate=yes that are up now, which
    /// an isolate leaves alone (systemd: rpc-statd.service, ...).
    pub(super) async fn ignored_on_isolate(&self) -> Vec<String> {
        let ids: Vec<String> = self.index.read().unwrap().units.keys().cloned().collect();
        let mut out = Vec::new();
        for n in ids {
            let (id, unit) = self.load_unit(&n);
            if self.kind_of(&id).is_none()
                || !unit.get_bool("Unit", "IgnoreOnIsolate", false)
                || out.contains(&id)
            {
                continue;
            }
            if self.is_up(&id, &unit).await {
                out.push(id);
            }
        }
        out
    }

    pub(super) fn kind_of(&self, id: &str) -> Option<Kind> {
        self.index.read().unwrap().units.get(id).map(|(k, _)| *k)
    }

    /// Runtime status of a unit, combining s6-rc state, s6-svstat and the
    /// runner's state files. A unit with a job is `activating` or
    /// `deactivating`, also while the job still waits.
    pub(super) async fn unit_status(
        &self,
        id: &str,
        active: &BTreeSet<String>,
        unit: &Unit,
    ) -> Status {
        self.status_with(id, active, unit, true).await
    }

    /// Whether a try-restart of the unit does something: it runs, whatever
    /// jobs wait for it, or a job is starting it.
    pub(super) async fn runs(&self, id: &str, unit: &Unit) -> bool {
        let starting = self.jobs.lock().unwrap().values().any(|j| {
            j.unit == id && matches!(j.jtype.as_str(), "start" | "restart" | "reload-or-restart")
        });
        if starting {
            return true;
        }
        let active = self.active_atoms().await;
        matches!(
            self.status_with(id, &active, unit, false).await.active,
            "active" | "activating" | "reloading"
        )
    }

    async fn status_with(
        &self,
        id: &str,
        active: &BTreeSet<String>,
        unit: &Unit,
        jobs: bool,
    ) -> Status {
        let st = state::for_unit(&self.cfg.run_dir, id);
        let result = st
            .get(keys::RESULT)
            .unwrap_or_else(|| state::result::SUCCESS.into());
        let failed_result = state::result::is_failure(&result);
        let condition_ok = !st.has(keys::CONDITION_FAILED);
        // Soft failures: reported to s6-rc as "up", but failed or never run.
        let dep_failed = st.has(keys::DEPENDENCY_FAILED) || st.has(keys::PARKED);
        let start_failed = st.has(keys::START_FAILED);
        let failed_now =
            failed_result && st.get_u64(keys::INACTIVE_ENTER) >= st.get_u64(keys::INACTIVE_EXIT);
        let result = if start_failed && !failed_result {
            "exit-code".to_string()
        } else {
            result
        };
        let mut s = Status {
            active: "inactive",
            sub: "dead",
            main_pid: 0,
            result: result.clone(),
            condition_ok,
        };

        if let Some(scope) = self.transient.lock().unwrap().get(id) {
            let populated = scope.kind == "slice" || !util::cgroup_pids(&scope.cgroup).is_empty();
            s.active = if populated { "active" } else { "inactive" };
            s.sub = if populated { "running" } else { "dead" };
            return s;
        }

        if let Some(job) = self
            .jobs
            .lock()
            .unwrap()
            .values()
            .find(|j| jobs && j.unit == id)
        {
            match job.jtype.as_str() {
                "stop" => (s.active, s.sub) = ("deactivating", "stop"),
                "reload" => {}
                _ => (s.active, s.sub) = ("activating", "start"),
            }
            if job.jtype != "reload" {
                return s;
            }
        }

        if self.connection(id).is_some() {
            self.connection_status(id, &mut s);
            return s;
        }

        if let Some(kind) = self.dynamic_kind(id) {
            if kind == Kind::Oneshot {
                let up = self
                    .dynamic
                    .lock()
                    .unwrap()
                    .get(id)
                    .map(|d| d.active)
                    .unwrap_or(false);
                if up {
                    (s.active, s.sub) = ("active", "exited");
                } else if failed_result {
                    (s.active, s.sub) = ("failed", "failed");
                }
                return s;
            }
            let Some(sv) = self.svstat_cached(id).await else {
                return s;
            };
            // As for the database's longruns: a skipped start stays up for s6.
            if !condition_ok || dep_failed || st.has(keys::SOCKET_WAIT) {
                return s;
            }
            if start_failed {
                (s.active, s.sub) = ("failed", "failed");
                return s;
            }
            if sv.up && (id.ends_with(".timer") || id.ends_with(".path")) {
                s.active = "active";
                s.sub = if st.has(crate::timer::ELAPSED) {
                    "elapsed"
                } else {
                    "waiting"
                };
                return s;
            }
            if sv.up {
                s.main_pid = st.process(keys::MAIN_PID).unwrap_or(sv.pid);
                (s.active, s.sub) = if sv.ready {
                    ("active", "running")
                } else {
                    ("activating", "start")
                };
            } else if sv.wanted_up {
                (s.active, s.sub) = ("activating", "auto-restart");
            } else if failed_result {
                (s.active, s.sub) = ("failed", "failed");
            }
            return s;
        }

        match self.kind_of(id) {
            None => {
                if failed_result && st.has(keys::INACTIVE_ENTER) {
                    (s.active, s.sub) = ("failed", "failed");
                }
            }
            Some(Kind::Bundle) if self.stopped_targets.lock().unwrap().contains(id) => {}
            Some(Kind::Bundle) => {
                let atoms = self.bundle_atoms(id).await.unwrap_or_default();
                let up = if atoms.is_empty() {
                    self.started_targets.lock().unwrap().contains(id) || self.default_active(active)
                } else {
                    atoms.iter().any(|a| active.contains(a))
                };
                if up {
                    (s.active, s.sub) = ("active", "active");
                }
            }
            Some(Kind::Oneshot) if matches!(unit.utype(), "mount" | "swap") => {
                let up = if unit.utype() == "mount" {
                    crate::mountunit::is_mounted(&crate::mountunit::where_of(unit))
                } else {
                    unit.get("Swap", "What")
                        .map(|w| crate::mountunit::swap_active(&w))
                        .unwrap_or(false)
                };
                if up {
                    (s.active, s.sub) = (
                        "active",
                        if unit.utype() == "mount" {
                            "mounted"
                        } else {
                            "active"
                        },
                    );
                } else if failed_result {
                    (s.active, s.sub) = ("failed", "failed");
                }
            }
            Some(Kind::Oneshot) => {
                let remain = unit.get_bool("Service", "RemainAfterExit", false);
                if dep_failed {
                    // never ran: inactive (systemd's "dependency" result)
                } else if failed_now {
                    (s.active, s.sub) = ("failed", "failed");
                } else if active.contains(id) && remain && condition_ok {
                    (s.active, s.sub) = ("active", "exited");
                }
            }
            Some(Kind::Longrun) if id.ends_with(".timer") || id.ends_with(".path") => {
                if !active.contains(id)
                    || !self.svstat_cached(id).await.map(|s| s.up).unwrap_or(false)
                {
                    return s;
                }
                s.active = "active";
                s.sub = if st.has(crate::timer::ELAPSED) {
                    "elapsed"
                } else {
                    let target = self.index.read().unwrap().triggers.get(id).cloned();
                    let running = match target {
                        Some(t) => {
                            let (_, tu) = self.load_unit(&t);
                            let ts = Box::pin(self.unit_status(&t, active, &tu)).await;
                            matches!(ts.active, "active" | "activating" | "reloading")
                        }
                        None => false,
                    };
                    if running {
                        "running"
                    } else {
                        "waiting"
                    }
                };
            }
            Some(Kind::Longrun) => {
                if !active.contains(id) {
                    if failed_result && st.has(keys::INACTIVE_ENTER) {
                        (s.active, s.sub) = ("failed", "failed");
                    }
                    return s;
                }
                let Some(sv) = self.svstat_cached(id).await else {
                    return s;
                };
                // Waiting for socket activity: the service itself is not running.
                if !condition_ok || dep_failed || st.has(keys::SOCKET_WAIT) {
                    return s;
                }
                if start_failed {
                    (s.active, s.sub) = ("failed", "failed");
                    return s;
                }
                if sv.up {
                    s.main_pid = st.process(keys::MAIN_PID).unwrap_or(sv.pid);
                    if sv.ready {
                        let reloading = self
                            .jobs
                            .lock()
                            .unwrap()
                            .values()
                            .any(|j| j.unit == id && j.jtype == "reload");
                        (s.active, s.sub) = if reloading {
                            ("reloading", "reload")
                        } else {
                            ("active", "running")
                        };
                    } else {
                        (s.active, s.sub) = ("activating", "start");
                    }
                } else if sv.wanted_up {
                    (s.active, s.sub) = ("activating", "auto-restart");
                } else if failed_result {
                    (s.active, s.sub) = ("failed", "failed");
                }
                // Accept=yes: s6-ipcserverd is the socket, not a main process.
                if id.ends_with(".socket") && s.sub == "running" {
                    (s.sub, s.main_pid) = ("listening", 0);
                }
            }
        }
        s
    }

    /// Whether an s6-rc change, not a job on the unit, is starting it: the
    /// boot's, or one that starts it as a dependency. s6-rc has it down
    /// until it is ready.
    pub(super) async fn started_by_change(&self, id: &str, active: &BTreeSet<String>) -> bool {
        if active.contains(id) {
            return false;
        }
        let starting = match self.kind_of(id) {
            // The runner's word, which one that was killed leaves behind:
            // hence only while a change runs.
            Some(Kind::Oneshot) => {
                let st = state::for_unit(&self.cfg.run_dir, id);
                st.get(keys::RESULT).as_deref() == Some(state::result::RUNNING)
            }
            Some(Kind::Longrun) => self.svstat_cached(id).await.is_some_and(|sv| sv.wanted_up),
            _ => false,
        };
        starting && self.s6rc_lock_held()
    }

    /// unit_status() as the bus shows it: also `activating` for a unit that
    /// started_by_change(). What the daemon decides itself goes by
    /// unit_status(): Conflicts= and PartOf= leave such a start alone.
    pub(super) async fn shown_status(
        &self,
        id: &str,
        active: &BTreeSet<String>,
        unit: &Unit,
    ) -> Status {
        let mut s = self.unit_status(id, active, unit).await;
        if s.active != "inactive" || !self.started_by_change(id, active).await {
            return s;
        }
        if self.kind_of(id) == Some(Kind::Oneshot) {
            (s.active, s.sub) = ("activating", "start");
            return s;
        }
        // As if s6-rc had it up already: skipped, waiting for its socket,
        // starting or ready.
        let mut with = active.clone();
        with.insert(id.to_string());
        self.unit_status(id, &with, unit).await
    }

    fn default_active(&self, active: &BTreeSet<String>) -> bool {
        !active.is_empty()
    }
}
