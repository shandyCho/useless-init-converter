//! org.freedesktop.systemd1.Service's properties, and the cgroup ones it
//! shares with the other types.

use super::*;

impl Daemon {
    pub(super) fn cgroup_props(&self, p: &mut Props, id: &str, unit: &Unit) {
        let slice = self
            .transient
            .lock()
            .unwrap()
            .get(id)
            .map(|t| t.slice.clone())
            .unwrap_or_else(|| cgroup::slice_of(unit));
        let dir = self.cgroup_dir_of(id, unit);
        let exists = dir.is_dir();
        p.insert("Slice".into(), s(slice.clone()));
        let rel = dir
            .strip_prefix(cgroup::CGROUP_ROOT)
            .map(|r| format!("/{}", r.display()))
            .unwrap_or_default();
        p.insert(
            "ControlGroup".into(),
            s(if exists { rel } else { String::new() }),
        );
        p.insert("ControlGroupId".into(), Value::from(0u64));
        let rd = |f: &str| {
            if exists {
                cgroup::read_u64(&dir, f).unwrap_or(u64::MAX)
            } else {
                u64::MAX
            }
        };
        p.insert("MemoryCurrent".into(), Value::from(rd("memory.current")));
        p.insert("MemoryPeak".into(), Value::from(rd("memory.peak")));
        p.insert(
            "MemorySwapCurrent".into(),
            Value::from(rd("memory.swap.current")),
        );
        p.insert("MemorySwapPeak".into(), Value::from(u64::MAX));
        p.insert("MemoryZSwapCurrent".into(), Value::from(u64::MAX));
        p.insert("MemoryAvailable".into(), Value::from(u64::MAX));
        p.insert(
            "CPUUsageNSec".into(),
            Value::from(if exists {
                cgroup::cpu_usage_nsec(&dir).unwrap_or(u64::MAX)
            } else {
                u64::MAX
            }),
        );
        p.insert(
            "TasksCurrent".into(),
            Value::from(if exists {
                cgroup::read_u64(&dir, "pids.current")
                    .unwrap_or_else(|| util::cgroup_pids(&dir).len() as u64)
            } else {
                u64::MAX
            }),
        );
        let tasks_max = match unit.get("Service", "TasksMax").as_deref() {
            Some("infinity") | None => u64::MAX,
            Some(v) => v.parse().unwrap_or(u64::MAX),
        };
        p.insert("TasksMax".into(), Value::from(tasks_max));
        p.insert("IPIngressBytes".into(), Value::from(u64::MAX));
        p.insert("IPEgressBytes".into(), Value::from(u64::MAX));
        p.insert("IPIngressPackets".into(), Value::from(u64::MAX));
        p.insert("IPEgressPackets".into(), Value::from(u64::MAX));
        p.insert("IOReadBytes".into(), Value::from(u64::MAX));
        p.insert("IOWriteBytes".into(), Value::from(u64::MAX));
        p.insert("IOReadOperations".into(), Value::from(u64::MAX));
        p.insert("IOWriteOperations".into(), Value::from(u64::MAX));
        p.insert("Delegate".into(), Value::from(false));
        p.insert("ManagedOOMMemoryPressure".into(), s("auto"));
        p.insert("ManagedOOMSwap".into(), s("auto"));
    }

