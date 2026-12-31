//! org.freedesktop.systemd1.Manager methods.

use super::scopes::blocking;
use super::*;
use crate::loader::NAME_MAX;

pub(super) type UnitEntry = (
    String,
    String,
    String,
    String,
    String,
    String,
    ObjectPath<'static>,
    u32,
    String,
    ObjectPath<'static>,
);

pub(super) type Changes = Vec<(String, String, String)>;

pub(super) fn changes(c: Vec<install::Change>) -> Changes {
    c.into_iter().map(|c| (c.kind, c.path, c.source)).collect()
}

pub(super) const FLAG_RUNTIME: u64 = 1;

pub(super) const FLAG_FORCE: u64 = 2;

/// The longest list of names, patterns or states a list method takes, its
/// entries as long as a unit's name can be: any user may send one, and each
/// name is a unit to load, each pattern one to try on every unit.
const LIST_MAX: usize = UNIT_CACHE_MAX;

/// The body of a call with two such lists (an entry has its length before
/// it and a NUL after it).
pub(super) const LISTS_BODY_MAX: usize = 2 * (4 + LIST_MAX * (4 + NAME_MAX + 1));

/// All entries with a `[` together: fnmatch() reads what follows it again
/// at each position of a name, which makes them by far the slowest.
const BRACKETS_MAX: usize = 4096;

type UnitFileList = Arc<[(String, String)]>;

/// The list of unit files. Any user may ask for it, and it takes reading
/// every one of them: on a thread of its own, once at a time, and for all
/// who asked before it began.
#[derive(Default)]
pub struct UnitFiles {
    last: tokio::sync::Mutex<Option<(std::time::Instant, UnitFileList)>>,
    waiting: Arc<()>,
}

impl UnitFiles {
    async fn get(&self, read: impl FnOnce() -> UnitFileList + Send + 'static) -> R<UnitFileList> {
        let asked = std::time::Instant::now();
        let waiting = self.waiting.clone();
        let mut last = self.last.lock().await;
        drop(waiting);
        let (began, list) = match last.take() {
            Some(l) if l.0 >= asked => l,
            _ => {
                let began = std::time::Instant::now();
                (began, blocking(move || Ok(read())).await?)
            }
        };
        // Kept only for those who wait.
        if Arc::strong_count(&self.waiting) > 1 {
            *last = Some((began, list.clone()));
        }
        Ok(list)
    }
}

/// Units loaded, and names matched, before other calls have their turn: a
/// few ms, some 20 ms at worst.
const LOAD_BATCH: usize = 64;
const MATCH_BATCH: usize = 16;

fn check_list(list: &[String]) -> R<()> {
    let brackets = list.iter().filter(|e| e.contains('['));
    let msg = if list.len() > LIST_MAX {
        format!("The list has more than {LIST_MAX} entries")
    } else if list.iter().any(|e| e.len() > NAME_MAX) {
        format!("An entry of the list has more than {NAME_MAX} bytes")
    } else if brackets.map(String::len).sum::<usize>() > BRACKETS_MAX {
        format!("The patterns with [ have more than {BRACKETS_MAX} bytes")
    } else {
        return Ok(());
    };
    Err(err(E_LIMITS, msg))
}

/// The `items` whose name one of the patterns matches; all without patterns.
async fn matching<T>(patterns: &[String], items: Vec<T>, name: impl Fn(&T) -> &str) -> Vec<T> {
    if patterns.is_empty() {
        return items;
    }
    let mut out = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        if i % MATCH_BATCH == MATCH_BATCH - 1 {
            tokio::task::yield_now().await;
        }
        if patterns.iter().any(|p| util::fnmatch(p, name(&item))) {
            out.push(item);
        }
    }
    out
}

/// systemd's env_assignment_is_valid(): the assignments go to a file, one
/// per line.
fn env_valid(s: &str) -> bool {
    let Some((k, v)) = s.split_once('=') else {
        return false;
    };
    !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !v
            .chars()
            .any(|c| c.is_ascii_control() && c != '\t' && c != '\n')
}

