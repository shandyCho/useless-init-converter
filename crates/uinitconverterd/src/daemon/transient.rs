//! Transient .service/.timer/.path units (systemd-run): D-Bus properties are
//! turned into a unit file under TRANSIENT_DIR and started on demand.

use std::collections::HashMap;
use std::fs;

use zbus::zvariant::{OwnedValue, Value};

use super::{Daemon, Transient};
use crate::state::{self, keys};

// Scopes and slices (systemd-run --scope, logind's session scopes, slices)
// are kept in RUN_DIR/units/<name>/, with the unit's other state, so a
// restarted daemon takes them over. gc_scopes() removes the directory once
// a scope is empty; stopping a slice removes it too. RUN_DIR is fresh at boot.
const T_KIND: &str = "transient-kind";
const T_CGROUP: &str = "transient-cgroup";
const T_SIGHUP: &str = "transient-sighup";
const T_SLICE: &str = "transient-slice";
const T_DESCRIPTION: &str = "transient-description";

pub(super) fn save_scope(run_dir: &std::path::Path, name: &str, t: &Transient) {
    let st = state::for_unit(run_dir, name);
    st.set(T_CGROUP, &t.cgroup.display().to_string());
    st.set(T_SIGHUP, if t.send_sighup { "1" } else { "0" });
    st.set(T_SLICE, &t.slice);
    st.set(T_DESCRIPTION, &t.description.replace('\n', " "));
    // Last: a record without it is incomplete and not loaded.
    st.set(T_KIND, t.kind);
}

/// The recorded scopes and slices whose cgroup still exists.
pub(super) fn load_scopes(run_dir: &std::path::Path) -> Vec<(String, Transient)> {
    let Ok(rd) = fs::read_dir(run_dir.join("units")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let st = state::for_unit(run_dir, &name);
        let kind = match st.get(T_KIND).as_deref() {
            Some("scope") => "scope",
            Some("slice") => "slice",
            _ => continue,
        };
        let Some(cgroup) = st.get(T_CGROUP).map(std::path::PathBuf::from) else {
            continue;
        };
        if !cgroup.is_dir() {
            continue;
        }
        out.push((
            name.clone(),
            Transient {
                kind,
                cgroup,
                send_sighup: st.get(T_SIGHUP).as_deref() == Some("1"),
                slice: st.get(T_SLICE).unwrap_or_default(),
                description: st.get(T_DESCRIPTION).unwrap_or(name),
            },
        ));
    }
    out
}

const UNIT_KEYS: &[&str] = &[
    "Description",
    "Documentation",
    "Requires",
    "Requisite",
    "Wants",
    "BindsTo",
    "PartOf",
    "Upholds",
    "Conflicts",
    "Before",
    "After",
    "OnFailure",
    "OnSuccess",
    "DefaultDependencies",
    "RefuseManualStart",
    "RefuseManualStop",
    "StopWhenUnneeded",
    "SourcePath",
    "RequiresMountsFor",
    "JoinsNamespaceOf",
    "CollectMode",
];
const IGNORED: &[&str] = &["AddRef", "PIDs", "PIDFDs", "JobTimeoutUSec"];

/// Quote one word for a unit file (no specifier expansion of literal '%').
fn quote(w: &str) -> String {
    let e = w
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('\n', "\\n");
    format!("\"{e}\"")
}

fn exec_line(path: &str, argv: &[String], ignore: bool, flags: &[String]) -> String {
    let mut prefix = String::new();
    if ignore || flags.iter().any(|f| f == "ignore-failure") {
        prefix.push('-');
    }
    if flags.iter().any(|f| f == "privileged") {
        prefix.push('+');
    }
    if flags.iter().any(|f| f == "no-env-expand") {
        prefix.push(':');
    }
    let argv0 = argv.first().cloned().unwrap_or_else(|| path.to_string());
    let mut s = String::new();
    if argv0 != path {
        prefix.push('@');
        s.push_str(&format!("{prefix}{} {}", quote(path), quote(&argv0)));
    } else {
        s.push_str(&format!("{prefix}{}", quote(path)));
    }
    for a in argv.iter().skip(1) {
        s.push(' ');
        s.push_str(&quote(a));
    }
    s
}

fn stdio_name(key: &str) -> &'static str {
    match key {
        "StandardInput" => "stdin",
        "StandardOutput" => "stdout",
        _ => "stderr",
    }
}

fn usec(v: u64) -> String {
    if v == u64::MAX {
        "infinity".into()
    } else {
        format!("{v}us")
    }
}

