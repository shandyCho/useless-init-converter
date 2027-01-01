//! The properties of the other unit types: sockets, timers, mounts, scopes.

use super::*;

impl Daemon {
    /// What `systemctl status` shows of a socket: Listen=, and for
    /// Accept=yes the connection counts kept by the runner's `connection`.
    pub(super) fn socket_iface(&self, id: &str, unit: &Unit) -> Props {
        use crate::acceptspec;
        let mut p = Props::new();
        let mut listen: Vec<(String, String)> = Vec::new();
        for key in [
            "ListenStream",
            "ListenDatagram",
            "ListenSequentialPacket",
            "ListenFIFO",
            "ListenSpecial",
            "ListenNetlink",
        ] {
            let ty = match key {
                "ListenFIFO" => "FIFO".to_string(),
                "ListenSpecial" => "Special".to_string(),
                "ListenNetlink" => "Netlink".to_string(),
                k => k.trim_start_matches("Listen").to_string(),
            };
            for v in unit.get_all("Socket", key) {
                // A bare port is bound on all addresses: systemd shows it so.
                let v = if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
                    if std::path::Path::new("/proc/net/if_inet6").exists() {
                        format!("[::]:{v}")
                    } else {
                        format!("0.0.0.0:{v}")
                    }
                } else {
                    v
                };
                listen.push((ty.clone(), v));
            }
        }
        p.insert("Listen".into(), Value::from(listen));
        let accept = acceptspec::is_accept(unit);
        p.insert("Accept".into(), Value::from(accept));
        let st = state::for_unit(&self.cfg.run_dir, id);
        let accepted = if accept {
            st.get_u64(acceptspec::ACCEPTED) as u32
        } else {
            0
        };
        let connections = if accept {
            std::fs::read_dir(st.dir.join(acceptspec::CONNECTIONS_DIR))
                .map(|rd| rd.flatten().count() as u32)
                .unwrap_or(0)
        } else {
            0
        };
        p.insert("NAccepted".into(), Value::from(accepted));
        p.insert("NConnections".into(), Value::from(connections));
        p.insert("NRefused".into(), Value::from(0u32));
        let ((max, per), _) = acceptspec::limits(unit);
        p.insert("MaxConnections".into(), Value::from(max));
        p.insert("MaxConnectionsPerSource".into(), Value::from(per));
        p.insert(
            "Result".into(),
            s(st.get(keys::RESULT)
                .map(|r| state::result::exported(&r).to_string())
                .unwrap_or_else(|| state::result::SUCCESS.into())),
        );
        self.cgroup_props(&mut p, id, unit);
        p
    }

    pub(super) fn timer_iface(&self, id: &str, unit: &Unit) -> Props {
        use crate::timer;
        let st = state::for_unit(&self.cfg.run_dir, id);
        let mut p = Props::new();
        let next_rt = st.get_u64(timer::NEXT_REALTIME);
        let next_mono = st.get_u64(timer::NEXT_MONOTONIC);
        let now = (util::now_realtime_usec() / 1_000_000) as i64;
        let cals: Vec<(String, String, u64)> = timer::calendars(unit)
            .into_iter()
            .map(|(raw, spec)| match spec {
                Some(sp) => {
                    let n = sp
                        .next_after(now)
                        .map(|t| t as u64 * 1_000_000)
                        .unwrap_or(0);
                    ("OnCalendar".to_string(), sp.render(), n)
                }
                None => ("OnCalendar".to_string(), raw, 0),
            })
            .collect();
        let monos: Vec<(String, u64, u64)> = timer::monotonic(unit)
            .into_iter()
            .map(|(_, prop, us)| (prop.to_string(), us, next_mono))
            .collect();
        p.insert("Unit".into(), s(timer::trigger_unit(unit)));
        p.insert("TimersMonotonic".into(), Value::from(monos));
        p.insert("TimersCalendar".into(), Value::from(cals));
        p.insert(
            "OnClockChange".into(),
            Value::from(unit.get_bool("Timer", "OnClockChange", false)),
        );
        p.insert(
            "OnTimezoneChange".into(),
            Value::from(unit.get_bool("Timer", "OnTimezoneChange", false)),
        );
        p.insert("NextElapseUSecRealtime".into(), Value::from(next_rt));
        p.insert("NextElapseUSecMonotonic".into(), Value::from(next_mono));
        p.insert(
            "LastTriggerUSec".into(),
            Value::from(st.get_u64(timer::LAST_TRIGGER)),
        );
        p.insert(
            "LastTriggerUSecMonotonic".into(),
            Value::from(st.get_u64(timer::LAST_TRIGGER_MONO)),
        );
        p.insert("Result".into(), s("success"));
        p.insert(
            "AccuracyUSec".into(),
            Value::from(timespan(unit, "Timer", &["AccuracySec"], 60_000_000)),
        );
        p.insert(
            "RandomizedDelayUSec".into(),
            Value::from(timespan(unit, "Timer", &["RandomizedDelaySec"], 0)),
        );
        p.insert("RandomizedOffsetUSec".into(), Value::from(0u64));
        p.insert(
            "FixedRandomDelay".into(),
            Value::from(unit.get_bool("Timer", "FixedRandomDelay", false)),
        );
        p.insert(
            "Persistent".into(),
            Value::from(unit.get_bool("Timer", "Persistent", false)),
        );
        p.insert(
            "WakeSystem".into(),
            Value::from(unit.get_bool("Timer", "WakeSystem", false)),
        );
        p.insert(
            "RemainAfterElapse".into(),
            Value::from(unit.get_bool("Timer", "RemainAfterElapse", true)),
        );
        p.insert("DeferReactivation".into(), Value::from(false));
        p
    }

    pub(super) fn mount_iface(&self, id: &str, unit: &Unit) -> Props {
        let mut p = Props::new();
        p.insert("Where".into(), s(crate::mountunit::where_of(unit)));
        p.insert(
            "What".into(),
            s(unit.get("Mount", "What").unwrap_or_default()),
        );
        p.insert(
            "Options".into(),
            s(unit.get("Mount", "Options").unwrap_or_default()),
        );
        p.insert(
            "Type".into(),
            s(unit.get("Mount", "Type").unwrap_or_default()),
        );
        p.insert(
            "TimeoutUSec".into(),
            Value::from(timeout(
                unit,
                "Mount",
                &["TimeoutSec"],
                crate::loader::MOUNT_TIMEOUT_USEC,
            )),
        );
        p.insert("ControlPID".into(), Value::from(0u32));
        p.insert("DirectoryMode".into(), Value::from(0o755u32));
        p.insert(
            "SloppyOptions".into(),
            Value::from(unit.get_bool("Mount", "SloppyOptions", false)),
        );
        p.insert(
            "LazyUnmount".into(),
            Value::from(unit.get_bool("Mount", "LazyUnmount", false)),
        );
        p.insert(
            "ForceUnmount".into(),
            Value::from(unit.get_bool("Mount", "ForceUnmount", false)),
        );
        p.insert(
            "ReadWriteOnly".into(),
            Value::from(unit.get_bool("Mount", "ReadWriteOnly", false)),
        );
        p.insert("Result".into(), s("success"));
        p.insert("UID".into(), Value::from(u32::MAX));
        p.insert("GID".into(), Value::from(u32::MAX));
        self.cgroup_props(&mut p, id, unit);
        p
    }

    pub(super) fn scope_iface(&self, id: &str) -> Props {
        let mut p = Props::new();
        let (_, unit) = self.load_unit(id);
        p.insert("Controller".into(), s(""));
        p.insert("Result".into(), s("success"));
        p.insert(
            "TimeoutStopUSec".into(),
            Value::from(crate::loader::DEFAULT_TIMEOUT_USEC),
        );
        p.insert("RuntimeMaxUSec".into(), Value::from(u64::MAX));
        p.insert("KillMode".into(), s("control-group"));
        p.insert("KillSignal".into(), Value::from(libc::SIGTERM));
        self.cgroup_props(&mut p, id, &unit);
        p
    }
}