impl Daemon {
    pub(super) async fn unit_entry(
        &self,
        id: &str,
        unit: &Unit,
        active: &BTreeSet<String>,
    ) -> UnitEntry {
        let st = self.shown_status(id, active, unit).await;
        let (job_id, job_type) = self
            .jobs
            .lock()
            .unwrap()
            .values()
            .find(|j| j.unit == id)
            .map(|j| (j.id, j.jtype.clone()))
            .unwrap_or((0, String::new()));
        (
            id.to_string(),
            unit.description(),
            unit.load_state.as_str().to_string(),
            st.active.to_string(),
            st.sub.to_string(),
            String::new(),
            op(unit_path(id)),
            job_id,
            job_type,
            op(if job_id > 0 {
                job_path(job_id)
            } else {
                "/".into()
            }),
        )
    }

    /// The arguments of a list method. One that is too long isn't even read,
    /// which takes its time too.
    fn list_args<T>(msg: &Message) -> R<T>
    where
        T: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        let len = msg.body().len();
        if len > LISTS_BODY_MAX {
            let msg = format!("The call has {len} bytes, more than {LISTS_BODY_MAX}");
            return Err(err(E_LIMITS, msg));
        }
        Self::args(msg)
    }

    /// ListUnits*: the units (those of `names`, or all) that match, also those
    /// the caller may not see: visible_units() is for the methods to call.
    pub(super) async fn list_units(
        &self,
        states: &[String],
        patterns: &[String],
        names: Option<Vec<String>>,
    ) -> R<Vec<UnitEntry>> {
        check_list(states)?;
        check_list(patterns)?;
        if let Some(n) = &names {
            check_list(n)?;
        }
        let active = self.active_atoms().await;
        let ids = names.map_or_else(|| self.known_units(), scopes::distinct);
        let ids = matching(patterns, ids, |n| n).await;
        let mut out = Vec::new();
        for batch in ids.chunks(LOAD_BATCH) {
            let selected: Vec<(String, Unit)> = batch.iter().map(|n| self.load_unit(n)).collect();
            // Status queries spawn s6-svstat: run them concurrently.
            let mut entries = futures_util::future::join_all(
                selected
                    .iter()
                    .map(|(id, unit)| self.unit_entry(id, unit, &active)),
            )
            .await;
            entries.retain(|e| {
                states.is_empty() || states.iter().any(|s| *s == e.2 || *s == e.3 || *s == e.4)
            });
            out.extend(entries);
            tokio::task::yield_now().await;
        }
        Ok(out)
    }

    pub(super) async fn count_failed(&self) -> u32 {
        let ids = self.known_units();
        let mut candidates = Vec::new();
        for id in ids {
            let st = state::for_unit(&self.cfg.run_dir, &id);
            if st
                .get(keys::RESULT)
                .map(|r| result::is_failure(&r))
                .unwrap_or(false)
            {
                candidates.push(id);
            }
        }
        if candidates.is_empty() {
            return 0;
        }
        let active = self.active_atoms().await;
        let mut n = 0;
        for id in candidates {
            let (_, unit) = self.load_unit(&id);
            if self.unit_status(&id, &active, &unit).await.active == "failed" {
                n += 1;
            }
        }
        n
    }

    /// install::list_unit_files() with the states as the s6 set has them.
    pub(super) async fn list_unit_files(&self) -> R<UnitFileList> {
        let cfg = self.cfg.clone();
        self.unit_files
            .get(move || {
                install::list_unit_files(&cfg)
                    .into_iter()
                    .map(|(p, st)| {
                        let name = p.rsplit('/').next().unwrap_or(&p);
                        let st = install::set_file_state(&cfg, name, st);
                        (p, st)
                    })
                    .collect()
            })
            .await
    }

    pub(super) async fn file_op_done(&self) {
        self.invalidate_caches();
        self.emit(MANAGER_PATH, MANAGER_IFACE, "UnitFilesChanged", &())
            .await;
    }

    pub(super) fn write_manager_env(&self) {
        let env = self.manager_env.lock().unwrap().clone();
        let mut text = String::new();
        for e in env {
            if let Some((k, v)) = e.split_once('=') {
                let v = v
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('$', "\\$")
                    .replace('`', "\\`");
                text.push_str(&format!("{k}=\"{v}\"\n"));
            }
        }
        let _ = util::write_atomic(&self.cfg.run_dir.join("manager.env"), text.as_bytes());
    }

    pub(super) async fn manager_method(&self, c: &Peer, msg: &Message, member: &str) -> R<()> {
        match member {
            "GetUnit" => {
                let (name,): (String,) = Self::args(msg)?;
                if crate::loader::parse_name(&name).is_none() {
                    return Err(err(E_NO_UNIT, format!("Unit {name} not loaded.")));
                }
                let (id, unit) = self.load_unit(&name);
                let known =
                    self.kind_of(&id).is_some() || self.transient.lock().unwrap().contains_key(&id);
                if !known && unit.load_state == LoadState::NotFound {
                    return Err(err(E_NO_UNIT, format!("Unit {name} not loaded.")));
                }
                self.mac_check(c, msg, Some(&unit), "status").await?;
                self.reply(c, msg, &(op(unit_path(&id)),)).await
            }
            "LoadUnit" => {
                let (name,): (String,) = Self::args(msg)?;
                Self::valid_name(&name)?;
                let (id, unit) = self.load_unit(&name);
                self.mac_check(c, msg, Some(&unit), "status").await?;
                self.reply(c, msg, &(op(unit_path(&id)),)).await
            }
            "GetUnitByPID" => {
                let (mut pid,): (u32,) = Self::args(msg)?;
                if pid == 0 {
                    pid = self.caller_pid(c, msg).await.unwrap_or(0);
                }
                match self.unit_of_pid(pid) {
                    Some(u) => {
                        self.mac_unit(c, msg, &u, "status").await?;
                        self.reply(c, msg, &(op(unit_path(&u)),)).await
                    }
                    None => Err(err(
                        E_NO_UNIT_FOR_PID,
                        format!("PID {pid} does not belong to any loaded unit."),
                    )),
                }
            }
            // polkitd asks this for every caller, then reads the unit's
            // NoNewPrivileges.
            "GetUnitByPIDFD" => {
                let pid = c
                    .fds
                    .pid_arg(&msg.body())?
                    .ok_or_else(|| err(E_NO_UNIT_FOR_PID, "Not a pidfd of a running process."))?;
                // Still that process: its number wasn't another's meanwhile.
                let unit = self
                    .unit_of_pid(pid)
                    .filter(|_| matches!(c.fds.pid_arg(&msg.body()), Ok(p) if p == Some(pid)));
                match unit {
                    Some(u) => {
                        self.mac_unit(c, msg, &u, "status").await?;
                        let inv = state::for_unit(&self.cfg.run_dir, &u)
                            .get(keys::INVOCATION)
                            .unwrap_or_default();
                        let bytes: Vec<u8> = (0..inv.len() / 2)
                            .filter_map(|i| u8::from_str_radix(inv.get(i * 2..i * 2 + 2)?, 16).ok())
                            .collect();
                        self.reply(c, msg, &(op(unit_path(&u)), u.clone(), bytes))
                            .await
                    }
                    None => Err(err(
                        E_NO_UNIT_FOR_PID,
                        format!("PID {pid} does not belong to any loaded unit."),
                    )),
                }
            }
            "StartUnit"
            | "StopUnit"
            | "ReloadUnit"
            | "RestartUnit"
            | "TryRestartUnit"
            | "ReloadOrRestartUnit"
            | "ReloadOrTryRestartUnit" => {
                let (name, mode): (String, String) = Self::args(msg)?;
                let jtype = match member {
                    "StartUnit" => "start",
                    "StopUnit" => "stop",
                    "ReloadUnit" => "reload",
                    "RestartUnit" => "restart",
                    "TryRestartUnit" => "try-restart",
                    "ReloadOrRestartUnit" => "reload-or-restart",
                    _ => "reload-or-try-restart",
                };
                self.job_method(c, msg, &name, &mode, jtype).await
            }
            "KillUnit" => {
                let (name, whom, sig): (String, String, i32) = Self::args(msg)?;
                self.kill_unit(c, msg, &name, &whom, sig).await
            }
            // systemd-sleep freezes user.slice around a suspend. It goes on
            // without for this error, but fails for an unknown method.
            "FreezeUnit" | "ThawUnit" => {
                Err(err(E_NOT_SUPPORTED, "uinitconverter does not freeze units"))
            }
            "ResetFailedUnit" => {
                let (name,): (String,) = Self::args(msg)?;
                Self::valid_name(&name)?;
                let id = self.load_unit(&name).0;
                self.mac_unit(c, msg, &id, "reload").await?;
                self.require_unit(c, msg, &id, "reset-failed").await?;
                self.reset_failed(&id);
                self.reply(c, msg, &()).await
            }
            "ResetFailed" => {
                self.mac_check(c, msg, None, "reload").await?;
                self.require_privileged(c, msg).await?;
                for u in self.known_units() {
                    self.reset_failed(&u);
                }
                self.reply(c, msg, &()).await
            }
            "GetUnitProcesses" => {
                let (name,): (String,) = Self::args(msg)?;
                if crate::loader::parse_name(&name).is_none() {
                    return Err(err(E_NO_UNIT, format!("Unit {name} not loaded.")));
                }
                let (id, unit) = self.load_unit(&name);
                self.mac_check(c, msg, Some(&unit), "status").await?;
                let dir = self.cgroup_dir_of(&id, &unit);
                // Not what the caller's /proc keeps from it.
                let uid = self.caller_uid(c, msg).await;
                let hidden = uid != Some(0)
                    && self
                        .caller_pid(c, msg)
                        .await
                        .is_none_or(caller::has_hidepid);
                let cmdline = |p: u32| {
                    use std::os::unix::fs::MetadataExt;
                    let owner = std::fs::metadata(format!("/proc/{p}")).map(|m| m.uid());
                    if hidden && owner.ok() != uid {
                        return String::new();
                    }
                    util::proc_cmdline(p)
                };
                let procs: Vec<(String, u32, String)> = util::cgroup_pids(&dir)
                    .into_iter()
                    .map(|p| (util::proc_cgroup(p).unwrap_or_default(), p, cmdline(p)))
                    .collect();
                self.reply(c, msg, &(procs,)).await
            }
            "StartTransientUnit" => self.start_transient(c, msg).await,
            "AttachProcessesToUnit" => self.attach_processes(c, msg).await,
            "SetUnitProperties" => {
                let name = {
                    let body = msg.body();
                    Self::signed(&body, "(sba(sv))")?;
                    // Only the name: see set_unit_properties().
                    let name = body.data().deserialize_for_signature::<_, String>("s");
                    name.map_err(|e| err(E_INVALID_ARGS, e.to_string()))?.0
                };
                self.set_unit_properties(c, msg, &name, || {
                    Self::args(msg).map(|(_, _, props): (String, bool, _)| props)
                })
                .await
            }
            "EnqueueMarkedJobs" => self.enqueue_marked(c, msg).await,
            // Reference counting is accepted and ignored.
            // RefUnit only: UnrefUnit, AbandonScope (logind abandons through
            // the scope's own Scope.Abandon) and GetJob have no caller on
            // Fedora (work_history part 217).
            "RefUnit" => {
                let (name,): (String,) = Self::args(msg)?;
                Self::valid_name(&name)?;
                self.mac_unit(c, msg, &name, "start").await?;
                self.require_privileged(c, msg).await?;
                self.reply(c, msg, &()).await
            }
            "CancelJob" => {
                let (id,): (u32,) = Self::args(msg)?;
                if let Some(u) = self.job_unit(id) {
                    self.mac_unit(c, msg, &u, "stop").await?;
                }
                self.require_privileged(c, msg).await?;
                self.cancel_job(id)?;
                self.reply(c, msg, &()).await
            }
            "ClearJobs" => {
                self.mac_check(c, msg, None, "reload").await?;
                self.reply(c, msg, &()).await
            }
            "ListJobs" => {
                self.mac_check(c, msg, None, "status").await?;
                let jobs: Vec<(
                    u32,
                    String,
                    String,
                    String,
                    ObjectPath<'static>,
                    ObjectPath<'static>,
                )> = self
                    .jobs
                    .lock()
                    .unwrap()
                    .values()
                    .map(|j| {
                        (
                            j.id,
                            j.unit.clone(),
                            j.jtype.clone(),
                            j.state.to_string(),
                            op(job_path(j.id)),
                            op(unit_path(&j.unit)),
                        )
                    })
                    .collect();
                self.reply(c, msg, &(jobs,)).await
            }
            "ListUnits" => {
                let v = self.list_units(&[], &[], None).await?;
                let v = self.visible_units(c, msg, v).await;
                self.reply(c, msg, &(v,)).await
            }
            "ListUnitsFiltered" => {
                let (states,): (Vec<String>,) = Self::list_args(msg)?;
                let v = self.list_units(&states, &[], None).await?;
                let v = self.visible_units(c, msg, v).await;
                self.reply(c, msg, &(v,)).await
            }
            "ListUnitsByPatterns" => {
                let (states, patterns): (Vec<String>, Vec<String>) = Self::list_args(msg)?;
                let v = self.list_units(&states, &patterns, None).await?;
                let v = self.visible_units(c, msg, v).await;
                self.reply(c, msg, &(v,)).await
            }
            "ListUnitsByNames" => {
                let (mut names,): (Vec<String>,) = Self::list_args(msg)?;
                // systemd skips names that aren't unit names.
                names.retain(|n| crate::loader::parse_name(n).is_some());
                // As in systemd, only this list method doesn't check whether
                // the caller may see the units (no visible_units()).
                let v = self.list_units(&[], &[], Some(names)).await?;
                self.reply(c, msg, &(v,)).await
            }
            "Subscribe" | "Unsubscribe" => {
                self.mac_check(c, msg, None, "status").await?;
                self.reply(c, msg, &()).await
            }
            "Reload" | "Reexecute" => {
                self.mac_check(c, msg, None, "reload").await?;
                self.authorize(c, msg, "org.freedesktop.systemd1.reload-daemon")
                    .await?;
                self.reload_db().await.map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &()).await
            }
            "PowerOff" | "Reboot" | "Halt" => {
                self.mac_check(
                    c,
                    msg,
                    None,
                    if member == "Reboot" { "reboot" } else { "halt" },
                )
                .await?;
                self.require_privileged(c, msg).await?;
                let cmd = match member {
                    "PowerOff" => self.cfg.poweroff_cmd.clone(),
                    "Reboot" => self.cfg.reboot_cmd.clone(),
                    _ => self.cfg.halt_cmd.clone(),
                };
                self.reply(c, msg, &()).await?;
                let _ = tokio::process::Command::new("/bin/sh")
                    .arg("-c")
                    .arg(cmd)
                    .spawn();
                Ok(())
            }
            "KExec" | "SoftReboot" | "SwitchRoot" | "Exit" => Err(err(
                E_NOT_SUPPORTED,
                format!("{member} is not supported by uinitconverter"),
            )),
            "SetEnvironment" | "UnsetEnvironment" | "UnsetAndSetEnvironment" => {
                self.mac_check(c, msg, None, "reload").await?;
                self.authorize(c, msg, "org.freedesktop.systemd1.set-environment")
                    .await?;
                let (unset, set): (Vec<String>, Vec<String>) = match member {
                    "SetEnvironment" => (Vec::new(), Self::args::<(Vec<String>,)>(msg)?.0),
                    "UnsetEnvironment" => (Self::args::<(Vec<String>,)>(msg)?.0, Vec::new()),
                    _ => Self::args(msg)?,
                };
                if !set.iter().all(|s| env_valid(s)) {
                    return Err(err(E_INVALID_ARGS, "Invalid environment assignments"));
                }
                {
                    let mut env = self.manager_env.lock().unwrap();
                    for u in &unset {
                        env.retain(|e| e != u && e.split('=').next() != Some(u.as_str()));
                    }
                    for s in set {
                        let k = s.split('=').next().unwrap_or("").to_string();
                        env.retain(|e| e.split('=').next() != Some(k.as_str()));
                        env.push(s);
                    }
                }
                self.write_manager_env();
                self.reply(c, msg, &()).await
            }
            "ListUnitFiles" => {
                self.mac_check(c, msg, None, "status").await?;
                let v = self.list_unit_files().await?;
                self.reply(c, msg, &(&*v,)).await
            }
            "ListUnitFilesByPatterns" => {
                self.mac_check(c, msg, None, "status").await?;
                let (states, patterns): (Vec<String>, Vec<String>) = Self::list_args(msg)?;
                check_list(&states)?;
                check_list(&patterns)?;
                let mut v = self.list_unit_files().await?.to_vec();
                v.retain(|(_, s)| states.is_empty() || states.contains(s));
                let v = matching(&patterns, v, |(p, _)| p.rsplit('/').next().unwrap_or(p)).await;
                self.reply(c, msg, &(v,)).await
            }
            "GetUnitFileState" => {
                self.mac_check(c, msg, None, "status").await?;
                let (name,): (String,) = Self::args(msg)?;
                let st =
                    install::unit_file_state(&self.cfg, &name).map_err(|e| err(E_NO_UNIT, e))?;
                let st = install::set_file_state(&self.cfg, &name, st);
                self.reply(c, msg, &(st,)).await
            }
            "EnableUnitFiles" | "ReenableUnitFiles" | "EnableUnitFilesWithFlags" => {
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (files, runtime, force) = if member == "EnableUnitFilesWithFlags" {
                    let (f, flags): (Vec<String>, u64) = Self::args(msg)?;
                    (f, flags & FLAG_RUNTIME != 0, flags & FLAG_FORCE != 0)
                } else {
                    Self::args::<(Vec<String>, bool, bool)>(msg)?
                };
                let mut all = Vec::new();
                if member == "ReenableUnitFiles" {
                    all.extend(
                        install::disable(&self.cfg, &files, runtime)
                            .map_err(|e| err(E_FAILED, e))?,
                    );
                }
                let (info, ch) = install::enable(&self.cfg, &files, runtime, force)
                    .map_err(|e| err(E_FAILED, e))?;
                all.extend(ch);
                self.reply(c, msg, &(info, changes(all))).await?;
                self.file_op_done().await;
                Ok(())
            }
            "DisableUnitFiles"
            | "DisableUnitFilesWithFlags"
            | "DisableUnitFilesWithFlagsAndInstallInfo" => {
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (files, runtime) = if member == "DisableUnitFiles" {
                    Self::args::<(Vec<String>, bool)>(msg)?
                } else {
                    let (f, flags): (Vec<String>, u64) = Self::args(msg)?;
                    (f, flags & FLAG_RUNTIME != 0)
                };
                let ch = changes(
                    install::disable(&self.cfg, &files, runtime).map_err(|e| err(E_FAILED, e))?,
                );
                if member == "DisableUnitFilesWithFlagsAndInstallInfo" {
                    self.reply(c, msg, &(true, ch)).await?;
                } else {
                    self.reply(c, msg, &(ch,)).await?;
                }
                self.file_op_done().await;
                Ok(())
            }
            "MaskUnitFiles" => {
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (files, runtime, force): (Vec<String>, bool, bool) = Self::args(msg)?;
                let ch = install::mask(&self.cfg, &files, runtime, force)
                    .map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &(changes(ch),)).await?;
                self.file_op_done().await;
                Ok(())
            }
            "UnmaskUnitFiles" => {
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (files, runtime): (Vec<String>, bool) = Self::args(msg)?;
                let ch =
                    install::unmask(&self.cfg, &files, runtime).map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &(changes(ch),)).await?;
                self.file_op_done().await;
                Ok(())
            }
            "PresetUnitFiles" | "PresetUnitFilesWithMode" => {
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (files, mode, runtime, force) = if member == "PresetUnitFiles" {
                    let (f, r, fo): (Vec<String>, bool, bool) = Self::args(msg)?;
                    (f, "full".to_string(), r, fo)
                } else {
                    Self::args::<(Vec<String>, String, bool, bool)>(msg)?
                };
                let (info, ch) = install::preset(&self.cfg, &files, &mode, runtime, force)
                    .map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &(info, changes(ch))).await?;
                self.file_op_done().await;
                Ok(())
            }
            "PresetAllUnitFiles" => {
                self.mac_check(c, msg, None, "enable").await?;
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (mode, runtime, force): (String, bool, bool) = Self::args(msg)?;
                let names: Vec<String> = install::list_unit_files(&self.cfg)
                    .into_iter()
                    .filter(|(_, s)| s == "enabled" || s == "disabled")
                    .map(|(p, _)| p.rsplit('/').next().unwrap_or(&p).to_string())
                    .collect();
                let (_, ch) = install::preset(&self.cfg, &names, &mode, runtime, force)
                    .map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &(changes(ch),)).await?;
                self.file_op_done().await;
                Ok(())
            }
            "GetDefaultTarget" => {
                self.mac_check(c, msg, None, "status").await?;
                let t = install::get_default_target(&self.cfg)
                    .ok_or_else(|| err(E_NO_UNIT, "No default target"))?;
                self.reply(c, msg, &(t,)).await
            }
            "SetDefaultTarget" => {
                self.mac_check(c, msg, None, "enable").await?;
                self.authorize(c, msg, "org.freedesktop.systemd1.manage-unit-files")
                    .await?;
                let (name, _force): (String, bool) = Self::args(msg)?;
                let ch =
                    install::set_default_target(&self.cfg, &name).map_err(|e| err(E_FAILED, e))?;
                self.reply(c, msg, &(changes(ch),)).await?;
                self.file_op_done().await;
                Ok(())
            }
            "Dump" => {
                self.mac_check(c, msg, None, "status").await?;
                self.reply(
                    c,
                    msg,
                    &("uinitconverter does not implement Dump\n".to_string(),),
                )
                .await
            }
            _ => Err(err(
                E_UNKNOWN_METHOD,
                format!("Unknown method {member} or interface {MANAGER_IFACE}."),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("a-unit-{i}.service")).collect()
    }

    fn refused<T>(r: R<T>) -> bool {
        r.is_err_and(|e| e.name == E_LIMITS)
    }

    /// Those who ask while the files are read share one more reading.
    #[tokio::test]
    async fn unit_files_are_read_for_all_who_wait() {
        use std::sync::atomic::AtomicUsize;
        let files = UnitFiles::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let ask = || {
            let reads = reads.clone();
            files.get(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                Arc::new([])
            })
        };
        futures_util::future::join_all((0..20).map(|_| ask())).await;
        assert!(reads.load(Ordering::SeqCst) <= 2);
        assert!(files.last.lock().await.is_none(), "kept for nobody");
        assert!(ask().await.is_ok());
        assert!(reads.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn lists_have_limits() {
        assert!(check_list(&[]).is_ok());
        assert!(check_list(&names(LIST_MAX)).is_ok());
        assert!(refused(check_list(&names(LIST_MAX + 1))));
        assert!(check_list(&["x".repeat(NAME_MAX)]).is_ok());
        assert!(refused(check_list(&["x".repeat(NAME_MAX + 1)])));
        // All with a [ together, whatever the others have.
        let mut patterns = names(LIST_MAX - 64);
        patterns.extend(vec![format!("*[{}", ",".repeat(62)); 64]);
        assert!(check_list(&patterns).is_ok());
        patterns[0] = "[".into();
        assert!(refused(check_list(&patterns)));
    }

    #[test]
    fn a_too_long_call_isnt_read() {
        let read = |lists: (Vec<String>, Vec<String>)| {
            let call = Message::method_call("/", "ListUnitsByPatterns").unwrap();
            Daemon::list_args::<(Vec<String>, Vec<String>)>(&call.build(&lists).unwrap())
        };
        // The longest lists that check_list() lets pass.
        let longest = || vec!["x".repeat(NAME_MAX); LIST_MAX];
        assert!(read((longest(), longest())).is_ok_and(|l| l == (longest(), longest())));
        assert!(refused(read((longest(), vec![String::new(); 1_000_000]))));
    }

    #[test]
    fn a_name_is_looked_up_once() {
        let mut twice = names(3);
        twice.extend(names(4));
        assert_eq!(scopes::distinct(twice), names(4));
    }

    #[tokio::test]
    async fn matching_keeps_the_order_and_gives_others_a_turn() {
        let units = names(700);
        let all = matching(&[], units.clone(), |n| n).await;
        assert_eq!(all, units);
        let patterns = ["*-9?.service".to_string(), "a-unit-7.*".to_string()];
        let mut found = vec!["a-unit-7.service".to_string()];
        found.extend((90..100).map(|i| format!("a-unit-{i}.service")));
        assert_eq!(matching(&patterns, units.clone(), |n| n).await, found);
        // As many patterns as may be, on this test's only thread.
        let long = tokio::spawn(async move { matching(&names(LIST_MAX), units, |n| n).await });
        for _ in 0..700 / MATCH_BATCH {
            tokio::task::yield_now().await;
            assert!(!long.is_finished());
        }
        assert_eq!(long.await.unwrap(), names(700));
    }

    #[test]
    fn environment_assignments() {
        for ok in ["A=1", "_x=", "LANG=ko_KR.UTF-8", "A=b=c", "A=two\nlines"] {
            assert!(super::env_valid(ok), "{ok}");
        }
        for bad in ["A", "=1", "1A=1", "A B=1", "A\nB=1", "A=\x1b[0m"] {
            assert!(!super::env_valid(bad), "{bad}");
        }
    }
}