/// Settings that are a mode: a number on D-Bus, octal in a unit file.
fn is_mode(name: &str) -> bool {
    name == "UMask" || name == "SocketMode" || name.ends_with("DirectoryMode")
}

/// Render one property as unit-file lines ([section], key, value).
fn render(
    name: &str,
    v: &Value<'_>,
    is_timer: bool,
) -> Result<Vec<(&'static str, String, String)>, String> {
    let main_sec: &'static str = if is_timer { "Timer" } else { "Service" };
    let sec_for = |k: &str| -> &'static str {
        if UNIT_KEYS.contains(&k) || k.starts_with("Condition") || k.starts_with("Assert") {
            "Unit"
        } else {
            main_sec
        }
    };
    let mut out = Vec::new();

    // Exec* lines: a(sasb) or the newer a(sasas) (ExecStartEx and friends).
    if name.starts_with("Exec") {
        let key = name.trim_end_matches("Ex").to_string();
        if let Value::Array(a) = v {
            for item in a.iter() {
                let Value::Structure(st) = item else { continue };
                let f = st.fields();
                if f.len() < 2 {
                    return Err(format!("{name}: malformed value"));
                }
                let path = <&str>::try_from(&f[0])
                    .map_err(|e| e.to_string())?
                    .to_string();
                let argv: Vec<String> = match &f[1] {
                    Value::Array(av) => av
                        .iter()
                        .filter_map(|x| <&str>::try_from(x).ok().map(String::from))
                        .collect(),
                    _ => Vec::new(),
                };
                let (ignore, flags) = match f.get(2) {
                    Some(Value::Bool(b)) => (*b, Vec::new()),
                    Some(Value::Array(fl)) => (
                        false,
                        fl.iter()
                            .filter_map(|x| <&str>::try_from(x).ok().map(String::from))
                            .collect(),
                    ),
                    _ => (false, Vec::new()),
                };
                out.push((
                    "Service",
                    key.clone(),
                    exec_line(&path, &argv, ignore, &flags),
                ));
            }
        }
        return Ok(out);
    }
    match name {
        // systemd-run --pipe/--stdio: start_transient_file puts the fds into
        // the fd store as "<unit>#stdio"; the runner takes them from there.
        n if n.starts_with("Standard") && n.ends_with("FileDescriptor") => {
            let key = n.trim_end_matches("FileDescriptor");
            out.push((
                "Service",
                key.to_string(),
                format!("fd:{}", stdio_name(key)),
            ));
        }
        "Environment" => {
            if let Value::Array(a) = v {
                let words: Vec<String> = a
                    .iter()
                    .filter_map(|x| <&str>::try_from(x).ok().map(quote))
                    .collect();
                if !words.is_empty() {
                    out.push(("Service", "Environment".into(), words.join(" ")));
                }
            }
        }
        "EnvironmentFiles" => {
            if let Value::Array(a) = v {
                for item in a.iter() {
                    if let Value::Structure(st) = item {
                        let f = st.fields();
                        if f.len() < 2 {
                            return Err(format!("{name}: malformed value"));
                        }
                        let p = <&str>::try_from(&f[0]).unwrap_or("");
                        let opt = matches!(f.get(1), Some(Value::Bool(true)));
                        out.push((
                            "Service",
                            "EnvironmentFile".into(),
                            format!("{}{p}", if opt { "-" } else { "" }),
                        ));
                    }
                }
            }
        }
        "TimersCalendar" => {
            if let Value::Array(a) = v {
                for item in a.iter() {
                    if let Value::Structure(st) = item {
                        let f = st.fields();
                        if f.len() < 2 {
                            return Err(format!("{name}: malformed value"));
                        }
                        let spec = <&str>::try_from(&f[1]).unwrap_or("");
                        out.push(("Timer", "OnCalendar".into(), spec.to_string()));
                    }
                }
            }
        }
        "TimersMonotonic" => {
            if let Value::Array(a) = v {
                for item in a.iter() {
                    if let Value::Structure(st) = item {
                        let f = st.fields();
                        if f.len() < 2 {
                            return Err(format!("{name}: malformed value"));
                        }
                        let base = <&str>::try_from(&f[0]).unwrap_or("");
                        let t = <u64>::try_from(&f[1]).unwrap_or(0);
                        out.push(("Timer", base.replace("USec", "Sec"), usec(t)));
                    }
                }
            }
        }
        "CPUQuotaPerSecUSec" => {
            if let Ok(t) = <u64>::try_from(v) {
                if t != u64::MAX {
                    out.push(("Service", "CPUQuota".into(), format!("{}%", t / 10_000)));
                }
            }
        }
        _ => {
            let key = if name.ends_with("USec") {
                format!("{}Sec", name.trim_end_matches("USec"))
            } else {
                name.to_string()
            };
            let sec = sec_for(&key);
            let val = match v {
                Value::Bool(b) => {
                    if *b {
                        "yes".into()
                    } else {
                        "no".into()
                    }
                }
                Value::Str(s) => s.to_string(),
                Value::U64(n) if name.ends_with("USec") => usec(*n),
                Value::U64(n) => {
                    if *n == u64::MAX {
                        "infinity".into()
                    } else {
                        n.to_string()
                    }
                }
                Value::I64(n) => n.to_string(),
                Value::U32(n) if is_mode(name) => format!("{n:04o}"),
                Value::U32(n) => n.to_string(),
                Value::I32(n) => n.to_string(),
                Value::U16(n) => n.to_string(),
                Value::I16(n) => n.to_string(),
                Value::U8(n) => n.to_string(),
                Value::Array(a) => a
                    .iter()
                    .filter_map(|x| <&str>::try_from(x).ok().map(String::from))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => {
                    eprintln!(
                        "initconvertd: transient property {name} with an unsupported type, ignored"
                    );
                    return Ok(out);
                }
            };
            out.push((sec, key, val));
        }
    }
    Ok(out)
}