    fn exec_list(&self, id: &str, unit: &Unit, key: &str) -> Value<'static> {
        type Exec = (String, Vec<String>, bool, u64, u64, u64, u64, u32, i32, i32);
        let st = state::for_unit(&self.cfg.run_dir, id);
        let mut out: Vec<Exec> = Vec::new();
        for line in unit.file.get_all("Service", key) {
            if let Ok(cmds) = execcmd::parse(line, unit) {
                for c in cmds {
                    // Runtime details are only tracked for the main command.
                    let (t0, m0, t1, m1, pid, code, status) = if key == "ExecStart" {
                        let exited = st.get_u64(keys::EXEC_MAIN_EXIT)
                            >= st.get_u64(keys::EXEC_MAIN_START)
                            && st.has(keys::EXEC_MAIN_EXIT);
                        (
                            st.get_u64(keys::EXEC_MAIN_START),
                            st.get_u64("exec-main-start-mono"),
                            if exited {
                                st.get_u64(keys::EXEC_MAIN_EXIT)
                            } else {
                                0
                            },
                            if exited {
                                st.get_u64("exec-main-exit-mono")
                            } else {
                                0
                            },
                            st.get_u64(keys::MAIN_PID) as u32,
                            if exited {
                                st.get_i64(keys::EXEC_MAIN_CODE) as i32
                            } else {
                                0
                            },
                            if exited {
                                st.get_i64(keys::EXEC_MAIN_STATUS) as i32
                            } else {
                                0
                            },
                        )
                    } else {
                        (0, 0, 0, 0, 0, 0, 0)
                    };
                    out.push((
                        c.path,
                        c.argv,
                        c.ignore_failure,
                        t0,
                        m0,
                        t1,
                        m1,
                        pid,
                        code,
                        status,
                    ));
                }
            }
        }
        Value::from(out)
    }

    pub(super) fn service_iface(&self, id: &str, unit: &Unit, status: &Status) -> Props {
        let st = state::for_unit(&self.cfg.run_dir, id);
        let mut p = Props::new();
        let get = |k: &str| unit.get("Service", k).unwrap_or_default();
        let ty = unit.service_type();
        p.insert("Type".into(), s(ty));
        p.insert(
            "ExitType".into(),
            s(unit
                .get("Service", "ExitType")
                .unwrap_or_else(|| "main".into())),
        );
        p.insert(
            "Restart".into(),
            s(unit
                .get("Service", "Restart")
                .unwrap_or_else(|| "no".into())),
        );
        p.insert("RestartMode".into(), s("normal"));
        p.insert("PIDFile".into(), s(get("PIDFile")));
        p.insert(
            "NotifyAccess".into(),
            s(unit
                .get("Service", "NotifyAccess")
                .unwrap_or_else(|| "none".into())),
        );
        p.insert(
            "RestartUSec".into(),
            Value::from(timespan(unit, "Service", &["RestartSec"], 100_000)),
        );
        p.insert("RestartSteps".into(), Value::from(0u32));
        p.insert("RestartMaxDelayUSec".into(), Value::from(u64::MAX));
        p.insert(
            "RestartUSecNext".into(),
            Value::from(timespan(unit, "Service", &["RestartSec"], 100_000)),
        );
        p.insert(
            "TimeoutStartUSec".into(),
            Value::from(unit.start_timeout_usec()),
        );
        p.insert(
            "TimeoutStopUSec".into(),
            Value::from(unit.stop_timeout_usec()),
        );
        p.insert(
            "TimeoutAbortUSec".into(),
            Value::from(timeout(
                unit,
                "Service",
                &["TimeoutAbortSec", "TimeoutStopSec", "TimeoutSec"],
                90_000_000,
            )),
        );
        p.insert("TimeoutStartFailureMode".into(), s("terminate"));
        p.insert("TimeoutStopFailureMode".into(), s("terminate"));
        p.insert("RuntimeMaxUSec".into(), Value::from(u64::MAX));
        p.insert("RuntimeRandomizedExtraUSec".into(), Value::from(0u64));
        p.insert("WatchdogUSec".into(), Value::from(0u64));
        p.insert("WatchdogTimestamp".into(), Value::from(0u64));
        p.insert("WatchdogTimestampMonotonic".into(), Value::from(0u64));
        p.insert("RootDirectoryStartOnly".into(), Value::from(false));
        p.insert(
            "RemainAfterExit".into(),
            Value::from(unit.get_bool("Service", "RemainAfterExit", false)),
        );
        p.insert(
            "GuessMainPID".into(),
            Value::from(unit.get_bool("Service", "GuessMainPID", true)),
        );
        p.insert("MainPID".into(), Value::from(status.main_pid));
        p.insert("ControlPID".into(), Value::from(0u32));
        p.insert("BusName".into(), s(get("BusName")));
        p.insert(
            "FileDescriptorStoreMax".into(),
            Value::from(get("FileDescriptorStoreMax").parse::<u32>().unwrap_or(0)),
        );
        p.insert("NFileDescriptorStore".into(), Value::from(0u32));
        p.insert("FileDescriptorStorePreserve".into(), s("restart"));
        p.insert(
            "StatusText".into(),
            s(st.get(keys::STATUS_TEXT).unwrap_or_default()),
        );
        p.insert("StatusErrno".into(), Value::from(0i32));
        p.insert("StatusBusError".into(), s(""));
        p.insert("StatusVarlinkError".into(), s(""));
        let result = state::result::exported(&status.result).to_string();
        p.insert("Result".into(), s(result));
        p.insert("ReloadResult".into(), s("success"));
        p.insert("CleanResult".into(), s("success"));
        p.insert("LiveMountResult".into(), s("success"));
        p.insert("USBFunctionDescriptors".into(), s(""));
        p.insert("USBFunctionStrings".into(), s(""));
        p.insert("UID".into(), Value::from(u32::MAX));
        p.insert("GID".into(), Value::from(u32::MAX));
        p.insert(
            "NRestarts".into(),
            Value::from(st.get_u64(keys::NRESTARTS) as u32),
        );
        p.insert("OOMPolicy".into(), s("stop"));
        p.insert(
            "OpenFile".into(),
            Value::from(Vec::<(String, String, u64)>::new()),
        );
        p.insert("ExtraFileDescriptorNames".into(), strv(Vec::new()));
        let reload_signal = unit
            .get("Service", "ReloadSignal")
            .and_then(|s| util::signal_number(&s));
        p.insert(
            "ReloadSignal".into(),
            Value::from(reload_signal.unwrap_or(libc::SIGHUP)),
        );
        p.insert(
            "ExecMainStartTimestamp".into(),
            Value::from(st.get_u64(keys::EXEC_MAIN_START)),
        );
        p.insert(
            "ExecMainStartTimestampMonotonic".into(),
            Value::from(st.get_u64("exec-main-start-mono")),
        );
        p.insert(
            "ExecMainExitTimestamp".into(),
            Value::from(st.get_u64(keys::EXEC_MAIN_EXIT)),
        );
        p.insert(
            "ExecMainExitTimestampMonotonic".into(),
            Value::from(st.get_u64("exec-main-exit-mono")),
        );
        p.insert("ExecMainHandoffTimestamp".into(), Value::from(0u64));
        p.insert(
            "ExecMainHandoffTimestampMonotonic".into(),
            Value::from(0u64),
        );
        let exec_main_pid = if status.main_pid > 0 {
            status.main_pid
        } else {
            st.get_u64(keys::MAIN_PID) as u32
        };
        p.insert("ExecMainPID".into(), Value::from(exec_main_pid));
        p.insert(
            "ExecMainCode".into(),
            Value::from(st.get_i64(keys::EXEC_MAIN_CODE) as i32),
        );
        p.insert(
            "ExecMainStatus".into(),
            Value::from(st.get_i64(keys::EXEC_MAIN_STATUS) as i32),
        );
        for k in [
            "ExecCondition",
            "ExecStartPre",
            "ExecStart",
            "ExecStartPost",
            "ExecReload",
            "ExecStop",
            "ExecStopPost",
        ] {
            p.insert(k.into(), self.exec_list(id, unit, k));
        }
        p.insert("User".into(), s(get("User")));
        p.insert("Group".into(), s(get("Group")));
        p.insert(
            "DynamicUser".into(),
            Value::from(unit.get_bool("Service", "DynamicUser", false)),
        );
        p.insert(
            "SupplementaryGroups".into(),
            strv(unit.get_words("Service", "SupplementaryGroups")),
        );
        p.insert(
            "Environment".into(),
            strv(unit.get_words("Service", "Environment")),
        );
        p.insert(
            "EnvironmentFiles".into(),
            Value::from(
                unit.get_all("Service", "EnvironmentFile")
                    .into_iter()
                    .map(|f| match f.strip_prefix('-') {
                        Some(p) => (p.to_string(), true),
                        None => (f, false),
                    })
                    .collect::<Vec<(String, bool)>>(),
            ),
        );
        p.insert("WorkingDirectory".into(), s(get("WorkingDirectory")));
        p.insert("RootDirectory".into(), s(get("RootDirectory")));
        p.insert(
            "KillMode".into(),
            s(unit
                .get("Service", "KillMode")
                .unwrap_or_else(|| "control-group".into())),
        );
        p.insert(
            "KillSignal".into(),
            Value::from(
                unit.get("Service", "KillSignal")
                    .and_then(|s| util::signal_number(&s))
                    .unwrap_or(libc::SIGTERM),
            ),
        );
        p.insert("FinalKillSignal".into(), Value::from(libc::SIGKILL));
        p.insert(
            "SendSIGKILL".into(),
            Value::from(unit.get_bool("Service", "SendSIGKILL", true)),
        );
        p.insert(
            "SendSIGHUP".into(),
            Value::from(unit.get_bool("Service", "SendSIGHUP", false)),
        );
        p.insert("WatchdogSignal".into(), Value::from(libc::SIGABRT));
        p.insert(
            "StandardInput".into(),
            s(unit
                .get("Service", "StandardInput")
                .unwrap_or_else(|| "null".into())),
        );
        p.insert(
            "StandardOutput".into(),
            s(unit
                .get("Service", "StandardOutput")
                .unwrap_or_else(|| "journal".into())),
        );
        p.insert(
            "StandardError".into(),
            s(unit
                .get("Service", "StandardError")
                .unwrap_or_else(|| "inherit".into())),
        );
        p.insert(
            "PrivateTmp".into(),
            Value::from(unit.get_bool("Service", "PrivateTmp", false)),
        );
        p.insert(
            "ProtectSystem".into(),
            s(unit
                .get("Service", "ProtectSystem")
                .unwrap_or_else(|| "no".into())),
        );
        p.insert(
            "ProtectHome".into(),
            s(unit
                .get("Service", "ProtectHome")
                .unwrap_or_else(|| "no".into())),
        );
        p.insert(
            "NoNewPrivileges".into(),
            Value::from(unit.get_bool("Service", "NoNewPrivileges", false)),
        );
        self.cgroup_props(&mut p, id, unit);
        p
    }
}
