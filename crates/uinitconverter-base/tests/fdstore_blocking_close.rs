//! A service chooses what it stores with FDSTORE=1, and close() may wait on
//! it for as long as the service likes: that may hold up the service's own
//! unit, within limits, and nobody else's.
//!
//! A test binary of its own: a fork in another test would hold a copy of the
//! descriptors, and the store's close() would not be the last one, which waits.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{self, sockopt};
use uinitconverter_base::fdstore::{del, get, put, recv, send, Store};

/// More requests than the store lets wait for one key.
const MANY: usize = 40;

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "uinitconverter-fdstore-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

fn answered(s: &OwnedFd, within: Duration) -> bool {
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
    assert!(took < Duration::from_secs(1), "{what}: {took:?}");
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

#[test]
fn a_close_that_waits_holds_up_nobody() {
    let dir = test_dir("close");
    let sock = dir.join("s");
    Store::default().serve(&sock, |_| 0).unwrap();

    // Removed by name (FDSTOREREMOVE=1): del() waits, no longer than its
    // limit, and the unit's own key is served meanwhile.
    let (a, a_peer) = lingering();
    put(&sock, "x.service", "a", a.as_fd(), 2).unwrap();
    drop(a);
    let t = Instant::now();
    del(&sock, "x.service", Some("a"));
    let took = t.elapsed();
    assert!(took > Duration::from_secs(4), "close() waited: {took:?}");
    assert!(took < Duration::from_secs(20), "{took:?}");
    served(&sock, "other.service");
    served(&sock, "x.service");

    // Refused, the store holding the last copy.
    let (b, b_peer) = lingering();
    let refused = request(&sock, "PUT\0x.service\0b\x000", Some(b.into()));
    assert!(!answered(&refused, Duration::from_millis(500)));
    served(&sock, "other.service");
    served(&sock, "x.service");
    drop(b_peer);
    assert!(answered(&refused, Duration::from_secs(10)));

    // The whole key (a stop).
    let (c, c_peer) = lingering();
    put(&sock, "x.service", "c", c.as_fd(), 2).unwrap();
    drop(c);
    let stopped = request(&sock, "DEL\0x.service", None);
    assert!(!answered(&stopped, Duration::from_millis(500)));
    served(&sock, "other.service");
    served(&sock, "x.service");
    drop((a_peer, c_peer));
    assert!(answered(&stopped, Duration::from_secs(10)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit can't add waiting requests to the store without end.
#[test]
fn a_key_with_too_many_waiting_requests_is_turned_away() {
    let dir = test_dir("busy");
    let sock = dir.join("s");
    Store::default().serve(&sock, |_| 0).unwrap();
    let kept = std::fs::File::open("/dev/null").unwrap();
    put(&sock, "x.service", "kept", kept.as_fd(), 100).unwrap();
    let mut peers = Vec::new();
    for i in 0..MANY {
        let (a, peer) = lingering();
        put(&sock, "x.service", &format!("l{i}"), a.as_fd(), 100).unwrap();
        peers.push(peer);
    }
    let waiting: Vec<OwnedFd> = (0..MANY)
        .map(|i| request(&sock, &format!("DEL\0x.service\0l{i}"), None))
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    let turned_away = waiting
        .iter()
        .filter(|s| answered(s, Duration::ZERO))
        .count();
    assert_eq!(MANY - turned_away, 16, "requests under way for the key");

    // Turned away at once: a FDSTORE=1, and the unit's next start.
    at_once("put", || {
        assert_eq!(
            put(&sock, "x.service", "n", kept.as_fd(), 100).unwrap_err(),
            "ERR fd store busy"
        );
    });
    at_once("get", || assert!(get(&sock, "x.service").is_empty()));
    served(&sock, "other.service");
    served(&sock, "x.service#sockets");

    // A stop still empties the key.
    let stopped = request(&sock, "DEL\0x.service", None);
    std::thread::sleep(Duration::from_millis(500));
    drop(peers);
    assert!(answered(&stopped, Duration::from_secs(20)));
    for s in &waiting {
        assert!(answered(s, Duration::from_secs(20)));
    }
    assert!(get(&sock, "x.service").is_empty());
    served(&sock, "x.service");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store that never answers: a start, a stop and the notify helper go on.
/// And put() asks before it hands over the descriptor.
#[test]
fn a_client_doesnt_wait_for_ever() {
    let dir = test_dir("silent-store");
    let sock = dir.join("s");
    let l = seqpacket();
    net::bind(&l, &net::SocketAddrUnix::new(&sock).unwrap()).unwrap();
    net::listen(&l, 8).unwrap();
    let null = std::fs::File::open("/dev/null").unwrap();
    std::thread::scope(|s| {
        let t = Instant::now();
        let calls = [
            s.spawn(|| assert!(put(&sock, "x.service", "n", null.as_fd(), 1).is_err())),
            s.spawn(|| assert!(get(&sock, "x.service").is_empty())),
            s.spawn(|| del(&sock, "x.service", None)),
        ];
        for c in calls {
            c.join().unwrap();
        }
        let took = t.elapsed();
        assert!(took < Duration::from_secs(20), "{took:?}");
    });
    for _ in 0..3 {
        let conn = net::accept(&l).unwrap();
        let (data, fds, _) = recv(conn.as_raw_fd()).unwrap();
        assert!(fds.is_empty(), "{}", String::from_utf8_lossy(&data));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit without FileDescriptorStoreMax= can't reach the store with its
/// descriptors: there is none here, and the answer is still the store's.
#[test]
fn nothing_is_sent_when_nothing_may_be_stored() {
    let (a, _b) = UnixStream::pair().unwrap();
    let nowhere = std::env::temp_dir().join(format!("no-fdstore-{}", std::process::id()));
    assert_eq!(
        put(&nowhere, "a.service", "x", a.as_fd(), 0).unwrap_err(),
        "ERR fd store full"
    );
    assert_eq!(
        put(&nowhere, "a.service", "x", a.as_fd(), 1).unwrap_err(),
        "fd store not reachable"
    );
}
