//! Transient .service/.timer/.path units (systemd-run): D-Bus properties are
//! turned into a unit file under TRANSIENT_DIR and started on demand.

use std::collections::HashMap;
use std::fs;

use uinitconverter_exec::seccomp::all_namespaces;
use zbus::zvariant::Value;

use super::{Daemon, Handles, Transient};
use crate::state::{self, keys};
use crate::unit::parse_bool;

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

/// The settings that confine a program and that a transient unit can't have
/// here, by their D-Bus names. Asking for one fails the call, as a property
/// that systemd doesn't know does there: the program would run without it.
const REFUSED: &[&str] = &[
    // The runner applies them, but render() doesn't know their D-Bus types.
    "DeviceAllow",
    "IPAddressDeny",
    "RestrictAddressFamilies",
    "RestrictNamespaces",
    "RootDirectoryFileDescriptor",
    "SystemCallFilter",
    // The values other than yes and no of what is a boolean without the Ex.
    "PrivateTmpEx",
    "PrivateUsersEx",
    "ProtectControlGroupsEx",
    "ProtectHostnameEx",
    // Old names, which the runner doesn't read.
    "InaccessibleDirectories",
    "ReadOnlyDirectories",
    "ReadWriteDirectories",
    // The runner doesn't apply them.
    "AppArmorProfile",
    "BPFProgram",
    "BindNetworkInterface",
    "BindReadOnlyPaths",
    "IPCNamespacePath",
    "IPEgressFilterPath",
    "IPIngressFilterPath",
    "KeyringMode",
    "NFTSet",
    "NetworkNamespacePath",
    "NoExecPaths",
    "PrivateBPF",
    "PrivatePIDs",
    "RestrictFileSystems",
    "RestrictNetworkInterfaces",
    "RootEphemeral",
    "RootImage",
    "RootMStack",
    "SELinuxContext",
    "SecureBits",
    "SmackProcessLabel",
    "SocketBindDeny",
    "TemporaryFileSystem",
    "UserNamespacePath",
];

/// Whether a value of a REFUSED setting asks for nothing.
fn asks_nothing(name: &str, v: &Value<'_>) -> bool {
    match v {
        Value::Bool(b) => !b,
        Value::I32(n) => *n == 0,
        // The namespace types that stay allowed.
        Value::U64(n) if name == "RestrictNamespaces" => n & all_namespaces() == all_namespaces(),
        Value::Str(s) => match name {
            "KeyringMode" => s.is_empty() || *s == "inherit",
            "SELinuxContext" => s.is_empty() || *s == "-",
            // PrivatePIDs= and the like: a word or a boolean.
            n if n.starts_with("Pr") => s.is_empty() || parse_bool(s) == Some(false),
            _ => s.is_empty(),
        },
        Value::Array(a) => a.is_empty(),
        // A flag (an allow list, or to ignore a failure) and a list or a name:
        // an empty one is a reset. Only RestrictAddressFamilies= takes an empty
        // allow list as it is: no family is allowed.
        Value::Structure(s) => s.fields().iter().all(|f| match f {
            Value::Bool(_) if name != "RestrictAddressFamilies" => true,
            f => asks_nothing(name, f),
        }),
        _ => false,
    }
}

/// Whether the caller asks for a confinement that the unit wouldn't get.
pub(super) fn not_applied(name: &str, v: &Value<'_>) -> bool {
    REFUSED.contains(&name) && !asks_nothing(name, v)
}

/// The limits on resources that the runner reads, and those that it doesn't.
const LIMITS: [&str; 2] = [
    "CPUQuotaPerSecUSec MemoryHigh MemoryLimit MemoryMax TasksMax",
    "IOReadBandwidthMax IOReadIOPSMax IOWriteBandwidthMax IOWriteIOPSMax MemorySwapMax MemoryZSwapMax RuntimeMaxUSec",
];

/// For a limit other than infinity, whether the runner reads it: none of the
/// Startup* ones and of the percentages (MemoryMaxScale).
pub(super) fn limit(name: &str, v: &Value<'_>) -> Option<bool> {
    let base = name.trim_start_matches("Startup").trim_end_matches("Scale");
    let list = LIMITS
        .iter()
        .position(|l| l.split(' ').any(|l| l == base))?;
    (*v != Value::U64(u64::MAX)).then_some(list == 0 && base == name)
}

/// What DynamicUser=yes implies in systemd and the runner applies.
const DYNAMIC_USER: &[(&str, &str)] = &[
    ("NoNewPrivileges", "yes"),
    ("PrivateTmp", "yes"),
    ("ProtectHome", "read-only"),
    ("ProtectSystem", "strict"),
    ("RestrictSUIDSGID", "yes"),
];

