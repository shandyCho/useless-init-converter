//! s6 / s6-rc backend: its state in the daemon and the calls to s6's tools
//! (s6-rc, s6-svc, s6-svstat). Unit states are in status.rs, jobs' work in
//! startstop.rs and beside.rs.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::Daemon;
use crate::config::runner_cmd;
use crate::loader::Unit;
use crate::state::{self, keys};
use crate::tools;
use crate::util;

/// What the s6 backend keeps in the daemon. The rest of the daemon reaches
/// it only through Daemon's methods in this file, status.rs, beside.rs,
/// startstop.rs and dynamic.rs, plus clear_caches() and database_changed()
/// after a reload.
#[derive(Default)]
pub struct State {
    /// Held across s6-rc changes and database updates.
    pub lock: tokio::sync::Mutex<()>,
    /// Longruns started with s6-svc while another s6-rc change held the
    /// lock, not yet recorded in s6-rc's state (see start_beside).
    pub beside: Mutex<BTreeSet<String>>,
    /// Set while reload_db() holds `lock` (see reloading()).
    pub(super) reloading: AtomicBool,
    /// (compiled db path, atom names in live state order)
    pub atom_order: Mutex<Option<(PathBuf, Vec<String>)>>,
    /// Short-lived s6-svstat answers, with when they were taken and the
    /// identity of the supervise/status file they came from (see
    /// svstat_cached()).
    pub svstat_cache: Mutex<HashMap<String, (Instant, Option<(u64, u64, i64)>, SvStat)>>,
    /// Bundle contents per database.
    pub bundle_cache: Mutex<HashMap<String, Vec<String>>>,
    /// Whether the live state-file reader agrees with `s6-rc -a list`
    /// (None = not verified yet for the current database).
    pub state_reader: Mutex<(Option<bool>, Option<Instant>)>,
}

impl State {
    pub fn clear_caches(&self) {
        self.bundle_cache.lock().unwrap().clear();
        self.svstat_cache.lock().unwrap().clear();
    }

    /// A new database was installed: verify the state reader again.
    pub fn database_changed(&self) {
        *self.state_reader.lock().unwrap() = (None, None);
    }

    /// Marks a database update in progress until the guard is dropped:
    /// start_beside() then leaves the start to wait for `lock`. Taken by
    /// reload_db() while it holds `lock`.
    pub fn reloading(&self) -> ReloadingGuard<'_> {
        self.reloading.store(true, Ordering::SeqCst);
        ReloadingGuard(&self.reloading)
    }
}

pub struct ReloadingGuard<'a>(&'a AtomicBool);

impl Drop for ReloadingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Default)]
pub struct SvStat {
    pub up: bool,
    pub wanted_up: bool,
    pub ready: bool,
    pub pid: u32,
}

pub(super) use uinitconverter_base::util::lock_held;

impl Daemon {
    pub(super) fn runner_cmd(&self, sub: &str) -> Command {
        let mut c = Command::new(&self.cfg.runner);
        c.arg(sub);
        if !self.cfg.runner_args().is_empty() {
            c.arg("--config").arg(&self.cfg.config_path);
        }
        c
    }

    pub(super) fn scandir(&self, atom: &str) -> PathBuf {
        self.cfg.live_dir.join("scandir").join(atom)
    }

