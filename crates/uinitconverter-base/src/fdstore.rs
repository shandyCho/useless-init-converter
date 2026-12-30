//! The client side of the file descriptor store (systemd's FDSTORE=1 /
//! FileDescriptorStoreMax=), so descriptors survive service restarts. Also
//! keeps a service's listening sockets open across restarts (key
//! "<unit>#sockets").
//!
//! The server is a program of its own, run by the s6 service
//! uinitconverter-fdstore: the standalone initconvert-fdstore, or any other
//! that keeps to docs/fdstore-protocol.md. The protocol is defined there, and
//! tests/fdstore_server.rs checks a server against it. In short, over
//! SOCK_SEQPACKET at RUN_DIR/fdstore, one fd per message (SCM_RIGHTS):
//!   PUT\0<key>\0<name>\0<max>  +fd   -> "OK" | "ERR <msg>"
//!   GET\0<key>                -> "FD\0<name>" +fd ... then "END"
//!   DEL\0<key>[\0<name>]      -> "OK"
//!
//! What a service stores can keep the store from answering for its key (a
//! close() or poll() that blocks), for as long as the service likes. So no
//! client waits longer than ANSWER_MAX at a step, a start not beyond its time
//! limit (put_until(), get_until()) and initconvertd not in a call at all
//! (put_now(), del_now()). A removal that found no room in the store's queue is
//! left as a file, RUN_DIR/fdstore-drop/<key> (owe_del()).

use std::io::{self, ErrorKind, IoSlice, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{self, sockopt};

pub fn send(sock: impl AsFd, data: &[u8], fd: Option<BorrowedFd<'_>>) -> std::io::Result<()> {
    let fds;
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = net::SendAncillaryBuffer::new(&mut space);
    if let Some(fd) = fd {
        fds = [fd];
        let pushed = control.push(net::SendAncillaryMessage::ScmRights(&fds));
        debug_assert!(pushed, "the buffer is sized for one fd");
    }
    net::sendmsg(
        sock,
        &[IoSlice::new(data)],
        &mut control,
        net::SendFlags::NOSIGNAL,
    )?;
    Ok(())
}

/// Receive one message; returns (data, fds, sender credentials). The
/// credentials are only present if the socket has SO_PASSCRED set.
///
/// On libc, not rustix: the kernel reports pid 0 for a sender it has no pid
/// for (sent before SO_PASSCRED was set, or from outside our PID namespace),
/// and rustix's UCred holds a non-zero Pid, so reading that through rustix
/// would be undefined behaviour. The notify socket is world-writable, so any
/// local process could cause it.
pub fn recv(sock: RawFd) -> std::io::Result<(Vec<u8>, Vec<OwnedFd>, Option<libc::ucred>)> {
    recv_max(sock, 8192)
}

/// `recv` with a receive buffer of `cap` bytes; a longer datagram is cut.
pub fn recv_max(
    sock: RawFd,
    cap: usize,
) -> std::io::Result<(Vec<u8>, Vec<OwnedFd>, Option<libc::ucred>)> {
    // Room for the most descriptors a message has (253), and the
    // credentials: what doesn't fit is closed by recvmsg() itself.
    let (data, fds, cred, _) = recv_msg(sock, cap, &mut [0; 160], 0)?;
    Ok((data, fds, cred))
}

/// The next message as `recv` would get it, but it stays in the queue, and
/// its descriptors with it: only whether it has any.
pub fn peek(sock: RawFd) -> std::io::Result<(Vec<u8>, bool, Option<libc::ucred>)> {
    // Room for the credentials only (CMSG_SPACE of a ucred: 32 bytes).
    let (data, _, cred, cut) = recv_msg(sock, 8192, &mut [0; 4], libc::MSG_PEEK)?;
    Ok((data, cut, cred))
}

type Received = (Vec<u8>, Vec<OwnedFd>, Option<libc::ucred>, bool);

/// `control`: room for the control messages, in u64s: aligned for cmsghdr,
/// as a byte array is not. The bool: some had none.
fn recv_msg(
    sock: RawFd,
    cap: usize,
    control: &mut [u64],
    flags: libc::c_int,
) -> std::io::Result<Received> {
    unsafe {
        let mut buf = vec![0u8; cap];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = std::mem::size_of_val(control) as _;
        let n = libc::recvmsg(sock, &mut msg, flags | libc::MSG_CMSG_CLOEXEC);
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        buf.truncate(n as usize);
        let mut fds = Vec::new();
        let mut cred = None;
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(c) as *const RawFd;
                let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize)
                    / std::mem::size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                }
            } else if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_CREDENTIALS
            {
                cred = Some(std::ptr::read_unaligned(
                    libc::CMSG_DATA(c) as *const libc::ucred
                ));
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
        Ok((buf, fds, cred, msg.msg_flags & libc::MSG_CTRUNC != 0))
    }
}

