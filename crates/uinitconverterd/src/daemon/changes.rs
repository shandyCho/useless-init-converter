//! Lets the daemon's periodic tasks sleep while nothing changes. They look
//! every second when something is pending, as they always did; otherwise
//! until inotify reports a change of a unit's state files (the runner
//! replaces them by rename) or of s6-rc's live state, at most IDLE. Every
//! second for good, they were a third of uinitconverter's CPU use at idle
//! and kept the CPU from its deep sleep states (work_history part 284).

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::sync::watch;

use uinitconverter_base::inotify::{Inotify, WatchFlags};

/// A pass comes this long after a change: the runner writes a state file a
/// moment before s6 has the state it belongs to.
const SETTLE: Duration = Duration::from_millis(500);
/// The longest sleep, for anything inotify doesn't show.
const IDLE: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct Changes(watch::Receiver<()>);

impl Changes {
    /// Start watching. Without inotify every wait is a second in all.
    pub(super) fn start(run_dir: &Path, live_dir: &Path) -> Changes {
        let (tx, rx) = watch::channel(());
        let units = run_dir.join("units");
        let live = live_dir.to_path_buf();
        let _ = std::fs::create_dir_all(&units);
        // SAFETY: Inotify owns its descriptor and never closes or replaces it.
        let ino = Inotify::new()
            .and_then(|i| unsafe { AsyncFd::register_with_interest(i, Interest::READABLE) }.ok());
        match ino {
            Some(ino) => {
                watch_all(ino.get_ref(), &units, &live);
                tokio::spawn(run(ino, units, live, tx));
            }
            _ => eprintln!("initconvertd: no inotify, looking for changes every second"),
        }
        Changes(rx)
    }

    /// Before a pass: what changed up to now is covered by it.
    pub(super) async fn settle(&mut self) {
        tokio::time::sleep(SETTLE).await;
        self.0.borrow_and_update();
    }

    /// After a pass: until the next change, or a moment with `pending`.
    pub(super) async fn wait(&mut self, pending: bool) {
        if pending {
            tokio::time::sleep(SETTLE).await;
            return;
        }
        if let Ok(Err(_)) = tokio::time::timeout(IDLE, self.0.changed()).await {
            tokio::time::sleep(SETTLE).await;
        }
    }
}

/// Every unit's state directory, their parent (new ones), and s6-rc's live
/// directory, which s6-rc-update may replace.
fn watch_all(ino: &Inotify, units: &Path, live: &Path) {
    let entries = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVED_TO;
    ino.watch(units, entries);
    for e in std::fs::read_dir(units).into_iter().flatten().flatten() {
        ino.watch(&e.path(), WatchFlags::DELETE | WatchFlags::MOVED_TO);
    }
    if let Ok(live) = std::fs::canonicalize(live) {
        ino.watch(&live, entries | WatchFlags::CLOSE_WRITE);
    }
}

async fn run(ino: AsyncFd<Inotify>, units: PathBuf, live: PathBuf, tx: watch::Sender<()>) {
    loop {
        let Ok(mut ready) = ino.readable().await else {
            return;
        };
        ino.get_ref().drain();
        ready.clear_ready();
        // Before telling: a file written before its directory was watched
        // is seen by the pass this starts.
        watch_all(ino.get_ref(), &units, &live);
        if tx.send(()).is_err() {
            return;
        }
        // A start writes a dozen files.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn a_state_file_ends_the_wait() {
        let d = std::env::temp_dir().join(format!("uinitconverter-changes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("live")).unwrap();
        let mut c = Changes::start(&d, &d.join("live"));
        let write = |unit: &str| {
            let st = crate::state::UnitState::new(d.join("units").join(unit));
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                st.set("result", "success");
            })
        };
        // A new unit's directory, then the same one again.
        for _ in 0..2 {
            c.settle().await;
            write("a.service");
            let t = Instant::now();
            c.wait(false).await;
            assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        }
        // s6-rc's state.
        c.settle().await;
        std::fs::write(d.join("live/state"), "x").unwrap();
        let t = Instant::now();
        c.wait(false).await;
        assert!(t.elapsed() < Duration::from_secs(2));
        // Nothing changes: IDLE; something pending: a moment.
        c.settle().await;
        let t = Instant::now();
        c.wait(false).await;
        assert!(t.elapsed() >= IDLE);
        let t = Instant::now();
        c.wait(true).await;
        assert!(t.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&d);
    }
}
