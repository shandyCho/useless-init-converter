//! The daemon's requests to the fd store (base/fdstore.rs). What a service
//! stored can keep the store from answering for as long as its owner likes,
//! so nothing here blocks one of the two workers or waits without a limit.
//! Requests of a key may overtake each other in the store (each has a
//! thread there), so the next one is sent after the answer to the last. One
//! left unanswered is still done: it had its turn long before the unit's next
//! run asks for something.
//!
//! And the store itself, when the uinitconverter-fdstore service doesn't serve
//! it (serve_own()).

use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncReadExt, Interest};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout, timeout_at, Instant};

use crate::config::Config;
use crate::fdstore;

/// How long a request waits for the store, which answers within
/// microseconds unless something keeps it.
const ANSWER_MAX: Duration = Duration::from_secs(5);
/// The same once it left a request unanswered, until it answers again: stops
/// one after another (a shutdown's) must not add up to minutes.
const STALLED_MAX: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct State {
    stalled: AtomicBool,
}

impl State {
    fn limit(&self) -> Instant {
        Instant::now()
            + if self.stalled.load(Ordering::Relaxed) {
                STALLED_MAX
            } else {
                ANSWER_MAX
            }
    }

    fn note(&self, stalled: bool) {
        if !self.stalled.swap(stalled, Ordering::Relaxed) && stalled {
            eprintln!("initconvertd: the fd store does not answer, going on without it");
        }
    }

    /// Drop what is stored under `keys`. On return it is gone, unless the
    /// store doesn't answer: then it goes before anything asked later.
    pub async fn drop_keys(&self, store: &Path, keys: &[&str]) {
        let until = self.limit();
        let mut asked = Vec::new();
        for key in keys {
            let r = match drop_later(store, key) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    with_room(until, || fdstore::send_owed_del(store, key)).await
                }
                r => r.map(Some),
            };
            match r {
                Ok(sock) => asked.extend(sock),
                // Without a store nothing is stored.
                Err(e) => self.note(e.kind() == ErrorKind::WouldBlock),
            }
        }
        for sock in asked {
            self.answer(sock, until).await;
        }
    }

    /// Store the fd that `send` sends with the request, without asking first as
    /// fdstore::put() does: a unit's stdio is three at most. Ok also without an
    /// answer in time: the request is ahead of the one with which the unit's
    /// runner takes the fd.
    pub async fn put(
        &self,
        store: &Path,
        key: &str,
        name: &str,
        send: impl Fn(BorrowedFd<'_>, &[u8]) -> io::Result<()>,
        max: usize,
    ) -> Result<(), String> {
        let until = self.limit();
        let owed = with_room(until, || fdstore::send_owed_del(store, key)).await;
        if let Ok(Some(sock)) = owed {
            self.answer(sock, until).await;
        }
        let mut old = false;
        loop {
            let sock = with_room(until, || fdstore::put_by(store, key, name, &send, max, old))
                .await
                .map_err(|e| {
                    self.note(e.kind() == ErrorKind::WouldBlock);
                    fdstore::why(e)
                })?;
            let Some(reply) = self.answer(sock, until).await else {
                return Ok(());
            };
            match fdstore::put_answered(&reply.map_err(fdstore::why)?) {
                None if !old => old = true,
                r => return r.unwrap_or_else(|| Err("fd store: bad request".into())),
            }
        }
    }

    /// The answer to a request; None if there is none at `until`.
    async fn answer(&self, sock: OwnedFd, until: Instant) -> Option<io::Result<Vec<u8>>> {
        let r = timeout_at(until, read_answer(sock)).await.ok();
        self.note(r.is_none());
        r
    }
}

/// `ask`, again until the store's queue has room for it or it is `until`.
async fn with_room<T>(until: Instant, mut ask: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match ask() {
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < until => {
                sleep(Duration::from_millis(20)).await
            }
            r => return r,
        }
    }
}

async fn read_answer(sock: OwnedFd) -> io::Result<Vec<u8>> {
    match fdstore::answer_now(&sock) {
        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
        r => return r,
    }
    // SAFETY: the OwnedFd stays in the AsyncFd until both are dropped.
    let sock = unsafe { AsyncFd::register_with_interest(sock, Interest::READABLE) }?;
    loop {
        if let Ok(r) = sock
            .readable()
            .await?
            .try_io(|s| fdstore::answer_now(s.get_ref()))
        {
            return r;
        }
    }
}

/// Ask for the removal of one key. WouldBlock: the store's queue is full, so
/// it is left for whoever asks for the key next, or for
/// fdstore::send_owed_dels() (the daemon's 5 s tick).
fn drop_later(store: &Path, key: &str) -> io::Result<OwnedFd> {
    let r = fdstore::del_now(store, key);
    if matches!(&r, Err(e) if e.kind() == ErrorKind::WouldBlock) {
        if let Err(e) = fdstore::owe_del(store, key) {
            eprintln!("initconvertd: {key}: stored fds not dropped: {e}");
        }
    }
    r
}

/// initconvertd's command for the process that serve_own() starts.
pub const OWN_STORE: &str = "fdstore";

