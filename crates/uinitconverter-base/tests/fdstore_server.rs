//! docs/fdstore-protocol.md, checked against a server through the core's own
//! client. The server is the program that UINITCONVERTER_FDSTORE_BIN= names,
//! else the standalone initconvert-fdstore if it is built (tests/all.sh builds
//! it); without either the test is skipped, with a note.
//!
//! One test, for one server that is started before anything else: a fork while
//! the cases run would hold copies of their descriptors, and the store's
//! close() would not be the last one.

use std::fs::File;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{self, sockopt};
use uinitconverter_base::fdstore::{
    answer_now, del, del_now, get, put, put_now, recv, send, try_server,
};

/// More requests than the store lets wait for one key.
const MANY: usize = 40;

#[test]
fn a_server_keeps_to_the_protocol() {
    let Some(bin) = server() else {
        eprintln!("skipped: no initconvert-fdstore built (cargo build --manifest-path standalone/uinitconverter-fdstore/Cargo.toml)");
        return;
    };
    eprintln!("server: {}", bin.display());
    let dir = std::env::temp_dir().join(format!("uinitconverter-fds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("s");
    // What `initconvert init` asks before it goes on.
    try_server(&bin).unwrap();
    let _running = start(&bin, &sock);
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "only root may use the socket");
    let cases: [(&str, fn(&Path)); 9] = [
        ("requests and answers", requests_and_answers),
        ("the same descriptor again", the_same_descriptor),
        ("requests nobody waits for", nobody_waits),
        ("wrong requests", wrong_requests),
        ("hung up descriptors", hung_up_descriptors),
        ("a silent client", a_silent_client),
        ("more than 1024 descriptors", many_descriptors),
        ("a close() that waits", a_close_that_waits_holds_up_nobody),
        (
            "too many requests",
            a_key_with_too_many_waiting_requests_is_turned_away,
        ),
    ];
    // Each has keys of its own.
    let failed: Vec<&str> = std::thread::scope(|s| {
        let sock = &sock;
        let runs = cases.map(|(name, case)| (name, s.spawn(move || case(sock))));
        let failed = |(name, run): (_, std::thread::ScopedJoinHandle<'_, ()>)| {
            let ok = run.join().is_ok();
            eprintln!("{} {name}", if ok { "PASS" } else { "FAIL" });
            (!ok).then_some(name)
        };
        runs.into_iter().filter_map(failed).collect()
    });
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failed.is_empty(), "{failed:?}");
}

fn server() -> Option<PathBuf> {
    std::env::var_os("UINITCONVERTER_FDSTORE_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let top = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../standalone/uinitconverter-fdstore/target");
            ["debug", "release"]
                .iter()
                .map(|b| top.join(b).join("initconvert-fdstore"))
                .find(|p| p.exists())
        })
}

/// Killed however the test ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// As the s6 service does, with the usual soft limit of open files; returns
/// once the server says that it is ready.
fn start(bin: &Path, sock: &Path) -> Running {
    let mut child = Command::new("sh")
        .args([
            "-c",
            r#"ulimit -Sn 1024; exec "$0" --socket "$1" --ready-fd 3 3>&1 >/dev/null"#,
        ])
        .args([bin, sock])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = child.stdout.take().unwrap();
    let running = Running(child);
    assert!(answered(&ready, Duration::from_secs(10)), "not ready");
    let mut byte = [0];
    let n = rustix::io::read(&ready, &mut byte).unwrap();
    assert_eq!(
        (n, byte),
        (1, *b"\n"),
        "it ended, or its readiness isn't a newline"
    );
    running
}

fn null() -> File {
    File::open("/dev/null").unwrap()
}

fn names(sock: &Path, key: &str) -> Vec<String> {
    get(sock, key).into_iter().map(|(n, _)| n).collect()
}

/// A request as it is, and the last message of the answer.
fn ask(sock: &Path, msg: &str, fd: Option<BorrowedFd<'_>>) -> String {
    let fd = fd.map(|f| f.try_clone_to_owned().unwrap());
    let s = request(sock, msg, fd);
    assert!(answered(&s, Duration::from_secs(5)), "{msg:?}: no answer");
    String::from_utf8(recv(s.as_raw_fd()).unwrap().0).unwrap()
}

/// An error, and not the one that means go on.
fn refused(answer: &str) {
    assert!(
        answer.starts_with("ERR ") && answer != "ERR no fd",
        "{answer}"
    );
}