/// A line of the unit file must stay one `Key=value` line: the caller
/// chooses property names and values, and a newline (or a trailing `\`,
/// a continuation) would add lines of its own.
fn check_line(key: &str, val: &str) -> Result<(), String> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("Invalid transient property name {key:?}"));
    }
    if val.contains(['\n', '\r']) || val.ends_with('\\') {
        return Err(format!("Invalid value for transient property {key}"));
    }
    Ok(())
}

pub fn unit_file(name: &str, props: &[(String, OwnedValue)]) -> Result<String, String> {
    let is_timer = name.ends_with(".timer");
    let mut sections: Vec<(&'static str, Vec<String>)> = vec![
        ("Unit", Vec::new()),
        (if is_timer { "Timer" } else { "Service" }, Vec::new()),
    ];
    for (k, v) in props {
        if IGNORED.contains(&k.as_str()) {
            continue;
        }
        for (sec, key, val) in render(k, v, is_timer)? {
            check_line(&key, &val)?;
            if let Some(s) = sections.iter_mut().find(|(n, _)| *n == sec) {
                s.1.push(format!("{key}={val}"));
            } else {
                sections.push((sec, vec![format!("{key}={val}")]));
            }
        }
    }
    let mut text = format!("# Transient unit created by uinitconverter (StartTransientUnit)\n");
    for (sec, lines) in sections {
        if lines.is_empty() && sec == "Unit" {
            continue;
        }
        text.push_str(&format!("[{sec}]\n"));
        for l in lines {
            text.push_str(&l);
            text.push('\n');
        }
    }
    Ok(text)
}

impl Daemon {
    pub(super) fn is_transient_file(&self, unit: &crate::loader::Unit) -> bool {
        unit.fragment
            .as_ref()
            .map(|f| f.starts_with(&self.cfg.transient_dir))
            .unwrap_or(false)
    }

    /// Write the main unit and auxiliary units.
    pub(super) fn write_transient(
        &self,
        name: &str,
        props: &[(String, OwnedValue)],
        aux: &[(String, Vec<(String, OwnedValue)>)],
    ) -> Result<(), String> {
        fs::create_dir_all(&self.cfg.transient_dir).map_err(|e| e.to_string())?;
        let mut files = vec![(name.to_string(), unit_file(name, props)?)];
        for (n, p) in aux {
            // Becomes a file name in TRANSIENT_DIR, as the main name does.
            if crate::loader::parse_name(n).is_none() {
                return Err(format!("Invalid unit name {n}"));
            }
            files.push((n.clone(), unit_file(n, p)?));
        }
        for (n, text) in files {
            let path = self.cfg.transient_dir.join(&n);
            if path.exists() {
                return Err(format!("Unit {n} already exists."));
            }
            fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
            self.unit_cache.lock().unwrap().remove(&n);
        }
        Ok(())
    }

