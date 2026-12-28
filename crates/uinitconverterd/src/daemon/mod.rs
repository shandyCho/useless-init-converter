//! initconvertd: serves org.freedesktop.systemd1 on the system bus and
//! carries out requests with s6-rc. The real `systemctl`, libsystemd and other
//! D-Bus clients talk to it as if it were systemd.
//!
//! Dispatch is done by hand (no zbus ObjectServer) because systemd clients
//! rely on details such as Properties.GetAll("") returning every interface.

mod accept;
mod access;
mod beside;
mod caller;
mod changes;
mod dispatch;
mod dynamic;
mod errors;
mod held;
mod introspect;
mod jobs;
mod manager;
mod private;
mod prop_order;
mod props;
mod received;
mod relations;
mod s6;
mod scopes;
mod startstop;
mod status;
mod stored;
mod transient;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use zbus::message::Type as MsgType;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, Message, MessageStream};

use crate::config::Config;
use crate::index::{Index, Kind};
use crate::install;
use crate::loader::{LoadState, Loader, Unit};
use crate::state::{self, keys, result};
use crate::unit::UnitFile;
use crate::util;
use props::{Ifaces, MANAGER_IFACE, UNIT_IFACE};

/// systemd version we claim API compatibility with.
pub const COMPAT_VERSION: &str = "259";

const BUS_NAME: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const UNIT_PREFIX: &str = "/org/freedesktop/systemd1/unit/";
/// The caller's own unit (systemd's bus_unit_find): systemd-run --scope
/// reads its InvocationID here once it is in the scope.
const SELF_UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/self";
const JOB_PREFIX: &str = "/org/freedesktop/systemd1/job/";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

use uinitconverter_base::config::UINITCONVERTER_IFACE;

use errors::*;
use jobs::*;
use manager::*;
use received::{Arrived, Brought, Handles};
#[cfg(test)]
use scopes::*;
pub use stored::{own_store, OWN_STORE};

pub struct Job {
    pub id: u32,
    pub unit: String,
    pub jtype: String,
    /// "waiting" (queued behind another job on the same unit) or "running"
    pub state: &'static str,
    pub canceled: bool,
    /// Queued with mode replace-irreversibly: later conflicting requests
    /// fail instead of cancelling it.
    pub irreversible: bool,
}

/// The connection a request arrived on: the system bus, or a peer-to-peer
/// connection on the private socket (which carries the peer's credentials).
#[derive(Clone)]
pub struct Peer {
    pub conn: Connection,
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    /// SO_PEERSEC of a private socket peer (bus callers: asked of the bus).
    pub label: Option<String>,
    /// The descriptors that came with the request.
    pub fds: Brought,
}

#[derive(Clone)]
pub struct Transient {
    /// "scope" or "slice"
    pub kind: &'static str,
    pub cgroup: PathBuf,
    pub send_sighup: bool,
    pub slice: String,
    pub description: String,
}

