//! Jobs: checking a start/stop/reload request, running it, and reporting its result.

use super::*;

/// Apply a Markers= assignment with systemd's syntax: "+m"/"-m" add or
/// remove single markers, a plain list replaces them all.
pub(super) fn apply_markers(
    mut cur: BTreeSet<String>,
    words: &[String],
) -> Result<BTreeSet<String>, String> {
    let relative = words.iter().any(|w| w.starts_with(['+', '-']));
    if relative && words.iter().any(|w| !w.starts_with(['+', '-'])) {
        return Err("Bad marker syntax.".into());
    }
    if !relative {
        cur.clear();
    }
    for w in words {
        let m = w.trim_start_matches(['+', '-']);
        if !matches!(m, "needs-reload" | "needs-restart") {
            return Err(format!("Unknown marker \"{m}\"."));
        }
        if w.starts_with('-') {
            cur.remove(m);
        } else {
            cur.insert(m.to_string());
        }
    }
    Ok(cur)
}

impl Daemon {
    pub(super) fn new_job(&self, unit: &str, jtype: &str) -> u32 {
        let id = self.next_job.fetch_add(1, Ordering::SeqCst) + 1;
        self.jobs.lock().unwrap().insert(
            id,
            Job {
                id,
                unit: unit.into(),
                jtype: jtype.into(),
                state: "waiting",
                canceled: false,
                irreversible: false,
            },
        );
        id
    }

    /// Validate a job request; returns the canonical unit id. `manual`: asked
    /// for by a client, so RefuseManualStart=/RefuseManualStop= apply.
    pub(super) async fn check_job(
        &self,
        name: &str,
        jtype: &str,
        allow_reload: bool,
        manual: bool,
    ) -> R<(String, Unit)> {
        let (id, unit) = self.load_unit(name);
        if jtype == "start" && shutdown_action(&id).is_some() {
            return Ok((id, unit));
        }
        match unit.load_state {
            LoadState::NotFound => return Err(err(E_NO_UNIT, format!("Unit {name} not found."))),
            LoadState::Masked => return Err(err(E_MASKED, format!("Unit {name} is masked."))),
            LoadState::BadSetting => {
                return Err(err(
                    E_LOAD_FAILED,
                    unit.load_error.clone().unwrap_or_default(),
                ))
            }
            LoadState::Loaded => {}
        }
        let starts = matches!(jtype, "start" | "restart" | "reload-or-restart");
        // rc.shutdown's `s6-rc change` holds the s6-rc lock until everything
        // is down, so a start would wait for it; a D-Bus caller (wireplumber
        // stopping in the user manager) then hung for the bus's 25 s
        // activation timeout and delayed the shutdown. systemd refuses here.
        if starts && self.cfg.shutting_down() {
            return Err(err(
                E_DESTRUCTIVE,
                format!(
                    "Transaction for {id}/{jtype} is destructive (the system is shutting down)."
                ),
            ));
        }
        // A try-restart too: a package update marks cups.socket beside
        // cups.service (work_history part 270); restarting the runner that
        // holds the socket is the socket's restart.
        let follows_service = starts || jtype == "try-restart";
        if follows_service && self.kind_of(&id).is_none() && !self.cfg.is_excluded(&id) {
            if let Some(svc) = socket_service(&id, &unit) {
                let refused = crate::acceptspec::refused(&unit).filter(|_| starts);
                if let Some(why) = refused {
                    if jtype == "start" || !self.close_refused(&svc).await {
                        return Err(err(
                            E_LOAD_FAILED,
                            format!("Unit {name} cannot be managed: {why}."),
                        ));
                    }
                    eprintln!("initconvertd: {id}: {why}; restarting {svc}");
                } else if starts {
                    // Sockets are bound by their service's runner: record
                    // this one so the runner binds it too, then start the
                    // service.
                    if let Err(e) = crate::socket::mark_requested(&self.cfg.run_dir, &id) {
                        eprintln!("initconvertd: {id}: {e}");
                    }
                    // Its service's runner binds it; a socket the database
                    // doesn't carry is read from here.
                    self.write_runtime_snapshot(&unit);
                }
                return Box::pin(self.check_job(&svc, jtype, allow_reload, manual)).await;
            }
        }
        if manual && starts && unit.get_bool("Unit", "RefuseManualStart", false) {
            return Err(err(
                E_ONLY_BY_DEP,
                format!("Operation refused, unit {name} may be requested by dependency only (it is configured to refuse manual start/stop)."),
            ));
        }
        if manual && jtype == "stop" && unit.get_bool("Unit", "RefuseManualStop", false) {
            return Err(err(E_ONLY_BY_DEP, format!("Operation refused, unit {name} may be requested by dependency only (it is configured to refuse manual start/stop).")));
        }
        if jtype == "reload" && !Self::can_reload(&unit) {
            return Err(err(
                E_NOT_APPLICABLE,
                format!("Job type reload is not applicable for unit {name}."),
            ));
        }
        // logrotate reloads rsyslog.service, rsyslog's update restarts it.
        match jtype {
            "reload" if self.is_syslog(&id) => {
                return match self.svstat(SYSLOG_SERVICE).await {
                    Some(sv) if sv.up => Ok((id, unit)),
                    _ => Err(err(E_INACTIVE, format!("Unit {name} is not active."))),
                }
            }
            "try-restart" if self.is_syslog(&id) => return Ok((id, unit)),
            _ => {}
        }
        // As systemd, a reload behind a queued or running start-type job is
        // accepted and runs after it (jobs on a unit are serialized);
        // unit_status() would say "activating" for that job and refuse.
        if jtype == "reload" {
            let behind_job = self
                .jobs
                .lock()
                .unwrap()
                .values()
                .any(|j| j.unit == id && j.jtype != "stop");
            let active = self.active_atoms().await;
            if !behind_job && self.unit_status(&id, &active, &unit).await.active != "active" {
                return Err(err(E_INACTIVE, format!("Unit {name} is not active.")));
            }
        }
        let transient = self.transient.lock().unwrap().contains_key(&id);
        let dynamic = self.dynamic_kind(&id).is_some() || self.can_be_dynamic(&id, &unit);
        if !transient && !dynamic && self.kind_of(&id).is_none() && jtype != "stop" {
            // Masked in the s6 set by the admin.
            if crate::install::set_rx(&self.cfg, &id) == Some("masked") {
                return Err(err(
                    E_MASKED,
                    format!(
                        "Unit {name} is masked in the s6 set ({}).",
                        self.cfg.set_name
                    ),
                ));
            }
            // New unit file since the last reload: translate it now (not for
            // bus activation, which any user can trigger).
            if allow_reload && !self.cfg.is_excluded(&id) {
                let _ = self.reload_db().await;
            }
            if self.kind_of(&id).is_none() && !self.can_be_dynamic(&id, &unit) {
                let why = if self.cfg.is_excluded(&id) {
                    "excluded by uinitconverter configuration".to_string()
                } else {
                    // What the last reload made of it (for a caller who may
                    // reload, the one just above). Not `gen plan`: any user
                    // can have a bus activation refused.
                    let report = self.cfg.state_dir.join("current/report.txt");
                    let report = std::fs::read_to_string(report).unwrap_or_default();
                    let entry = crate::genout::plan_entry(&report, &id);
                    not_managed_why(
                        entry.skipped.as_deref(),
                        entry.translated,
                        self.next_boot_db_differs(),
                    )
                };
                return Err(err(
                    E_LOAD_FAILED,
                    format!("Unit {name} cannot be managed: {why}."),
                ));
            }
        }
        Ok((id, unit))
    }