    /// Put the fds of Standard*FileDescriptor properties into the fd store.
    pub(super) async fn store_stdio(
        &self,
        name: &str,
        props: &[(String, OwnedValue)],
    ) -> Result<(), String> {
        use std::os::fd::AsFd;
        let store = self.cfg.run_dir.join("fdstore");
        for (k, v) in props {
            let Some(key) = k
                .strip_suffix("FileDescriptor")
                .filter(|k| k.starts_with("Standard"))
            else {
                continue;
            };
            let Value::Fd(fd) = &**v else {
                return Err(format!("{k}: not a file descriptor"));
            };
            self.stored
                .put(
                    &store,
                    &format!("{name}#stdio"),
                    stdio_name(key),
                    fd.as_fd(),
                    3,
                )
                .await
                .map_err(|e| format!("{k}: {e}"))?;
        }
        Ok(())
    }

    pub(super) async fn remove_transient_file(&self, id: &str) {
        // Done before the name is free for a new unit, whose own fds it
        // would take otherwise.
        let store = self.cfg.run_dir.join("fdstore");
        self.stored
            .drop_keys(&store, &[&format!("{id}#stdio")])
            .await;
        let _ = fs::remove_file(self.cfg.transient_dir.join(id));
        self.unit_cache.lock().unwrap().remove(id);
        let _ = fs::remove_dir_all(self.cfg.unit_run_dir(id));
    }