pub struct Daemon {
    pub cfg: Config,
    /// The bus.
    conn: RwLock<Option<Connection>>,
    /// The last start job of each unit, by when it finished (start_seq),
    /// and its result: a start merged into it (execute_job) gets the same.
    last_start: Mutex<HashMap<String, (u64, &'static str)>>,
    /// Finished start jobs, counted.
    start_seq: std::sync::atomic::AtomicU64,
    pub index: RwLock<Index>,
    pub jobs: Mutex<BTreeMap<u32, Job>>,
    pub next_job: AtomicU32,
    /// The s6 backend's locks and caches (see s6.rs).
    pub s6: s6::State,
    pub started_targets: Mutex<BTreeSet<String>>,
    /// Targets stopped by a job: inactive until started again, though the
    /// units they pulled in may still run (as systemd, a target's state is
    /// its own, not its members').
    pub stopped_targets: Mutex<BTreeSet<String>>,
    pub transient: Mutex<BTreeMap<String, Transient>>,
    pub manager_env: Mutex<Vec<String>>,
    uid_cache: Mutex<HashMap<String, u32>>,
    /// Bus callers' SELinux labels, by unique name (see access.rs).
    label_cache: Mutex<HashMap<String, String>>,
    pub started: (u64, u64),
    pub boot_done: AtomicBool,
    pub boot_finished: Mutex<Option<(u64, u64)>>,
    /// Peer-to-peer connections on the private socket (signals go to these too).
    pub private: Mutex<Vec<(u64, Connection)>>,
    /// Template instances started on demand (see dynamic.rs).
    pub dynamic: Mutex<BTreeMap<String, dynamic::Dynamic>>,
    /// Unit markers (needs-restart, needs-reload) set by package scriptlets
    /// through SetUnitProperties, acted on by EnqueueMarkedJobs.
    pub markers: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// Jobs on the same unit run one after another.
    unit_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Who waits for which of them (see held.rs).
    waits: held::Waits,
    /// Calls in progress, by user.
    calls: Arc<caller::Calls>,
    /// The unit files as last listed, while calls wait for it.
    unit_files: manager::UnitFiles,
    /// AttachProcessesToUnit calls of the same user run one after another.
    attach_turns: scopes::AttachTurns,
    /// Parsed unit files (cleared by Reload and unit file operations).
    /// Loaded units (snapshot.rs: the live database's, those written for
    /// units started outside it, else read from disk), until a reload.
    pub unit_cache: Mutex<HashMap<String, crate::snapshot::Snapshot>>,
    /// UnitFileState values (cleared like unit_cache, and when the s6 set
    /// changes: see file_state_cache_check()).
    pub file_state_cache: Mutex<HashMap<String, String>>,
    /// The s6 set's directories' mtimes the cache was filled under.
    file_state_set_stamp: Mutex<Vec<Option<std::time::SystemTime>>>,
    /// Our requests to the fd store, whoever serves it (see stored.rs).
    stored: stored::State,
}

pub fn unit_path(name: &str) -> String {
    format!("{UNIT_PREFIX}{}", util::bus_label_escape(name))
}

pub fn job_path(id: u32) -> String {
    format!("{JOB_PREFIX}{id}")
}

/// The service an Accept=no socket unit activates.
fn socket_service(id: &str, unit: &Unit) -> Option<String> {
    if !id.ends_with(".socket") || unit.get_bool("Socket", "Accept", false) {
        return None;
    }
    Some(
        unit.get("Socket", "Service")
            .unwrap_or_else(|| format!("{}.service", id.trim_end_matches(".socket"))),
    )
}

fn shutdown_action(id: &str) -> Option<&'static str> {
    match id {
        "poweroff.target" | "systemd-poweroff.service" => Some("poweroff"),
        "reboot.target"
        | "systemd-reboot.service"
        | "ctrl-alt-del.target"
        | "kexec.target"
        | "systemd-kexec.service"
        | "soft-reboot.target"
        | "systemd-soft-reboot.service" => Some("reboot"),
        "halt.target" | "systemd-halt.service" => Some("halt"),
        _ => None,
    }
}

fn op(p: String) -> ObjectPath<'static> {
    ObjectPath::try_from(p).unwrap_or_else(|_| ObjectPath::try_from("/").unwrap())
}

/// Units kept in unit_cache; Fedora has about 600 unit files.
const UNIT_CACHE_MAX: usize = 4096;

impl Daemon {
    /// Resolve aliases and load the unit file.
    fn load_unit(&self, name: &str) -> (String, Unit) {
        let resolved = self.index.read().unwrap().resolve(name).to_string();
        if let Some(t) = self.transient.lock().unwrap().get(&resolved) {
            let mut file = UnitFile::default();
            file.entries
                .push(("Unit".into(), "Description".into(), t.description.clone()));
            return (
                resolved.clone(),
                Unit {
                    id: resolved.clone(),
                    names: vec![resolved],
                    fragment: None,
                    dropins: Vec::new(),
                    load_state: LoadState::Loaded,
                    load_error: None,
                    file,
                },
            );
        }
        let snap = self.load_snapshot(&resolved);
        (snap.unit.id.clone(), snap.unit)
    }

    /// The unit as the tools run it: the live database's (or what was
    /// written for a unit started outside it). A unit the database doesn't
    /// carry is loaded from disk, as systemd loads any unit on demand
    /// (`systemctl status` of a disabled one), and kept until a reload.
    fn load_snapshot(&self, resolved: &str) -> crate::snapshot::Snapshot {
        if let Some(s) = self.unit_cache.lock().unwrap().get(resolved) {
            return s.clone();
        }
        let snap = crate::snapshot::find_live(&self.cfg, resolved).unwrap_or_else(|| {
            let ld = Loader::new(&self.cfg);
            crate::snapshot::Snapshot::take(&ld, ld.load(resolved))
        });
        // Not-found units are re-read every time (systemd retries them too),
        // and what isn't a unit's name is never kept.
        if snap.unit.load_state != LoadState::NotFound
            && crate::loader::parse_name(resolved).is_some()
        {
            let mut cache = self.unit_cache.lock().unwrap();
            // Any caller may ask for any instance of a template.
            if cache.len() >= UNIT_CACHE_MAX {
                cache.clear();
            }
            cache.insert(resolved.to_string(), snap.clone());
        }
        snap
    }