    /// A restart of a socket that must not be opened, and may be open from
    /// before: the fd store lets go of its service's sockets, whatever comes
    /// of the service's next start. True if a process has them too, so that
    /// the service must be restarted: it is up, or waits for activity.
    async fn close_refused(&self, svc: &str) -> bool {
        let (id, unit) = self.load_unit(svc);
        let store = self.cfg.run_dir.join("fdstore");
        self.stored
            .drop_keys(&store, &[&format!("{id}#sockets")])
            .await;
        let st = state::for_unit(&self.cfg.run_dir, &id);
        st.has(keys::SOCKET_WAIT) || self.is_up(&id, &unit).await
    }

    /// Whether `id` is the distribution's unit of the syslog daemon, which
    /// runs as the s6 service SYSLOG_SERVICE (JOURNAL=no).
    fn is_syslog(&self, id: &str) -> bool {
        id.ends_with(".service")
            && self.cfg.is_excluded(id)
            && self.cfg.mapped_dep(id) == Some(SYSLOG_SERVICE)
    }

    /// The two jobs that SYSLOG_SERVICE takes for is_syslog() units:
    /// `reload`, as logrotate's after it moved the log files (SIGHUP, which
    /// is ExecReload= of both daemons), and `try-restart`, as a package
    /// update's, for the daemon that SYSLOG= names. Every other job is
    /// refused or does nothing, and the unit itself stays inactive.
    async fn syslog_job(&self, id: &str, jtype: &str) -> Option<&'static str> {
        if !matches!(jtype, "reload" | "try-restart") || !self.is_syslog(id) {
            return None;
        }
        // `s6-svc -wr` would wait for one that isn't wanted up.
        let up = self.svstat(SYSLOG_SERVICE).await.is_some_and(|sv| sv.up);
        let args: &[&str] = match jtype {
            "reload" if up => &["-h"],
            "reload" => return Some("invalid"),
            _ if up && id == format!("{}.service", self.cfg.syslog) => {
                &["-wr", "-T", "10000", "-r"]
            }
            _ => return Some("done"),
        };
        let told = tokio::process::Command::new(crate::tools::path("s6-svc"))
            .args(args)
            .arg(self.scandir(SYSLOG_SERVICE))
            .status()
            .await;
        Some(match told {
            Ok(s) if s.success() => "done",
            _ => "failed",
        })
    }

    /// A job and its side effects on other units (see relations.rs).
    pub(super) async fn run_job(
        &self,
        id: &str,
        unit: &Unit,
        jtype: &str,
        mode: &str,
    ) -> &'static str {
        if let Some(r) = self.syslog_job(id, jtype).await {
            return r;
        }
        // As systemd, nothing for a unit that doesn't run, nor for the
        // units bound to it. For s6-rc it may be up: a skipped or failed
        // start is.
        if matches!(jtype, "try-restart" | "reload-or-try-restart") && !self.runs(id, unit).await {
            return "done";
        }
        // A restart's BindsTo= dependents that run now: systemd's restart
        // job adds a try-restart for each when the transaction is built, so
        // they come back after it even if they stopped meanwhile (wireplumber
        // exits when pipewire goes; left stopped, no sound reached a sink).
        let bound = if matches!(jtype, "restart" | "try-restart") {
            self.bound_up(id).await
        } else {
            Vec::new()
        };
        let r = self.run_job_once(id, unit, jtype, mode).await;
        if r == "done" {
            let mut seen = BTreeSet::from([id.to_string()]);
            for (did, du) in bound {
                if seen.insert(did.clone()) {
                    eprintln!("initconvertd: restart {did} (BindsTo={id})");
                    Box::pin(self.run_job_once(&did, &du, "restart", "replace")).await;
                }
            }
            self.propagate(id, jtype, &mut seen).await;
        }
        r
    }

    /// The running units with BindsTo= `id`.
    async fn bound_up(&self, id: &str) -> Vec<(String, Unit)> {
        let mut out = Vec::new();
        for (did, du) in self.reverse(id, "BindsTo") {
            // Not is_up(): a package update marks a service and the ones
            // bound to it, and a waiting try-restart isn't a running unit
            // (sssd's responders were started this way, and failed).
            if did != id && self.runs(&did, &du).await {
                out.push((did, du));
            }
        }
        out
    }

    /// The job on this unit alone.
    pub(super) async fn run_job_once(
        &self,
        id: &str,
        unit: &Unit,
        jtype: &str,
        mode: &str,
    ) -> &'static str {
        let transient = self.transient.lock().unwrap().contains_key(id);
        if transient {
            if jtype == "stop" {
                self.stop_transient(id).await;
            }
            return "done";
        }
        if jtype == "start" {
            if let Some(action) = shutdown_action(id) {
                let cmd = match action {
                    "poweroff" => self.cfg.poweroff_cmd.clone(),
                    "reboot" => self.cfg.reboot_cmd.clone(),
                    _ => self.cfg.halt_cmd.clone(),
                };
                eprintln!("initconvertd: {id} requested, running: {cmd}");
                let _ = tokio::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(cmd)
                    .spawn();
                return "done";
            }
        }
        // A running Accept=yes connection: not an s6 service, and it can't
        // be started again without its client.
        if self.connection(id).is_some() {
            return match jtype {
                "stop" => self.stop_connection(id, unit).await,
                "start" | "try-restart" | "reload-or-try-restart" => "done",
                _ => "failed",
            };
        }
        if self.dynamic_kind(id).is_some() || self.can_be_dynamic(id, unit) {
            // Not unit_status(): it reports this very job as "activating", so
            // try-restart would start an inactive instance (user@UID after
            // logout).
            let active = || async {
                match self.dynamic_kind(id) {
                    Some(Kind::Oneshot) => self
                        .dynamic
                        .lock()
                        .unwrap()
                        .get(id)
                        .map(|d| d.active)
                        .unwrap_or(false),
                    Some(_) => self.svstat(id).await.map(|s| s.up).unwrap_or(false),
                    None => false,
                }
            };
            return match jtype {
                // Without its dependencies, as systemd's
                // ignore-dependencies (and here ignore-requirements too).
                "start" if mode.starts_with("ignore-") => self.dyn_start_one(id, unit).await,
                "start" => self.dyn_start(id, unit).await,
                "stop" => {
                    let r = self.dyn_stop(id, unit).await;
                    if r != "done" {
                        return r;
                    }
                    if self.is_transient_file(unit) {
                        self.remove_transient_file(id).await;
                    }
                    self.emit(
                        MANAGER_PATH,
                        MANAGER_IFACE,
                        "UnitRemoved",
                        &(id.to_string(), op(unit_path(id))),
                    )
                    .await;
                    r
                }
                "restart" => self.dyn_restart(id, unit).await,
                "try-restart" => {
                    if active().await {
                        self.dyn_restart(id, unit).await
                    } else {
                        "done"
                    }
                }
                "reload" => self.reload_if_active(id, unit).await,
                // One that crashed may be up for s6, and still can't reload.
                _ if Self::can_reload(unit) => match self.is_active(id, unit).await {
                    true => self.do_reload(id).await,
                    false if jtype == "reload-or-restart" => self.dyn_start(id, unit).await,
                    false if active().await => self.dyn_restart(id, unit).await,
                    false => "done",
                },
                _ => {
                    if jtype == "reload-or-restart" || active().await {
                        self.dyn_restart(id, unit).await
                    } else {
                        "done"
                    }
                }
            };
        }
        match jtype {
            "start" => self.do_start(id, unit, mode == "isolate").await,
            "stop" => self.do_stop(id, unit).await,
            "restart" => self.do_restart(id, unit, false).await,
            "try-restart" => self.do_restart(id, unit, true).await,
            "reload" => self.reload_if_active(id, unit).await,
            // s6-rc has a service that crashed up as well: what counts is
            // whether it runs. Reloaded if so, otherwise started.
            "reload-or-restart" if Self::can_reload(unit) => match self.is_active(id, unit).await {
                true => self.do_reload(id).await,
                false => self.do_start(id, unit, false).await,
            },
            "reload-or-restart" => self.do_restart(id, unit, false).await,
            // Nothing for an inactive unit (run_job).
            "reload-or-try-restart" => {
                if Self::can_reload(unit) && self.is_active(id, unit).await {
                    self.do_reload(id).await
                } else {
                    self.do_restart(id, unit, true).await
                }
            }
            _ => "failed",
        }
    }

    /// A reload accepted behind another job: that job may have left the
    /// unit inactive (systemd's job result "invalid").
    pub(super) async fn reload_if_active(&self, id: &str, unit: &Unit) -> &'static str {
        let active = self.active_atoms().await;
        if !matches!(
            self.unit_status(id, &active, unit).await.active,
            "active" | "reloading"
        ) {
            return "invalid";
        }
        self.do_reload(id).await
    }

    pub(super) async fn finish_job(&self, job: u32, id: &str, result: &str) {
        self.jobs.lock().unwrap().remove(&job);
        self.forget_unit_state(id);
        self.emit(
            MANAGER_PATH,
            MANAGER_IFACE,
            "JobRemoved",
            &(job, op(job_path(job)), id.to_string(), result.to_string()),
        )
        .await;
        let (_, unit) = self.load_unit(id);
        let active = self.active_atoms().await;
        let st = self.shown_status(id, &active, &unit).await;
        let mut changed: HashMap<String, Value<'static>> = HashMap::new();
        changed.insert("ActiveState".into(), Value::from(st.active.to_string()));
        changed.insert("SubState".into(), Value::from(st.sub.to_string()));
        self.emit(
            &unit_path(id),
            PROPS_IFACE,
            "PropertiesChanged",
            &(UNIT_IFACE, changed, Vec::<String>::new()),
        )
        .await;
    }

    /// Run a registered job: wait for earlier jobs on the same unit, honour
    /// CancelJob while waiting, then emit JobRemoved.
    pub(super) async fn execute_job(
        &self,
        job: u32,
        id: &str,
        unit: &Unit,
        jtype: &str,
        mode: &str,
    ) -> &'static str {
        // A start while another start of the unit is pending merges into it,
        // as systemd merges jobs: it gets that one's result without running
        // again. GNOME's leader and two gnome-session-ctl started
        // gnome-session-shutdown.target within 50 ms; run three times, it
        // restarted the bus three times. Decided once the unit's lock is
        // ours: a start of it that finished since this job was made was
        // pending then (jobs run in lock order, which need not be the
        // order of their ids).
        let created = self.start_seq.load(std::sync::atomic::Ordering::SeqCst);
        let lock = self.unit_lock(id);
        let _guard = lock.lock().await;
        let merged_result = (jtype == "start")
            .then(|| {
                self.last_start
                    .lock()
                    .unwrap()
                    .get(id)
                    .filter(|(seq, _)| *seq > created)
                    .map(|(_, r)| *r)
            })
            .flatten();
        let canceled = {
            let mut jobs = self.jobs.lock().unwrap();
            match jobs.get_mut(&job) {
                Some(j) if !j.canceled => {
                    j.state = "running";
                    false
                }
                _ => true,
            }
        };
        // rc.shutdown stops everything: one that still waited would only
        // fail, but not the shutdown's own units.
        let too_late =
            jtype == "start" && self.cfg.shutting_down() && shutdown_action(id).is_none();
        let result = if canceled || too_late {
            "canceled"
        } else if let Some(r) = merged_result {
            r
        } else {
            held::holding(id, self.run_job(id, unit, jtype, mode)).await
        };
        // For starts that wait to merge into: one that came to an end. A job
        // that was canceled before it ran changed nothing; any other one
        // (a stop, a start that a stop ended) leaves nothing to merge into.
        if !canceled {
            let mut last = self.last_start.lock().unwrap();
            if jtype == "start" && result != "canceled" {
                let seq = self
                    .start_seq
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                last.insert(id.to_string(), (seq, result));
            } else {
                last.remove(id);
            }
        }
        self.finish_job(job, id, result).await;
        // Only a job made before that start ended merges into it.
        if !self.jobs.lock().unwrap().values().any(|j| j.unit == id) {
            self.last_start.lock().unwrap().remove(id);
        }
        drop(_guard);
        // After the job is gone, so a unit started by it counts too.
        self.stop_unneeded(0).await;
        result
    }

    /// Reply with the job path; if the caller is already gone, drop the job
    /// instead of leaving it registered forever.
    pub(super) async fn reply_job(&self, c: &Peer, msg: &Message, job: u32) -> R<()> {
        if let Err(e) = self.reply(c, msg, &(op(job_path(job)),)).await {
            self.jobs.lock().unwrap().remove(&job);
            return Err(e);
        }
        Ok(())
    }

    pub(super) async fn job_method(
        &self,
        c: &Peer,
        msg: &Message,
        name: &str,
        mode: &str,
        jtype: &str,
    ) -> R<()> {
        Self::valid_name(name)?;
        // UINITCONVERTER_LOG_JOBS=1: who asks for what (debugging a
        // session's logout).
        if std::env::var_os("UINITCONVERTER_LOG_JOBS").is_some() {
            let pid = self.caller_pid(c, msg).await.unwrap_or(0);
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            eprintln!(
                "initconvertd: job {jtype} {name} ({mode}) from PID {pid} {}",
                comm.trim()
            );
        }
        let (asked, unit) = self.load_unit(name);
        self.mac_unit(c, msg, &asked, access::job_access(jtype))
            .await?;
        self.require_unit(c, msg, &asked, jtype).await?;
        // A reload of its service doesn't close a socket that must not be
        // opened.
        let jtype = match jtype {
            "reload-or-restart" if crate::acceptspec::refused(&unit).is_some() => "restart",
            t => t,
        };
        let reload = self.not_in_database(&asked, &unit) && self.may_reload(c, msg).await;
        let (id, unit) = self.check_job(name, jtype, reload, true).await?;
        // A socket's job is its service's.
        if id != asked {
            self.mac_unit(c, msg, &id, access::job_access(jtype))
                .await?;
            self.require_unit(c, msg, &id, jtype).await?;
        }
        if mode == "flush" {
            self.may_flush(c, msg).await?;
        }
        check_isolate(&unit, jtype, mode)?;
        self.apply_job_mode(&id, jtype, mode)?;
        let job = self.new_job(&id, jtype);
        if mode == "replace-irreversibly" {
            if let Some(j) = self.jobs.lock().unwrap().get_mut(&job) {
                j.irreversible = true;
            }
        }
        self.reply_job(c, msg, job).await?;
        self.emit(
            MANAGER_PATH,
            MANAGER_IFACE,
            "JobNew",
            &(job, op(job_path(job)), id.clone()),
        )
        .await;
        self.execute_job(job, &id, &unit, jtype, mode).await;
        Ok(())
    }

    /// Whether the unit file (its service's, for a socket) is newer than the
    /// database, so that a job needs a reload first (check_job).
    fn not_in_database(&self, id: &str, unit: &Unit) -> bool {
        match socket_service(id, unit) {
            Some(svc) => {
                let (id, unit) = self.load_unit(&svc);
                self.kind_of(&id).is_none() && !self.can_be_dynamic(&id, &unit)
            }
            None => self.kind_of(id).is_none() && !self.can_be_dynamic(id, unit),
        }
    }

    /// Whether a job of this caller may reload the database: with the
    /// permission that Reload needs. Not dbus-broker's launcher, which any
    /// user has start a service (dbus-daemon's requests are signals, see
    /// handle_activation).
    async fn may_reload(&self, c: &Peer, msg: &Message) -> bool {
        let Some(pid) = self.caller_pid(c, msg).await else {
            return false;
        };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        // The kernel keeps 15 characters.
        !matches!(comm.trim_end(), "" | "dbus-broker-lau")
            && self.mac_check(c, msg, None, "reload").await.is_ok()
            && self
                .authorize(c, msg, "org.freedesktop.systemd1.reload-daemon")
                .await
                .is_ok()
    }

    /// The flush mode cancels other units' jobs: what CancelJob needs.
    async fn may_flush(&self, c: &Peer, msg: &Message) -> R<()> {
        let units: BTreeSet<String> = {
            let jobs = self.jobs.lock().unwrap();
            jobs.values().map(|j| j.unit.clone()).collect()
        };
        for u in units {
            self.mac_unit(c, msg, &u, "stop").await?;
        }
        self.require_privileged(c, msg).await
    }

    /// Like systemd's: try-restart the units marked needs-restart, reload the
    /// active ones marked only needs-reload, and clear the markers. Package
    /// updates restart their services this way (systemd-update-helper).
    pub(super) async fn enqueue_marked(&self, c: &Peer, msg: &Message) -> R<()> {
        self.mac_check(c, msg, None, "start").await?;
        self.require_privileged(c, msg).await?;
        let marked = std::mem::take(&mut *self.markers.lock().unwrap());
        let mut checked: Vec<(String, Unit, &str)> = Vec::new();
        for (name, m) in marked {
            let jtype = if m.contains("needs-restart") {
                "try-restart"
            } else {
                "reload"
            };
            // As systemd: a unit the caller may not act on is skipped.
            if let Err(e) = self
                .mac_unit(c, msg, &name, access::job_access(jtype))
                .await
            {
                eprintln!(
                    "initconvertd: {name}: failed to enqueue marked job: {}",
                    e.msg
                );
                continue;
            }
            match self.check_job(&name, jtype, true, false).await {
                // A runner-bound socket comes back as its service, which
                // may be marked too: one job per unit, a restart over a
                // reload (it reloads the configuration as well).
                Ok((id, unit)) => match checked.iter_mut().find(|(i, ..)| *i == id) {
                    Some(dup) => {
                        if jtype == "try-restart" {
                            dup.2 = jtype;
                        }
                    }
                    None => checked.push((id, unit, jtype)),
                },
                // A reload of an inactive unit is a no-op for systemd too.
                Err(e) if e.name == E_INACTIVE => {}
                Err(e) => eprintln!("initconvertd: marked {name}: {}", e.msg),
            }
        }
        let queued: Vec<_> = checked
            .into_iter()
            .map(|(id, unit, jtype)| (self.new_job(&id, jtype), id, unit, jtype))
            .collect();
        let paths: Vec<ObjectPath<'static>> =
            queued.iter().map(|(job, ..)| op(job_path(*job))).collect();
        if let Err(e) = self.reply(c, msg, &(paths,)).await {
            let mut jobs = self.jobs.lock().unwrap();
            for (job, ..) in &queued {
                jobs.remove(job);
            }
            return Err(e);
        }
        for (job, id, ..) in &queued {
            self.emit(
                MANAGER_PATH,
                MANAGER_IFACE,
                "JobNew",
                &(*job, op(job_path(*job)), id.clone()),
            )
            .await;
        }
        // In After=/Before= order, as systemd's one transaction runs them:
        // tuned-ppd (After=tuned.service, Type=dbus) restarted beside tuned
        // found no TuneD on the bus and failed (work_history part 269).
        let units: Vec<&Unit> = queued.iter().map(|(_, _, unit, _)| unit).collect();
        for wave in order_waves(&units) {
            futures_util::future::join_all(wave.into_iter().map(|i| {
                let (job, id, unit, jtype) = &queued[i];
                self.execute_job(*job, id, unit, jtype, "fail")
            }))
            .await;
        }
        Ok(())
    }

    /// Queued jobs can be cancelled; running ones finish (s6-rc transitions
    /// cannot be interrupted safely).
    /// The job mode against the jobs already queued, as systemd's
    /// transaction (jobs here run one after another per unit, so only
    /// waiting jobs can be cancelled). A job conflicts with another on the
    /// same unit when one stops and the other starts, restarts or reloads.
    /// - replace (and isolate, ignore-*): conflicting waiting jobs are
    ///   cancelled;
    /// - fail: any conflicting job, waiting or running, fails the request;
    /// - replace-irreversibly: as replace, and the job itself can't be
    ///   replaced (an irreversible conflicting job fails any request);
    /// - flush: every waiting job, of any unit, is cancelled.
    /// ignore-dependencies and ignore-requirements start the unit alone
    /// (run_job_once).
    pub(super) fn apply_job_mode(&self, id: &str, jtype: &str, mode: &str) -> R<()> {
        if !JOB_MODES.contains(&mode) {
            return Err(err(E_INVALID_ARGS, format!("Job mode {mode} invalid.")));
        }
        let stops = |t: &str| t == "stop";
        let mut jobs = self.jobs.lock().unwrap();
        let conflicting: Vec<u32> = jobs
            .values()
            .filter(|j| j.unit == id && !j.canceled && stops(&j.jtype) != stops(jtype))
            .map(|j| j.id)
            .collect();
        let destructive = |j: &Job| {
            err(
                E_DESTRUCTIVE,
                format!(
                    "Transaction for {id}/{jtype} is destructive ({id} has '{}' job queued, but '{jtype}' is included in transaction).",
                    j.jtype
                ),
            )
        };
        for c in &conflicting {
            let j = &jobs[c];
            if j.irreversible || mode == "fail" {
                return Err(destructive(j));
            }
        }
        if mode == "flush" {
            for j in jobs.values_mut() {
                if j.state == "waiting" && !j.irreversible {
                    j.canceled = true;
                }
            }
        }
        for c in conflicting {
            if let Some(j) = jobs.get_mut(&c) {
                if j.state == "waiting" {
                    j.canceled = true;
                }
            }
        }
        Ok(())
    }

    pub(super) fn cancel_job(&self, id: u32) -> R<()> {
        let mut jobs = self.jobs.lock().unwrap();
        match jobs.get_mut(&id) {
            None => Err(err(E_NO_JOB, format!("Job {id} does not exist."))),
            Some(j) if j.state == "waiting" => {
                j.canceled = true;
                Ok(())
            }
            Some(_) => Err(err(
                E_NOT_SUPPORTED,
                "Job is already running and cannot be cancelled",
            )),
        }
    }
}

