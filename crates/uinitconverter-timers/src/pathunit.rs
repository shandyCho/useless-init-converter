//! .path units. Each becomes an s6 longrun running `initconvert-timers path-run`,
//! which watches with inotify and asks the daemon to start the unit.
//!
//! PathExists=, PathExistsGlob=, DirectoryNotEmpty= are levels: the unit is
//! started whenever the condition holds and the unit is not active.
//! PathChanged= / PathModified= are edges: started on each matching event.

use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use uinitconverter_base::inotify::{Events, Inotify, WatchFlags};
use uinitconverter_base::owndir;

use crate::config::Config;

use crate::state::{self, keys};
use crate::util::{self, CapabilitySet};
pub use uinitconverter_base::pathspec::*;

fn glob_any(pattern: &str) -> bool {
    let Ok(c) = CString::new(pattern) else {
        return false;
    };
    unsafe {
        let mut g: libc::glob_t = std::mem::zeroed();
        let r = libc::glob(c.as_ptr(), 0, None, &mut g);
        let found = r == 0 && g.gl_pathc > 0;
        libc::globfree(&mut g);
        found
    }
}

fn level_holds(kind: &str, p: &str) -> bool {
    match kind {
        "PathExists" => Path::new(p).exists(),
        "PathExistsGlob" => glob_any(p),
        "DirectoryNotEmpty" => fs::read_dir(p)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false),
        _ => false,
    }
}

/// The nearest existing ancestor (inotify needs something to watch).
fn watch_target(p: &str) -> PathBuf {
    let mut cur = PathBuf::from(p);
    if p.contains(['*', '?', '[']) {
        cur = cur
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| "/".into());
    }
    while !cur.exists() {
        match cur.parent() {
            Some(par) => cur = par.to_path_buf(),
            None => return "/".into(),
        }
    }
    cur
}

fn watch(ino: &Inotify, p: &Path) -> Option<i32> {
    ino.watch(
        p,
        WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MOVED_TO
            | WatchFlags::MOVED_FROM
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MODIFY
            | WatchFlags::ATTRIB
            | WatchFlags::DELETE_SELF
            | WatchFlags::MOVE_SELF,
    )
}

fn register(ino: Inotify) -> Option<AsyncFd<Inotify>> {
    // SAFETY: Inotify owns its descriptor and never closes or replaces it.
    unsafe { AsyncFd::register_with_interest(ino, Interest::READABLE) }.ok()
}

/// The unit to start, at the daemon.
struct Target {
    conn: zbus::Connection,
    path: zbus::zvariant::OwnedObjectPath,
    /// Its PropertiesChanged: the daemon tells when it ends.
    changes: zbus::MessageStream,
}

impl Target {
    async fn connect(cfg: &Config, unit: &str) -> Result<Target, String> {
        let conn = crate::client::connect(cfg).await?;
        let reply = crate::client::manager_call(&conn, "LoadUnit", &(unit,)).await?;
        let (path,) = reply
            .body()
            .deserialize::<(zbus::zvariant::OwnedObjectPath,)>()
            .map_err(|e| e.to_string())?;
        let mut rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")
            .and_then(|b| b.member("PropertiesChanged"))
            .and_then(|b| b.path(path.as_str().to_string()))
            .map_err(|e| e.to_string())?;
        // On the bus anybody can send such a signal; the daemon's own socket
        // has no sender names.
        if conn.is_bus() {
            rule = rule
                .sender("org.freedesktop.systemd1")
                .map_err(|e| e.to_string())?;
        }
        let changes = zbus::MessageStream::for_match_rule(rule.build(), &conn, None)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Target {
            conn,
            path,
            changes,
        })
    }

    async fn active(&self) -> Result<bool, String> {
        let r = self
            .conn
            .call_method(
                Some("org.freedesktop.systemd1"),
                self.path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.systemd1.Unit", "ActiveState"),
            )
            .await
            .map_err(|e| e.to_string())?;
        let (v,) = r
            .body()
            .deserialize::<(zbus::zvariant::OwnedValue,)>()
            .map_err(|e| e.to_string())?;
        let s: String = <&str>::try_from(&*v)
            .map(|s| s.to_string())
            .unwrap_or_default();
        Ok(matches!(
            s.as_str(),
            "active" | "activating" | "reloading" | "deactivating"
        ))
    }
}

/// What went wrong last: said once, not at every try.
#[derive(Default)]
struct Trouble(String);

impl Trouble {
    fn say(&mut self, unit: &str, what: String) {
        if self.0 != what {
            eprintln!("uinitconverter[{unit}]: {what} (will retry)");
            self.0 = what;
        }
    }
    fn over(&mut self) {
        self.0.clear();
    }
}

/// Without an event, look again after this long, doubled each time up to
/// IDLE_MAX: only for what neither inotify nor the daemon's signals show.
const IDLE_MIN: Duration = Duration::from_secs(2);
const IDLE_MAX: Duration = Duration::from_secs(60);