    /// `unit` with what it was loaded with (a transient scope: only the
    /// unit).
    pub(super) fn load_snapshot_of(&self, unit: &Unit) -> crate::snapshot::Snapshot {
        if self.transient.lock().unwrap().contains_key(&unit.id) {
            return crate::snapshot::Snapshot {
                unit: unit.clone(),
                dir_deps: Default::default(),
                mtimes: Default::default(),
            };
        }
        self.load_snapshot(&unit.id)
    }

    /// A reload loads again what was loaded outside the database: each
    /// runtime snapshot (snapshot::runtime_file) is rewritten from the unit
    /// files now, or dropped when the new database carries the unit.
    fn refresh_runtime_snapshots(&self) {
        let Ok(rd) = std::fs::read_dir(self.cfg.run_dir.join("units")) else {
            return;
        };
        let ld = Loader::new(&self.cfg);
        for e in rd.flatten() {
            let file = e.path().join("snapshot");
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let Ok(old) = crate::snapshot::Snapshot::parse(&text) else {
                let _ = std::fs::remove_file(&file);
                continue;
            };
            let id = old.unit.id;
            let _ = std::fs::remove_file(&file);
            if crate::snapshot::find_live(&self.cfg, &id).is_some() {
                continue;
            }
            let snap = crate::snapshot::Snapshot::take(&ld, ld.load(&id));
            if let Err(e) = crate::snapshot::write_runtime(&self.cfg, &snap) {
                eprintln!("initconvertd: {id}: snapshot: {e}");
            }
        }
    }

    /// NeedDaemonReload: the unit files differ from what was loaded (the
    /// database's unit, or the one loaded on demand). `systemctl status`
    /// then warns "changed on disk".
    pub(super) fn need_daemon_reload(&self, unit: &Unit) -> bool {
        if self.transient.lock().unwrap().contains_key(&unit.id) {
            return false;
        }
        self.load_snapshot(&unit.id)
            .changed_on_disk(&Loader::new(&self.cfg))
    }

    /// The entries of `unit`'s NAME.KIND/ directories, as loaded with it.
    pub(super) fn dir_deps(&self, unit: &Unit, kind: &str) -> Vec<String> {
        if self.transient.lock().unwrap().contains_key(&unit.id) {
            return Vec::new();
        }
        self.load_snapshot(&unit.id).dir_deps(kind)
    }

    /// UnitFileState follows the s6 set, which `s6 set enable|disable`
    /// changes without telling the daemon: drop the cached states when a
    /// directory of the set changed.
    pub(super) fn file_state_cache_check(&self) {
        let set = self.cfg.repo_dir.join("sources").join(&self.cfg.set_name);
        let stamp: Vec<_> = ["", "always", "active", "usable", "masked"]
            .iter()
            .map(|d| {
                std::fs::metadata(set.join(d))
                    .and_then(|m| m.modified())
                    .ok()
            })
            .collect();
        let mut last = self.file_state_set_stamp.lock().unwrap();
        if *last != stamp {
            *last = stamp;
            self.file_state_cache.lock().unwrap().clear();
        }
    }

    pub(super) fn invalidate_caches(&self) {
        self.unit_cache.lock().unwrap().clear();
        self.file_state_cache.lock().unwrap().clear();
        self.s6.clear_caches();
    }

    /// The unit an object path names. Checked after unescaping: `_2e_2e_2f`
    /// decodes to "../", and an invalid name stays the unit's id, which
    /// names its state directory (RUN_DIR/units/ID): any caller could have
    /// made the daemon read files from other directories and return them
    /// as properties.
    fn unit_from_path(&self, path: &str) -> Option<String> {
        let label = path.strip_prefix(UNIT_PREFIX)?;
        if label.contains('/') {
            return None;
        }
        let name = util::bus_label_unescape(label);
        crate::loader::parse_name(&name)?;
        Some(name)
    }