fn seqpacket_socket(flags: net::SocketFlags) -> rustix::io::Result<OwnedFd> {
    net::socket_with(
        net::AddressFamily::UNIX,
        net::SocketType::SEQPACKET,
        net::SocketFlags::CLOEXEC | flags,
        None,
    )
}

/// How long a client waits for the store, at each step. It answers at once,
/// unless what a service stored makes it wait: that must not hold up a start
/// (and with it s6-rc's lock) or a stop.
const ANSWER_MAX: Duration = Duration::from_secs(5);

fn connect_with(path: &Path, fd: OwnedFd) -> io::Result<OwnedFd> {
    if path.as_os_str().len() >= 100 {
        return Err(ErrorKind::InvalidInput.into());
    }
    net::connect(&fd, &net::SocketAddrUnix::new(path)?)?;
    Ok(fd)
}

/// Waits while the store's queue is full, at most until `until`.
fn connect(path: &Path, until: Option<Instant>) -> io::Result<OwnedFd> {
    let fd = seqpacket_socket(net::SocketFlags::empty())?;
    give_up_at(&fd, until)?;
    connect_with(path, fd)
}

/// Never waits: WouldBlock when the store's queue is full.
fn connect_now(path: &Path) -> io::Result<OwnedFd> {
    connect_with(path, seqpacket_socket(net::SocketFlags::NONBLOCK)?)
}

/// The next call on `sock` waits for ANSWER_MAX at most, and not beyond
/// `until`; then it is WouldBlock.
fn give_up_at(sock: &OwnedFd, until: Option<Instant>) -> io::Result<()> {
    let left = until.map_or(ANSWER_MAX, |until| {
        until
            .saturating_duration_since(Instant::now())
            // Zero would be no limit.
            .clamp(Duration::from_millis(1), ANSWER_MAX)
    });
    for kind in [sockopt::Timeout::Recv, sockopt::Timeout::Send] {
        sockopt::set_socket_timeout(sock, kind, Some(left))?;
    }
    Ok(())
}

/// One message of the store's answer, until `until`.
fn answer(sock: &OwnedFd, until: Option<Instant>) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    loop {
        give_up_at(sock, until)?;
        match recv(sock.as_raw_fd()) {
            // With a socket timeout, also a SIGCONT ends the call (signal(7)).
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            r => return r.map(|(data, fds, _)| (data, fds)),
        }
    }
}

/// The answer to a request of put_now() or del_now(); WouldBlock: none yet.
pub fn answer_now(sock: &OwnedFd) -> io::Result<Vec<u8>> {
    recv(sock.as_raw_fd()).map(|(data, _, _)| data)
}

/// The file that says a removal of `key` is owed.
fn owed(path: &Path, key: &str) -> PathBuf {
    owed_dir(path).join(&*crate::util::path_component(key))
}

fn owed_dir(path: &Path) -> PathBuf {
    let mut d = path.as_os_str().to_owned();
    d.push("-drop");
    d.into()
}

/// Client: del_now() of `key` found no room in the store's queue. What the
/// store holds under it goes before anything else is asked for the key, by
/// whichever process asks, and otherwise with send_owed_dels().
pub fn owe_del(path: &Path, key: &str) -> io::Result<()> {
    std::fs::create_dir_all(owed_dir(path))?;
    std::fs::write(owed(path, key), "")
}