pub fn cmd_path_run(cfg: Config, name: &str) -> i32 {
    let unit = uinitconverter_base::snapshot::Units::get_settled(&cfg, name)
        .1
        .unit;
    if !unit.is_loaded() {
        eprintln!(
            "uinitconverter: path unit {name}: {}",
            unit.load_state.as_str()
        );
        return 1;
    }
    let target = trigger_unit(&unit);
    let specs = specs(&unit);
    if unit.get_bool("Path", "MakeDirectory", false) {
        let mode = unit
            .get("Path", "DirectoryMode")
            .and_then(|m| u32::from_str_radix(&m, 8).ok())
            .unwrap_or(0o755);
        let mut dirs: Vec<&Path> = specs
            .iter()
            .filter(|(_, p)| !p.contains(['*', '?', '[']))
            .map(|(_, p)| Path::new(p))
            .collect();
        // A directory before one in it, which would make it without the mode.
        dirs.sort();
        for d in dirs {
            // As root, and the path may lead through a service user's directory.
            if let Err(e) = owndir::make_new(d, rustix::fs::Mode::from_raw_mode(mode)) {
                eprintln!("uinitconverter[{name}]: making {}: {e}", d.display());
            }
        }
    }
    let st = state::for_unit(&cfg.run_dir, &unit.id);
    st.ensure();
    st.stamp(keys::ACTIVE_ENTER);
    // The paths may lead through directories closed to root's own rights.
    util::keep_capabilities(CapabilitySet::DAC_READ_SEARCH);
    unsafe {
        if libc::fcntl(3, libc::F_GETFD) >= 0 {
            libc::write(3, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(3);
        }
    }

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("uinitconverter: {e}");
            return 1;
        }
    };
    rt.block_on(async move {
        let mut at: Option<Target> = None;
        let mut idle = IDLE_MIN;
        // TriggerLimitBurst within TriggerLimitIntervalSec (defaults 200 / 2 s).
        let burst: usize = unit
            .get("Path", "TriggerLimitBurst")
            .and_then(|v| v.parse().ok())
            .unwrap_or(200);
        let mut recent: Vec<u64> = Vec::new();
        // One inotify instance for the whole run: a new one each round would
        // lose the events between closing the old and watching with the new.
        let Some(ino) = Inotify::new().and_then(register) else {
            eprintln!("uinitconverter[{name}]: inotify unavailable");
            return 1;
        };
        let mut wds: Vec<i32> = Vec::new();
        let mut trouble = Trouble::default();
        loop {
            // Watched paths may have appeared, vanished or been re-created:
            // watch what is there now (adding an existing watch returns its
            // descriptor), and drop the rest, such as the ancestor watched
            // while the path did not exist yet.
            let mut now: Vec<i32> = Vec::new();
            for (_, p) in &specs {
                now.extend(watch(ino.get_ref(), &watch_target(p)));
                if Path::new(p).is_dir() {
                    now.extend(watch(ino.get_ref(), Path::new(p)));
                }
            }
            for wd in wds.iter().filter(|w| !now.contains(w)) {
                ino.get_ref().unwatch(*wd);
            }
            wds = now;
            if at.is_none() {
                match Target::connect(&cfg, &target).await {
                    Ok(t) => at = Some(t),
                    Err(e) => trouble.say(&name, format!("asking the daemon for {target}: {e}")),
                }
            }
            let Some(t) = at.as_mut() else {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            // The signals so far say nothing that active() doesn't. Left there
            // while the unit is started over and over, they fill the stream's
            // queue (64), and then no reply arrives on this connection either.
            while let Some(Some(_)) = t.changes.next().now_or_never() {}
            let level = specs.iter().any(|(k, p)| level_holds(k, p));
            let mut fire = false;
            if level {
                match t.active().await {
                    Ok(active) => fire = !active,
                    // Not known isn't "not running": it would be started
                    // again and again.
                    Err(e) => {
                        trouble.say(&name, format!("the state of {target}: {e}"));
                        at = None;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                }
            }
            if !fire {
                let events = tokio::select! {
                    r = ino.readable() => {
                        let Ok(mut ready) = r else { return 1 };
                        let e = ino.get_ref().drain();
                        ready.clear_ready();
                        idle = IDLE_MIN;
                        e
                    }
                    m = t.changes.next() => {
                        idle = IDLE_MIN;
                        if m.is_none() {
                            // The daemon went away.
                            at = None;
                        }
                        Events::default()
                    }
                    _ = tokio::time::sleep(idle) => {
                        idle = (idle * 2).min(IDLE_MAX);
                        Events::default()
                    }
                };
                fire = specs.iter().any(|(k, _)| {
                    (k == "PathChanged" && events.changed)
                        || (k == "PathModified" && (events.changed || events.modified))
                });
            }
            if fire {
                let now = util::now_monotonic_usec();
                recent.retain(|&t| now - t < 2_000_000);
                recent.push(now);
                if recent.len() > burst {
                    eprintln!("uinitconverter[{name}]: trigger limit hit, waiting");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                let Some(t) = &at else { continue };
                idle = IDLE_MIN;
                match crate::client::manager_call(
                    &t.conn,
                    "StartUnit",
                    &(target.as_str(), "replace"),
                )
                .await
                {
                    Ok(_) => {
                        trouble.over();
                        st.set(
                            crate::timer::LAST_TRIGGER,
                            &util::now_realtime_usec().to_string(),
                        );
                        // Let the unit become active before re-checking levels.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                    Err(e) => {
                        trouble.say(&name, format!("starting {target}: {e}"));
                        if !crate::client::answered(&e) {
                            at = None;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    })
}