/// The words the runner knows for these settings; it ignores any other.
const WORDS: &[(&str, &str)] = &[
    ("DevicePolicy", "auto closed strict"),
    ("ProcSubset", "all pid"),
    ("ProtectProc", "default noaccess invisible ptraceable"),
];

const PATHS: &[&str] = &["InaccessiblePaths", "ReadOnlyPaths", "ReadWritePaths"];

/// Whether a path has the `+` prefix: meant below RootDirectory=, while the
/// runner takes it on the host.
fn has_plus(name: &str, v: &Value<'_>) -> bool {
    let plus = |p: &str| p.trim_start_matches('-').starts_with('+');
    let plus = |x: &Value<'_>| <&str>::try_from(x).is_ok_and(plus);
    PATHS.contains(&name) && matches!(v, Value::Array(a) if a.iter().any(plus))
}

fn ignored(name: &str) {
    eprintln!("initconvertd: transient property {name} with an unsupported type, ignored");
}

/// Quote one word for a unit file (no specifier expansion of literal '%').
fn quote(w: &str) -> String {
    let e = w
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('\n', "\\n");
    format!("\"{e}\"")
}

/// A word of the *Paths= settings, quoted: an apostrophe in one path would
/// lose the whole line. None if it isn't absolute, which systemd refuses too:
/// the runner skips a `-` path that it doesn't find.
fn quote_path(w: &str) -> Option<String> {
    let path = w.trim_start_matches(['-', '+']);
    path.starts_with('/').then(|| quote(w))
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
                // The runner reads prefixes within quotes too, as systemd does.
                if path.starts_with(['-', '@', '+', '!', ':', '|']) {
                    return Err(format!("Invalid path in transient property {name}"));
                }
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
                    // The kernel refuses 0 %, which would leave no limit.
                    let pct = (t / 10_000).max(1);
                    out.push(("Service", "CPUQuota".into(), format!("{pct}%")));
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
                Value::Array(a) if a.iter().all(|x| matches!(x, Value::Str(_))) => {
                    let words = a.iter().filter_map(|x| <&str>::try_from(x).ok());
                    match name {
                        n if PATHS.contains(&n) => words
                            .map(quote_path)
                            .collect::<Option<Vec<_>>>()
                            .ok_or_else(|| format!("Invalid value for transient property {name}"))?
                            .join(" "),
                        _ => words.collect::<Vec<_>>().join(" "),
                    }
                }
                _ => {
                    ignored(name);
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
    let unknown = |(k, words): &(&str, &str)| *k == key && !words.split(' ').any(|w| w == val);
    let unknown = !val.is_empty() && WORDS.iter().any(unknown);
    if unknown || val.contains(['\n', '\r']) || val.ends_with('\\') {
        return Err(format!("Invalid value for transient property {key}"));
    }
    Ok(())
}

pub fn unit_file(name: &str, props: &[(String, Value<'_>)]) -> Result<String, String> {
    let is_timer = name.ends_with(".timer");
    let mut sections: Vec<(&'static str, Vec<String>)> = vec![
        ("Unit", Vec::new()),
        (if is_timer { "Timer" } else { "Service" }, Vec::new()),
    ];
    let host = [Value::from(""), Value::from("/")];
    let root = |(k, v): &(String, Value<'_>)| k == "RootDirectory" && !host.contains(v);
    let root = props.iter().any(root);
    for (k, v) in props {
        if not_applied(k, v) || root && has_plus(k, v) {
            return Err(format!(
                "Transient property {k} is not supported by uinitconverter with this value: the program would run without it"
            ));
        }
        if IGNORED.contains(&k.as_str()) || REFUSED.contains(&k.as_str()) {
            continue;
        }
        // The runner makes the mounts of a sandboxed service slave anyway.
        if k == "MountFlags" || limit(k, v) == Some(false) {
            ignored(k);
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
    // At the end: the last line of a setting counts.
    let mut file = crate::unit::UnitFile::default();
    file.parse_str(&text);
    if file.get_bool("Service", "DynamicUser") == Some(true) {
        text.push_str("[Service]\n");
        for (key, want) in DYNAMIC_USER {
            let had = file.get("Service", key).unwrap_or("no");
            // ProtectHome=yes and tmpfs are stricter.
            if had != *want && (*key != "ProtectHome" || parse_bool(had) == Some(false)) {
                text.push_str(&format!("{key}={want}\n"));
            }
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
        props: &[(String, Value<'_>)],
        aux: &[(String, Vec<(String, Value<'_>)>)],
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
        props: &[(String, Value<'_>)],
        fds: &Handles<'_>,
    ) -> Result<(), String> {
        let store = self.cfg.run_dir.join("fdstore");
        for (k, v) in props {
            let Some(key) = k
                .strip_suffix("FileDescriptor")
                .filter(|k| k.starts_with("Standard"))
            else {
                continue;
            };
            let Value::Fd(fd) = v else {
                return Err(format!("{k}: not a file descriptor"));
            };
            self.stored
                .put(
                    &store,
                    &format!("{name}#stdio"),
                    stdio_name(key),
                    |sock, request| fds.send(fd, sock, request),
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
    use uinitconverter_exec::sandbox::Sandbox;

    fn prop<'a>(k: &str, v: Value<'a>) -> (String, Value<'a>) {
        (k.to_string(), v)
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
        // Nor a prefix in the program's path: "+" runs it as root, unconfined.
        for path in ["+/bin/sh", "-/bin/sh", "!/bin/sh", "@/bin/sh", ":/bin/sh"] {
            let exec = Value::from(vec![(path, vec![path], false)]);
            assert!(
                unit_file("a.service", &[prop("ExecStart", exec)]).is_err(),
                "{path}"
            );
        }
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

    /// The [Service] lines of one property.
    fn lines(k: &str, v: Value<'_>) -> Result<Vec<String>, String> {
        let text = unit_file("a.service", &[prop(k, v)])?;
        let (_, body) = text.split_once("[Service]\n").unwrap();
        Ok(body.lines().map(String::from).collect())
    }

    /// The value of a list with its allow flag (bas).
    fn bas(allow: bool, l: &[&str]) -> Value<'static> {
        Value::from((allow, l.iter().map(|s| s.to_string()).collect::<Vec<_>>()))
    }

    /// A confinement that would be missing fails the call; the types are
    /// systemd's.
    #[test]
    fn missing_confinement_is_refused() {
        for (k, v) in [
            // Types that aren't rendered.
            ("SystemCallFilter", bas(true, &["@system-service"])),
            ("SystemCallFilter", bas(false, &["kill"])),
            ("RestrictAddressFamilies", bas(true, &["AF_UNIX"])),
            ("RestrictAddressFamilies", bas(true, &[])),
            // yes, and ~user.
            ("RestrictNamespaces", Value::from(0u64)),
            (
                "RestrictNamespaces",
                Value::from(all_namespaces() & !(libc::CLONE_NEWUSER as u64)),
            ),
            (
                "IPAddressDeny",
                Value::from(vec![(2i32, vec![0u8; 4], 0u32)]),
            ),
            ("DeviceAllow", Value::from(vec![("/dev/null", "rw")])),
            // The other D-Bus names of settings the runner applies.
            ("PrivateTmpEx", Value::from("disconnected")),
            ("PrivateUsersEx", Value::from("self")),
            ("ProtectControlGroupsEx", Value::from("strict")),
            ("ProtectHostnameEx", Value::from(("private", ""))),
            // Old names.
            ("InaccessibleDirectories", Value::from(vec!["/home"])),
            ("ReadOnlyDirectories", Value::from(vec!["/etc"])),
            ("ReadWriteDirectories", Value::from(vec!["/var"])),
            // Settings that the runner doesn't apply.
            ("PrivatePIDs", Value::from("yes")),
            ("KeyringMode", Value::from("private")),
            ("NoExecPaths", Value::from(vec!["/"])),
            ("RootEphemeral", Value::from(true)),
            ("SecureBits", Value::from(1i32)),
            ("SELinuxContext", Value::from("-x_t")),
            ("SmackProcessLabel", Value::from((true, "x"))),
            // A name, not a boolean.
            ("AppArmorProfile", Value::from((false, "off"))),
            ("RestrictFileSystems", bas(false, &["ext4"])),
            (
                "BindReadOnlyPaths",
                Value::from(vec![("/etc", "/etc", false, 0u64)]),
            ),
            (
                "SocketBindDeny",
                Value::from(vec![(0i32, 0i32, 0u16, 0u16)]),
            ),
        ] {
            let e = lines(k, v).unwrap_err();
            assert!(e.contains(&format!("{k} is not supported")), "{k}: {e}");
        }
    }

    /// What asks for nothing, or confines nothing, starts.
    #[test]
    fn other_settings_still_start() {
        for (k, v) in [
            // Refused with another value.
            ("SystemCallFilter", bas(true, &[])),
            ("RestrictAddressFamilies", bas(false, &[])),
            ("RestrictNamespaces", Value::from(all_namespaces())),
            ("PrivatePIDs", Value::from("no")),
            ("KeyringMode", Value::from("inherit")),
            ("RootEphemeral", Value::from(false)),
            ("SELinuxContext", Value::from("")),
            // `RestrictFileSystems=` and `AppArmorProfile=-` of systemd-run.
            ("RestrictFileSystems", bas(true, &[])),
            ("RestrictNetworkInterfaces", bas(true, &[])),
            ("SELinuxContext", Value::from("-")),
            ("AppArmorProfile", Value::from((true, ""))),
            ("SmackProcessLabel", Value::from((true, ""))),
            ("NoExecPaths", Value::from(Vec::<String>::new())),
            // Nothing reads them: left out.
            ("MountFlags", Value::from(libc::MS_SLAVE as u64)),
            ("RuntimeMaxUSec", Value::from(5u64)),
            ("MemorySwapMax", Value::from(0u64)),
            ("MemoryZSwapMax", Value::from(0u64)),
            ("MemoryMaxScale", Value::from(1u32)),
            ("StartupMemoryMax", Value::from(1u64)),
            // No unit-file form here: left out.
            (
                "SuccessExitStatus",
                Value::from((vec![3i32], Vec::<i32>::new())),
            ),
            ("CPUAffinity", Value::from(vec![1u8, 0])),
            ("LoadCredential", Value::from(vec![("a", "/etc/hostname")])),
            (
                "BindPaths",
                Value::from(vec![("/tmp", "/tmp", false, 0u64)]),
            ),
            (
                "IPAddressAllow",
                Value::from(vec![(2i32, vec![127u8, 0, 0, 1], 32u32)]),
            ),
        ] {
            assert_eq!(lines(k, v).unwrap(), Vec::<String>::new(), "{k}");
        }
        for (k, v, want) in [
            // A line that the runner doesn't read.
            (
                "StandardOutputFile",
                Value::from("/tmp/x"),
                "StandardOutputFile=/tmp/x",
            ),
            (
                "StandardOutputFileToAppend",
                Value::from("/tmp/x"),
                "StandardOutputFileToAppend=/tmp/x",
            ),
            ("LimitNOFILESoft", Value::from(9u64), "LimitNOFILESoft=9"),
            ("MemoryMax", Value::from(1024u64), "MemoryMax=1024"),
            ("TasksMax", Value::from(u64::MAX), "TasksMax=infinity"),
            // 50 %, and 0.5 %, which must not become 0 %.
            (
                "CPUQuotaPerSecUSec",
                Value::from(500_000u64),
                "CPUQuota=50%",
            ),
            ("CPUQuotaPerSecUSec", Value::from(5_000u64), "CPUQuota=1%"),
            // Confinement that the runner applies.
            ("PrivateTmp", Value::from(true), "PrivateTmp=yes"),
            (
                "ProtectSystem",
                Value::from("strict"),
                "ProtectSystem=strict",
            ),
            ("DevicePolicy", Value::from("closed"), "DevicePolicy=closed"),
            (
                "SystemCallArchitectures",
                Value::from(vec!["native"]),
                "SystemCallArchitectures=native",
            ),
        ] {
            assert_eq!(lines(k, v).unwrap(), [want]);
        }
    }

    /// The unit the runner loads from these properties.
    fn unit(props: &[(String, Value<'_>)]) -> crate::loader::Unit {
        let mut file = crate::unit::UnitFile::default();
        file.parse_str(&unit_file("a.service", props).unwrap());
        crate::loader::Unit {
            id: "a.service".into(),
            names: vec!["a.service".into()],
            fragment: None,
            dropins: Vec::new(),
            load_state: crate::loader::LoadState::Loaded,
            load_error: None,
            file,
        }
    }

    /// The words of WORDS are those the runner acts on; another one, which it
    /// would ignore, fails the call.
    #[test]
    fn unknown_words_are_refused() {
        for (k, words) in WORDS {
            for w in words.split(' ') {
                let u = unit(&[prop(k, Value::from(w))]);
                let sb = Sandbox::from_unit(&u, std::path::Path::new("/nonexistent"), Vec::new());
                let acted_on = match *k {
                    "ProtectProc" => sb.protect_proc == w || w == "default",
                    "ProcSubset" => sb.proc_subset_pid || w == "all",
                    _ => {
                        let mut msgs = Vec::new();
                        uinitconverter_exec::bpf::device_rules(&u, "Service", &mut msgs);
                        msgs.is_empty()
                    }
                };
                assert!(acted_on, "{k}={w}");
            }
            assert_eq!(lines(k, Value::from("")).unwrap(), [format!("{k}=")]);
            let e = lines(k, Value::from("invisble")).unwrap_err();
            assert!(e.starts_with("Invalid"), "{k}: {e}");
        }
    }

    /// DynamicUser=yes brings what it implies, and the service's own
    /// directories stay writable with it.
    #[test]
    fn dynamic_user_confines() {
        let dynamic = || prop("DynamicUser", Value::from(true));
        let implied = |more: &[(&str, Value<'static>)]| {
            let mut props = vec![dynamic()];
            props.extend(more.iter().map(|(k, v)| prop(k, v.try_clone().unwrap())));
            let u = unit(&props);
            DYNAMIC_USER
                .iter()
                .map(|(k, _)| u.get("Service", k).unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let all = ["yes", "yes", "read-only", "strict", "yes"];
        assert_eq!(implied(&[]), all);
        // A weaker value doesn't win.
        assert_eq!(
            implied(&[
                ("NoNewPrivileges", Value::from(false)),
                ("PrivateTmp", Value::from(false)),
                ("ProtectHome", Value::from("no")),
                ("ProtectSystem", Value::from("full")),
                ("RestrictSUIDSGID", Value::from(false)),
            ]),
            all
        );
        for home in ["yes", "true", "tmpfs"] {
            let got = implied(&[("ProtectHome", Value::from(home))]);
            assert_eq!(got, ["yes", "yes", home, "strict", "yes"]);
        }
        let off = unit(&[prop("DynamicUser", Value::from(false))]);
        assert_eq!(off.get("Service", "ProtectSystem"), None);

        // As the runner does with a StateDirectory=, in a user namespace. Not
        // with PrivateTmp=, which would cover the directories of this test.
        let dir =
            std::env::temp_dir().join(format!("uinitconverter-dynuser-{}", std::process::id()));
        fs::create_dir_all(dir.join("state")).unwrap();
        let mut u = unit(&[
            dynamic(),
            prop("StateDirectory", Value::from(vec!["state"])),
        ]);
        assert_eq!(u.get_words("Service", "StateDirectory"), ["state"]);
        u.file.entries.retain(|(_, k, _)| k != "PrivateTmp");
        let own = vec![dir.join("state").display().to_string()];
        let sandbox = Sandbox::from_unit(&u, &dir.join("run"), own);
        fs::create_dir_all(dir.join("run")).unwrap();
        sandbox.prepare().unwrap();
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = (|| {
                if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) } < 0
                    || fs::write("/proc/self/setgroups", "deny").is_err()
                    || fs::write("/proc/self/uid_map", format!("0 {uid} 1")).is_err()
                    || fs::write("/proc/self/gid_map", format!("0 {gid} 1")).is_err()
                {
                    return 77;
                }
                if let Err(e) = sandbox.apply() {
                    eprintln!("apply: {e}");
                    return 2;
                }
                let writes = |p: &str| fs::write(dir.join(p), "x").is_ok();
                i32::from(!writes("state/x")) * 3 + i32::from(writes("x")) * 4
            })();
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let _ = fs::remove_dir_all(&dir);
        match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
            (true, 77) => eprintln!("no user namespaces, skipping"),
            got => assert_eq!(got, (true, 0)),
        }
    }

    /// The runner reads back each path as it was sent.
    #[test]
    fn paths_keep_their_words() {
        let sent = ["/home", "-/srv/Bob's files", "+/a\"b\\c", "/100%n"];
        for k in ["InaccessiblePaths", "ReadOnlyPaths", "ReadWritePaths"] {
            let paths = prop(k, Value::from(sent.to_vec()));
            let own = unit(std::slice::from_ref(&paths));
            assert_eq!(own.get_words("Service", k), sent, "{k}");
            // The `+` one would be meant below the new root.
            let root = |dir: &'static str| prop("RootDirectory", Value::from(dir));
            let e = unit_file("a.service", &[paths, root("/srv/root")]).unwrap_err();
            assert!(e.contains("not supported"), "{k}: {e}");
            for (p, dir) in [("+/a", "/"), ("+/a", ""), ("-/a+", "/srv/root")] {
                let p = prop(k, Value::from(vec![p]));
                assert!(unit_file("a.service", &[root(dir), p]).is_ok());
            }
            assert_eq!(
                lines(k, Value::from(Vec::<String>::new())).unwrap(),
                [format!("{k}=")]
            );
            for bad in ["", "etc", "-%h/x"] {
                let e = lines(k, Value::from(vec!["/home", bad])).unwrap_err();
                assert!(e.starts_with("Invalid"), "{k} {bad}: {e}");
            }
        }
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