/// Why a unit with a unit file has no s6 service in the running database.
/// `skipped`: gen's reason, at the last reload, for not translating it;
/// `planned`: gen translated it then; `held_back`: the boot database isn't the running one (a
/// reload that would restart running services is installed for the next
/// boot only, work_history part 238; or this boot runs
/// `uinitconverter.db=previous`).
pub(super) fn not_managed_why(skipped: Option<&str>, planned: bool, held_back: bool) -> String {
    match (skipped, planned, held_back) {
        (Some(why), _, _) => why.to_string(),
        (None, true, true) => "it is only in the s6 database for the next boot; the running \
             system keeps an older one until then (a reload that would restart running \
             services is not applied live)"
            .to_string(),
        (None, true, false) => {
            "it is not in the running s6 database yet (run systemctl daemon-reload)".to_string()
        }
        (None, false, _) => "the last reload didn't translate it to s6-rc (run systemctl \
             daemon-reload if its unit file is newer)"
            .to_string(),
    }
}

impl Daemon {
    /// Whether the boot database is another one than the running one.
    fn next_boot_db_differs(&self) -> bool {
        let live = std::fs::canonicalize(self.cfg.live_dir.join("compiled"));
        let boot = std::fs::canonicalize(self.cfg.boot_db());
        matches!((live, boot), (Ok(l), Ok(b)) if l != b)
    }
}