    /// For methods that take a unit name, as systemd answers them.
    fn valid_name(name: &str) -> R<()> {
        match crate::loader::parse_name(name) {
            Some(_) => Ok(()),
            None => Err(err(
                E_INVALID_ARGS,
                format!("Unit name {name} is not valid."),
            )),
        }
    }

    async fn emit(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
    ) {
        let bus = self.bus();
        if let Some(conn) = bus {
            if let Err(e) = conn
                .emit_signal(None::<&str>, path, iface, member, body)
                .await
            {
                eprintln!("initconvertd: emit {member}: {e}");
            }
        }
        let peers: Vec<(u64, Connection)> = self.private.lock().unwrap().clone();
        for (id, p) in peers {
            // A peer that went away is dropped by its own reader task. One
            // that stopped reading (its socket buffer is full) would block
            // every later signal and so every job: drop it, as systemd drops
            // a client whose queue overflows. It reconnects when it needs to.
            let send = p.emit_signal(None::<&str>, path, iface, member, body);
            if tokio::time::timeout(std::time::Duration::from_millis(500), send)
                .await
                .is_err()
            {
                eprintln!("initconvertd: a private-socket client is not reading its messages; disconnecting it");
                self.private.lock().unwrap().retain(|(i, _)| *i != id);
                tokio::spawn(async move {
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_secs(1), p.close()).await;
                });
            }
        }
    }

    pub(super) fn bus(&self) -> Option<Connection> {
        self.conn.read().unwrap().clone()
    }

    /// `initconvert-gen [--config PATH] COMMAND...`, the tool that translates
    /// the units (rule 5: the daemon runs it, it doesn't contain it).
    pub(super) fn gen_command(&self, args: &[&str]) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(self.cfg.gen_tool());
        if let Some(path) = self.cfg.runner_args().strip_prefix(" --config ") {
            c.args(["--config", path]);
        }
        c.args(args);
        c
    }

    /// The reload itself: `initconvert-gen reload --direct`, with s6.lock
    /// held by the caller. Its stdout is the result (genout::Reloaded);
    /// its stderr goes to our log, and its last message is the error when
    /// it fails.
    async fn run_gen_reload(&self) -> Result<crate::genout::Reloaded, String> {
        let out = self
            .gen_command(&["reload", "--direct"])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("{}: {e}", self.cfg.gen_tool().display()))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        for l in stderr.lines() {
            eprintln!("{l}");
        }
        let parsed = crate::genout::Reloaded::parse(
            &String::from_utf8_lossy(&out.stdout),
            &self.cfg.set_name,
        );
        match parsed {
            Some(r) if out.status.success() => Ok(r),
            _ => {
                // The tool's last message: from its last "initconvert-gen: "
                // line to the end (a failed command's output has more lines).
                let lines: Vec<&str> = stderr.lines().collect();
                let from = lines
                    .iter()
                    .rposition(|l| l.starts_with("initconvert-gen: "))
                    .unwrap_or(0);
                let text = lines[from..].join("\n");
                let text = text.trim_start_matches("initconvert-gen: ").trim();
                Err(if text.is_empty() {
                    format!("initconvert-gen reload: {}", out.status)
                } else {
                    text.to_string()
                })
            }
        }
    }

    async fn reload_db(&self) -> Result<(), String> {
        self.emit(MANAGER_PATH, MANAGER_IFACE, "Reloading", &(true,))
            .await;
        let moving = crate::install::auto_masked(&self.cfg);
        // What AUTO_MASK= masked goes back into the database: no job runs
        // on them until the new database and index are in place (a start
        // from the old database would be stopped by s6-rc-update, a dynamic
        // instance would meet the database's service of the same name).
        // Taken before s6.lock, as jobs do.
        let unit_guards = self.lock_units(&moving).await;
        // A dynamic instance of one going back to the database: stop it now
        // and start it from the database after the update.
        let mut restart = Vec::new();
        for id in &moving {
            if self.dynamic_kind(id).is_none() {
                continue;
            }
            let before = self.active_dynamic().await;
            let (_, unit) = self.load_unit(id);
            self.dyn_stop(id, &unit).await;
            let after = self.active_dynamic().await;
            restart.extend(before.difference(&after).cloned());
        }
        if !restart.is_empty() {
            eprintln!(
                "initconvertd: {}: back to the database, restarted from it",
                restart.join(" ")
            );
        }
        let res = {
            let _guard = self.s6.lock.lock().await;
            // No start beside the update (s6.rs, beside_allowed()).
            let _reloading = self.s6.reloading();
            // s6-rc-update must see those units as up, or it keeps them down.
            self.reconcile_beside_locked().await;
            let res = self.run_gen_reload().await;
            // Before s6.lock and the units' locks go: a job must find each
            // unit where the new database has it.
            *self.index.write().unwrap() = Index::load(&self.cfg);
            res
        };
        drop(unit_guards);
        if let Ok(r) = &res {
            eprintln!(
                "initconvertd: reloaded: {} units, database {}",
                r.units,
                r.db_dir.display()
            );
            for c in &r.set_changes {
                eprintln!("initconvertd: set {}: {c}", self.cfg.set_name);
            }
        }
        self.refresh_runtime_snapshots();
        self.invalidate_caches();
        self.s6.database_changed();
        for id in &restart {
            let r = self.start_any(id).await;
            if r != "done" {
                eprintln!("initconvertd: {id}: start from the database: {r}");
            }
        }
        self.emit(MANAGER_PATH, MANAGER_IFACE, "Reloading", &(false,))
            .await;
        res.map(|_| ())
    }

    // ---- jobs ----

    pub(super) fn unit_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.unit_locks.lock().unwrap();
        // Connections and transient units have a new name each time. A lock
        // that somebody has or waits for is referred to there as well.
        if locks.len() >= 256 && !locks.contains_key(id) {
            locks.retain(|_, l| Arc::strong_count(l) > 1);
        }
        locks.entry(id.to_string()).or_default().clone()
    }

    /// dbus-daemon --systemd-activation asks us to start a service.
    async fn handle_activation(&self, name: String) {
        let res = match self.check_job(&name, "start", false, true).await {
            Ok((id, unit)) => {
                let job = self.new_job(&id, "start");
                self.emit(
                    MANAGER_PATH,
                    MANAGER_IFACE,
                    "JobNew",
                    &(job, op(job_path(job)), id.clone()),
                )
                .await;
                let r = self.execute_job(job, &id, &unit, "start", "replace").await;
                if r == "done" {
                    Ok(())
                } else {
                    Err(err(E_FAILED, format!("Unit {name} failed to start ({r}).")))
                }
            }
            Err(e) => Err(e),
        };
        if let Err(e) = res {
            eprintln!("initconvertd: activation of {name} failed: {}", e.msg);
            let Some(conn) = self.bus() else { return };
            let r = conn
                .emit_signal(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    "org.freedesktop.systemd1.Activator",
                    "ActivationFailure",
                    &(name, e.name.to_string(), e.msg),
                )
                .await;
            if let Err(e) = r {
                eprintln!("initconvertd: ActivationFailure: {e}");
            }
        }
    }

    // ---- transient scopes and slices ----

    // ---- listing ----

    // ---- properties ----

    // ---- method dispatch ----
}

