//! initconvert-fdstore: holds file descriptors for services (systemd's
//! FDSTORE=1 and the listening sockets of socket-activated services), so
//! they survive a restart of the service and of the service manager.
//!
//! Standalone: reads no configuration and no unit files. The client says
//! how many fds a key may hold. Only root may use it, or, when it isn't
//! started as root, the user that runs it.

use std::os::fd::RawFd;
use std::path::PathBuf;
use std::process::exit;

mod store;
mod user;

/// Who the store runs as when it is started as root (sysusers.conf).
const USER: &str = "uinitconverter-fdstore";

const USAGE: &str = "\
usage: initconvert-fdstore [--socket PATH] [--ready-fd N] [--user NAME]

  --socket PATH   where to listen (default /run/uinitconverter/fdstore)
  --ready-fd N    write a newline to fd N once listening (s6 readiness)
  --user NAME     started as root: the user to run as once the socket is
                  bound (default uinitconverter-fdstore, if it exists)
";

/// Every stored fd is one of ours: journald's streams alone can be more than
/// the usual soft limit (1024; its FileDescriptorStoreMax= is 4224).
fn raise_fd_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let maximum = getrlimit(Resource::Nofile).maximum;
    let _ = setrlimit(
        Resource::Nofile,
        Rlimit {
            current: maximum,
            maximum,
        },
    );
}

fn die(msg: &str) -> ! {
    eprintln!("initconvert-fdstore: {msg}");
    exit(1)
}