/// Send the removal owed for `key`, if there is one, on a connection from
/// `conn`. Connected before the file is taken: who finds it gone then has its
/// own request behind this one, and a client that ends while it waits for
/// room leaves the file.
fn send_owed(
    path: &Path,
    key: &str,
    conn: impl FnOnce() -> io::Result<OwnedFd>,
) -> io::Result<Option<OwnedFd>> {
    let file = owed(path, key);
    if !file.exists() {
        return Ok(None);
    }
    let s = conn()?;
    if std::fs::remove_file(&file).is_err() {
        return Ok(None);
    }
    send(&s, del_msg(key, None).as_bytes(), None)?;
    Ok(Some(s))
}

/// Client: del_now() for the removal owed for `key`; None: none is.
pub fn send_owed_del(path: &Path, key: &str) -> io::Result<Option<OwnedFd>> {
    send_owed(path, key, || connect_now(path))
}

/// Client: send the removals still owed, as far as the store has room for them.
pub fn send_owed_dels(path: &Path) {
    for e in std::fs::read_dir(owed_dir(path)).into_iter().flatten() {
        let Ok(e) = e else { return };
        let key = e.file_name().to_string_lossy().into_owned();
        match send_owed_del(path, &key) {
            // No store: what it held went with it.
            Err(why)
                if matches!(
                    why.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                let _ = std::fs::remove_file(e.path());
            }
            Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn settle(path: &Path, key: &str, until: Option<Instant>) -> io::Result<()> {
    if let Some(s) = send_owed(path, key, || connect(path, until))? {
        answer(&s, until)?;
    }
    Ok(())
}

fn put_request(key: &str, name: &str, max: usize) -> Result<String, String> {
    // NUL separates the fields.
    if key.contains('\0') || name.contains('\0') {
        return Err("invalid fd store key or name".into());
    }
    Ok(format!("PUT\0{key}\0{name}\0{max}"))
}

/// What the store's answer to a PUT says.
pub fn put_answer(reply: &[u8]) -> Result<(), String> {
    if reply == b"OK" {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(reply).into_owned())
    }
}

/// Client: store one fd; `max` is how many the key may hold.
pub fn put(
    path: &Path,
    key: &str,
    name: &str,
    fd: BorrowedFd<'_>,
    max: usize,
) -> Result<(), String> {
    put_until(path, key, name, fd, max, None)
}

/// put(), but it gives up waiting at `until`: the store may still take the fd
/// if it was sent by then.
pub fn put_until(
    path: &Path,
    key: &str,
    name: &str,
    fd: BorrowedFd<'_>,
    max: usize,
    until: Option<Instant>,
) -> Result<(), String> {
    let msg = put_request(key, name, max)?;
    // Nothing may be stored (a unit without FileDescriptorStoreMax=): the
    // store's own answer, without handing it a descriptor to refuse.
    if max == 0 {
        return Err("ERR fd store full".into());
    }
    settle(path, key, until).map_err(why)?;
    // Without the descriptor first: once it is sent, the store has to close
    // it, also for a key whose close() calls wait already, and if we are
    // killed meanwhile (the notify helper, when its service ends) that one is
    // the last.
    match put_msg(path, &msg, None, until) {
        Err(e) if e == "ERR no fd" => put_msg(path, &msg, fd, until),
        r => r,
    }
}

fn put_msg<'a>(
    path: &Path,
    msg: &str,
    fd: impl Into<Option<BorrowedFd<'a>>>,
    until: Option<Instant>,
) -> Result<(), String> {
    let s = connect(path, until).map_err(why)?;
    send(&s, msg.as_bytes(), fd.into()).map_err(why)?;
    put_answer(&answer(&s, until).map_err(why)?.0)
}

/// Why a request came to nothing.
pub fn why(e: io::Error) -> String {
    match e.kind() {
        ErrorKind::WouldBlock => "the fd store does not answer".into(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => "fd store not reachable".into(),
        _ => format!("fd store: {e}"),
    }
}

/// Client: fetch every fd stored under `key` (the store keeps its copies).
pub fn get(path: &Path, key: &str) -> Vec<(String, OwnedFd)> {
    get_until(path, key, None).unwrap_or_default()
}

/// get(), but Err if the whole answer isn't there at `until`.
pub fn get_until(
    path: &Path,
    key: &str,
    until: Option<Instant>,
) -> Result<Vec<(String, OwnedFd)>, String> {
    let mut out = Vec::new();
    let mut ask = || -> io::Result<()> {
        settle(path, key, until)?;
        let s = connect(path, until)?;
        send(&s, format!("GET\0{key}").as_bytes(), None)?;
        loop {
            let (data, mut fds) = answer(&s, until)?;
            if data == b"END" || data.is_empty() {
                return Ok(());
            }
            if let (Some(name), Some(fd)) = (data.strip_prefix(b"FD\0"), fds.pop()) {
                out.push((String::from_utf8_lossy(name).into_owned(), fd));
            }
        }
    };
    match ask() {
        Err(e) if e.kind() == ErrorKind::WouldBlock => Err(why(e)),
        // No store: nothing is stored.
        _ => Ok(out),
    }
}

/// How many listening sockets a unit's "#sockets" key may hold.
pub const SOCKETS_MAX: usize = 1024;

fn del_msg(key: &str, name: Option<&str>) -> String {
    match name {
        Some(n) => format!("DEL\0{key}\0{n}"),
        None => format!("DEL\0{key}"),
    }
}

/// Client: drop what is stored under `key`, or only `name`. Returns once it is
/// closed, but after ANSWER_MAX in any case; the store goes on closing then.
pub fn del(path: &Path, key: &str, name: Option<&str>) {
    del_until(path, key, name, None);
}

/// del(), but it gives up waiting at `until`.
pub fn del_until(path: &Path, key: &str, name: Option<&str>, until: Option<Instant>) {
    if let Ok(s) = connect(path, until) {
        let _ = send(&s, del_msg(key, name).as_bytes(), None);
        let _ = answer(&s, until);
    }
}

/// Client: ask for the removal of `key` without waiting. It is done also if
/// the connection, which the answer comes on, is closed before; a request sent
/// after the answer finds the key empty.
/// WouldBlock: the store's queue is full, so nothing was asked.
pub fn del_now(path: &Path, key: &str) -> io::Result<OwnedFd> {
    let s = connect_now(path)?;
    send(&s, del_msg(key, None).as_bytes(), None)?;
    Ok(s)
}

/// Client: store one fd without waiting, as del_now(). A removal owed for the
/// key is the caller's to send first (send_owed_del()).
pub fn put_now(
    path: &Path,
    key: &str,
    name: &str,
    fd: BorrowedFd<'_>,
    max: usize,
) -> io::Result<OwnedFd> {
    put_by(path, key, name, |s, msg| send(s, msg, Some(fd)), max)
}

/// put_now() of an fd that another process has: `send` has it sent over the
/// connection, with the request.
pub fn put_by(
    path: &Path,
    key: &str,
    name: &str,
    send: impl FnOnce(BorrowedFd<'_>, &[u8]) -> io::Result<()>,
    max: usize,
) -> io::Result<OwnedFd> {
    let msg = put_request(key, name, max).map_err(io::Error::other)?;
    let s = connect_now(path)?;
    send(s.as_fd(), msg.as_bytes())?;
    Ok(s)
}

/// Start the program `bin` as a store on a socket of its own and ask it for
/// each request once: whether it can be the store, for `initconvert init`.
/// (tests/fdstore_server.rs checks the whole protocol.)
pub fn try_server(bin: &Path) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("uinitconverter-try-{}", std::process::id()));
    // Not one that another user made first.
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let sock = dir.join("s");
    let tried = Command::new(bin)
        .arg("--socket")
        .arg(&sock)
        .args(["--ready-fd", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())
        .and_then(|mut server| {
            let r = try_requests(server.stdout.take().unwrap(), &sock);
            let _ = server.kill();
            let _ = server.wait();
            r
        });
    let _ = std::fs::remove_dir_all(&dir);
    tried
}

fn try_requests(mut ready: ChildStdout, sock: &Path) -> Result<(), String> {
    let mut p = [PollFd::new(&ready, PollFlags::IN)];
    let limit = Timespec {
        tv_sec: ANSWER_MAX.as_secs() as i64,
        tv_nsec: 0,
    };
    let mut byte = [0];
    if !matches!(poll(&mut p, Some(&limit)), Ok(1))
        || ready.read(&mut byte).ok() != Some(1)
        || byte != *b"\n"
    {
        return Err("it doesn't say that it is ready".into());
    }
    let null = std::fs::File::open("/dev/null").map_err(|e| e.to_string())?;
    let key = "try.service";
    put(sock, key, "n", null.as_fd(), 1).map_err(|e| format!("PUT: {e}"))?;
    if !matches!(&get(sock, key)[..], [(name, _)] if name == "n") {
        return Err("GET doesn't give back what was stored".into());
    }
    del(sock, key, None);
    if !get(sock, key).is_empty() {
        return Err("DEL leaves what was stored".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_store;

    /// A store that is stuck until the sender is dropped, as in a close() that
    /// blocks. "a.service" has a stored fd.
    fn stuck_store(name: &str) -> (PathBuf, PathBuf, std::sync::mpsc::Sender<()>) {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        let (go, stop) = std::sync::mpsc::channel();
        let (is_stuck, stuck) = std::sync::mpsc::channel();
        fake_store::serve(&sock, move || {
            let _ = is_stuck.send(());
            let _ = stop.recv();
        });
        let f = std::fs::File::open("/dev/null").unwrap();
        put(&sock, "a.service", "old", f.as_fd(), 9).unwrap();
        drop(del_now(&sock, "stuck").unwrap());
        // Taken from the queue, which has the room of one more until then.
        stuck.recv().unwrap();
        (dir, sock, go)
    }

    fn names(sock: &Path, key: &str) -> Vec<String> {
        get(sock, key).into_iter().map(|(n, _)| n).collect()
    }

    fn soon() -> Option<Instant> {
        Some(Instant::now() + Duration::from_millis(100))
    }

    #[test]
    fn given_up_requests_are_done_in_order() {
        let (dir, sock, go) = stuck_store("order");
        let f = std::fs::File::open("/dev/null").unwrap();
        let t = Instant::now();
        drop(del_now(&sock, "a.service").unwrap());
        assert!(get_until(&sock, "a.service", soon()).is_err());
        assert_eq!(
            put_until(&sock, "a.service", "new", f.as_fd(), 9, soon()).unwrap_err(),
            "the fd store does not answer"
        );
        del_until(&sock, "b.service", None, soon());
        let waited = t.elapsed();
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        // put_until() gave up before it sent its fd; this one is sent.
        drop(put_now(&sock, "a.service", "newer", f.as_fd(), 9).unwrap());
        drop(go);
        // The removal took the old one, not what came after it.
        assert_eq!(names(&sock, "a.service"), ["newer"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removal_without_room_is_owed() {
        let (dir, sock, go) = stuck_store("owed");
        let f = std::fs::File::open("/dev/null").unwrap();
        let full = |e: io::Error| assert_eq!(e.kind(), ErrorKind::WouldBlock);
        let sent = (0..1000)
            .take_while(|_| del_now(&sock, "other.service").is_ok())
            .count();
        assert!(sent < 1000);
        full(del_now(&sock, "a.service").unwrap_err());
        full(put_now(&sock, "a.service", "x", f.as_fd(), 9).unwrap_err());
        owe_del(&sock, "a.service").unwrap();
        // Tried in vain, by the daemon and by a start: still owed.
        send_owed_dels(&sock);
        full(send_owed_del(&sock, "a.service").unwrap_err());
        assert!(get_until(&sock, "a.service", soon()).is_err());
        assert!(owed(&sock, "a.service").exists());
        drop(go);
        // The next run doesn't get what the stopped one had stored, and the
        // removal is done once: what it stores itself stays.
        assert!(names(&sock, "a.service").is_empty());
        put(&sock, "a.service", "new", f.as_fd(), 9).unwrap();
        send_owed_dels(&sock);
        assert_eq!(names(&sock, "a.service"), ["new"]);
        // Nobody asks for the key: the daemon's turn.
        owe_del(&sock, "a.service").unwrap();
        send_owed_dels(&sock);
        assert!(!owed(&sock, "a.service").exists());
        assert!(names(&sock, "a.service").is_empty());
        // Without a store nothing is owed.
        let gone = dir.join("gone");
        owe_del(&gone, "a.service").unwrap();
        send_owed_dels(&gone);
        assert!(!owed(&gone, "a.service").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Close `peer` and wait until `a` sees the hang-up. Another test's fork
    /// (others start processes) holds a copy of `peer` until
    /// its exec, and the hang-up comes only then.
    fn close_peer(a: &impl AsFd, peer: std::os::unix::net::UnixStream) {
        drop(peer);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let mut p = [PollFd::new(a, PollFlags::empty())];
            let t = Timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            };
            if matches!(poll(&mut p, Some(&t)), Ok(n) if n > 0)
                && p[0].revents().contains(PollFlags::HUP)
            {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "no hang-up");
        }
    }

    #[test]
    fn a_passed_fd_arrives_usable_and_cloexec() {
        use std::io::{Read, Write};
        use std::os::unix::net::{UnixDatagram, UnixStream};
        let (a, b) = UnixDatagram::pair().unwrap();
        let (mut payload, other) = UnixStream::pair().unwrap();
        send(&a, b"hello", Some(other.as_fd())).unwrap();
        drop(other);
        let (data, mut fds, cred) = recv(b.as_raw_fd()).unwrap();
        assert_eq!(data, b"hello");
        assert_eq!(fds.len(), 1);
        assert!(cred.is_none(), "no credentials without SO_PASSCRED");
        let got = fds.pop().unwrap();
        let flags = unsafe { libc::fcntl(got.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        let mut got = std::fs::File::from(got);
        got.write_all(b"x").unwrap();
        let mut one = [0u8; 1];
        payload.read_exact(&mut one).unwrap();
        assert_eq!(&one, b"x");
        // No fd: just the data.
        send(&a, b"plain", None).unwrap();
        let (data, fds, _) = recv(b.as_raw_fd()).unwrap();
        assert_eq!((data.as_slice(), fds.len()), (&b"plain"[..], 0));
    }

    #[test]
    fn sending_to_a_closed_peer_is_an_error() {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        close_peer(&a, b);
        let e = send(&a, b"x", None).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_long_message_is_cut_to_the_buffer() {
        let (a, b) = std::os::unix::net::UnixDatagram::pair().unwrap();
        send(&a, b"0123456789", None).unwrap();
        let (data, _, _) = recv_max(b.as_raw_fd(), 4).unwrap();
        assert_eq!(data, b"0123");
    }

    /// The kernel reports pid 0 for a sender it has no pid for: here a
    /// datagram sent before the receiver set SO_PASSCRED. This is why recv()
    /// stays on libc: rustix's UCred holds a non-zero Pid, so reading this
    /// through it would be undefined behaviour, and the notify socket is
    /// world-writable. Also for a sender outside the receiver's PID namespace.
    #[test]
    fn credentials_with_pid_zero_are_read() {
        use std::os::unix::net::UnixDatagram;
        let (a, b) = UnixDatagram::pair().unwrap();
        a.send(b"early").unwrap();
        let on: libc::c_int = 1;
        let r = unsafe {
            libc::setsockopt(
                b.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                &on as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as u32,
            )
        };
        assert_eq!(r, 0);
        a.send(b"late").unwrap();
        let (data, _, cred) = recv(b.as_raw_fd()).unwrap();
        assert_eq!(data, b"early");
        assert_eq!(cred.unwrap().pid, 0);
        let (data, _, cred) = recv(b.as_raw_fd()).unwrap();
        assert_eq!(data, b"late");
        assert_eq!(cred.unwrap().pid, std::process::id() as i32);
    }
}