/// The isolate mode's two refusals, as systemd's manager_add_job(): only a
/// start, and only of a unit with AllowIsolate=yes (systemctl isolate's
/// targets: multi-user, graphical, rescue, emergency, ...).
pub(super) fn check_isolate(unit: &Unit, jtype: &str, mode: &str) -> R<()> {
    if mode != "isolate" {
        return Ok(());
    }
    if jtype != "start" {
        return Err(err(E_INVALID_ARGS, "Isolate is only valid for start."));
    }
    if !unit.get_bool("Unit", "AllowIsolate", false) {
        return Err(err(
            E_NO_ISOLATION,
            "Operation refused, unit may not be isolated.",
        ));
    }
    Ok(())
}

/// systemd's job modes (JOB_MODE_*).
pub(super) const JOB_MODES: &[&str] = &[
    "replace",
    "fail",
    "isolate",
    "replace-irreversibly",
    "flush",
    "ignore-dependencies",
    "ignore-requirements",
];

/// `units` as waves by their After=/Before= among themselves: each wave
/// runs after the ones before it, its units side by side. Units in an
/// ordering cycle go together into the last wave.
pub(super) fn order_waves(units: &[&Unit]) -> Vec<Vec<usize>> {
    let names: Vec<BTreeSet<String>> = units
        .iter()
        .map(|u| {
            let mut n: BTreeSet<String> = u.names.iter().cloned().collect();
            n.insert(u.id.clone());
            n
        })
        .collect();
    let refers =
        |i: usize, key: &str, j: usize| units[i].deps(key).iter().any(|d| names[j].contains(d));
    // before[j]: the units that must finish before j.
    let n = units.len();
    let before: Vec<BTreeSet<usize>> = (0..n)
        .map(|j| {
            (0..n)
                .filter(|&i| i != j && (refers(j, "After", i) || refers(i, "Before", j)))
                .collect()
        })
        .collect();
    let mut done = BTreeSet::new();
    let mut waves = Vec::new();
    while done.len() < n {
        let wave: Vec<usize> = (0..n)
            .filter(|j| !done.contains(j) && before[*j].is_subset(&done))
            .collect();
        if wave.is_empty() {
            waves.push((0..n).filter(|j| !done.contains(j)).collect());
            break;
        }
        done.extend(wave.iter().copied());
        waves.push(wave);
    }
    waves
}