fn main() {
    let mut socket = PathBuf::from("/run/uinitconverter/fdstore");
    let mut ready_fd: Option<RawFd> = None;
    let mut name = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .unwrap_or_else(|| die(&format!("{a} needs a value")))
        };
        match a.as_str() {
            "--socket" => socket = PathBuf::from(val()),
            "--user" => name = Some(val()),
            "--ready-fd" => {
                ready_fd = Some(
                    val()
                        .parse()
                        .unwrap_or_else(|_| die("--ready-fd needs a number")),
                )
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            o => die(&format!("unknown option {o}")),
        }
    }
    raise_fd_limit();
    let user = user::target(name.as_deref(), USER).unwrap_or_else(|e| die(&e));
    let st = store::Store::run_as(user);
    if let Err(e) = st.serve(&socket, |key| store::key_limit(key).unwrap_or(0)) {
        die(&e);
    }
    if let Some(fd) = ready_fd {
        unsafe {
            libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(fd);
        }
    }
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::store::{self, Store};
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::path::Path;

    fn connect(path: &Path) -> OwnedFd {
        use rustix::net;
        let fd = net::socket_with(
            net::AddressFamily::UNIX,
            net::SocketType::SEQPACKET,
            net::SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        net::connect(&fd, &net::SocketAddrUnix::new(path).unwrap()).unwrap();
        fd
    }

    fn request(path: &Path, msg: &str, fd: Option<BorrowedFd<'_>>) -> Vec<Vec<u8>> {
        let s = connect(path);
        store::send(&s, msg.as_bytes(), fd).unwrap();
        let mut out = Vec::new();
        loop {
            let mut buf = [0u8; 256];
            let n = rustix::io::read(&s, &mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            let data = buf[..n].to_vec();
            let more = data.starts_with(b"FD\0");
            out.push(data);
            if !more {
                break;
            }
        }
        out
    }

    #[test]
    fn the_socket_is_private_and_a_silent_client_doesnt_stop_the_store() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-silent-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default().serve(&sock, |_| 0).unwrap();
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let silent = connect(&sock);
        let start = std::time::Instant::now();
        assert_eq!(request(&sock, "GET\0nothing.service", None), [b"END"]);
        let waited = start.elapsed();
        assert!(waited < std::time::Duration::from_secs(5), "{waited:?}");
        drop(silent);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A connection whose last close() waits (SO_LINGER, more data than the
    /// peer, which doesn't read, has room for), as a service can store one,
    /// and that peer; dropping it ends the wait.
    fn lingering() -> (std::net::TcpStream, std::net::TcpStream) {
        use rustix::net::sockopt;
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        sockopt::set_socket_recv_buffer_size(&listener, 4096).unwrap();
        let mut a = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (peer, _) = listener.accept().unwrap();
        sockopt::set_socket_linger(&a, Some(std::time::Duration::from_secs(60))).unwrap();
        a.set_nonblocking(true).unwrap();
        while a.write(&[0; 65536]).is_ok() {}
        (a, peer)
    }

    /// A request sent without waiting for the answer.
    fn start(sock: &Path, msg: &str, fd: Option<OwnedFd>) -> OwnedFd {
        let s = connect(sock);
        store::send(&s, msg.as_bytes(), fd.as_ref().map(|f| f.as_fd())).unwrap();
        s
    }

    fn answered(s: &OwnedFd, seconds: i64) -> bool {
        use rustix::event::{poll, PollFd, PollFlags, Timespec};
        let mut p = [PollFd::new(s, PollFlags::IN)];
        let t = Timespec {
            tv_sec: seconds,
            tv_nsec: 500_000_000,
        };
        poll(&mut p, Some(&t)).unwrap() > 0
    }

    /// `key` is served, and at once.
    fn served(sock: &Path, key: &str) {
        let begun = std::time::Instant::now();
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let has = || request(sock, &format!("GET\0{key}"), None).contains(&b"FD\0n".to_vec());
        let put = format!("PUT\0{key}\0n\0100");
        assert_eq!(request(sock, &put, Some(a.as_fd()))[0], b"OK");
        assert!(has(), "{key}");
        assert_eq!(request(sock, &format!("DEL\0{key}\0n"), None)[0], b"OK");
        assert!(!has(), "{key}");
        // The close() that waits takes 60 s; a busy machine takes its time too.
        let took = begun.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{key}: {took:?}");
    }

    #[test]
    fn a_close_that_waits_holds_up_nobody() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-close-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default().serve(&sock, |_| 0).unwrap();
        let (a, a_peer) = lingering();
        let (b, b_peer) = lingering();
        let (c, c_peer) = lingering();
        for (name, fd) in [("a", a), ("c", c)] {
            let put = format!("PUT\0x.service\0{name}\0100");
            assert_eq!(request(&sock, &put, Some(fd.as_fd()))[0], b"OK");
        }
        // Removed by name, refused, and the whole key.
        for (what, fd) in [
            ("DEL\0x.service\0a", None),
            ("PUT\0x.service\0b\x000", Some(b.into())),
            ("DEL\0x.service", None),
        ] {
            let s = start(&sock, what, fd);
            assert!(!answered(&s, 0), "{what:?}: this close() waits");
            served(&sock, "other.service");
            served(&sock, "x.service");
        }
        drop((a_peer, b_peer, c_peer));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_with_too_many_waiting_requests_is_turned_away() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-busy-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default().serve(&sock, |_| 0).unwrap();
        let mut peers = Vec::new();
        for i in 0..40 {
            let (a, peer) = lingering();
            let put = format!("PUT\0x.service\0l{i}\0100");
            assert_eq!(request(&sock, &put, Some(a.as_fd()))[0], b"OK");
            peers.push(peer);
        }
        let waiting: Vec<OwnedFd> = (0..40)
            .map(|i| start(&sock, &format!("DEL\0x.service\0l{i}"), None))
            .collect();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let begun = std::time::Instant::now();
        for r in [
            "GET\0x.service",
            "PUT\0x.service\0n\0100",
            "DEL\0x.service\0n",
        ] {
            assert_eq!(request(&sock, r, None), [b"ERR fd store busy"], "{r:?}");
        }
        assert!(begun.elapsed() < std::time::Duration::from_secs(5));
        served(&sock, "other.service");
        // A stop still empties the key.
        let stopped = start(&sock, "DEL\0x.service", None);
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(peers);
        assert!(answered(&stopped, 20));
        assert!(waiting.iter().all(|s| answered(s, 20)));
        assert_eq!(request(&sock, "GET\0x.service", None), [b"END"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_get_respects_client_max() {
        let dir =
            std::env::temp_dir().join(format!("uinitconverter-fdstore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default()
            .serve(&sock, |k| store::key_limit(k).unwrap_or(0))
            .unwrap();
        let file = std::fs::File::open("/dev/null").unwrap();
        let fd = Some(file.as_fd());

        // A unit's key without <max>: the store knows no unit files, so 0.
        assert_eq!(
            request(&sock, "PUT\0a.service\0x", fd)[0],
            b"ERR fd store full"
        );
        // With <max> from the client.
        assert_eq!(request(&sock, "PUT\0a.service\0x\x001", fd)[0], b"OK");
        // The same open file again is stored once (systemd's same_fd()).
        assert_eq!(request(&sock, "PUT\0a.service\0x\x001", fd)[0], b"OK");
        let other = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(
            request(&sock, "PUT\0a.service\0y\x001", Some(other.as_fd()))[0],
            b"ERR fd store full"
        );
        // Held sockets have their own limit.
        assert_eq!(request(&sock, "PUT\0a.service#sockets\0s", fd)[0], b"OK");

        let got = request(&sock, "GET\0a.service", None);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], b"FD\0x");
        assert_eq!(got[1], b"END");
        assert_eq!(request(&sock, "DEL\0a.service", None)[0], b"OK");
        assert_eq!(request(&sock, "GET\0a.service", None)[0], b"END");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hung_up_fds_go() {
        let dir =
            std::env::temp_dir().join(format!("uinitconverter-fdstore-hup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default()
            .serve(&sock, |k| store::key_limit(k).unwrap_or(0))
            .unwrap();
        // A journald stream whose other end is closed: dropped, as systemd
        // drops FDSTORE= fds on POLLHUP, so the key has room again.
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(
            request(&sock, "PUT\0j.service\0stored\x001", Some(a.as_fd()))[0],
            b"OK"
        );
        drop(b);
        let file = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(
            request(&sock, "PUT\0j.service\0stored\x001", Some(file.as_fd()))[0],
            b"OK"
        );
        assert_eq!(request(&sock, "GET\0j.service", None).len(), 2);
        // Held sockets and stdio ("#" keys) stay.
        let (c, d) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(
            request(&sock, "PUT\0j.service#stdio\0stdin", Some(c.as_fd()))[0],
            b"OK"
        );
        drop(d);
        assert_eq!(request(&sock, "GET\0j.service#stdio", None).len(), 2);
        // One socket as both stdin and stdout keeps both names.
        let (e, _f) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(
            request(&sock, "PUT\0k.service#stdio\0stdin", Some(e.as_fd()))[0],
            b"OK"
        );
        assert_eq!(
            request(&sock, "PUT\0k.service#stdio\0stdout", Some(e.as_fd()))[0],
            b"OK"
        );
        assert_eq!(request(&sock, "GET\0k.service#stdio", None).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
