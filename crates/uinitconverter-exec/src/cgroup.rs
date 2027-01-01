//! cgroup v2 layout compatible with systemd: /sys/fs/cgroup/system.slice/<unit>.
//!
//! Using the same paths means sd_pid_get_unit(), `systemctl status` process
//! trees and resource-control settings work as on systemd.

use std::fs;
use std::path::{Path, PathBuf};

use crate::loader::Unit;

pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Where units' slices and cgroups are: the cgroup2 root.
pub fn base() -> PathBuf {
    PathBuf::from(CGROUP_ROOT)
}

/// A slice's cgroup.
pub fn slice_dir(slice: &str) -> PathBuf {
    base().join(slice_path(slice))
}

pub fn available() -> bool {
    Path::new(CGROUP_ROOT).join("cgroup.controllers").exists()
}

/// Whether the hierarchy is this process's user's, so that enter() has to
/// work. Root of a user namespace sees the real root's as nobody's.
pub fn is_own() -> bool {
    use std::os::unix::fs::MetadataExt;
    let euid = unsafe { libc::geteuid() };
    available() && fs::metadata(CGROUP_ROOT).is_ok_and(|m| m.uid() == euid)
}

/// "foo-bar.slice" -> "foo.slice/foo-bar.slice"
pub fn slice_path(slice: &str) -> PathBuf {
    let stem = slice.trim_end_matches(".slice");
    if stem == "-" || stem.is_empty() {
        return PathBuf::new();
    }
    let mut p = PathBuf::new();
    let mut acc = String::new();
    for part in stem.split('-') {
        if !acc.is_empty() {
            acc.push('-');
        }
        acc.push_str(part);
        p.push(format!("{acc}.slice"));
    }
    p
}

/// Parent slice of a slice: "user-1000.slice" -> "user.slice", "user.slice" -> "-.slice".
pub fn parent_slice(slice: &str) -> String {
    let stem = slice.trim_end_matches(".slice");
    match stem.rsplit_once('-') {
        Some((p, _)) if !p.is_empty() => format!("{p}.slice"),
        _ => "-.slice".into(),
    }
}

pub fn slice_of(unit: &Unit) -> String {
    unit.get("Service", "Slice")
        .or_else(|| unit.get("Scope", "Slice"))
        .unwrap_or_else(|| "system.slice".into())
}

pub fn unit_cgroup_dir(unit_id: &str, slice: &str) -> PathBuf {
    slice_dir(slice).join(&*crate::util::path_component(unit_id))
}

/// Enable the controllers we may need along the path from the root.
fn enable_controllers(dir: &Path) {
    let root = base();
    let Ok(rel) = dir.strip_prefix(&root) else {
        return;
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        let avail = fs::read_to_string(cur.join("cgroup.controllers")).unwrap_or_default();
        for c in ["cpu", "memory", "pids", "io"] {
            if avail.split_whitespace().any(|a| a == c) {
                let _ = fs::write(cur.join("cgroup.subtree_control"), format!("+{c}"));
            }
        }
        cur.push(comp);
    }
}

fn parse_bytes(v: &str) -> Option<String> {
    let v = v.trim();
    if v == "infinity" {
        return Some("max".into());
    }
    if let Some(pct) = v.strip_suffix('%') {
        let pct: f64 = pct.parse().ok()?;
        let total = fs::read_to_string("/proc/meminfo")
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|l| l.trim().trim_end_matches("kB").trim().parse::<u64>().ok())?
            * 1024;
        return Some(((total as f64) * pct / 100.0) as u64).map(|b| b.to_string());
    }
    let (num, mult) = match v.chars().last()? {
        'K' => (&v[..v.len() - 1], 1u64 << 10),
        'M' => (&v[..v.len() - 1], 1 << 20),
        'G' => (&v[..v.len() - 1], 1 << 30),
        'T' => (&v[..v.len() - 1], 1 << 40),
        _ => (v, 1),
    };
    let n: f64 = num.parse().ok()?;
    Some(((n * mult as f64) as u64).to_string())
}

fn chown_delegated(dir: &Path, uid: u32, gid: u32) {
    // cgroup v2 delegation: the directory and these three files.
    for p in [
        dir.to_path_buf(),
        dir.join("cgroup.procs"),
        dir.join("cgroup.threads"),
        dir.join("cgroup.subtree_control"),
    ] {
        if let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) {
            unsafe { libc::chown(c.as_ptr(), uid, gid) };
        }
    }
}