pub enum Bus {
    System,
    Session,
    Address(String),
}

/// Connect, watch ActivationRequest and own BUS_NAME. The stream is made
/// before the name is owned, so no call to it is missed.
async fn connect_bus(bus: &Bus) -> Result<(Connection, MessageStream, Arrived), String> {
    let address = match bus {
        Bus::System => zbus::Address::system(),
        Bus::Session => zbus::Address::session(),
        Bus::Address(a) => a.parse(),
    }
    .map_err(|e| e.to_string())?;
    let (conn, arrived) = received::connect(&address)
        .await
        .map_err(|e| format!("connecting to D-Bus: {e}"))?;
    let stream = MessageStream::from(&conn);

    let dbus = zbus::fdo::DBusProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let rule = zbus::MatchRule::builder()
        .msg_type(MsgType::Signal)
        .interface("org.freedesktop.systemd1.Activator")
        .and_then(|b| b.member("ActivationRequest"))
        .map_err(|e| e.to_string())?
        .build();
    if let Err(e) = dbus.add_match_rule(rule).await {
        eprintln!("initconvertd: cannot watch ActivationRequest: {e}");
    }
    conn.request_name(BUS_NAME)
        .await
        .map_err(|e| format!("cannot own {BUS_NAME}: {e}"))?;
    Ok((conn, stream, arrived))
}