fn requests_and_answers(sock: &Path) {
    let files = [null(), null(), null()];
    let [fd, fd2, fd3] = files.each_ref().map(|f| f.as_fd());
    assert!(names(sock, "nothing.service").is_empty());
    put(sock, "c.service", "x", fd, 2).unwrap();
    put(sock, "c.service", "y", fd2, 2).unwrap();
    // <max> is the client's, and is each time what it says.
    refused(&put(sock, "c.service", "z", fd3, 2).unwrap_err());
    // In the order stored; the store keeps its own.
    assert_eq!(names(sock, "c.service"), ["x", "y"]);
    assert_eq!(names(sock, "c.service"), ["x", "y"]);
    // Two may have one name.
    put(sock, "c.service", "x", fd3, 3).unwrap();
    assert_eq!(names(sock, "c.service"), ["x", "y", "x"]);
    // DEL one name, then the key.
    del(sock, "c.service", Some("x"));
    assert_eq!(names(sock, "c.service"), ["y"]);
    del(sock, "c.service", None);
    assert!(names(sock, "c.service").is_empty());
    // What comes back is the open file that was stored.
    let (a, mut b) = UnixStream::pair().unwrap();
    put(sock, "c.service#sockets", "s", a.as_fd(), 1).unwrap();
    let ino = File::from(OwnedFd::from(a)).metadata().unwrap().ino();
    let back = File::from(get(sock, "c.service#sockets").pop().unwrap().1);
    assert_eq!(back.metadata().unwrap().ino(), ino);
    b.write_all(b"still open").unwrap();
}

fn the_same_descriptor(sock: &Path) {
    let f = null();
    put(sock, "same.service", "x", f.as_fd(), 1).unwrap();
    put(sock, "same.service", "x", f.as_fd(), 1).unwrap();
    assert_eq!(names(sock, "same.service"), ["x"]);
    // One socket can be a service's stdin and stdout.
    put(sock, "same.service#stdio", "stdin", f.as_fd(), 3).unwrap();
    put(sock, "same.service#stdio", "stdout", f.as_fd(), 3).unwrap();
    assert_eq!(names(sock, "same.service#stdio"), ["stdin", "stdout"]);
}

/// Each is done once it is answered, and also when the sender is gone at once.
fn nobody_waits(sock: &Path) {
    let f = null();
    let done = |s: OwnedFd| {
        assert!(answered(&s, Duration::from_secs(5)));
        assert_eq!(answer_now(&s).unwrap(), b"OK");
    };
    done(put_now(sock, "now.service", "x", f.as_fd(), 2).unwrap());
    assert_eq!(names(sock, "now.service"), ["x"]);
    done(del_now(sock, "now.service").unwrap());
    done(put_now(sock, "now.service", "y", f.as_fd(), 2).unwrap());
    assert_eq!(names(sock, "now.service"), ["y"]);
    drop(del_now(sock, "now.service").unwrap());
    let t = Instant::now();
    while !names(sock, "now.service").is_empty() {
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}

fn wrong_requests(sock: &Path) {
    let f = null();
    let fd = Some(f.as_fd());
    for bad in ["NOPE\0w.service", "PUT\0w.service", "GET", "DEL"] {
        refused(&ask(sock, bad, fd));
    }
    assert_eq!(ask(sock, "PUT\0w.service\0x\x001", None), "ERR no fd");
    refused(&ask(sock, "PUT\0w.service\0x\x000", fd));
    assert!(names(sock, "w.service").is_empty());
}

/// journald stores one per stdout stream and never removes it.
fn hung_up_descriptors(sock: &Path) {
    let (a, b) = UnixStream::pair().unwrap();
    put(sock, "hup.service", "stored", a.as_fd(), 1).unwrap();
    drop(b);
    put(sock, "hup.service", "new", null().as_fd(), 1).unwrap();
    assert_eq!(names(sock, "hup.service"), ["new"]);
    // Held sockets and stdio stay: a stdin may be at its end already.
    let (c, d) = UnixStream::pair().unwrap();
    for key in ["hup.service#stdio", "hup.service#sockets"] {
        put(sock, key, "n", c.as_fd(), 3).unwrap();
    }
    drop(d);
    for key in ["hup.service#stdio", "hup.service#sockets"] {
        assert_eq!(names(sock, key), ["n"], "{key}");
    }
}

fn a_silent_client(sock: &Path) {
    let silent = seqpacket();
    net::connect(&silent, &net::SocketAddrUnix::new(sock).unwrap()).unwrap();
    served(sock, "silent.service");
}

/// journald alone may store 4224.
fn many_descriptors(sock: &Path) {
    for _ in 0..1500 {
        put(sock, "many.service", "n", null().as_fd(), 4224).unwrap();
    }
    let s = request(sock, "GET\0many.service", None);
    let n = std::iter::repeat_with(|| recv(s.as_raw_fd()).unwrap().0)
        .take_while(|m| m.starts_with(b"FD\0"))
        .count();
    assert_eq!(n, 1500);
}

/// A connection whose last close() waits (SO_LINGER, more data than the peer,
/// which doesn't read, has room for), and that peer; dropping it ends the wait.
fn lingering() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    sockopt::set_socket_recv_buffer_size(&listener, 4096).unwrap();
    let mut a = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    sockopt::set_socket_linger(&a, Some(Duration::from_secs(60))).unwrap();
    a.set_nonblocking(true).unwrap();
    while a.write(&[0; 65536]).is_ok() {}
    (a, peer)
}

