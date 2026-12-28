//! File descriptor store (systemd's FDSTORE=1 / FileDescriptorStoreMax=),
//! so descriptors survive service restarts. Also keeps a service's
//! listening sockets open across restarts (key "<unit>#sockets").
//!
//! Served by the standalone initconvert-fdstore, its own s6 service, so the
//! descriptors also survive a restart of initconvertd; the daemon serves it
//! (Store, in a process that ends with it) when that service is not running.
//!
//! Protocol: SOCK_SEQPACKET at RUN_DIR/fdstore, one fd per message (SCM_RIGHTS).
//!   PUT\0<key>\0<name>\0<max>  +fd   -> "OK" | "ERR <msg>"
//!     <max>: how many fds the key may hold (FileDescriptorStoreMax=); the
//!     client sends it so the server needs no unit files. Without it the
//!     server falls back to its own limit for the key.
//!   GET\0<key>                -> "FD\0<name>" +fd ... then "END"
//!   DEL\0<key>[\0<name>]      -> "OK"
//!   Any of them -> "ERR fd store busy" when too many requests for the key
//!   are waiting (REQUESTS_MAX), but not a PUT that carries its fd (a client
//!   asks without it first: "ERR no fd" means go on) nor a DEL of the key.
//!
//! What a service stores can keep the store from answering for its key (a
//! close() or poll() that blocks), for as long as the service likes; a store
//! from before each request had its thread (still running until the next boot
//! after an upgrade) then answers nobody. A removal that was sent is done
//! also when its sender has given up waiting, and it takes the descriptors out
//! before it closes them. What is asked for after its answer comes after it.
//! So no client waits longer than ANSWER_MAX at a step, a start not beyond its
//! time limit (put_until(), get_until()) and initconvertd not in a call at all
//! (put_now(), del_now()). A removal that found no room in the store's queue is
//! left as a file, RUN_DIR/fdstore-drop/<key> (owe_del()).

use std::collections::HashMap;
use std::io::{self, ErrorKind, IoSlice};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
    unsafe {
        let mut buf = vec![0u8; cap];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        // u64s: aligned for cmsghdr, as a byte array is not.
        let mut cbuf = [0u64; 128];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = std::mem::size_of_val(&cbuf) as _;
        let n = libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC);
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
        Ok((buf, fds, cred))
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

/// A PUT request, and the form a store from before <max> was added takes
/// (still running until the next boot after an upgrade): it answers
/// BAD_REQUEST to the first and reads the limit from the unit file itself.
fn put_msgs(key: &str, name: &str, max: usize) -> Result<[String; 2], String> {
    // NUL separates the fields: "x\0<n>" as a name would turn the second
    // form into a request with the client's own <max>.
    if key.contains('\0') || name.contains('\0') {
        return Err("invalid fd store key or name".into());
    }
    Ok([
        format!("PUT\0{key}\0{name}\0{max}"),
        format!("PUT\0{key}\0{name}"),
    ])
}

const BAD_REQUEST: &str = "ERR bad request";