/// TasksMax= as pids.max takes it. A percentage is of what systemd takes it
/// of: the smallest of the kernel's limits and a container's own.
fn parse_tasks(v: &str) -> Option<String> {
    let v = v.trim();
    if v == "infinity" {
        return Some("max".into());
    }
    let Some(pct) = v.strip_suffix('%') else {
        return v.parse::<u64>().ok().map(|n| n.to_string());
    };
    let pct: f64 = pct.parse().ok()?;
    let most = [
        "/proc/sys/kernel/pid_max",
        "/proc/sys/kernel/threads-max",
        "/sys/fs/cgroup/pids.max",
    ]
    .iter()
    .filter_map(|f| fs::read_to_string(f).ok()?.trim().parse::<u64>().ok())
    .min()?;
    Some(((most as f64 * pct / 100.0) as u64).to_string())
}

/// The unit's TasksMax= as a number, u64::MAX for none.
pub fn tasks_max(unit: &Unit) -> u64 {
    unit.get(&unit.type_section(), "TasksMax")
        .and_then(|v| parse_tasks(&v)?.parse().ok())
        .unwrap_or(u64::MAX)
}

/// The unit's resource settings: a cgroup's file and what to write to it.
fn settings(unit: &Unit) -> Vec<(&'static str, String)> {
    let sec = unit.type_section();
    let get = |k: &str| unit.get(&sec, k);
    let quota = |v: String| {
        let pct = v.trim_end_matches('%').parse::<f64>().ok()?;
        Some(format!("{} 100000", (pct * 1000.0) as u64))
    };
    [
        (
            "memory.max",
            get("MemoryMax")
                .or_else(|| get("MemoryLimit"))
                .and_then(|v| parse_bytes(&v)),
        ),
        (
            "memory.high",
            get("MemoryHigh").and_then(|v| parse_bytes(&v)),
        ),
        ("cpu.max", get("CPUQuota").and_then(quota)),
        (
            "cpu.weight",
            get("CPUWeight").map(|v| v.replace("idle", "1")),
        ),
        ("io.weight", get("IOWeight").map(|v| format!("default {v}"))),
        ("pids.max", get("TasksMax").and_then(|v| parse_tasks(&v))),
    ]
    .into_iter()
    .filter_map(|(file, v)| Some((file, v?)))
    .collect()
}

fn write_settings(unit: &Unit, dir: &Path) {
    for (file, val) in settings(unit) {
        if let Err(e) = fs::write(dir.join(file), &val) {
            eprintln!("uinitconverter: {}: cannot set {file}={val}: {e}", unit.id);
        }
    }
}

/// The kernel's default for the limits that the unit doesn't set. Its cgroup
/// may be there from before, with processes that outlived the last run
/// (KillMode=process), and with a limit taken out of the unit since.
/// uresourced's weights and protection, maybe written already, stay.
fn lift_limits(unit: &Unit, dir: &Path) {
    let set = settings(unit);
    for (file, none) in [
        ("memory.max", "max"),
        ("memory.high", "max"),
        ("cpu.max", "max 100000"),
        ("pids.max", "max"),
    ] {
        if !set.iter().any(|(f, _)| *f == file) {
            // Not there without its controller.
            let _ = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(dir.join(file))
                .and_then(|mut f| std::io::Write::write_all(&mut f, none.as_bytes()));
        }
    }
}

/// The slice's cgroup, made with those of its parents where they are missing.
/// Each new one gets the limits of its unit, which `load` gives; one that is
/// there keeps what it has, as uresourced may have changed it since
/// (live_setting()).
pub fn make_slice(slice: &str, load: &dyn Fn(&str) -> Unit) -> Result<PathBuf, String> {
    make_slice_in(&base(), slice, load)
}