#[cfg(test)]
mod tests {
    use super::{check_isolate, not_managed_why, order_waves};
    use uinitconverter_base::loader::{LoadState, Unit};
    use uinitconverter_base::unit::UnitFile;

    fn unit(text: &str) -> Unit {
        let mut file = UnitFile::default();
        file.parse_str(text);
        Unit {
            id: "t.target".into(),
            names: vec!["t.target".into()],
            fragment: None,
            dropins: Vec::new(),
            load_state: LoadState::Loaded,
            load_error: None,
            file,
        }
    }

    fn named(id: &str, text: &str) -> Unit {
        Unit {
            id: id.into(),
            names: vec![id.into()],
            ..unit(text)
        }
    }

    /// A package update's marked restarts (systemd-update-helper's
    /// enqueue-marked) run in After=/Before= order: tuned-ppd after tuned.
    #[test]
    fn marked_jobs_run_in_order() {
        let ppd = named(
            "tuned-ppd.service",
            "[Unit]\nRequires=tuned.service\nAfter=tuned.service\n",
        );
        let tuned = named("tuned.service", "[Unit]\nAfter=dbus.service\n");
        let other = named("cups.service", "[Unit]\nDescription=x\n");
        assert_eq!(
            order_waves(&[&ppd, &tuned, &other]),
            vec![vec![1, 2], vec![0]]
        );
        // Before= on the other side orders the same way.
        let a = named("a.service", "[Unit]\nBefore=b.service\n");
        let b = named("b.service", "[Unit]\nDescription=x\n");
        assert_eq!(order_waves(&[&b, &a]), vec![vec![1], vec![0]]);
        // A cycle doesn't hang: its units go together last.
        let c = named("c.service", "[Unit]\nAfter=d.service\n");
        let d = named("d.service", "[Unit]\nAfter=c.service\n");
        assert_eq!(order_waves(&[&c, &d, &b]), vec![vec![2], vec![0, 1]]);
        assert!(order_waves(&[]).is_empty());
    }