/// Serve the store in a process of its own, which ends with us, and what it
/// holds with it. Not in this one: services choose what they store (journald a
/// stream for each user's program that connects to it), and it could fill our
/// table. And every process we fork first closes its copies of what is in that,
/// which may never end (a file on a FUSE mount): no keeper would answer
/// (received.rs), and the bus wouldn't be read.
pub async fn serve_own(cfg: &Config) -> Option<Child> {
    let start = async {
        // Ourselves, also when an upgrade has replaced the file.
        let mut c = Command::new("/proc/self/exe");
        c.arg0("initconvertd");
        if let Some(path) = cfg.runner_args().strip_prefix(" --config ") {
            c.args(["--config", path]);
        }
        let mut store = c
            .arg(OWN_STORE)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        // It says when it listens. If not, it ends as `store` is dropped.
        store.stdout.take().unwrap().read_u8().await?;
        Ok(store)
    };
    let r = timeout(ANSWER_MAX, start).await;
    r.unwrap_or_else(|e| Err(e.into()))
        .map_err(|e: io::Error| eprintln!("initconvertd: fd store unavailable: {e}"))
        .ok()
}

/// What that process does, until its stdin closes.
pub fn own_store(cfg: Config) -> Result<(), String> {
    use std::io::{Read, Write};
    // Not taken for the daemon (pgrep -x).
    unsafe { libc::prctl(libc::PR_SET_NAME, c"initconvertd-st".as_ptr()) };
    // As initconvert-fdstore: journald's streams alone can be more than the
    // usual soft limit.
    unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 {
            lim.rlim_cur = lim.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
        }
    }
    let path = cfg.run_dir.join("fdstore");
    let listener = fdstore::Store::default().serve(&path, move |key| fdstore::limit(&cfg, key))?;
    let mut out = io::stdout();
    let _ = out.write_all(b"\n").and_then(|()| out.flush());
    let _ = io::stdin().read_to_end(&mut Vec::new());
    // A close() that hangs also keeps this process, and with it the socket. The
    // next daemon must not take that for a store.
    unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::path::PathBuf;

    /// A store whose thread is stuck, once the key "stuck" is asked for,
    /// until the sender is dropped (as in a close() that blocks).
    fn store(name: &str) -> (PathBuf, PathBuf, std::sync::mpsc::Sender<()>) {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-stored-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        let (go, stop) = std::sync::mpsc::channel();
        fdstore::Store::default()
            .serve_in_turn(&sock, move |_| {
                let _ = stop.recv();
                0
            })
            .unwrap();
        (dir, sock, go)
    }

    #[tokio::test]
    async fn dropped_on_return() {
        let (dir, sock, _go) = store("drop");
        let f = std::fs::File::open("/dev/null").unwrap();
        let st = State::default();
        st.put(&sock, "a.service", "x", sends(&f), 1).await.unwrap();
        assert_eq!(
            st.put(&sock, "a.service", "y", sends(&dir_fd(&dir)), 1)
                .await
                .unwrap_err(),
            "ERR fd store full"
        );
        assert_eq!(fdstore::get(&sock, "a.service").len(), 1);
        st.drop_keys(&sock, &["a.service", "a.service#sockets"])
            .await;
        assert!(fdstore::get(&sock, "a.service").is_empty());
        // No store: at once, and nothing is owed.
        let gone = dir.join("gone");
        let t = Instant::now();
        st.drop_keys(&gone, &["a.service"]).await;
        assert!(st.put(&gone, "a.service", "x", sends(&f), 1).await.is_err());
        assert!(t.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            fdstore::send_owed_del(&gone, "a.service"),
            Ok(None)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sends(f: &std::fs::File) -> impl Fn(BorrowedFd<'_>, &[u8]) -> io::Result<()> + '_ {
        |sock, request| fdstore::send(sock, request, Some(f.as_fd()))
    }

    fn dir_fd(dir: &Path) -> std::fs::File {
        std::fs::File::open(dir).unwrap()
    }

    /// On one thread: whatever blocked it would stop the ticks.
    #[tokio::test]
    async fn a_stalled_store_holds_up_nobody() {
        let (dir, sock, go) = store("stall");
        let f = std::fs::File::open("/dev/null").unwrap();
        let st = State::default();
        st.put(&sock, "a.service", "x", sends(&f), 9).await.unwrap();
        st.put(&sock, "b.service", "x", sends(&f), 9).await.unwrap();
        drop(fdstore::put_now(&sock, "stuck", "x", f.as_fd(), 9, true).unwrap());

        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let t2 = ticks.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_millis(10)).await;
                t2.fetch_add(1, Ordering::Relaxed);
            }
        });
        let t = Instant::now();
        st.drop_keys(&sock, &["a.service", "a.service#sockets"])
            .await;
        let waited = t.elapsed();
        assert!(waited >= ANSWER_MAX, "{waited:?}");
        assert!(waited < ANSWER_MAX + Duration::from_secs(1), "{waited:?}");
        assert!(ticks.load(Ordering::Relaxed) > 100);
        // Only the first one waits for long, and a start's fd goes in after
        // the removal.
        let t = Instant::now();
        st.drop_keys(&sock, &["a.service"]).await;
        st.put(&sock, "a.service", "new", sends(&f), 9)
            .await
            .unwrap();
        // The queue fills up.
        while drop_later(&sock, "c.service").is_ok() {}
        st.drop_keys(&sock, &["b.service"]).await;
        assert_eq!(
            st.put(&sock, "d.service", "x", sends(&f), 9)
                .await
                .unwrap_err(),
            "the fd store does not answer"
        );
        let waited = t.elapsed();
        assert!(waited < Duration::from_secs(3), "{waited:?}");

        drop(go);
        let asked = sock.clone();
        let (a, b) = tokio::task::spawn_blocking(move || {
            (
                fdstore::get(&asked, "a.service"),
                fdstore::get(&asked, "b.service"),
            )
        })
        .await
        .unwrap();
        let names: Vec<&str> = a.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["new"]);
        assert!(b.is_empty());
        // It answers again: waited for as before.
        st.drop_keys(&sock, &["a.service"]).await;
        assert!(!st.stalled.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
