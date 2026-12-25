//! org.freedesktop.systemd1.Unit's properties.

use super::*;

impl Daemon {
    pub(super) fn unit_iface(&self, id: &str, unit: &Unit, status: &Status) -> Props {
        let st = state::for_unit(&self.cfg.run_dir, id);
        let mut p = Props::new();
        let words = |k: &str| strv(unit.get_words("Unit", k));
        p.insert("Id".into(), s(id));
        let mut names = unit.names.clone();
        if names.is_empty() {
            names.push(id.to_string());
        }
        p.insert("Names".into(), strv(names));
        p.insert("Following".into(), s(""));
        for k in [
            "Requires",
            "Requisite",
            "Wants",
            "BindsTo",
            "PartOf",
            "Upholds",
            "Conflicts",
            "Before",
            "After",
            "OnSuccess",
            "OnFailure",
            "PropagatesReloadTo",
            "ReloadPropagatedFrom",
            "PropagatesStopTo",
            "StopPropagatedFrom",
            "JoinsNamespaceOf",
            "RequiresMountsFor",
        ] {
            p.insert(k.into(), words(k));
        }
        // As systemd's: the .wants/, .requires/ and .upholds/ entries too
        // (pipewire.service Wants=wireplumber.service from
        // /etc/systemd/user/pipewire.service.wants/).
        for (k, dir) in [
            ("Wants", "wants"),
            ("Requires", "requires"),
            ("Upholds", "upholds"),
        ] {
            let mut v = unit.get_words("Unit", k);
            for d in self.dir_deps(unit, dir) {
                if !v.contains(&d) {
                    v.push(d);
                }
            }
            p.insert(k.into(), strv(v));
        }
        for k in [
            "RequiredBy",
            "RequisiteOf",
            "WantedBy",
            "BoundBy",
            "UpheldBy",
            "ConsistsOf",
            "ConflictedBy",
            "OnSuccessOf",
            "OnFailureOf",
        ] {
            p.insert(k.into(), strv(Vec::new()));
        }
        let (triggers, triggered_by) = {
            let idx = self.index.read().unwrap();
            let t: Vec<String> = idx.triggers.get(id).cloned().into_iter().collect();
            let by: Vec<String> = idx
                .triggers
                .iter()
                .filter(|(_, u)| *u == id)
                .map(|(t, _)| t.clone())
                .collect();
            (t, by)
        };
        p.insert("Triggers".into(), strv(triggers));
        p.insert("TriggeredBy".into(), strv(triggered_by));
        p.insert("Documentation".into(), words("Documentation"));
        p.insert("Description".into(), s(unit.description()));
        p.insert("AccessSELinuxContext".into(), s(""));
        p.insert("LoadState".into(), s(unit.load_state.as_str()));
        p.insert("ActiveState".into(), s(status.active));
        p.insert("FreezerState".into(), s("running"));
        p.insert("SubState".into(), s(status.sub));
        p.insert(
            "FragmentPath".into(),
            s(unit
                .fragment
                .as_ref()
                .map(|f| f.display().to_string())
                .unwrap_or_default()),
        );
        p.insert(
            "SourcePath".into(),
            s(unit.get("Unit", "SourcePath").unwrap_or_default()),
        );
        p.insert(
            "DropInPaths".into(),
            strv(
                unit.dropins
                    .iter()
                    .map(|d| d.display().to_string())
                    .collect(),
            ),
        );
        let ufs = if self.transient.lock().unwrap().contains_key(id) || self.is_transient_file(unit)
        {
            "transient".to_string()
        } else {
            self.file_state_cache_check();
            // Bind first: a guard in an `if let` condition lives through `else`.
            let cached = self.file_state_cache.lock().unwrap().get(id).cloned();
            match cached {
                Some(v) => v,
                None => {
                    let v = install::unit_file_state(&self.cfg, id).unwrap_or_default();
                    let v = install::set_file_state(&self.cfg, id, v);
                    let mut cache = self.file_state_cache.lock().unwrap();
                    if cache.len() >= super::super::UNIT_CACHE_MAX {
                        cache.clear();
                    }
                    cache.insert(id.to_string(), v.clone());
                    v
                }
            }
        };
        p.insert("UnitFileState".into(), s(ufs));
        p.insert(
            "UnitFilePreset".into(),
            s(install::preset_state(&self.cfg, id)),
        );

        let ts = |k: &str| st.get_u64(k);
        let (ae, ax, ie, ix) = (
            ts(keys::ACTIVE_ENTER),
            ts(keys::ACTIVE_EXIT),
            ts(keys::INACTIVE_ENTER),
            ts(keys::INACTIVE_EXIT),
        );
        let mono = |k: &str| st.get_u64(&format!("{k}-mono"));
        let change = ae.max(ax).max(ie).max(ix);
        p.insert("StateChangeTimestamp".into(), Value::from(change));
        p.insert("StateChangeTimestampMonotonic".into(), Value::from(0u64));
        p.insert("InactiveExitTimestamp".into(), Value::from(ix));
        p.insert(
            "InactiveExitTimestampMonotonic".into(),
            Value::from(mono(keys::INACTIVE_EXIT)),
        );
        p.insert("ActiveEnterTimestamp".into(), Value::from(ae));
        p.insert(
            "ActiveEnterTimestampMonotonic".into(),
            Value::from(mono(keys::ACTIVE_ENTER)),
        );
        p.insert("ActiveExitTimestamp".into(), Value::from(ax));
        p.insert(
            "ActiveExitTimestampMonotonic".into(),
            Value::from(mono(keys::ACTIVE_EXIT)),
        );
        p.insert("InactiveEnterTimestamp".into(), Value::from(ie));
        p.insert(
            "InactiveEnterTimestampMonotonic".into(),
            Value::from(mono(keys::INACTIVE_ENTER)),
        );

        let refuse_start = unit.get_bool("Unit", "RefuseManualStart", false);
        let refuse_stop = unit.get_bool("Unit", "RefuseManualStop", false);
        p.insert(
            "CanStart".into(),
            Value::from(!refuse_start && unit.is_loaded()),
        );
        p.insert(
            "CanStop".into(),
            Value::from(!refuse_stop && unit.is_loaded()),
        );
        p.insert("CanReload".into(), Value::from(Self::can_reload(unit)));
        p.insert(
            "CanIsolate".into(),
            Value::from(unit.get_bool("Unit", "AllowIsolate", false)),
        );
        p.insert("CanClean".into(), strv(Vec::new()));
        p.insert("CanFreeze".into(), Value::from(false));
        p.insert("CanLiveMount".into(), Value::from(false));
        let job = self
            .jobs
            .lock()
            .unwrap()
            .values()
            .find(|j| j.unit == id)
            .map(|j| (j.id, op(job_path(j.id))))
            .unwrap_or((0, op("/".into())));
        p.insert("Job".into(), Value::from(job));
        p.insert(
            "StopWhenUnneeded".into(),
            Value::from(unit.get_bool("Unit", "StopWhenUnneeded", false)),
        );
        p.insert("RefuseManualStart".into(), Value::from(refuse_start));
        p.insert("RefuseManualStop".into(), Value::from(refuse_stop));
        p.insert(
            "AllowIsolate".into(),
            Value::from(unit.get_bool("Unit", "AllowIsolate", false)),
        );
        p.insert(
            "DefaultDependencies".into(),
            Value::from(unit.get_bool("Unit", "DefaultDependencies", true)),
        );
        p.insert("SurviveFinalKillSignal".into(), Value::from(false));
        p.insert("OnSuccessJobMode".into(), s("fail"));
        p.insert("OnFailureJobMode".into(), s("replace"));
        p.insert(
            "IgnoreOnIsolate".into(),
            Value::from(unit.get_bool("Unit", "IgnoreOnIsolate", false)),
        );
        p.insert(
            "NeedDaemonReload".into(),
            Value::from(self.need_daemon_reload(unit)),
        );
        p.insert(
            "Markers".into(),
            strv(
                self.markers
                    .lock()
                    .unwrap()
                    .get(id)
                    .map(|m| m.iter().cloned().collect())
                    .unwrap_or_default(),
            ),
        );
        p.insert("JobTimeoutUSec".into(), Value::from(u64::MAX));
        p.insert("JobRunningTimeoutUSec".into(), Value::from(u64::MAX));
        p.insert("JobTimeoutAction".into(), s("none"));
        p.insert("JobTimeoutRebootArgument".into(), s(""));
        p.insert("ConditionResult".into(), Value::from(status.condition_ok));
        p.insert(
            "AssertResult".into(),
            Value::from(!st.has(keys::ASSERT_FAILED)),
        );
        p.insert("ConditionTimestamp".into(), Value::from(ix));
        p.insert(
            "ConditionTimestampMonotonic".into(),
            Value::from(mono(keys::INACTIVE_EXIT)),
        );
        p.insert("AssertTimestamp".into(), Value::from(ix));
        p.insert(
            "AssertTimestampMonotonic".into(),
            Value::from(mono(keys::INACTIVE_EXIT)),
        );

        // Conditions are evaluated lazily for display only.
        let ev = conditions::evaluate(unit);
        let conv = |v: &[conditions::CheckResult]| -> Vec<(String, bool, bool, String, i32)> {
            v.iter()
                .map(|r| (r.key.clone(), r.trigger, r.negate, r.param.clone(), r.state))
                .collect()
        };
        p.insert("Conditions".into(), Value::from(conv(&ev.conditions)));
        p.insert("Asserts".into(), Value::from(conv(&ev.asserts)));
        let load_error = match &unit.load_error {
            Some(e) => ("org.freedesktop.systemd1.LoadFailed".to_string(), e.clone()),
            None if !unit.is_loaded() => (
                "org.freedesktop.systemd1.NoSuchUnit".to_string(),
                format!("Unit {id} not found."),
            ),
            None => (String::new(), String::new()),
        };
        p.insert("LoadError".into(), Value::from(load_error));
        p.insert(
            "Transient".into(),
            Value::from(
                self.transient.lock().unwrap().contains_key(id) || self.is_transient_file(unit),
            ),
        );
        p.insert("Perpetual".into(), Value::from(false));
        p.insert(
            "StartLimitIntervalUSec".into(),
            Value::from(timespan(
                unit,
                "Unit",
                &["StartLimitIntervalSec"],
                10_000_000,
            )),
        );
        p.insert(
            "StartLimitBurst".into(),
            Value::from(
                unit.get("Unit", "StartLimitBurst")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(5),
            ),
        );
        p.insert("StartLimitAction".into(), s("none"));
        p.insert("FailureAction".into(), s("none"));
        p.insert("FailureActionExitStatus".into(), Value::from(-1i32));
        p.insert("SuccessAction".into(), s("none"));
        p.insert("SuccessActionExitStatus".into(), Value::from(-1i32));
        p.insert("RebootArgument".into(), s(""));
        let inv = st.get(keys::INVOCATION).unwrap_or_default();
        let inv_bytes: Vec<u8> = (0..inv.len() / 2)
            .filter_map(|i| u8::from_str_radix(&inv[i * 2..i * 2 + 2], 16).ok())
            .collect();
        p.insert("InvocationID".into(), Value::from(inv_bytes));
        p.insert(
            "CollectMode".into(),
            Value::from(
                unit.get("Unit", "CollectMode")
                    .unwrap_or_else(|| "inactive".into()),
            ),
        );
        p.insert("Refs".into(), strv(Vec::new()));
        p.insert(
            "ActivationDetails".into(),
            Value::from(Vec::<(String, String)>::new()),
        );
        p
    }
}