    /// systemd's two refusals for the isolate mode; other modes pass.
    #[test]
    fn isolate_needs_allow_isolate_and_a_start() {
        let allowed = unit("[Unit]\nAllowIsolate=yes\n");
        let plain = unit("[Unit]\nDescription=x\n");
        assert!(check_isolate(&allowed, "start", "isolate").is_ok());
        assert!(check_isolate(&plain, "start", "replace").is_ok());
        let e = check_isolate(&plain, "start", "isolate").err().unwrap();
        assert_eq!(e.name, super::E_NO_ISOLATION);
        let e = check_isolate(&allowed, "stop", "isolate").err().unwrap();
        assert_eq!(e.name, super::E_INVALID_ARGS);
    }

    /// gen's own reason first; a translated unit missing from the running
    /// database is either waiting for the next boot or for a reload.
    #[test]
    fn why_a_unit_is_not_managed() {
        assert_eq!(
            not_managed_why(Some("no ExecStart="), true, true),
            "no ExecStart="
        );
        assert!(not_managed_why(None, true, true).contains("next boot"));
        assert!(not_managed_why(None, true, false).contains("daemon-reload"));
        for held_back in [true, false] {
            assert!(not_managed_why(None, false, held_back).contains("the last reload didn't"));
        }
    }
}