fn make_slice_in(root: &Path, slice: &str, load: &dyn Fn(&str) -> Unit) -> Result<PathBuf, String> {
    let mut dir = root.to_path_buf();
    for name in &slice_path(slice) {
        dir.push(name);
        match fs::create_dir(&dir) {
            Ok(()) => {
                enable_controllers(&dir);
                write_settings(&load(&name.to_string_lossy()), &dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    Ok(dir)
}

/// Create the unit's cgroup, apply resource settings and move `pid` into it.
/// `load` gives the units of the slices it is in.
/// With Delegate=, the cgroup (and DelegateSubgroup=, which receives the
/// process) is handed to `owner`.
pub fn enter(
    unit: &Unit,
    pid: u32,
    owner: Option<(u32, u32)>,
    load: &dyn Fn(&str) -> Unit,
) -> Result<PathBuf, String> {
    if !available() {
        return Err("cgroup2 not mounted".into());
    }
    let slice = slice_of(unit);
    make_slice(&slice, load)?;
    let dir = unit_cgroup_dir(&unit.id, &slice);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    enable_controllers(&dir);

    lift_limits(unit, &dir);
    write_settings(unit, &dir);

    let sec = unit.type_section();
    let delegate = unit
        .get(&sec, "Delegate")
        .map(|v| crate::unit::parse_bool(&v) != Some(false))
        .unwrap_or(false);
    let mut target = dir.clone();
    if delegate {
        if let Some(sub) = unit.get(&sec, "DelegateSubgroup") {
            target = dir.join(sub);
            fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
        if let Some((uid, gid)) = owner {
            chown_delegated(&dir, uid, gid);
            if target != dir {
                chown_delegated(&target, uid, gid);
            }
        }
    }
    let join = || fs::write(target.join("cgroup.procs"), pid.to_string());
    join()
        .or_else(|e| {
            // Left by the last run: a delegated cgroup whose controllers its
            // user gave to subgroups takes no process (EBUSY).
            if !delegate || !crate::util::cgroup_pids(&dir).is_empty() {
                return Err(e);
            }
            reset_delegated(&dir, &target);
            join()
        })
        .map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(dir)
}

/// What SetUnitProperties may change of a running unit: its weights and
/// memory protection, as uresourced sets them for the active user's session
/// (work_history part 341). The cgroup's file and what to write to it, an
/// error for a value it can't have, None for any other property.
pub fn live_setting(name: &str, value: u64) -> Option<Result<(&'static str, String), String>> {
    let (file, prefix) = match name {
        "CPUWeight" => ("cpu.weight", ""),
        "IOWeight" => ("io.weight", "default "),
        "MemoryMin" => ("memory.min", ""),
        "MemoryLow" => ("memory.low", ""),
        _ => return None,
    };
    let weight = file.ends_with(".weight");
    let text = match value {
        // Not set: the kernel's default.
        u64::MAX if weight => "100".to_string(),
        u64::MAX => "max".to_string(),
        v if weight && !(1..=10000).contains(&v) => {
            return Some(Err(format!("{name}={v} is not between 1 and 10000")))
        }
        v => v.to_string(),
    };
    Some(Ok((file, format!("{prefix}{text}"))))
}

/// Write live_setting()s to the cgroup `dir`, which has to exist: a unit's
/// last process takes its cgroup with it.
pub fn set_live(dir: &Path, settings: &[(&str, String)]) -> Result<(), String> {
    if !dir.is_dir() {
        return Err("it has no cgroup, so it isn't running".into());
    }
    enable_controllers(dir);
    for (file, value) in settings {
        // Without O_CREAT, as a cgroup's files are the kernel's.
        fs::OpenOptions::new()
            .write(true)
            .open(dir.join(file))
            .and_then(|mut f| std::io::Write::write_all(&mut f, value.as_bytes()))
            .map_err(|e| format!("cannot set {file}={value}: {e}"))?;
    }
    Ok(())
}

/// The subgroup for a unit's ExecStop=, ExecReload= and ExecStopPost=
/// commands, as systemd names it. Its own, because the unit's cgroup takes
/// no process once a delegated one has given its controllers to subgroups.
pub const CONTROL: &str = ".control";

/// Move `pid` into CONTROL below the unit's cgroup `dir`.
pub fn enter_control(dir: &Path, pid: u32) -> std::io::Result<()> {
    let control = dir.join(CONTROL);
    match fs::create_dir(&control) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    fs::write(control.join("cgroup.procs"), pid.to_string())
}

/// Without a process in it: remove what is below `dir`, but not `keep`, and
/// take the controllers back from there.
fn reset_delegated(dir: &Path, keep: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p != keep && e.file_type().is_ok_and(|t| t.is_dir()) {
            remove(&p);
        }
    }
    for d in [keep, dir] {
        let f = d.join("cgroup.subtree_control");
        let on = fs::read_to_string(&f).unwrap_or_default();
        for c in on.split_whitespace() {
            let _ = fs::write(&f, format!("-{c}"));
        }
    }
}

/// MEMORY_PRESSURE_WATCH= and MEMORY_PRESSURE_WRITE= for the unit's
/// processes, as systemd's exec_invoke() sets them (MemoryPressureWatch=,
/// MemoryPressureThresholdSec=). Without them sd-event's
/// sd_event_add_memory_pressure() looks for the file itself and first checks
/// /proc/pressure, which the service's SELinux domain may not search
/// (systemd_hostnamed_t and proc_psi_t on Fedora). `dir` is the unit's
/// cgroup, None if it has none; "off" still gives /dev/null then.
pub fn memory_pressure_env(unit: &Unit, dir: Option<&Path>) -> Vec<(String, String)> {
    let sec = unit.type_section();
    pressure_env(
        unit.get(&sec, "MemoryPressureWatch").as_deref(),
        unit.get(&sec, "MemoryPressureThresholdSec").as_deref(),
        dir.map(|d| d.join("memory.pressure")).as_deref(),
    )
}

fn pressure_env(
    watch: Option<&str>,
    threshold: Option<&str>,
    file: Option<&Path>,
) -> Vec<(String, String)> {
    let watch = watch.unwrap_or("auto");
    if watch == "skip" {
        return Vec::new();
    }
    if crate::unit::parse_bool(watch) == Some(false) {
        return vec![("MEMORY_PRESSURE_WATCH".into(), "/dev/null".into())];
    }
    // No file: no cgroup, no memory controller or no PSI; systemd sets nothing.
    let Some(file) = file.filter(|f| f.exists()) else {
        return Vec::new();
    };
    const WINDOW_USEC: u64 = 2_000_000;
    let usec = match threshold.and_then(|v| crate::unit::parse_timespan_usec(v, 1_000_000)) {
        None | Some(u64::MAX) => 200_000,
        Some(u) => u.clamp(1, WINDOW_USEC),
    };
    // The trigger line is encoded with its trailing NUL, as systemd does.
    let write = base64(format!("some {usec} {WINDOW_USEC}\0").as_bytes());
    vec![
        ("MEMORY_PRESSURE_WATCH".into(), file.display().to_string()),
        ("MEMORY_PRESSURE_WRITE".into(), write),
    ]
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Signal every process in the unit's cgroup except `except` (0: none) and
/// those in the cgroups `spare`. Returns how many there were.
pub fn kill_all(dir: &Path, sig: i32, except: u32, spare: &[PathBuf]) -> usize {
    let others = || {
        let mut pids = crate::util::cgroup_pids(dir);
        let all = pids.len();
        let spared: Vec<u32> = spare
            .iter()
            .flat_map(|d| crate::util::cgroup_pids(d))
            .collect();
        pids.retain(|p| *p != 0 && *p != except && !spared.contains(p));
        let inside = pids.len() < all;
        (pids, inside)
    };
    let (mut pids, inside) = others();
    let n = pids.len();
    // The kernel's own, which no fork() gets away from.
    if sig == libc::SIGKILL && !inside && fs::write(dir.join("cgroup.kill"), "1").is_ok() {
        return n;
    }
    let kill = |pids: &[u32]| {
        for &p in pids {
            unsafe { libc::kill(p as i32, sig) };
        }
    };
    kill(&pids);
    // With `except` in there, by hand: again for those forked since the list
    // was read. The limit is for one that can't be killed (state D).
    let mut round = 0;
    while sig == libc::SIGKILL && !pids.is_empty() && round < 200 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pids = others().0;
        kill(&pids);
        round += 1;
    }
    n
}

/// Remove a cgroup and those below it, the deepest first.
pub fn remove(dir: &Path) {
    let rmdir = |d: &Path| {
        let _ = fs::remove_dir(d);
    };
    crate::util::walk_cgroup(dir, |_| {}, rmdir);
}

pub fn read_u64(dir: &Path, file: &str) -> Option<u64> {
    let s = fs::read_to_string(dir.join(file)).ok()?;
    s.split_whitespace().next()?.parse().ok()
}

pub fn cpu_usage_nsec(dir: &Path) -> Option<u64> {
    let s = fs::read_to_string(dir.join("cpu.stat")).ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix("usage_usec "))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|u| u * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices() {
        assert_eq!(slice_path("system.slice"), PathBuf::from("system.slice"));
        assert_eq!(
            slice_path("system-getty.slice"),
            PathBuf::from("system.slice/system-getty.slice")
        );
    }

    fn unit(id: &str, text: &str) -> Unit {
        let mut file = crate::unit::UnitFile::default();
        file.parse_str(text);
        Unit {
            id: id.into(),
            names: vec![id.into()],
            fragment: None,
            dropins: Vec::new(),
            load_state: crate::loader::LoadState::Loaded,
            load_error: None,
            file,
        }
    }

    #[test]
    fn new_slices_get_their_limits() {
        let root = std::env::temp_dir().join(format!("uinitconverter-mks-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let load = |n: &str| {
            asked.borrow_mut().push(n.to_string());
            match n {
                "a.slice" => unit(n, "[Slice]\nMemoryMax=1M\nCPUQuota=200%\n"),
                _ => unit(
                    n,
                    "[Slice]\nTasksMax=7\nIOWeight=50\n[Service]\nTasksMax=9\n",
                ),
            }
        };
        let make = |n: &str| make_slice_in(&root, n, &load).unwrap();
        let has = |f: &str| fs::read_to_string(root.join(f)).unwrap();
        assert_eq!(make("a-b.slice"), root.join("a.slice/a-b.slice"));
        assert_eq!(*asked.borrow(), ["a.slice", "a-b.slice"]);
        assert_eq!(has("a.slice/memory.max"), "1048576");
        assert_eq!(has("a.slice/cpu.max"), "200000 100000");
        assert_eq!(has("a.slice/a-b.slice/pids.max"), "7");
        assert_eq!(has("a.slice/a-b.slice/io.weight"), "default 50");
        // What was changed since stays.
        fs::write(root.join("a.slice/memory.max"), "5").unwrap();
        make("a-b.slice");
        make("a-c.slice");
        assert_eq!(has("a.slice/memory.max"), "5");
        assert_eq!(asked.borrow().len(), 3);
        assert_eq!(make("-.slice"), root);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_limit_taken_out_is_lifted() {
        let d = std::env::temp_dir().join(format!("uinitconverter-lift-{}", std::process::id()));
        fs::create_dir(&d).unwrap();
        for f in ["memory.max", "cpu.max", "pids.max", "cpu.weight"] {
            fs::write(d.join(f), "1234").unwrap();
        }
        lift_limits(&unit("a.service", "[Service]\nTasksMax=9\n"), &d);
        let has = |f: &str| fs::read_to_string(d.join(f)).ok();
        let now = [
            "memory.max",
            "cpu.max",
            "pids.max",
            "cpu.weight",
            "memory.high",
        ]
        .map(has);
        fs::remove_dir_all(&d).unwrap();
        // pids.max is write_settings()'s, and no file is made.
        let want = [
            Some("max"),
            Some("max 100000"),
            Some("1234"),
            Some("1234"),
            None,
        ];
        assert_eq!(now.each_ref().map(|v| v.as_deref()), want);
    }

    #[test]
    fn tasks() {
        let n = |v: &str| parse_tasks(v);
        assert_eq!(n("infinity").as_deref(), Some("max"));
        assert_eq!(n("200").as_deref(), Some("200"));
        assert_eq!(n("many"), None);
        let all: u64 = n("100%").unwrap().parse().unwrap();
        for f in ["pid_max", "threads-max"] {
            let v = fs::read_to_string(format!("/proc/sys/kernel/{f}")).unwrap();
            assert!(all <= v.trim().parse().unwrap());
        }
        let third: u64 = n("33%").unwrap().parse().unwrap();
        assert!(third > 0 && third.abs_diff(all * 33 / 100) <= 1);
        let u = unit("a.slice", "[Slice]\nTasksMax=12\n");
        assert_eq!(
            (tasks_max(&u), tasks_max(&unit("b.slice", ""))),
            (12, u64::MAX)
        );
    }

    #[test]
    fn live_settings() {
        let ok = |n: &str, v: u64| live_setting(n, v).unwrap().unwrap();
        assert_eq!(ok("CPUWeight", 500), ("cpu.weight", "500".into()));
        assert_eq!(ok("CPUWeight", u64::MAX), ("cpu.weight", "100".into()));
        assert_eq!(ok("IOWeight", 500), ("io.weight", "default 500".into()));
        assert_eq!(
            ok("MemoryMin", 262144000),
            ("memory.min", "262144000".into())
        );
        assert_eq!(ok("MemoryLow", 0), ("memory.low", "0".into()));
        assert_eq!(ok("MemoryLow", u64::MAX), ("memory.low", "max".into()));
        assert!(live_setting("CPUWeight", 0).unwrap().is_err());
        assert!(live_setting("IOWeight", 10001).unwrap().is_err());
        assert!(live_setting("MemoryMax", 1).is_none());

        let d = std::env::temp_dir().join(format!("uinitconverter-live-{}", std::process::id()));
        let set = |f: &str| set_live(&d, &[(f, "500".to_string())]);
        assert!(set("cpu.weight").unwrap_err().contains("isn't running"));
        fs::create_dir(&d).unwrap();
        fs::write(d.join("cpu.weight"), "").unwrap();
        let there = set("cpu.weight");
        let missing = set("io.weight");
        let text = fs::read_to_string(d.join("cpu.weight")).unwrap();
        let made = d.join("io.weight").exists();
        fs::remove_dir_all(&d).unwrap();
        assert_eq!((there, text.as_str()), (Ok(()), "500"));
        assert!(missing.is_err() && !made);
    }

    /// A tree with more levels than the daemon may open files, and with
    /// siblings above, beside and below the deep part.
    #[test]
    fn deep_tree() {
        const LEVELS: u32 = 1100;
        // The daemon's soft limit, also where the tests run with a higher one.
        let mut files = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `files` is a valid rlimit in both calls.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut files), 0);
            files.rlim_cur = files.rlim_max.min(1024);
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &files), 0);
        }
        let root = std::env::temp_dir().join(format!("uinitconverter-deep-{}", std::process::id()));
        let mut procs = Vec::new();
        let mut cgroup = |dir: &Path, pid: u32| {
            fs::create_dir(dir).unwrap();
            procs.push(dir.join("cgroup.procs"));
            fs::write(dir.join("cgroup.procs"), format!("{pid}\n")).unwrap();
        };
        cgroup(&root, 1);
        cgroup(&root.join("a"), 2001);
        cgroup(&root.join("a/d"), 2002);
        cgroup(&root.join("z"), 2003);
        let mut dir = root.clone();
        for pid in 2..=LEVELS {
            dir.push("d");
            cgroup(&dir, pid);
        }
        cgroup(&dir.join("a"), 2004);
        cgroup(&dir.join("a/d"), 2005);
        cgroup(&dir.join("z"), 2006);

        let (deep, mut rest): (Vec<u32>, Vec<u32>) = crate::util::cgroup_pids(&root)
            .into_iter()
            .partition(|p| *p <= LEVELS);
        // Parents before their children, whatever the siblings' order.
        assert_eq!(deep, (1..=LEVELS).collect::<Vec<u32>>());
        rest.sort_unstable();
        assert_eq!(rest, [2001, 2002, 2003, 2004, 2005, 2006]);

        // Unlike a cgroup's, these files keep their directory from going.
        for f in &procs {
            fs::remove_file(f).unwrap();
        }
        remove(&root);
        assert!(!root.exists());
    }

    #[test]
    fn memory_pressure() {
        let dir = std::env::temp_dir().join(format!("uinitconverter-psi-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("memory.pressure");
        assert!(pressure_env(None, None, Some(&file)).is_empty());
        assert!(pressure_env(None, None, None).is_empty());
        assert_eq!(pressure_env(Some("no"), None, None)[0].1, "/dev/null");
        assert_eq!(
            pressure_env(Some("off"), None, Some(&file)),
            vec![("MEMORY_PRESSURE_WATCH".into(), "/dev/null".into())]
        );
        fs::write(&file, "").unwrap();
        assert!(pressure_env(Some("skip"), None, Some(&file)).is_empty());
        let env = pressure_env(None, None, Some(&file));
        assert_eq!(env[0].1, file.display().to_string());
        // base64("some 200000 2000000\0"), the value systemd writes.
        assert_eq!(env[1].1, "c29tZSAyMDAwMDAgMjAwMDAwMAA=");
        assert_eq!(
            pressure_env(Some("on"), Some("10s"), Some(&file))[1].1,
            base64(b"some 2000000 2000000\0")
        );
        assert_eq!(base64(b"ab"), "YWI=");
        fs::remove_dir_all(&dir).unwrap();
    }
}
