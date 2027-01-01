//! D-Bus property tables for the Manager, Unit, Service, Target, Scope and Job
//! objects, with systemd's names and signatures.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use zbus::zvariant::Value;

use super::status::Status;
use super::{job_path, op, unit_path, Daemon};
use crate::cgroup;
use crate::conditions;
use crate::execcmd;
use crate::install;
use crate::loader::{Unit, DEFAULT_TIMEOUT_USEC};
use crate::state::{self, keys};
use crate::unit::{parse_timeout_usec, parse_timespan_usec};
use crate::util;

mod service;
mod types;
mod unit;

pub type Props = BTreeMap<String, Value<'static>>;
/// interface name -> properties
pub type Ifaces = BTreeMap<String, Props>;

/// An a{sv} sent in a given order: GetAll as systemd sends it (see
/// prop_order.rs). zvariant's maps and Dict sort or hash their keys.
pub struct OrderedProps(pub Vec<(String, Value<'static>)>);

impl zbus::zvariant::Type for OrderedProps {
    const SIGNATURE: &'static zbus::zvariant::Signature =
        <std::collections::HashMap<String, Value<'static>> as zbus::zvariant::Type>::SIGNATURE;
}

impl serde::Serialize for OrderedProps {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut m = ser.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

/// The properties of `ifaces` in systemd's GetAll order: the Unit
/// interface first, then the others by name; within one, its vtable order
/// (prop_order::ORDER), then any it doesn't list, by name.
pub fn ordered(ifaces: Ifaces) -> OrderedProps {
    let mut names: Vec<String> = ifaces.keys().cloned().collect();
    names.sort_by_key(|n| (n != UNIT_IFACE, n.clone()));
    let mut out = Vec::new();
    let mut ifaces = ifaces;
    for name in names {
        let Some(props) = ifaces.remove(&name) else {
            continue;
        };
        let order = super::prop_order::ORDER
            .iter()
            .find(|(i, _)| *i == name)
            .map(|(_, o)| *o)
            .unwrap_or(&[]);
        let mut v: Vec<(String, Value<'static>)> = props.into_iter().collect();
        v.sort_by_key(|(k, _)| match order.iter().position(|o| o == k) {
            Some(i) => (0, i, String::new()),
            None => (1, 0, k.clone()),
        });
        out.extend(v);
    }
    OrderedProps(out)
}

pub const UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
pub const MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";

/// A D-Bus string has no NUL: one in a value would fail the whole reply.
fn s(v: impl Into<String>) -> Value<'static> {
    Value::from(v.into().replace('\0', ""))
}

fn strv(v: Vec<String>) -> Value<'static> {
    Value::from(v)
}

fn timespan(unit: &Unit, sec: &str, keys_: &[&str], default: u64) -> u64 {
    keys_
        .iter()
        .find_map(|k| unit.get(sec, k))
        .and_then(|v| parse_timespan_usec(&v, 1_000_000))
        .unwrap_or(default)
}

/// A Timeout*Sec= setting as a property: 0 means infinity, as in systemd.
fn timeout(unit: &Unit, sec: &str, keys_: &[&str], default: u64) -> u64 {
    keys_
        .iter()
        .find_map(|k| unit.get(sec, k))
        .and_then(|v| parse_timeout_usec(&v))
        .unwrap_or(default)
}

impl Daemon {
    pub(super) fn manager_props(&self, nfailed: u32, nnames: u32) -> Props {
        let mut p = Props::new();
        let njobs = self.jobs.lock().unwrap().len() as u32;
        let state = if njobs > 0 && !self.boot_done.load(std::sync::atomic::Ordering::Relaxed) {
            "starting"
        } else if nfailed > 0 {
            "degraded"
        } else {
            "running"
        };
        p.insert(
            "Version".into(),
            s(format!("{} (uinitconverter)", super::COMPAT_VERSION)),
        );
        p.insert(
            "Features".into(),
            s("-PAM -AUDIT +SELINUX -APPARMOR -SECCOMP uinitconverter"),
        );
        p.insert(
            "Virtualization".into(),
            s(match conditions::detect_virtualization() {
                "none" => "",
                v => v,
            }),
        );
        p.insert("ConfidentialVirtualization".into(), s(""));
        p.insert("Architecture".into(), s(crate::loader::systemd_arch()));
        p.insert("Tainted".into(), s(""));
        for k in [
            "FirmwareTimestamp",
            "FirmwareTimestampMonotonic",
            "LoaderTimestamp",
            "LoaderTimestampMonotonic",
            "KernelTimestamp",
            "KernelTimestampMonotonic",
            "InitRDTimestamp",
            "InitRDTimestampMonotonic",
            "SecurityStartTimestamp",
            "SecurityStartTimestampMonotonic",
            "SecurityFinishTimestamp",
            "SecurityFinishTimestampMonotonic",
            "GeneratorsStartTimestamp",
            "GeneratorsStartTimestampMonotonic",
            "GeneratorsFinishTimestamp",
            "GeneratorsFinishTimestampMonotonic",
            "UnitsLoadStartTimestamp",
            "UnitsLoadStartTimestampMonotonic",
            "UnitsLoadFinishTimestamp",
            "UnitsLoadFinishTimestampMonotonic",
            "InitRDSecurityStartTimestamp",
            "InitRDSecurityStartTimestampMonotonic",
            "InitRDSecurityFinishTimestamp",
            "InitRDSecurityFinishTimestampMonotonic",
            "InitRDGeneratorsStartTimestamp",
            "InitRDGeneratorsStartTimestampMonotonic",
            "InitRDGeneratorsFinishTimestamp",
            "InitRDGeneratorsFinishTimestampMonotonic",
            "InitRDUnitsLoadStartTimestamp",
            "InitRDUnitsLoadStartTimestampMonotonic",
            "InitRDUnitsLoadFinishTimestamp",
            "InitRDUnitsLoadFinishTimestampMonotonic",
        ] {
            p.insert(k.into(), Value::from(0u64));
        }
        p.insert("UserspaceTimestamp".into(), Value::from(self.started.0));
        p.insert(
            "UserspaceTimestampMonotonic".into(),
            Value::from(self.started.1),
        );
        let fin = self.boot_finished.lock().unwrap().unwrap_or((0, 0));
        p.insert("FinishTimestamp".into(), Value::from(fin.0));
        p.insert("FinishTimestampMonotonic".into(), Value::from(fin.1));
        p.insert("LogLevel".into(), s("info"));
        p.insert("LogTarget".into(), s("console"));
        p.insert("NNames".into(), Value::from(nnames));
        p.insert("NFailedUnits".into(), Value::from(nfailed));
        p.insert("NJobs".into(), Value::from(njobs));
        p.insert(
            "NInstalledJobs".into(),
            Value::from(self.next_job.load(std::sync::atomic::Ordering::Relaxed)),
        );
        p.insert("NFailedJobs".into(), Value::from(0u32));
        p.insert("Progress".into(), Value::from(1.0f64));
        p.insert(
            "Environment".into(),
            strv(self.manager_env.lock().unwrap().clone()),
        );
        p.insert("ConfirmSpawn".into(), Value::from(false));
        p.insert("ShowStatus".into(), Value::from(false));
        p.insert(
            "UnitPath".into(),
            strv(
                self.cfg
                    .unit_path
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
            ),
        );
        p.insert("DefaultStandardOutput".into(), s("journal"));
        p.insert("DefaultStandardError".into(), s("inherit"));
        p.insert("RuntimeWatchdogUSec".into(), Value::from(0u64));
        p.insert("RebootWatchdogUSec".into(), Value::from(0u64));
        p.insert("KExecWatchdogUSec".into(), Value::from(0u64));
        p.insert("ServiceWatchdogs".into(), Value::from(true));
        p.insert("ControlGroup".into(), s(""));
        p.insert("SystemState".into(), s(state));
        p.insert("ExitCode".into(), Value::from(0u8));
        p.insert(
            "DefaultTimeoutStartUSec".into(),
            Value::from(DEFAULT_TIMEOUT_USEC),
        );
        p.insert(
            "DefaultTimeoutStopUSec".into(),
            Value::from(DEFAULT_TIMEOUT_USEC),
        );
        p.insert(
            "DefaultTimeoutAbortUSec".into(),
            Value::from(DEFAULT_TIMEOUT_USEC),
        );
        p.insert("DefaultRestartUSec".into(), Value::from(100_000u64));
        p.insert(
            "DefaultStartLimitIntervalUSec".into(),
            Value::from(10_000_000u64),
        );
        p.insert("DefaultStartLimitBurst".into(), Value::from(5u32));
        p.insert("DefaultTasksMax".into(), Value::from(u64::MAX));
        p.insert("TimerSlackNSec".into(), Value::from(50_000u64));
        p.insert("DefaultOOMPolicy".into(), s("stop"));
        p.insert("CtrlAltDelBurstAction".into(), s("reboot-force"));
        p
    }

    /// The property interfaces of a unit object: all of them, or `only` that
    /// one (Get and GetAll name an interface; building the others would
    /// read state files and cgroups for nothing).
    pub(super) async fn unit_props(
        &self,
        id: &str,
        unit: &Unit,
        active: &BTreeSet<String>,
        only: Option<&str>,
    ) -> Ifaces {
        let mut out = Ifaces::new();
        let type_iface = match unit.utype() {
            "service" => "org.freedesktop.systemd1.Service",
            "target" => "org.freedesktop.systemd1.Target",
            "timer" => "org.freedesktop.systemd1.Timer",
            "scope" => "org.freedesktop.systemd1.Scope",
            "mount" => "org.freedesktop.systemd1.Mount",
            "swap" => "org.freedesktop.systemd1.Swap",
            "path" => "org.freedesktop.systemd1.Path",
            "slice" => "org.freedesktop.systemd1.Slice",
            "socket" => "org.freedesktop.systemd1.Socket",
            _ => "",
        };
        let want_unit = only.is_none_or(|o| o == UNIT_IFACE);
        let want_type = !type_iface.is_empty() && only.is_none_or(|o| o == type_iface);
        if !want_unit && !want_type {
            return out;
        }
        // The status (s6-svstat) only for the interfaces that show it.
        let status = if want_unit || (want_type && unit.utype() == "service") {
            Some(self.shown_status(id, active, unit).await)
        } else {
            None
        };
        if let (true, Some(st)) = (want_unit, &status) {
            out.insert(UNIT_IFACE.into(), self.unit_iface(id, unit, st));
        }
        if !want_type {
            return out;
        }
        match unit.utype() {
            "service" => {
                if let Some(st) = &status {
                    out.insert(
                        "org.freedesktop.systemd1.Service".into(),
                        self.service_iface(id, unit, st),
                    );
                }
            }
            "target" => {
                out.insert("org.freedesktop.systemd1.Target".into(), Props::new());
            }
            "timer" => {
                out.insert(
                    "org.freedesktop.systemd1.Timer".into(),
                    self.timer_iface(id, unit),
                );
            }
            "scope" => {
                out.insert(
                    "org.freedesktop.systemd1.Scope".into(),
                    self.scope_iface(id),
                );
            }
            "mount" => {
                out.insert(
                    "org.freedesktop.systemd1.Mount".into(),
                    self.mount_iface(id, unit),
                );
            }
            "swap" => {
                let mut p = Props::new();
                p.insert(
                    "What".into(),
                    s(unit.get("Swap", "What").unwrap_or_default()),
                );
                p.insert(
                    "Priority".into(),
                    Value::from(
                        unit.get("Swap", "Priority")
                            .and_then(|v| v.parse::<i32>().ok())
                            .unwrap_or(-1),
                    ),
                );
                p.insert(
                    "Options".into(),
                    s(unit.get("Swap", "Options").unwrap_or_default()),
                );
                p.insert("Result".into(), s("success"));
                self.cgroup_props(&mut p, id, unit);
                out.insert("org.freedesktop.systemd1.Swap".into(), p);
            }
            "path" => {
                let mut p = Props::new();
                p.insert("Unit".into(), s(crate::pathunit::trigger_unit(unit)));
                p.insert("Paths".into(), Value::from(crate::pathunit::specs(unit)));
                p.insert(
                    "MakeDirectory".into(),
                    Value::from(unit.get_bool("Path", "MakeDirectory", false)),
                );
                p.insert(
                    "DirectoryMode".into(),
                    Value::from(
                        unit.get("Path", "DirectoryMode")
                            .and_then(|m| u32::from_str_radix(&m, 8).ok())
                            .unwrap_or(0o755),
                    ),
                );
                p.insert("Result".into(), s("success"));
                p.insert("TriggerLimitIntervalUSec".into(), Value::from(2_000_000u64));
                p.insert("TriggerLimitBurst".into(), Value::from(200u32));
                out.insert("org.freedesktop.systemd1.Path".into(), p);
            }
            "slice" => {
                let mut p = Props::new();
                self.cgroup_props(&mut p, id, unit);
                out.insert("org.freedesktop.systemd1.Slice".into(), p);
            }
            "socket" => {
                out.insert(
                    "org.freedesktop.systemd1.Socket".into(),
                    self.socket_iface(id, unit),
                );
            }
            _ => {}
        }
        out
    }

    pub(super) fn cgroup_dir_of(&self, id: &str, unit: &Unit) -> PathBuf {
        if let Some(t) = self.transient.lock().unwrap().get(id) {
            return t.cgroup.clone();
        }
        if id.ends_with(".slice") {
            return cgroup::slice_dir(id);
        }
        state::for_unit(&self.cfg.run_dir, id)
            .get(keys::CGROUP)
            .map(PathBuf::from)
            .unwrap_or_else(|| cgroup::unit_cgroup_dir(id, &cgroup::slice_of(unit)))
    }

    pub(super) fn job_props(&self, id: u32) -> Option<Props> {
        let jobs = self.jobs.lock().unwrap();
        let j = jobs.get(&id)?;
        let mut p = Props::new();
        p.insert("Id".into(), Value::from(j.id));
        p.insert(
            "Unit".into(),
            Value::from((j.unit.clone(), op(unit_path(&j.unit)))),
        );
        p.insert("JobType".into(), s(j.jtype.clone()));
        p.insert("State".into(), s(j.state));
        p.insert(
            "ActivationDetails".into(),
            Value::from(Vec::<(String, String)>::new()),
        );
        Some(p)
    }

    /// Units shown by ListUnits.
    pub(super) fn known_units(&self) -> Vec<String> {
        // One lock at a time: no order between them to keep.
        let mut v: Vec<String> = self.index.read().unwrap().units.keys().cloned().collect();
        v.extend(self.transient.lock().unwrap().keys().cloned());
        v.extend(self.dynamic.lock().unwrap().keys().cloned());
        // Accept=yes connections, while they run.
        v.extend(self.connections().into_iter().map(|(i, _, _)| i));
        v
    }
}