pub async fn run(cfg: Config, bus: Bus, ready_fd: Option<i32>) -> Result<(), String> {
    let first = connect_bus(&bus).await?;

    let manager_env = crate::envfile::load(&cfg.run_dir.join("manager.env"))
        .map(|v| v.into_iter().map(|(k, v)| format!("{k}={v}")).collect())
        .unwrap_or_default();
    let daemon = Arc::new(Daemon {
        index: RwLock::new(Index::load(&cfg)),
        cfg,
        conn: RwLock::new(Some(first.0.clone())),
        last_start: Mutex::new(HashMap::new()),
        start_seq: std::sync::atomic::AtomicU64::new(0),
        jobs: Mutex::new(BTreeMap::new()),
        next_job: AtomicU32::new(0),
        s6: s6::State::default(),
        started_targets: Mutex::new(BTreeSet::new()),
        stopped_targets: Mutex::new(BTreeSet::new()),
        transient: Mutex::new(BTreeMap::new()),
        manager_env: Mutex::new(manager_env),
        uid_cache: Mutex::new(HashMap::new()),
        label_cache: Mutex::new(HashMap::new()),
        started: (util::now_realtime_usec(), util::now_monotonic_usec()),
        boot_done: AtomicBool::new(true),
        boot_finished: Mutex::new(Some((
            util::now_realtime_usec(),
            util::now_monotonic_usec(),
        ))),
        private: Mutex::new(Vec::new()),
        dynamic: Mutex::new(BTreeMap::new()),
        markers: Mutex::new(BTreeMap::new()),
        unit_locks: Mutex::new(HashMap::new()),
        waits: held::Waits::default(),
        calls: Arc::default(),
        unit_files: manager::UnitFiles::default(),
        attach_turns: scopes::AttachTurns::default(),
        unit_cache: Mutex::new(HashMap::new()),
        file_state_cache: Mutex::new(HashMap::new()),
        file_state_set_stamp: Mutex::new(Vec::new()),
        stored: stored::State::default(),
    });
    daemon.verify_state_reader().await;
    daemon.load_dynamic();
    daemon
        .transient
        .lock()
        .unwrap()
        .extend(transient::load_scopes(&daemon.cfg.run_dir));
    if let Some(def) = daemon.index.read().unwrap().default_target.clone() {
        daemon.started_targets.lock().unwrap().insert(def);
    }
    if daemon.index.read().unwrap().units.is_empty() {
        eprintln!(
            "initconvertd: no generated database in {} (run `initconvert-gen reload`)",
            daemon.cfg.state_dir.display()
        );
    }

    if let Some(flag) = &daemon.cfg.booted_flag {
        if let Err(e) = std::fs::create_dir_all(flag) {
            eprintln!("initconvertd: cannot create {}: {e}", flag.display());
        }
    }
    eprintln!("initconvertd: ready, serving {BUS_NAME}");
    if let Some(fd) = ready_fd {
        // s6 readiness notification (notification-fd).
        unsafe {
            libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(fd);
        }
    }

    // The uinitconverter-fdstore service keeps the fds across our own restarts;
    // without it, a process of ours serves the store (they then go with the
    // daemon).
    let store_path = daemon.cfg.run_dir.join("fdstore");
    let mut own_store = None;
    if !crate::fdstore::is_served(&store_path) {
        own_store = stored::serve_own(&daemon.cfg).await;
    }

    if let Some(sock) = daemon.cfg.private_socket.clone() {
        tokio::spawn(private::listen(daemon.clone(), sock));
    }

    let changes = changes::Changes::start(&daemon.cfg.run_dir, &daemon.cfg.live_dir);
    let watcher = daemon.clone();
    let mut changed = changes.clone();
    tokio::spawn(async move {
        let mut last = HashMap::new();
        let mut mtimes = HashMap::new();
        loop {
            changed.settle().await;
            watcher.watch_dynamic(&mut last).await;
            watcher.watch_states(&mut mtimes, &mut last).await;
            // An on-demand unit that isn't up is unloaded after a while.
            let pending = watcher
                .dynamic
                .lock()
                .unwrap()
                .keys()
                .any(|n| last.get(n).is_none_or(|(active, _)| active != "active"));
            changed.wait(pending).await;
        }
    });

    let mut current: Option<(Connection, MessageStream, Arrived)> = Some(first);

    let rec = daemon.clone();
    let mut changed = changes;
    tokio::spawn(async move {
        loop {
            changed.settle().await;
            // `s6 live install` makes a live directory with a lock that
            // everybody can take (uinitconverter-gen's private()).
            util::close_to_others(&rec.cfg.live_dir.join("lock"));
            let beside = rec.reconcile_beside().await;
            let stops = rec.reconcile_stop_atoms().await;
            changed.wait(!beside || !stops).await;
        }
    });

    let gc = daemon.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            gc.gc_scopes().await;
            // Ours was killed, and no other one has come since.
            if own_store
                .as_mut()
                .is_some_and(|s| !matches!(s.try_wait(), Ok(None)))
                && !crate::fdstore::is_served(&store_path)
            {
                eprintln!("initconvertd: the fd store has ended, starting it again");
                own_store = stored::serve_own(&gc.cfg).await.or(own_store);
            }
            crate::fdstore::send_owed_dels(&store_path);
            received::keepers();
        }
    });

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    let mut stopping: Option<tokio::task::JoinHandle<()>> = None;
    let mut stopped = false;
    loop {
        tokio::select! {
            _ = term.recv(), if stopping.is_none() => {
                if !daemon.cfg.shutting_down() {
                    break;
                }
                // Keep answering the bus while the units stop: their
                // ExecStop=, a PAM session close or a daemon stopping beside
                // them may call us, and the bus would hold such a caller
                // for its 25 s timeout (NetworkManager did, at power-off).
                let d = daemon.clone();
                stopping = Some(tokio::spawn(async move { d.stop_dynamic_at_shutdown().await }));
            }
            _ = async { stopping.as_mut().unwrap().await }, if stopping.is_some() => {
                stopped = true;
                break;
            }
            m = async { current.as_mut().unwrap().1.next().await }, if current.is_some() => {
                let Some(m) = m else {
                    break;
                };
                let Ok(msg) = m else { continue };
                match msg.message_type() {
                    MsgType::MethodCall => {
                        let d = daemon.clone();
                        let (conn, _, arrived) = current.as_ref().unwrap();
                        let (conn, fds) = (conn.clone(), arrived.take(&msg));
                        let peer = Peer { conn, uid: None, pid: None, label: None, fds };
                        tokio::spawn(d.handle_call(peer, msg));
                    }
                    MsgType::Signal => {
                        let hdr = msg.header();
                        // Only the bus daemon may ask for activation: the bus
                        // sets the sender field, clients cannot forge it.
                        let is_activation = hdr.interface().map(|i| i.as_str()) == Some("org.freedesktop.systemd1.Activator")
                            && hdr.member().map(|m| m.as_str()) == Some("ActivationRequest")
                            && hdr.sender().map(|s| s.as_str()) == Some("org.freedesktop.DBus");
                        drop(hdr);
                        if is_activation {
                            if let Ok((name,)) = msg.body().deserialize::<(String,)>() {
                                let d = daemon.clone();
                                tokio::spawn(async move { d.handle_activation(name).await });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // The bus went away (stream ended): still finish, or do, the shutdown
    // stop. A finished JoinHandle must not be awaited again.
    match stopping {
        Some(h) if !stopped => {
            let _ = h.await;
        }
        Some(_) => {}
        None if daemon.cfg.shutting_down() => daemon.stop_dynamic_at_shutdown().await,
        None => {}
    }
    if let Some(flag) = &daemon.cfg.booted_flag {
        let _ = std::fs::remove_dir(flag);
    }
    received::leave();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GetAll in systemd's order: the Unit interface first, each in its
    /// vtable order, properties systemd lacks last by name.
    #[test]
    fn getall_order_is_systemds() {
        use zbus::zvariant::Value;
        let p = |names: &[&str]| -> props::Props {
            names
                .iter()
                .map(|n| (n.to_string(), Value::from(0u32)))
                .collect()
        };
        let mut ifaces = Ifaces::new();
        ifaces.insert(
            "org.freedesktop.systemd1.Service".into(),
            p(&["MainPID", "ZzOurs", "Type"]),
        );
        ifaces.insert(UNIT_IFACE.into(), p(&["ActiveState", "Id", "AaOurs"]));
        let got: Vec<String> = props::ordered(ifaces)
            .0
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            got,
            ["Id", "ActiveState", "AaOurs", "Type", "MainPID", "ZzOurs"]
        );
    }

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn markers_syntax() {
        let m = apply_markers(set(&["needs-reload"]), &words(&["+needs-restart"])).unwrap();
        assert_eq!(m, set(&["needs-reload", "needs-restart"]));
        assert_eq!(
            apply_markers(m.clone(), &words(&["-needs-reload"])).unwrap(),
            set(&["needs-restart"])
        );
        assert_eq!(
            apply_markers(m.clone(), &words(&["needs-reload"])).unwrap(),
            set(&["needs-reload"])
        );
        assert_eq!(apply_markers(m, &[]).unwrap(), set(&[]));
        assert!(apply_markers(set(&[]), &words(&["+needs-restart", "needs-reload"])).is_err());
        assert!(apply_markers(set(&[]), &words(&["+bogus"])).is_err());
    }

    #[test]
    fn subcgroup_normalized() {
        assert_eq!(subcgroup(""), Some(""));
        assert_eq!(subcgroup("/"), Some(""));
        assert_eq!(subcgroup("payload"), Some("payload"));
        assert_eq!(subcgroup("/a/b/"), Some("a/b"));
        assert_eq!(subcgroup("a..b/.c"), Some("a..b/.c"));
        for bad in ["..", "../x", "a/../../b", "a/./b", "a//b", "/.", "x/.."] {
            assert_eq!(subcgroup(bad), None, "{bad}");
        }
    }

    #[test]
    fn attached_pids_are_few_and_distinct() {
        assert_eq!(distinct(vec![7, 3, 7, 7, 3, 9]), [7, 3, 9]);
        assert_eq!(distinct(vec![7; 100_000]), [7]);
        let body_len = |name: &str, sub: &str, pids: Vec<u32>| {
            Message::method_call("/", "AttachProcessesToUnit")
                .unwrap()
                .build(&(name, sub, pids))
                .unwrap()
                .body()
                .len()
        };
        let app = "/app.slice/app-flatpak-org.example.App-1234.scope";
        assert!(body_len("user@1000.service", app, vec![1234]) <= ATTACH_BODY_MAX);
        let (name, sub) = ("u".repeat(255), "s".repeat(4095));
        assert!(body_len(&name, &sub, vec![1234; 3000]) <= ATTACH_BODY_MAX);
        assert!(body_len("", "x", vec![1234; 5000]) > ATTACH_BODY_MAX);
    }

    #[test]
    fn attach_turns_are_per_user() {
        let turns = scopes::AttachTurns::default();
        let first = turns.of(Some(1000)).try_lock_owned().unwrap();
        assert!(turns.of(Some(1000)).try_lock_owned().is_err());
        assert!(turns.of(Some(1001)).try_lock_owned().is_ok());
        // Another user's call in between doesn't forget the turn.
        assert!(turns.of(Some(1000)).try_lock_owned().is_err());
        drop(first);
        assert!(turns.of(Some(1000)).try_lock_owned().is_ok());
    }

    #[test]
    fn scopes_are_waited_for() {
        let d = std::env::temp_dir().join(format!("uinitconverter-wait-{}", std::process::id()));
        let (busy, empty) = (d.join("busy.scope"), d.join("empty.scope"));
        std::fs::create_dir_all(&busy).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::write(busy.join("cgroup.procs"), "123\n").unwrap();
        std::fs::write(empty.join("cgroup.procs"), "").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let dirs = [busy.clone(), empty.clone()];
            // Nothing to wait for: at once.
            let t = std::time::Instant::now();
            assert_eq!(
                wait_cgroups_empty(std::slice::from_ref(&empty), Duration::from_secs(5)).await,
                0
            );
            assert!(t.elapsed() < Duration::from_secs(1));
            // Never empties: gives up at the limit and says how many.
            let t = std::time::Instant::now();
            assert_eq!(
                wait_cgroups_empty(&dirs, Duration::from_millis(100)).await,
                1
            );
            assert!(t.elapsed() >= Duration::from_millis(100));
            // Waits until the last process has left.
            let p = busy.join("cgroup.procs");
            let writer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                std::fs::write(p, "").unwrap();
            });
            let t = std::time::Instant::now();
            assert_eq!(wait_cgroups_empty(&dirs, Duration::from_secs(5)).await, 0);
            assert!(t.elapsed() >= Duration::from_millis(100));
            writer.await.unwrap();
        });
        let _ = std::fs::remove_dir_all(&d);
    }
}
