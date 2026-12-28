//! What the fd store's client does when there is no store that answers.

use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::net;
use uinitconverter_base::fdstore::{del, get, put, recv, try_server};

/// A store that never answers: a start, a stop and the notify helper go on.
/// And put() asks before it hands over the descriptor.
#[test]
fn a_client_doesnt_wait_for_ever() {
    let dir = std::env::temp_dir().join(format!("uinitconverter-silent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("s");
    let (unix, kind) = (net::AddressFamily::UNIX, net::SocketType::SEQPACKET);
    let l = net::socket_with(unix, kind, net::SocketFlags::CLOEXEC, None).unwrap();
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

/// What `initconvert init` says of a program that is no store, or none at all.
#[test]
fn not_every_program_is_a_store() {
    let tried = |bin: &str| try_server(bin.as_ref()).unwrap_err();
    assert_eq!(tried("/bin/true"), "it doesn't say that it is ready");
    assert!(tried("/nonexistent/store").contains("No such file"));
    // Ready, but nobody listens: `echo` prints its arguments.
    assert_eq!(tried("/bin/echo"), "it doesn't say that it is ready");
}