    /// Unload finished transient units, remove the supervisors of on-demand
    /// services that ended (collect_exited), and watch on-demand units for
    /// state changes (systemd-run --wait waits for PropertiesChanged).
    pub(super) async fn watch_dynamic(&self, last: &mut HashMap<String, (String, String)>) {
        let names: Vec<String> = self.dynamic.lock().unwrap().keys().cloned().collect();
        let active = self.active_atoms().await;
        // The unit a transient timer or path unit triggers stays while that
        // unit is loaded, as in systemd: its next elapse starts it again
        // (systemd-run --on-calendar).
        let triggered: std::collections::HashSet<String> = names
            .iter()
            .filter_map(|n| {
                let (_, u) = self.load_unit(n);
                if !self.is_transient_file(&u) {
                    return None;
                }
                let t = match u.utype() {
                    "timer" => crate::timer::trigger_unit(&u),
                    "path" => crate::pathunit::trigger_unit(&u),
                    _ => return None,
                };
                Some(self.load_unit(&t).0)
            })
            .collect();
        for n in names {
            let (id, unit) = self.load_unit(&n);
            let st = self.unit_status(&id, &active, &unit).await;
            let cur = (st.active.to_string(), st.sub.to_string());
            if last.get(&id) != Some(&cur) {
                last.insert(id.clone(), cur.clone());
                let mut changed: HashMap<String, Value<'static>> = HashMap::new();
                changed.insert("ActiveState".into(), Value::from(cur.0.clone()));
                changed.insert("SubState".into(), Value::from(cur.1.clone()));
                self.emit(
                    &super::unit_path(&id),
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    &(
                        "org.freedesktop.systemd1.Unit",
                        changed,
                        Vec::<String>::new(),
                    ),
                )
                .await;
                let mut svc: HashMap<String, Value<'static>> = HashMap::new();
                svc.insert("Result".into(), Value::from(st.result.clone()));
                svc.insert("MainPID".into(), Value::from(st.main_pid));
                self.emit(
                    &super::unit_path(&id),
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    &(
                        "org.freedesktop.systemd1.Service",
                        svc,
                        Vec::<String>::new(),
                    ),
                )
                .await;
            }
            if !self.is_transient_file(&unit) {
                if self.collect_exited(&id, &unit, 10_000_000).await {
                    last.remove(&id);
                }
                continue;
            }
            // CollectMode=inactive: unload after it has been inactive for a while,
            // so clients like `systemd-run --wait` can still read the results.
            let rs = state::for_unit(&self.cfg.run_dir, &id);
            let since = rs.get_u64(keys::INACTIVE_ENTER);
            let elapsed_timer = unit.utype() == "timer"
                && rs.has(crate::timer::ELAPSED)
                && !unit.get_bool("Timer", "RemainAfterElapse", true);
            // CollectMode=inactive-or-failed (dbus-broker's transient
            // services, gnome-desktop's app scopes): a failed one goes too,
            // instead of staying in `systemctl --failed`.
            let collect_failed = cur.0 == "failed"
                && unit.get("Unit", "CollectMode").as_deref() == Some("inactive-or-failed");
            let since = if collect_failed && since == 0 {
                rs.get_u64(keys::ACTIVE_EXIT)
            } else {
                since
            };
            // An inactive one waits 10 s (systemd-run --wait reads it); a
            // failed one to collect goes at once, as systemd does.
            let grace = if collect_failed { 0 } else { 10_000_000 };
            let idle = (cur.0 == "inactive" || collect_failed)
                && since > 0
                && crate::util::now_realtime_usec().saturating_sub(since) >= grace
                && !triggered.contains(&id);
            if idle || elapsed_timer {
                self.dyn_stop(&id, &unit).await;
                self.remove_transient_file(&id).await;
                last.remove(&id);
                self.emit(
                    super::MANAGER_PATH,
                    super::props::MANAGER_IFACE,
                    "UnitRemoved",
                    &(id.clone(), super::op(super::unit_path(&id))),
                )
                .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::result;

    fn prop(k: &str, v: Value<'_>) -> (String, OwnedValue) {
        (k.to_string(), v.try_to_owned().unwrap())
    }

    #[test]
    fn lines_cannot_be_injected() {
        // A value or property name with a newline would add its own lines.
        let bad = [
            prop("Description", Value::from("x\nExecStartPre=/bin/false")),
            prop("Description", Value::from("x\\")),
            prop("User=root\nGroup", Value::from("x")),
            prop("WorkingDirectory", Value::from(vec!["/a", "b\nc"])),
        ];
        for p in bad {
            assert!(
                unit_file("a.service", std::slice::from_ref(&p)).is_err(),
                "{p:?}"
            );
        }
        // Exec lines and Environment= quote their words: newlines stay inside.
        let exec = Value::from(vec![(
            "/bin/echo".to_string(),
            vec!["echo".to_string(), "a\nb".to_string()],
            false,
        )]);
        let text = unit_file(
            "a.service",
            &[
                prop("ExecStart", exec),
                prop("Description", Value::from("ok")),
            ],
        )
        .unwrap();
        assert!(
            text.contains("ExecStart=@\"/bin/echo\" \"echo\" \"a\\nb\"\n"),
            "{text}"
        );
        assert!(text.contains("Description=ok\n"), "{text}");
    }

    #[test]
    fn modes_are_octal() {
        // Read back as the runner does: the text is octal.
        let read = |k: &str, v: u32| {
            let text = unit_file("a.service", &[prop(k, Value::from(v))]).unwrap();
            let mut f = crate::unit::UnitFile::default();
            f.parse_str(&text);
            let val = f
                .entries
                .iter()
                .find(|(s, key, _)| s == "Service" && key == k)
                .map(|(_, _, val)| val.clone())
                .unwrap_or_else(|| panic!("{k} is not in {text}"));
            (u32::from_str_radix(&val, 8).ok(), val)
        };
        for k in [
            "UMask",
            "RuntimeDirectoryMode",
            "StateDirectoryMode",
            "CacheDirectoryMode",
            "LogsDirectoryMode",
            "ConfigurationDirectoryMode",
        ] {
            for v in [0, 0o022, 0o066, 0o077, 0o700, 0o750, 0o2755, 0o7777] {
                assert_eq!(read(k, v).0, Some(v), "{k} {v:o}");
            }
        }
        assert_eq!(read("UMask", 0o077).1, "0077");
        // Other numbers stay decimal.
        assert_eq!(read("FileDescriptorStoreMax", 63).1, "63");
    }

    #[test]
    fn scope_round_trip() {
        let run =
            std::env::temp_dir().join(format!("uinitconverter-scopes-{}", std::process::id()));
        let cg = run.join("cg");
        std::fs::create_dir_all(cg.join("run-u1.scope")).unwrap();
        let scope = Transient {
            kind: "scope",
            cgroup: cg.join("run-u1.scope"),
            send_sighup: true,
            slice: "system.slice".into(),
            description: "a\nb".into(),
        };
        save_scope(&run, "run-u1.scope", &scope);
        // Its cgroup is gone: not taken over.
        let gone = Transient {
            cgroup: cg.join("gone.slice"),
            kind: "slice",
            ..scope.clone()
        };
        save_scope(&run, "gone.slice", &gone);
        // Ordinary unit state is not a scope record.
        state::for_unit(&run, "x.service").set(keys::RESULT, result::SUCCESS);
        let got = load_scopes(&run);
        assert_eq!(got.len(), 1);
        let (n, t) = &got[0];
        assert_eq!(n, "run-u1.scope");
        assert_eq!(
            (t.kind, &t.cgroup, t.send_sighup),
            ("scope", &scope.cgroup, true)
        );
        assert_eq!(
            (t.slice.as_str(), t.description.as_str()),
            ("system.slice", "a b")
        );
        std::fs::remove_dir_all(&run).unwrap();
    }
}