    /// s6-svstat for status queries, cached for 500 ms (jobs use svstat()).
    /// s6-svstat, cached. s6-supervise writes supervise/status anew (a new
    /// file renamed into place) on every change, so while that file is the
    /// same (device, inode, mtime) the answer is too: watch_dynamic() then
    /// costs a stat() per instance and second, not a process. Without the
    /// file, answers are kept for 500 ms as before.
    pub(super) async fn svstat_cached(&self, atom: &str) -> Option<SvStat> {
        let ident = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(self.scandir(atom).join("supervise/status"))
                .ok()
                .map(|m| (m.dev(), m.ino(), m.mtime_nsec() + m.mtime() * 1_000_000_000))
        };
        if let Some((t, i, v)) = self.s6.svstat_cache.lock().unwrap().get(atom) {
            let same = match (ident, i) {
                (Some(a), Some(b)) => a == *b,
                _ => t.elapsed() < Duration::from_millis(500),
            };
            if same {
                return Some(v.clone());
            }
        }
        let v = self.svstat(atom).await?;
        self.s6
            .svstat_cache
            .lock()
            .unwrap()
            .insert(atom.to_string(), (Instant::now(), ident, v.clone()));
        Some(v)
    }

    /// A real stop discards the unit's stored fds and its held sockets.
    pub(super) fn drop_stored_fds(&self, id: &str) {
        let store = self.cfg.run_dir.join("fdstore");
        // del() may wait for its limit: not on one of the two workers.
        tokio::task::block_in_place(|| {
            crate::fdstore::del(&store, id, None);
            crate::fdstore::del(&store, &format!("{id}#sockets"), None);
        });
    }

    pub(super) fn forget_unit_state(&self, id: &str) {
        self.s6.svstat_cache.lock().unwrap().remove(id);
    }

    /// `s6-svc -wD -d -T LIMIT DIR` without its three processes (s6-svc,
    /// s6-svlisten, s6-ftrigrd; a shutdown started about 200 of each set,
    /// work_history part 187): `d` written to supervise/control, then
    /// supervise/status read every 5 ms until the service is down with its
    /// finish done. The commands themselves for what this can't do (no
    /// FIFO, a status file of another format).
    pub(super) async fn svc_down_wait(&self, dir: &std::path::Path, limit: Duration) {
        use crate::util::{s6_control, svstatus, CtlWrite, SvRead};
        let fallback = || async {
            let _ = Command::new(tools::path("s6-svc"))
                .args(["-wD", "-d", "-T", &limit.as_millis().to_string()])
                .arg(dir)
                .status()
                .await;
        };
        match s6_control(&dir.join("supervise/control"), b"d") {
            CtlWrite::Written => {}
            // No s6-supervise: nothing runs (s6-svc fails the same way).
            CtlWrite::NoReader => return,
            CtlWrite::Missing | CtlWrite::Failed => return fallback().await,
        }
        let t = Instant::now();
        loop {
            match svstatus(dir) {
                SvRead::NotSupervised => return,
                SvRead::Status(s) if s.down_done => return,
                SvRead::Status(_) => {}
                SvRead::Unknown => return fallback().await,
            }
            if t.elapsed() >= limit {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// `s6-svc -u DIR`, returning once s6-supervise has taken it in: the
    /// status says wanted up, or changed since the command. s6-supervise
    /// reads its control FIFO in its own loop, so a status read at once
    /// could still be s6-svlink -d's "down, not wanted up", which
    /// wait_ready() took for a start that had already failed. At boot that
    /// ended logind's start job of user@1000 within milliseconds, so it let
    /// GDM start the session before the user manager and its bus were
    /// there, and the session failed (work_history part 193).
    pub(super) async fn svc_up(&self, dir: &std::path::Path) {
        use crate::util::{svstatus, SvRead};
        let before = match svstatus(dir) {
            SvRead::Status(s) => Some(s.stamp),
            _ => None,
        };
        let _ = Command::new(tools::path("s6-svc"))
            .arg("-u")
            .arg(dir)
            .status()
            .await;
        let Some(before) = before else { return };
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            match svstatus(dir) {
                SvRead::Status(s) if s.wanted_up || s.stamp != before => return,
                SvRead::Status(_) => {}
                _ => return,
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(super) async fn svstat(&self, atom: &str) -> Option<SvStat> {
        match crate::util::svstatus(&self.scandir(atom)) {
            crate::util::SvRead::NotSupervised => return None,
            crate::util::SvRead::Status(s) => {
                return Some(SvStat {
                    up: s.up,
                    wanted_up: s.wanted_up,
                    ready: s.ready,
                    pid: s.pid,
                })
            }
            crate::util::SvRead::Unknown => {}
        }
        let out = Command::new(tools::path("s6-svstat"))
            .args(["-o", "up,wantedup,ready,pid"])
            .arg(self.scandir(atom))
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let f: Vec<&str> = text.split_whitespace().collect();
        if f.len() < 4 {
            return None;
        }
        Some(SvStat {
            up: f[0] == "true",
            wanted_up: f[1] == "true",
            ready: f[2] == "true",
            pid: f[3].parse::<i64>().ok().filter(|&p| p > 0).unwrap_or(0) as u32,
        })
    }

    pub(super) async fn s6rc(&self, args: &[&str], names: &[String]) -> Result<(), String> {
        let _guard = self.s6.lock.lock().await;
        self.s6rc_locked(args, names).await
    }

    pub(super) async fn s6rc_locked(&self, args: &[&str], names: &[String]) -> Result<(), String> {
        // rc.shutdown ended the start that held the lock (`rc stop-starts`):
        // a job queued behind it, or recording what was started beside it,
        // must not take the lock with another start.
        if args.contains(&"-u") && self.cfg.shutting_down() {
            return Err("the system is shutting down".into());
        }
        let out = Command::new(tools::path("s6-rc"))
            .arg("-l")
            .arg(&self.cfg.live_dir)
            .arg("-b")
            .args(args)
            .args(names)
            .output()
            .await
            .map_err(|e| format!("s6-rc: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    /// Restart a running longrun with `s6-svc -r`. That only sends the down
    /// signal: s6-supervise arms timeout-kill for -d alone. So, as systemd's
    /// stop, SIGKILL after TimeoutStopSec=; and if the old process survives
    /// even that, the restart did not happen and RESTART_REQUESTED must not
    /// be left for a later exit.
    pub(super) async fn restart_longrun(
        &self,
        id: &str,
        unit: &Unit,
        old_pid: u32,
    ) -> &'static str {
        let st = state::for_unit(&self.cfg.run_dir, id);
        st.set(keys::RESTART_REQUESTED, "1");
        let _ = Command::new(tools::path("s6-svc"))
            .arg("-r")
            .arg(self.scandir(id))
            .status()
            .await;
        self.signal_rest_at_stop(id, unit, false).await;
        let usec = unit.stop_timeout_usec();
        let mut deadline = (usec != u64::MAX).then(|| Instant::now() + Duration::from_micros(usec));
        let mut killed = false;
        loop {
            match self.svstat(id).await {
                Some(sv) if sv.up && sv.pid == old_pid => {}
                _ => break,
            }
            if deadline.is_some_and(|d| Instant::now() > d) {
                if killed {
                    st.clear(keys::RESTART_REQUESTED);
                    eprintln!("initconvertd: restart {id}: process {old_pid} survived SIGKILL");
                    return "timeout";
                }
                eprintln!("initconvertd: restart {id}: stop timed out, killing");
                let _ = Command::new(tools::path("s6-svc"))
                    .arg("-k")
                    .arg(self.scandir(id))
                    .status()
                    .await;
                killed = true;
                deadline = Some(Instant::now() + Duration::from_secs(5));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.wait_ready(id, unit, Some(old_pid)).await
    }

    /// KillMode=control-group (the default): systemd sends KillSignal= to
    /// every process of the unit's cgroup when a stop begins, not only to
    /// the main one. s6-supervise signals only the process it supervises,
    /// and the runner's cleanup reaches the rest only after that one ended.
    /// A main process that waits for its children on SIGTERM then waited
    /// for them until TimeoutStopSec= killed it: gnome-shell for its glycin
    /// loaders, 5 s at every logout and reboot.
    ///
    /// Run beside a stop: `wait_down`, once s6-supervise has the down
    /// request (want up cleared, so it has signalled the main process);
    /// otherwise (a restart, `s6-svc -r`) at once. Then the rest of the
    /// cgroup gets KillSignal= and SIGCONT, as s6-supervise sends its
    /// process (without a cgroup: the supervised process's descendants).
    /// Not the supervised process nor MAIN_PID (a PAMName=
    /// runner forwards to it), so none gets the signal twice. mixed,
    /// process and none: nothing, as in systemd.
    pub(super) async fn signal_rest_at_stop(&self, id: &str, unit: &Unit, wait_down: bool) {
        if unit.utype() != "service"
            || unit
                .get("Service", "KillMode")
                .is_some_and(|m| m != "control-group")
        {
            return;
        }
        let st = state::for_unit(&self.cfg.run_dir, id);
        let dir = st.get(keys::CGROUP).map(std::path::PathBuf::from);
        let mut supervised = 0;
        for _ in 0..100 {
            match self.svstat(id).await {
                Some(sv) if sv.up => {
                    supervised = sv.pid;
                    if !wait_down || !sv.wanted_up {
                        break;
                    }
                }
                // Down already: the runner's cleanup does the rest.
                _ => return,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let main = st.get(keys::MAIN_PID).and_then(|p| p.parse::<u32>().ok());
        let sig = unit
            .get("Service", "KillSignal")
            .and_then(|s| util::signal_number(&s))
            .unwrap_or(libc::SIGTERM);
        // Without a cgroup (no delegation: the unprivileged sandbox, a user
        // manager without its own), the supervised process's descendants.
        let pids = match &dir {
            Some(d) => util::cgroup_pids(d),
            None => util::proc_descendants(supervised),
        };
        for pid in pids {
            if pid == 0 || pid == supervised || Some(pid) == main {
                continue;
            }
            unsafe {
                libc::kill(pid as i32, sig);
                libc::kill(pid as i32, libc::SIGCONT);
            }
        }
    }

    pub(super) async fn run_runner(&self, sub: &str, id: &str, main_pid: Option<u32>) -> bool {
        let mut c = self.runner_cmd(sub);
        if let Some(p) = main_pid {
            c.arg("--mainpid").arg(p.to_string());
        }
        c.arg("--").arg(id);
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("initconvertd: {sub} {id}: {e}");
                return false;
            }
        };
        // A oneshot's start has no time limit of its own: a shutdown ends it
        // (the runner passes the SIGTERM on and cleans up), as rc.shutdown
        // does for those s6-rc started.
        while sub == runner_cmd::UP {
            tokio::select! {
                r = child.wait() => return r.is_ok_and(|s| s.success()),
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            if self.cfg.shutting_down() {
                if let Some(pid) = child.id() {
                    eprintln!("initconvertd: shutdown: stopping the start of {id}");
                    // SAFETY: our own child, not reaped yet.
                    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                }
                break;
            }
        }
        child.wait().await.is_ok_and(|s| s.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloading_guard_clears_on_drop() {
        let s = State::default();
        {
            let _g = s.reloading();
            assert!(s.reloading.load(Ordering::SeqCst));
        }
        assert!(!s.reloading.load(Ordering::SeqCst));
    }
}