fn seqpacket() -> OwnedFd {
    net::socket_with(
        net::AddressFamily::UNIX,
        net::SocketType::SEQPACKET,
        net::SocketFlags::CLOEXEC,
        None,
    )
    .unwrap()
}

/// A request sent without waiting for the answer.
fn request(sock: &Path, msg: &str, fd: Option<OwnedFd>) -> OwnedFd {
    let s = seqpacket();
    net::connect(&s, &net::SocketAddrUnix::new(sock).unwrap()).unwrap();
    send(&s, msg.as_bytes(), fd.as_ref().map(|f| f.as_fd())).unwrap();
    s
}

fn answered(s: &impl AsFd, within: Duration) -> bool {
    let mut p = [PollFd::new(s, PollFlags::IN)];
    let t = Timespec {
        tv_sec: within.as_secs() as i64,
        tv_nsec: within.subsec_nanos().into(),
    };
    poll(&mut p, Some(&t)).unwrap() > 0
}

fn at_once<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let r = f();
    let took = t.elapsed();
    assert!(took < Duration::from_secs(4), "{what}: {took:?}");
    r
}

/// `key` is served, and at once.
fn served(sock: &Path, key: &str) {
    at_once(key, || {
        let (a, _b) = UnixStream::pair().unwrap();
        put(sock, key, "n", a.as_fd(), 100).unwrap();
        assert!(get(sock, key).iter().any(|(n, _)| n == "n"), "{key}");
        del(sock, key, Some("n"));
        assert!(!get(sock, key).iter().any(|(n, _)| n == "n"), "{key}");
    });
}

fn a_close_that_waits_holds_up_nobody(sock: &Path) {
    // Removed by name (FDSTOREREMOVE=1): del() waits, no longer than its
    // limit, and the unit's own key is served meanwhile.
    let (a, a_peer) = lingering();
    put(sock, "close.service", "a", a.as_fd(), 2).unwrap();
    drop(a);
    let t = Instant::now();
    del(sock, "close.service", Some("a"));
    let took = t.elapsed();
    assert!(took > Duration::from_secs(4), "close() waited: {took:?}");
    assert!(took < Duration::from_secs(20), "{took:?}");
    served(sock, "close-other.service");
    served(sock, "close.service");

    // Refused, the store holding the last copy.
    let (b, b_peer) = lingering();
    let refused = request(sock, "PUT\0close.service\0b\x000", Some(b.into()));
    assert!(!answered(&refused, Duration::from_millis(500)));
    served(sock, "close-other.service");
    served(sock, "close.service");
    drop(b_peer);
    assert!(answered(&refused, Duration::from_secs(10)));

    // The whole key (a stop).
    let (c, c_peer) = lingering();
    put(sock, "close.service", "c", c.as_fd(), 2).unwrap();
    drop(c);
    let stopped = request(sock, "DEL\0close.service", None);
    assert!(!answered(&stopped, Duration::from_millis(500)));
    served(sock, "close-other.service");
    served(sock, "close.service");
    drop((a_peer, c_peer));
    assert!(answered(&stopped, Duration::from_secs(10)));
}

/// A unit can't add waiting requests to the store without end.
fn a_key_with_too_many_waiting_requests_is_turned_away(sock: &Path) {
    let kept = std::fs::File::open("/dev/null").unwrap();
    put(sock, "busy.service", "kept", kept.as_fd(), 100).unwrap();
    let mut peers = Vec::new();
    for i in 0..MANY {
        let (a, peer) = lingering();
        put(sock, "busy.service", &format!("l{i}"), a.as_fd(), 100).unwrap();
        peers.push(peer);
    }
    let waiting: Vec<OwnedFd> = (0..MANY)
        .map(|i| request(sock, &format!("DEL\0busy.service\0l{i}"), None))
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    let turned_away = waiting
        .iter()
        .filter(|s| answered(s, Duration::ZERO))
        .count();
    let waiting_now = MANY - turned_away;
    assert!(
        waiting_now <= 32,
        "{waiting_now} requests under way for the key"
    );

    // Turned away at once: a FDSTORE=1, and the unit's next start.
    at_once("put", || {
        refused(&put(sock, "busy.service", "n", kept.as_fd(), 100).unwrap_err());
    });
    at_once("get", || assert!(get(sock, "busy.service").is_empty()));
    served(sock, "busy-other.service");
    served(sock, "busy.service#sockets");

    // A stop still empties the key.
    let stopped = request(sock, "DEL\0busy.service", None);
    std::thread::sleep(Duration::from_millis(500));
    drop(peers);
    assert!(answered(&stopped, Duration::from_secs(20)));
    for s in &waiting {
        assert!(answered(s, Duration::from_secs(20)));
    }
    assert!(get(sock, "busy.service").is_empty());
    served(sock, "busy.service");
}