fn put_answer(reply: &[u8]) -> Result<(), String> {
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
    let [msg, old] = put_msgs(key, name, max)?;
    // Nothing may be stored (a unit without FileDescriptorStoreMax=): the
    // store's own answer, without handing it a descriptor to refuse.
    if max == 0 {
        return Err("ERR fd store full".into());
    }
    settle(path, key, until).map_err(why)?;
    let ask = |fd: Option<BorrowedFd<'_>>| match put_msg(path, &msg, fd, until) {
        Err(e) if e == BAD_REQUEST => put_msg(path, &old, fd, until),
        r => r,
    };
    // Without the descriptor first: once it is sent, the store has to close
    // it, also for a key whose close() calls wait already, and if we are
    // killed meanwhile (the notify helper, when its service ends) that one is
    // the last.
    match ask(None) {
        Err(e) if e == "ERR no fd" => ask(Some(fd)),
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

/// The limit for keys that are not a unit's FDSTORE=: held sockets
/// ("<unit>#sockets") and a transient unit's stdio ("<unit>#stdio").
pub fn key_limit(key: &str) -> Option<usize> {
    if key.ends_with("#sockets") {
        Some(SOCKETS_MAX)
    } else if key.ends_with("#stdio") {
        Some(3)
    } else {
        None
    }
}

/// How many listening sockets a unit's "#sockets" key may hold.
pub const SOCKETS_MAX: usize = 1024;

/// Whether there is a store at `path`: also one that is too busy to take
/// another request now, which must not lose what it holds to a second one.
pub fn is_served(path: &Path) -> bool {
    match connect_now(path) {
        Ok(_) => true,
        Err(e) => e.kind() == ErrorKind::WouldBlock,
    }
}

/// FileDescriptorStoreMax= of the unit a key belongs to; held sockets (key
/// "<unit>#sockets") are not limited by it.
pub fn limit(cfg: &crate::config::Config, key: &str) -> usize {
    if let Some(n) = key_limit(key) {
        return n;
    }
    crate::loader::Loader::new(cfg)
        .load(key)
        .get("Service", "FileDescriptorStoreMax")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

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
/// key is the caller's to send first (send_owed_del()). `old`: in the form for
/// an older store, once put_answered() asked for it.
pub fn put_now(
    path: &Path,
    key: &str,
    name: &str,
    fd: BorrowedFd<'_>,
    max: usize,
    old: bool,
) -> io::Result<OwnedFd> {
    put_by(path, key, name, |s, msg| send(s, msg, Some(fd)), max, old)
}

/// put_now() of an fd that another process has: `send` has it sent over the
/// connection, with the request.
pub fn put_by(
    path: &Path,
    key: &str,
    name: &str,
    send: impl FnOnce(BorrowedFd<'_>, &[u8]) -> io::Result<()>,
    max: usize,
    old: bool,
) -> io::Result<OwnedFd> {
    let msgs = put_msgs(key, name, max).map_err(io::Error::other)?;
    let s = connect_now(path)?;
    send(s.as_fd(), msgs[usize::from(old)].as_bytes())?;
    Ok(s)
}

/// What the store's answer to put_now() says; None: send it again with `old`.
pub fn put_answered(reply: &[u8]) -> Option<Result<(), String>> {
    Some(put_answer(reply)).filter(|r| !matches!(r, Err(e) if e == BAD_REQUEST))
}

/// Drop stored fds whose other end hung up, as systemd does with FDSTORE=
/// fds (POLLHUP/POLLERR): journald stores one per stdout stream and never
/// removes it, so the key would grow until the store runs out of fds.
/// Held sockets and stdio ("#" keys) stay: a stdin pipe may be at EOF
/// before its service takes it. They move to `gone`, for the caller to
/// close once the key is unlocked. Files stay too: a FUSE server is asked for
/// an answer to poll(), and to fstat(), and could keep the store waiting.
fn prune_hung_up(key: &str, list: &mut Vec<(String, OwnedFd)>, gone: &mut Vec<(String, OwnedFd)>) {
    if key.contains('#') {
        return;
    }
    gone.extend(list.extract_if(.., |(_, fd)| {
        if !is_kernels(fd) {
            return false;
        }
        let mut p = [PollFd::new(fd, PollFlags::empty())];
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let ready = matches!(poll(&mut p, Some(&now)), Ok(n) if n > 0);
        ready
            && p[0]
                .revents()
                .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
    }));
}

/// Whether the kernel itself answers for a descriptor: a socket, a pipe and
/// the like. The link's text says so without asking the file; a file's is a
/// path.
fn is_kernels(fd: &OwnedFd) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .is_ok_and(|name| name.is_relative())
}

/// Both fds refer to the same open file description (systemd's same_fd():
/// kcmp(), or the inode and flags without it).
fn same_file(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> bool {
    // rustix has no kcmp().
    const KCMP_FILE: libc::c_int = 0;
    let pid = unsafe { libc::getpid() };
    let r = unsafe {
        libc::syscall(
            libc::SYS_kcmp,
            pid,
            pid,
            KCMP_FILE,
            a.as_raw_fd(),
            b.as_raw_fd(),
        )
    };
    if r >= 0 {
        return r == 0;
    }
    same_inode_and_flags(a, b)
}

fn same_inode_and_flags(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> bool {
    let stat = |fd| rustix::fs::fstat(fd).ok().map(|st| (st.st_dev, st.st_ino));
    let flags = |fd| rustix::fs::fcntl_getfl(fd).ok();
    stat(a).is_some() && stat(a) == stat(b) && flags(a) == flags(b)
}

/// Under SELinux only peers in the store's own domain may use it. Its
/// clients are the service manager's own processes (initconvertd and the
/// runner, init_t on the s6 boot), and it holds every service's
/// descriptors; root alone is not enough, as the policy lets many confined
/// root daemons connect to init_t's sockets. Keep in step with
/// standalone/uinitconverter-fdstore/src/store.rs (no shared code).
fn same_domain(fd: RawFd, own: Option<&str>) -> bool {
    let Some(own) = own else { return true };
    peer_label(fd).as_deref() == Some(own)
}

/// Our SELinux context; None without SELinux (no selinuxfs).
fn own_label() -> Option<String> {
    if !Path::new("/sys/fs/selinux/enforce").exists() {
        return None;
    }
    let s = std::fs::read_to_string("/proc/self/attr/current").ok()?;
    let s = s.trim_end_matches(['\0', '\n']).to_string();
    (!s.is_empty()).then_some(s)
}

/// The peer's SELinux context (SO_PEERSEC).
fn peer_label(fd: RawFd) -> Option<String> {
    let mut buf = [0u8; 4096];
    let mut len = buf.len() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERSEC,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    } < 0
    {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[..len as usize])
        .trim_end_matches('\0')
        .to_string();
    (!s.is_empty()).then_some(s)
}

/// The peer's uid (SO_PEERCRED); None if the lookup fails. On libc for the
/// same reason as recv(): a peer outside our PID namespace has pid 0.
fn peer_uid(fd: BorrowedFd<'_>) -> Option<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as u32;
    let r = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    // A failed lookup leaves the zeroed ucred, which would read as root.
    (r == 0).then_some(cred.uid)
}

/// How many requests for one key may be under way. One takes microseconds,
/// unless a descriptor of the key makes it wait.
const REQUESTS_MAX: usize = 16;

/// The descriptors of one key.
type Held = Arc<Mutex<Vec<(String, OwnedFd)>>>;

#[derive(Default)]
struct Inner {
    held: HashMap<String, Held>,
    /// One token per key, with a clone for each request under way.
    busy: HashMap<String, Arc<()>>,
}

/// The serving side. A service chooses what it stores, and with it how long
/// close() and poll() take: a FUSE file's wait for its server, which may be
/// the service's own and never answer; a socket's close() for SO_LINGER. So
/// each request has a thread, `inner` is never locked over a call that can
/// wait, a descriptor is closed with its key unlocked, and a key whose
/// requests pile up gets no more threads: a service holds up only itself.
/// Keep in step with standalone/uinitconverter-fdstore/src/store.rs (no shared code).
#[derive(Clone, Default)]
pub struct Store {
    inner: Arc<Mutex<Inner>>,
}

impl Store {
    /// Serve requests, each in its own thread. `limit(key)` returns the maximum
    /// number of fds for a key (FileDescriptorStoreMax=); 0 rejects. Returns the
    /// listening socket: once that is shut down, there is no store for a client.
    pub fn serve(
        &self,
        path: &Path,
        limit: impl Fn(&str) -> usize + Send + Sync + 'static,
    ) -> Result<Arc<OwnedFd>, String> {
        self.serve_as(path, limit, true)
    }

    /// One request after the other, as a store from before each had its thread:
    /// for the tests of what its clients do when it doesn't answer at all.
    #[doc(hidden)]
    pub fn serve_in_turn(
        &self,
        path: &Path,
        limit: impl Fn(&str) -> usize + Send + 'static,
    ) -> Result<Arc<OwnedFd>, String> {
        let limit = Mutex::new(limit);
        self.serve_as(path, move |key| (limit.lock().unwrap())(key), false)
    }

    fn serve_as(
        &self,
        path: &Path,
        limit: impl Fn(&str) -> usize + Send + Sync + 'static,
        threads: bool,
    ) -> Result<Arc<OwnedFd>, String> {
        let p = path.display().to_string();
        if path.as_os_str().len() >= 100 {
            return Err(format!("{p}: path too long"));
        }
        let _ = std::fs::remove_file(path);
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let addr = net::SocketAddrUnix::new(path).map_err(|e| format!("{p}: {e}"))?;
        let lfd = seqpacket_socket(net::SocketFlags::empty()).map_err(|e| e.to_string())?;
        let lfd = Arc::new(lfd);
        net::bind(&lfd, &addr)
            .and_then(|()| net::listen(&lfd, 64))
            .map_err(|e| format!("{p}: {e}"))?;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        let me = rustix::process::geteuid().as_raw();
        let own = own_label();
        let store = self.clone();
        let limit = Arc::new(limit);
        let listener = lfd.clone();
        std::thread::spawn(move || loop {
            let Ok(conn) = net::accept_with(&lfd, net::SocketFlags::CLOEXEC) else {
                // EMFILE and the like stay until something is freed: don't spin.
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            };
            // Only root (or the daemon's own user, in tests) may use the store.
            if !matches!(peer_uid(conn.as_fd()), Some(uid) if uid == 0 || uid == me) {
                continue;
            }
            if !same_domain(conn.as_raw_fd(), own.as_deref()) {
                continue;
            }
            // A client that connects and then neither sends nor reads must not
            // keep its thread.
            for kind in [sockopt::Timeout::Recv, sockopt::Timeout::Send] {
                let _ = sockopt::set_socket_timeout(
                    &conn,
                    kind,
                    Some(std::time::Duration::from_secs(2)),
                );
            }
            if !threads {
                store.handle(&conn, &*limit);
                continue;
            }
            // Received by the thread: a descriptor never becomes this
            // thread's to close, also when there is no thread to be had (as
            // with EMFILE above, wait for one).
            let conn = Arc::new(conn);
            loop {
                let (store, conn, limit) = (store.clone(), conn.clone(), limit.clone());
                let serve = move || store.handle(&conn, &*limit);
                if std::thread::Builder::new().spawn(serve).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        Ok(listener)
    }

    fn handle(&self, conn: &OwnedFd, limit: &dyn Fn(&str) -> usize) {
        let Ok((data, fds, _)) = recv(conn.as_raw_fd()) else {
            return;
        };
        let parts: Vec<String> = data
            .split(|&b| b == 0)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        let busy = self.enter(&parts, !fds.is_empty());
        let answer = if busy.is_some() {
            self.answer(conn, &parts, fds, limit)
        } else {
            b"ERR fd store busy"
        };
        // Before the answer: the client's next request doesn't count this one.
        drop(busy);
        let _ = send(conn, answer, None);
    }

    /// The token that counts a request for its key until it is dropped; None
    /// to turn the request away, as REQUESTS_MAX are under way. Never one
    /// with a descriptor, which would have to be closed all the same: a client
    /// sends that only after a request without it got through. Nor a stop's
    /// DEL of the whole key: it takes the descriptors out for good, and a
    /// busy key gets no new ones.
    fn enter(&self, parts: &[String], has_fd: bool) -> Option<Arc<()>> {
        let key = parts.get(1).cloned().unwrap_or_default();
        let whole_key = parts[0] == "DEL" && parts.len() == 2;
        let mut inner = self.inner.lock().unwrap();
        inner.busy.retain(|_, t| Arc::strong_count(t) > 1);
        let token = inner.busy.entry(key).or_default();
        // One of the count is the map's own.
        (has_fd || whole_key || Arc::strong_count(token) <= REQUESTS_MAX).then(|| token.clone())
    }

    fn held(&self, key: &str) -> Option<Held> {
        self.inner.lock().unwrap().held.get(key).cloned()
    }

    /// Do what a request asks and return the last message of the answer. All
    /// that it closes is closed on return: after a stop's DEL the unit's
    /// sockets can be bound again. `gone` is declared before `list`, so it is
    /// dropped (closed) after the key is unlocked.
    fn answer(
        &self,
        conn: &OwnedFd,
        parts: &[String],
        mut fds: Vec<OwnedFd>,
        limit: &dyn Fn(&str) -> usize,
    ) -> &'static [u8] {
        match parts.first().map(String::as_str) {
            Some("PUT") if parts.len() == 3 || parts.len() == 4 => {
                let Some(fd) = fds.pop() else {
                    return b"ERR no fd";
                };
                let max = match parts.get(3).and_then(|m| m.parse().ok()) {
                    Some(m) => m,
                    None => limit(&parts[1]),
                };
                let held = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.held.entry(parts[1].clone()).or_default().clone()
                };
                let mut gone = Vec::new();
                let mut list = held.lock().unwrap();
                prune_hung_up(&parts[1], &mut list, &mut gone);
                // As systemd's service_add_fd_store(): the same open file
                // passed again is stored once. Not for "#stdio": one socket can
                // be both stdin and stdout (sd-bus unixexec: systemd-run --pipe),
                // and each name must get its fd. Keep in step with
                // standalone/uinitconverter-fdstore/src/store.rs (no shared code).
                if !parts[1].ends_with("#stdio")
                    && list.iter().any(|(_, f)| same_file(f.as_fd(), fd.as_fd()))
                {
                    return b"OK";
                }
                if list.len() >= max {
                    return b"ERR fd store full";
                }
                list.push((parts[2].clone(), fd));
                b"OK"
            }
            Some("GET") if parts.len() == 2 => {
                if let Some(held) = self.held(&parts[1]) {
                    let mut gone = Vec::new();
                    let mut list = held.lock().unwrap();
                    prune_hung_up(&parts[1], &mut list, &mut gone);
                    for (n, fd) in list.iter() {
                        let _ = send(conn, format!("FD\0{n}").as_bytes(), Some(fd.as_fd()));
                    }
                }
                b"END"
            }
            Some("DEL") if parts.len() >= 2 => {
                let name = parts.get(2);
                let held = match name {
                    Some(_) => self.held(&parts[1]),
                    None => self.inner.lock().unwrap().held.remove(&parts[1]),
                };
                if let Some(held) = held {
                    let mut gone = Vec::new();
                    let mut list = held.lock().unwrap();
                    gone.extend(list.extract_if(.., |(n, _)| name.is_none_or(|name| n == name)));
                }
                b"OK"
            }
            _ => b"ERR bad request",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(path: &Path) -> io::Result<OwnedFd> {
        super::connect(path, None)
    }

    fn put_msg<'a>(
        path: &Path,
        msg: &str,
        fd: impl Into<Option<BorrowedFd<'a>>>,
    ) -> Result<(), String> {
        super::put_msg(path, msg, fd, None)
    }

    /// The protocol both servers speak (this Store, which initconvertd runs
    /// when the fd store service is down, and standalone/uinitconverter-fdstore,
    /// which may share no code with the core): one set of cases through the
    /// core's own client, run against each. A change on either side that
    /// breaks the other fails here.
    fn conformance(sock: &Path, server: &str) {
        let files: Vec<std::fs::File> = (0..3)
            .map(|_| std::fs::File::open("/dev/null").unwrap())
            .collect();
        let (fd, fd2, fd3) = (files[0].as_fd(), files[1].as_fd(), files[2].as_fd());
        let names =
            |key: &str| -> Vec<String> { get(sock, key).into_iter().map(|(n, _)| n).collect() };
        // PUT with the client's <max>; the same open file twice is stored once.
        put(sock, "c.service", "x", fd, 2).unwrap_or_else(|e| panic!("{server}: {e}"));
        put(sock, "c.service", "y", fd2, 2).unwrap();
        put(sock, "c.service", "x", fd, 2).unwrap();
        assert_eq!(
            put(sock, "c.service", "z", fd3, 2).unwrap_err(),
            "ERR fd store full",
            "{server}"
        );
        // GET: every fd in the order stored, then END.
        assert_eq!(names("c.service"), ["x", "y"], "{server}");
        assert!(names("nothing.service").is_empty(), "{server}");
        // "#stdio": the same open file under two names is kept twice.
        put(sock, "c.service#stdio", "stdin", fd, 2).unwrap();
        put(sock, "c.service#stdio", "stdout", fd, 2).unwrap();
        assert_eq!(names("c.service#stdio"), ["stdin", "stdout"], "{server}");
        // DEL one name, then the key.
        del(sock, "c.service", Some("x"));
        assert_eq!(names("c.service"), ["y"], "{server}");
        del(sock, "c.service", None);
        assert!(names("c.service").is_empty(), "{server}");
        // Without waiting: each done once it is answered, and also when the
        // sender is gone at once.
        let done = |sock: OwnedFd| {
            let mut p = [PollFd::new(&sock, PollFlags::IN)];
            poll(&mut p, None).unwrap();
            assert_eq!(answer_now(&sock).unwrap(), b"OK", "{server}");
        };
        done(put_now(sock, "c.service", "x", fd, 2, false).unwrap());
        assert_eq!(names("c.service"), ["x"], "{server}");
        done(del_now(sock, "c.service").unwrap());
        done(put_now(sock, "c.service", "y", fd, 2, false).unwrap());
        assert_eq!(names("c.service"), ["y"], "{server}");
        drop(del_now(sock, "c.service").unwrap());
        let t = Instant::now();
        while !names("c.service").is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5), "{server}");
        }
        done(put_now(sock, "c.service", "y", fd, 2, false).unwrap());
        owe_del(sock, "c.service").unwrap();
        assert!(names("c.service").is_empty(), "{server}");
        // Errors.
        assert_eq!(
            put_msg(sock, "NOPE\0c.service", fd).unwrap_err(),
            "ERR bad request",
            "{server}"
        );
        let s = connect(sock).unwrap();
        send(&s, b"PUT\0c.service\0x\01", None).unwrap();
        let (reply, _, _) = recv(s.as_raw_fd()).unwrap();
        assert_eq!(reply, b"ERR no fd", "{server}");
        // Without <max>: "#sockets" has the protocol's fixed limit on both.
        assert_eq!(
            put_msg(sock, "PUT\0c.service#sockets\0l", fd),
            Ok(()),
            "{server}"
        );
    }

    #[test]
    fn protocol_conformance_core_store() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-conf-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        // As initconvertd serves it, the unit's FileDescriptorStoreMax= being 1.
        Store::default()
            .serve(&sock, |k| key_limit(k).unwrap_or(1))
            .unwrap();
        conformance(&sock, "the core's Store");
        // Without <max> a plain key gets this server's own limit.
        let f = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(put_msg(&sock, "PUT\0old.service\0x", f.as_fd()), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The standalone initconvert-fdstore, if it is built (tests/sandbox.sh
    /// builds it; UINITCONVERTER_FDSTORE_BIN= names another one). The core
    /// works without it, so a missing binary skips, with a note.
    #[test]
    fn protocol_conformance_standalone_store() {
        let bin = std::env::var_os("UINITCONVERTER_FDSTORE_BIN")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let top = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../standalone/uinitconverter-fdstore/target");
                ["debug", "release"]
                    .iter()
                    .map(|b| top.join(b).join("initconvert-fdstore"))
                    .find(|p| p.exists())
            });
        let Some(bin) = bin else {
            eprintln!("skipped: no standalone initconvert-fdstore built (cargo build --manifest-path standalone/uinitconverter-fdstore/Cargo.toml)");
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("uinitconverter-fdstore-sa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("s");
        // Killed however the test ends (a failed assertion panics), and with
        // no stdio of ours: a leftover child holding the test's output pipe
        // would keep `cargo test` waiting.
        struct Server(std::process::Child);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _server = Server(
            std::process::Command::new(&bin)
                .arg("--socket")
                .arg(&sock)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap_or_else(|e| panic!("{}: {e}", bin.display())),
        );
        let t = std::time::Instant::now();
        while !is_served(&sock) {
            assert!(
                t.elapsed().as_secs() < 5,
                "{} did not listen",
                bin.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        conformance(&sock, "the standalone store");
        // Without <max> it reads no unit file: a plain key is refused.
        let f = std::fs::File::open("/dev/null").unwrap();
        assert_eq!(
            put_msg(&sock, "PUT\0old.service\0x", f.as_fd()).unwrap_err(),
            "ERR fd store full"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_get_del() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-base-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        // The server's own limit: 1 for "old.service", as a store that reads
        // unit files would; nothing for other keys.
        Store::default()
            .serve(&sock, |k| if k == "old.service" { 1 } else { 0 })
            .unwrap();
        let files: Vec<std::fs::File> = (0..3)
            .map(|_| std::fs::File::open("/dev/null").unwrap())
            .collect();
        let (fd, fd2, fd3) = (files[0].as_fd(), files[1].as_fd(), files[2].as_fd());

        // The client's <max> wins over the server's limit.
        put(&sock, "a.service", "x", fd, 2).unwrap();
        put(&sock, "a.service", "y", fd2, 2).unwrap();
        // The same open file again is stored once (systemd's same_fd()).
        put(&sock, "a.service", "x", fd, 2).unwrap();
        assert_eq!(
            put(&sock, "a.service", "z", fd3, 2).unwrap_err(),
            "ERR fd store full"
        );
        // Without <max> the server's limit applies.
        assert_eq!(put_msg(&sock, "PUT\0old.service\0x", fd), Ok(()));
        assert_eq!(
            put_msg(&sock, "PUT\0old.service\0y", fd2).unwrap_err(),
            "ERR fd store full"
        );

        let names: Vec<String> = get(&sock, "a.service")
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["x", "y"]);
        del(&sock, "a.service", Some("x"));
        assert_eq!(get(&sock, "a.service").len(), 1);
        del(&sock, "a.service", None);
        assert!(get(&sock, "a.service").is_empty());
        // A NUL in the name would add a field (and the client's own <max>).
        assert!(put(&sock, "a.service", "x\099", fd, 1).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A store whose thread is stuck until the sender is dropped, as in a
    /// close() that blocks: here it waits for the limit of the key "stuck".
    /// "a.service" has a stored fd.
    fn stuck_store(name: &str) -> (PathBuf, PathBuf, std::sync::mpsc::Sender<()>) {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        let (go, stop) = std::sync::mpsc::channel();
        let (is_stuck, stuck) = std::sync::mpsc::channel();
        Store::default()
            .serve_in_turn(&sock, move |_| {
                let _ = is_stuck.send(());
                let _ = stop.recv();
                0
            })
            .unwrap();
        let f = std::fs::File::open("/dev/null").unwrap();
        put(&sock, "a.service", "old", f.as_fd(), 9).unwrap();
        drop(put_now(&sock, "stuck", "x", f.as_fd(), 9, true).unwrap());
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
        drop(put_now(&sock, "a.service", "newer", f.as_fd(), 9, false).unwrap());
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
        full(put_now(&sock, "a.service", "x", f.as_fd(), 9, false).unwrap_err());
        // Not taken for a store that is gone.
        assert!(is_served(&sock));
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
    /// (the conformance tests start processes) holds a copy of `peer` until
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
    fn hung_up_fds_go() {
        let dir =
            std::env::temp_dir().join(format!("uinitconverter-fdstore-hup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default().serve(&sock, |_| 0).unwrap();
        // A journald stream: once its other end is closed the stored fd
        // hangs up and goes, so the key has room again.
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        put(&sock, "j.service", "stored", a.as_fd(), 1).unwrap();
        close_peer(&a, b);
        let f = std::fs::File::open("/dev/null").unwrap();
        put(&sock, "j.service", "stored", f.as_fd(), 1).unwrap();
        assert_eq!(get(&sock, "j.service").len(), 1);
        // Held sockets and stdio ("#" keys) stay.
        let (c, d) = std::os::unix::net::UnixStream::pair().unwrap();
        put(&sock, "j.service#stdio", "stdin", c.as_fd(), 3).unwrap();
        drop(d);
        assert_eq!(get(&sock, "j.service#stdio").len(), 1);
        // One socket as both stdin and stdout keeps both names.
        let (e, _f) = std::os::unix::net::UnixStream::pair().unwrap();
        put(&sock, "k.service#stdio", "stdin", e.as_fd(), 3).unwrap();
        put(&sock, "k.service#stdio", "stdout", e.as_fd(), 3).unwrap();
        assert_eq!(get(&sock, "k.service#stdio").len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn connecting_fails_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-conn-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_served(&dir.join("nothing")));
        let long = dir.join("x".repeat(120));
        assert!(!is_served(&long));
        assert!(Store::default().serve(&long, |_| 0).is_err());
        // Bound, but a directory is in the way of the socket.
        let blocked = dir.join("sub");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(Store::default().serve(&blocked, |_| 0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_socket_is_private_and_a_silent_client_doesnt_stop_the_store() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-silent-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        Store::default().serve(&sock, |_| 0).unwrap();
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let silent = connect(&sock).unwrap();
        let start = std::time::Instant::now();
        assert!(get(&sock, "nothing.service").is_empty());
        let waited = start.elapsed();
        assert!(waited < std::time::Duration::from_secs(5), "{waited:?}");
        drop(silent);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// same_file()'s fallback, for kernels without kcmp().
    #[test]
    fn same_inode_and_flags_as_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-fdstore-same-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (one, two) = (dir.join("one"), dir.join("two"));
        std::fs::write(&one, "").unwrap();
        std::fs::write(&two, "").unwrap();
        let a = std::fs::File::open(&one).unwrap();
        let again = a.try_clone().unwrap();
        let other = std::fs::File::open(&two).unwrap();
        let writing = std::fs::OpenOptions::new().write(true).open(&one).unwrap();
        assert!(same_inode_and_flags(a.as_fd(), again.as_fd()));
        assert!(!same_inode_and_flags(a.as_fd(), other.as_fd()));
        assert!(!same_inode_and_flags(a.as_fd(), writing.as_fd()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_stores_own_domain() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        // Without SELinux everyone passes (root-only is checked before).
        assert!(same_domain(a.as_raw_fd(), None));
        assert!(!same_domain(
            a.as_raw_fd(),
            Some("system_u:system_r:other_t:s0")
        ));
        if let Some(own) = own_label() {
            assert!(same_domain(a.as_raw_fd(), Some(&own)));
        }
    }
}
