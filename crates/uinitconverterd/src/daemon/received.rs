//! Descriptors that come with D-Bus messages.
//!
//! Any local user may attach descriptors to a message, and closing one can
//! block for as long as its sender wants: a socket with SO_LINGER and unsent
//! data, a file on the sender's own FUSE mount, or any file at all in an epoll
//! set that the sender keeps busy. In the last two not even SIGKILL ends the
//! wait, so on any thread of ours it would also hold up the daemon's exit. The
//! kernel closes, too, what it can't give a process (SELinux denies it, or the
//! process's table is full), before recvmsg() returns.
//!
//! So this process receives none, not even the bus's own: the pidfd it has of
//! each connection is the same open file for everyone who asks. We peek at the
//! bytes first, which opens and closes nothing. If descriptors come with them,
//! a keeper peeks as well: a forked process with a table of its own, which gets
//! copies of them that way. As long as it has them, our reading of the message
//! is never what closes one for good, and can't block. It closes them by
//! ending, once no handler needs them. A sender can make that hang, so there
//! is a limit (MAX_KEEPERS). It only holds for what a keeper is given: hence
//! its domain (keeper_context()). What it is refused all the same is read by
//! another such process (Reader::read_elsewhere()).
//!
//! Handlers use a descriptor where it is (Brought): they look at it in /proc,
//! or have the keeper send it on.

use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::mem::{size_of, size_of_val, zeroed};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::SocketAddr;
use std::pin::Pin;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::unix::AsyncFd;
use tokio::io::Interest;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::UnixStream;
use tokio::time::timeout;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::connection::socket::{BoxedSplit, ReadHalf, Split};
use zbus::message::{Body, Header, Type as MsgType};
use zbus::zvariant::serialized::{Context, Data};
use zbus::zvariant::{DynamicDeserialize, Endian, Fd, Signature};
use zbus::{connection::Builder, Connection, Message};

use uinitconverter_exec::selinux;

use super::{err, E_FAILED, E_INVALID_ARGS, R};

/// The methods that take descriptors. Those of any other message are closed
/// at once.
const TAKE_FDS: [&str; 2] = ["StartTransientUnit", "GetUnitByPIDFD"];

/// Keepers at a time, those included whose end hangs in a close. With so many,
/// a connection's newest one stays for its further messages: their descriptors
/// are closed late, but none is refused, and each only takes a place in its
/// table.
const MAX_KEEPERS: usize = 64;

/// Up to which number of a descriptor a keeper stays, if it may have as many
/// (Fedora's hard limit). Then a new one takes its place, and its own end may
/// hang: at most one more process for so many descriptors.
const MAX_HELD: usize = 524288;

/// With so many processes, what a keeper was refused isn't read before one of
/// them has ended: reading it could leave one more each time.
const MAX_HUNG: usize = 1024;

/// SCM_MAX_FD: how many descriptors come at once at most.
const FDS_MAX: usize = 253;

/// The most that a keeper is asked to read, and the longest request.
const CHUNK: usize = 4096;

/// A keeper answers at once, unless what an authorized caller sent hangs in
/// Handles::drop(): then another one is asked.
const ANSWER_MAX: Duration = Duration::from_secs(5);

/// How often to look whether a reading that doesn't end has taken place.
const TICK: Duration = Duration::from_millis(1);

/// How often to look at most which keepers have ended.
const REAP: Duration = Duration::from_secs(1);

// What a keeper is asked to do. Any other value is the number of a descriptor:
// to be sent over the socket that comes with the request, with the data that
// follows, or to be closed if there is neither.
/// Peek at as many bytes of the socket as the i32 that follows says.
const PEEK: i32 = -1;
/// Read them, then end.
const READ: i32 = -2;
/// Keep the socket open until we are gone.
const HOLD: i32 = -3;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- the keeper's process ----

struct Got {
    bytes: isize,
    /// Descriptors in the control buffer, from CMSG_LEN(0) on.
    fds: usize,
    /// There were more.
    refused: bool,
}

/// recvmsg(); opens no descriptor if `control` is empty.
fn receive(sock: RawFd, buf: &mut [u8], control: &mut [u64], flags: i32) -> Got {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: `msg` points to what outlives the call.
    unsafe {
        let mut msg: libc::msghdr = zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of_val(control) as _;
        let bytes = libc::recvmsg(sock, &mut msg, flags);
        let c = libc::CMSG_FIRSTHDR(&msg);
        let fds = if bytes < 0 || c.is_null() {
            0
        } else {
            ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>()
        };
        Got {
            bytes,
            fds,
            refused: msg.msg_flags & libc::MSG_CTRUNC != 0,
        }
    }
}

/// The SELinux context for a keeper of a daemon with the context `own`. The
/// policy lets the bus pass on much that init_t, the daemon's domain on the s6
/// boot, is refused (files on a FUSE mount, /dev/ptmx); unconfined_service_t
/// is refused none of it. See dist/selinux/uinitconverter.cil.
fn keeper_context(own: &str) -> Option<String> {
    let (init, to) = (":init_t:", ":unconfined_service_t:");
    own.contains(init).then(|| own.replacen(init, to, 1))
}

/// What a keeper does until we close our end of `ctl`. It is a fork of a
/// process with other threads: only async-signal-safe calls, no allocation,
/// no panic.
unsafe fn keep(ctl: RawFd, context: Option<&str>) -> ! {
    // setcon(). Where the policy doesn't allow it, we stay what we are.
    if let Some(c) = context {
        let attr = libc::open(c"/proc/thread-self/attr/current".as_ptr(), libc::O_WRONLY);
        libc::write(attr, c.as_ptr().cast(), c.len());
    }
    // Not taken for the daemon (pgrep -x).
    libc::prctl(libc::PR_SET_NAME, c"initconvertd-fd".as_ptr());
    // Nothing of the daemon's stays open here. Closing it doesn't hang: none of
    // it is anything that somebody else chose (the fd store has what services choose).
    let mut lim: libc::rlimit = zeroed();
    if libc::dup2(ctl, 0) != 0
        || libc::close_range(1, libc::c_uint::MAX, 0) != 0
        || libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0
    {
        libc::_exit(1);
    }
    lim.rlim_cur = lim.rlim_max;
    libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
    let mut buf = [0u8; CHUNK];
    let mut control = [0u64; 130];
    let mut answer = [0 as RawFd; 1 + FDS_MAX];
    let word = size_of::<i32>();
    loop {
        let request = receive(0, &mut buf, &mut control, 0).bytes;
        if request < word as isize {
            libc::_exit(0);
        }
        // The request's socket: 1 is always free here.
        let sock = 1;
        let what = buf.as_ptr().cast::<i32>().read_unaligned();
        let len = buf.as_ptr().add(word).cast::<i32>().read_unaligned() as usize;
        match what {
            HOLD => continue,
            PEEK => {
                let Some(into) = buf.get_mut(..len) else {
                    libc::_exit(1);
                };
                let flags = libc::MSG_PEEK | libc::MSG_DONTWAIT;
                let got = receive(sock, into, &mut control, flags);
                if got.bytes != len as isize || got.fds > FDS_MAX {
                    libc::_exit(1);
                }
                answer[0] = got.refused.into();
                let numbers = control.as_ptr().byte_add(libc::CMSG_LEN(0) as usize);
                let to = answer.as_mut_ptr().add(1);
                std::ptr::copy_nonoverlapping(numbers.cast(), to, got.fds);
                let size = (1 + got.fds) * word;
                libc::send(0, answer.as_ptr().cast(), size, libc::MSG_NOSIGNAL);
            }
            READ => {
                // A socket that lingers is given up when a signal comes.
                let mut none: libc::sigset_t = zeroed();
                libc::sigemptyset(&mut none);
                libc::signal(libc::SIGALRM, libc::SIG_DFL);
                libc::sigprocmask(libc::SIG_SETMASK, &none, null_mut());
                let mut soon: libc::itimerval = zeroed();
                soon.it_value.tv_usec = 50_000;
                libc::setitimer(libc::ITIMER_REAL, &soon, null_mut());
                let len = len.min(CHUNK);
                libc::recv(sock, buf.as_mut_ptr().cast(), len, libc::MSG_DONTWAIT);
                libc::_exit(0);
            }
            fd => match buf.get(word..request as usize) {
                Some(data) if !data.is_empty() => {
                    let fd = BorrowedFd::borrow_raw(fd);
                    let _ = crate::fdstore::send(BorrowedFd::borrow_raw(sock), data, Some(fd));
                }
                _ => {
                    libc::close(fd);
                }
            },
        }
        libc::close(sock);
    }
}

// ---- keepers, as the daemon sees them ----

struct Children {
    /// How many are in use.
    used: usize,
    /// Those that were told to end, and not waited for yet. Not before that,
    /// so that no other process gets a PID in use here.
    ending: Vec<libc::pid_t>,
    /// When we last did.
    reaped: Option<Instant>,
}

static CHILDREN: Mutex<Children> = Mutex::new(Children {
    used: 0,
    ending: Vec::new(),
    reaped: None,
});

/// How many keepers there are. Asked for each message, so those that have
/// ended are only waited for from time to time.
pub(super) fn keepers() -> usize {
    let mut all = lock(&CHILDREN);
    if all.reaped.is_none_or(|t| t.elapsed() >= REAP) {
        all.ending
            .retain(|&pid| unsafe { libc::waitpid(pid, null_mut(), libc::WNOHANG) } == 0);
        all.reaped = Some(Instant::now());
    }
    all.used + all.ending.len()
}

/// A keeper. It ends when this is dropped, which closes `ctl`.
#[derive(Debug)]
struct Keeper {
    pid: libc::pid_t,
    ctl: AsyncFd<OwnedFd>,
}

impl Keeper {
    fn start() -> io::Result<Self> {
        static CONTEXT: OnceLock<Option<String>> = OnceLock::new();
        let context =
            CONTEXT.get_or_init(|| selinux::own_context().and_then(|own| keeper_context(&own)));
        let mut pair = [0; 2];
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
        unsafe {
            if libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr()) < 0 {
                return Err(io::Error::last_os_error());
            }
            let [ours, theirs] = pair.map(|fd| OwnedFd::from_raw_fd(fd));
            if libc::fcntl(ours.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the OwnedFd stays in the AsyncFd until both are dropped.
            let ctl = AsyncFd::register_with_interest(ours, Interest::READABLE)?;
            // The keeper leaves them blocked: tokio's handlers would write to
            // a descriptor's number that means something else there.
            let mut all: libc::sigset_t = zeroed();
            let mut old: libc::sigset_t = zeroed();
            libc::sigfillset(&mut all);
            libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
            let pid = libc::fork();
            if pid == 0 {
                keep(theirs.as_raw_fd(), context.as_deref());
            }
            let e = io::Error::last_os_error();
            libc::pthread_sigmask(libc::SIG_SETMASK, &old, null_mut());
            if pid < 0 {
                return Err(e);
            }
            lock(&CHILDREN).used += 1;
            Ok(Keeper { pid, ctl })
        }
    }

    fn ask(&self, what: i32, data: &[u8], sock: Option<BorrowedFd<'_>>) -> io::Result<()> {
        let request = [&what.to_ne_bytes(), data].concat();
        if request.len() > CHUNK {
            return Err(ErrorKind::InvalidInput.into());
        }
        crate::fdstore::send(self.ctl.get_ref(), &request, sock)
    }

    /// Its answer; empty if it has ended.
    async fn answer(&self) -> io::Result<Vec<u8>> {
        loop {
            let mut ready = self.ctl.readable().await?;
            if let Ok(r) = ready.try_io(|s| crate::fdstore::answer_now(s.get_ref())) {
                return r;
            }
        }
    }

    /// Get it copies of the descriptors that come with the next `len` bytes of
    /// `sock`, which must be there. Returns whether these are all, and their
    /// numbers there.
    async fn peek(&self, sock: BorrowedFd<'_>, len: usize) -> io::Result<(bool, Vec<RawFd>)> {
        self.ask(PEEK, &(len as i32).to_ne_bytes(), Some(sock))?;
        let answer = timeout(ANSWER_MAX, self.answer()).await??;
        let mut words = answer
            .as_chunks()
            .0
            .iter()
            .map(|word| i32::from_ne_bytes(*word));
        match words.next() {
            Some(refused) => Ok((refused == 0, words.collect())),
            None => Err(ErrorKind::UnexpectedEof.into()),
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        let mut all = lock(&CHILDREN);
        all.used -= 1;
        all.ending.push(self.pid);
    }
}

// ---- reading a connection ----

fn check(r: libc::c_int) -> io::Result<()> {
    match r {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// SO_PEEK_OFF, which reading makes smaller (socket(7)); -1: peek at what is
/// next.
fn set_peek_offset(sock: RawFd, to: libc::c_int) -> io::Result<()> {
    let (level, size) = (libc::SOL_SOCKET, size_of_val(&to) as libc::socklen_t);
    check(unsafe { libc::setsockopt(sock, level, libc::SO_PEEK_OFF, (&raw const to).cast(), size) })
}

fn peek_offset(sock: RawFd) -> io::Result<libc::c_int> {
    let mut is: libc::c_int = 0;
    let mut size = size_of_val(&is) as libc::socklen_t;
    let to = (&raw mut is).cast();
    check(unsafe { libc::getsockopt(sock, libc::SOL_SOCKET, libc::SO_PEEK_OFF, to, &mut size) })?;
    Ok(is)
}

/// The next bytes, and whether descriptors come with them. Never more than
/// one message's: the kernel stops after those.
fn peek(sock: RawFd, buf: &mut [u8]) -> io::Result<(usize, bool)> {
    let got = receive(sock, buf, &mut [], libc::MSG_PEEK | libc::MSG_DONTWAIT);
    match got.bytes {
        n if n < 0 => Err(io::Error::last_os_error()),
        n => Ok((n as usize, got.refused)),
    }
}

/// Names a call of a connection: its sender and serial number.
type Call = (String, u32);

fn call(header: &Header<'_>) -> Call {
    let sender = header.sender().map(|s| s.to_string());
    let serial = header.primary().serial_num().get();
    (sender.unwrap_or_default(), serial)
}

/// The descriptors of a connection's calls that were not handled yet.
#[derive(Clone, Debug, Default)]
pub(super) struct Arrived(Arc<Mutex<HashMap<Call, Brought>>>);

impl Arrived {
    /// Those of `msg`: to be asked for each method call.
    pub(super) fn take(&self, msg: &Message) -> Brought {
        let call = call(&msg.header());
        lock(&self.0).remove(&call).unwrap_or_default()
    }
}

/// Reads a connection for zbus. The messages it returns have no descriptors.
#[derive(Debug)]
struct Reader {
    stream: OwnedReadHalf,
    arrived: Arrived,
    /// The keeper for the next messages, when there are too many others.
    staying: Option<Arc<Keeper>>,
    max_keepers: usize,
    max_held: usize,
    max_hung: usize,
}

impl Reader {
    /// peek(), once there is something.
    async fn next(&mut self, buf: &mut [u8]) -> io::Result<(usize, bool)> {
        loop {
            if self.staying.is_some() && keepers() < self.max_keepers {
                self.staying = None;
            }
            let stream: &UnixStream = self.stream.as_ref();
            match stream.try_io(Interest::READABLE, || peek(stream.as_raw_fd(), buf)) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                r => return r,
            }
            if self.staying.is_none() {
                stream.readable().await?;
            } else if let Ok(r) = timeout(Duration::from_secs(1), stream.readable()).await {
                r?;
            }
        }
    }

    /// Which call the next message is, if its descriptors are wanted.
    fn wanted(&self) -> Option<Call> {
        let mut buf = [0; CHUNK];
        let sock = self.stream.as_ref().as_raw_fd();
        let len = peek(sock, &mut buf).map_or(0, |(len, _)| len);
        let endian = match buf[0] {
            b'B' => Endian::Big,
            _ => Endian::Little,
        };
        let data = Data::new(buf[..len].to_vec(), Context::new_dbus(endian, 0));
        // As zbus reads it: a message that it then skips brings nothing. Not if
        // the header is too long for `buf`.
        // SAFETY: it checks the header; the body isn't looked at.
        let msg = unsafe { Message::from_bytes(data) }.ok()?;
        let header = msg.header();
        let wanted = header.message_type() == MsgType::MethodCall
            && header.member().is_some_and(|m| TAKE_FDS.contains(&&**m));
        wanted.then(|| call(&header))
    }

    /// Have a keeper get the descriptors of the next `len` bytes; false: it
    /// was refused some.
    async fn keep(&mut self, len: usize) -> io::Result<(bool, Brought)> {
        let keeper = match self.staying.take() {
            Some(k) if keepers() >= self.max_keepers => k,
            _ => Arc::new(Keeper::start()?),
        };
        let stream: &UnixStream = self.stream.as_ref();
        let (all, numbers) = keeper.peek(stream.as_fd(), len).await?;
        let last = numbers.iter().max().map_or(0, |&n| n as usize);
        if keepers() >= self.max_keepers && last < self.max_held {
            self.staying = Some(keeper.clone());
        }
        let keeper = Some(keeper);
        Ok((all, Brought { keeper, numbers }))
    }

    /// Have the next `len` bytes read by a process of its own, which may then
    /// hang: reading closes the descriptors that the kernel refuses to open.
    /// Its end isn't waited for, only that the bytes are gone.
    async fn read_elsewhere(&self, len: usize) -> io::Result<()> {
        let stream: &UnixStream = self.stream.as_ref();
        let sock = stream.as_raw_fd();
        set_peek_offset(sock, len as i32)?;
        if keepers() >= self.max_hung {
            eprintln!("initconvertd: too many processes hang closing descriptors, waiting");
            while keepers() >= self.max_hung {
                tokio::time::sleep(REAP).await;
            }
        }
        while peek_offset(sock)? != 0 {
            let reader = Keeper::start().and_then(|k| {
                k.ask(READ, &(len as i32).to_ne_bytes(), Some(stream.as_fd()))?;
                Ok(k)
            });
            match reader {
                Ok(k) => {
                    while timeout(TICK, k.answer()).await.is_err() && peek_offset(sock)? != 0 {}
                }
                Err(e) => retry(e).await,
            }
        }
        set_peek_offset(sock, -1)
    }

    async fn read(&mut self, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
        let (len, with_fds) = self.next(buf).await?;
        if len == 0 {
            // As zbus's own.
            return Err(ErrorKind::BrokenPipe.into());
        }
        let sock = self.stream.as_ref().as_raw_fd();
        // The same bytes again, and no more: descriptors may have come after
        // them by now.
        let read = |buf: &mut [u8]| {
            let (to, len) = (buf.as_mut_ptr().cast(), buf.len());
            match unsafe { libc::recv(sock, to, len, libc::MSG_DONTWAIT) } {
                n if n < 0 => Err(io::Error::last_os_error()),
                n => Ok((n as usize, Vec::new())),
            }
        };
        if !with_fds {
            return read(&mut buf[..len]);
        }
        let call = self.wanted();
        let len = len.min(CHUNK);
        let (all, brought) = loop {
            match self.keep(len).await {
                Ok(r) => break r,
                Err(e) => retry(e).await,
            }
        };
        // `brought` is held until the bytes are read (see above).
        let r = if all {
            read(&mut buf[..len])?
        } else {
            self.read_elsewhere(len).await?;
            (len, Vec::new())
        };
        if let Some(call) = call {
            lock(&self.arrived.0).insert(call, brought);
        }
        Ok(r)
    }
}

/// No process or descriptor to be had, or something killed the keeper: the
/// bytes are still there.
async fn retry(e: io::Error) {
    eprintln!("initconvertd: receiving descriptors: {e}");
    tokio::time::sleep(Duration::from_millis(200)).await;
}

impl ReadHalf for Reader {
    fn recvmsg<'a, 'b, 'f>(
        &'a mut self,
        buf: &'b mut [u8],
    ) -> Pin<Box<dyn Future<Output = io::Result<(usize, Vec<OwnedFd>)>> + Send + 'f>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(self.read(buf))
    }

    fn can_pass_unix_fd(&self) -> bool {
        true
    }
}

/// The socket for a zbus connection over `stream`.
pub(super) fn socket(stream: UnixStream) -> (BoxedSplit, Arrived) {
    let (stream, write) = stream.into_split();
    let arrived = Arrived::default();
    let mut lim: libc::rlimit = unsafe { zeroed() };
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) };
    let reader = Reader {
        stream,
        arrived: arrived.clone(),
        staying: None,
        max_keepers: MAX_KEEPERS,
        // Always with room for one more message's.
        max_held: (lim.rlim_max as usize)
            .min(MAX_HELD)
            .saturating_sub(2 * FDS_MAX),
        max_hung: MAX_HUNG,
    };
    (Split::new(Box::new(reader), Box::new(write)), arrived)
}

/// The bus connection's socket, for leave().
static BUS: OnceLock<OwnedFd> = OnceLock::new();

/// Connect to a bus. No descriptors come over what isn't a Unix socket.
pub(super) async fn connect(address: &zbus::Address) -> zbus::Result<(Connection, Arrived)> {
    let to = match address.transport() {
        Transport::Unix(unix) => match unix.path() {
            UnixSocket::File(p) => Some(SocketAddr::from_pathname(p)?),
            UnixSocket::Abstract(n) => Some(SocketAddr::from_abstract_name(n.as_encoded_bytes())?),
            _ => None,
        },
        _ => None,
    };
    let Some(to) = to else {
        let conn = Builder::address(address.clone())?.build().await?;
        return Ok((conn, Arrived::default()));
    };
    // As zbus's own, this waits while the bus has no room for one more: any
    // user may have filled its queue.
    let connect = move || std::os::unix::net::UnixStream::connect_addr(&to);
    let stream = tokio::task::spawn_blocking(connect).await;
    let stream = stream.map_err(io::Error::other)??;
    stream.set_nonblocking(true)?;
    let stream = UnixStream::from_std(stream)?;
    let _ = BUS.set(stream.as_fd().try_clone_to_owned()?);
    let (socket, arrived) = socket(stream);
    let conn = Builder::socket(socket).build().await?;
    match address.guid() {
        Some(guid) if guid != conn.server_guid().inner() => Err(zbus::Error::Handshake(format!(
            "Server GUID mismatch: expected {guid}, got {}",
            conn.server_guid()
        ))),
        _ => Ok((conn, arrived)),
    }
}

/// At the daemon's end. Messages may still wait in the bus connection's socket,
/// and whoever closes it last closes their descriptors: a keeper, which holds
/// it until this process is gone. The connection, and so our name, ends here.
pub(super) fn leave() {
    let Some(bus) = BUS.get() else { return };
    if let Ok(k) = Keeper::start() {
        let _ = k.ask(HOLD, &[], Some(bus.as_fd()));
        // Our end of `ctl` closes with the process.
        std::mem::forget(k);
    }
    unsafe { libc::shutdown(bus.as_raw_fd(), libc::SHUT_RDWR) };
}

// ---- for the handlers ----

/// The descriptors that came with a call, by their numbers in the keeper.
#[derive(Clone, Debug, Default)]
pub struct Brought {
    keeper: Option<Arc<Keeper>>,
    numbers: Vec<RawFd>,
}

impl Brought {
    /// The process of a pidfd, if it still runs. `index`: as in the message.
    pub(super) fn pid(&self, index: usize) -> Option<u32> {
        let proc = format!("/proc/{}", self.keeper.as_ref()?.pid);
        let number = self.numbers.get(index)?;
        // What a descriptor is called is known without asking the file, but
        // the fdinfo of an epoll set waits for its lock, which the sender may
        // keep. No path looks like these.
        let name = std::fs::read_link(format!("{proc}/fd/{number}")).ok()?;
        let name = name.to_str()?;
        if name != "anon_inode:[pidfd]" && !name.starts_with("pidfd:[") {
            return None;
        }
        std::fs::read_to_string(format!("{proc}/fdinfo/{number}"))
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("Pid:"))
            .and_then(|p| p.trim().parse::<i64>().ok())
            .filter(|&p| p > 0)
            .map(|p| p as u32)
    }

    /// The process of the pidfd that is a call's only argument.
    pub(super) fn pid_arg(&self, body: &Body) -> R<Option<u32>> {
        let bad = |e: String| err(E_INVALID_ARGS, e);
        if *body.signature() != Signature::Fd {
            return Err(bad(format!("expected h, not {}", body.signature())));
        }
        // On the wire it is the descriptor's index.
        let (index,): (u32,) = body
            .deserialize_unchecked()
            .map_err(|e| bad(e.to_string()))?;
        if index as usize >= self.numbers.len() {
            return Err(bad("the descriptor is missing".into()));
        }
        Ok(self.pid(index as usize))
    }
}

/// The body of an authorized call with descriptors among its arguments.
/// zvariant only reads a handle as a descriptor that is open here, so each has
/// a stand-in (/dev/null), and arguments must borrow from this (`Value<'_>`):
/// an OwnedValue would have a duplicate, which index() doesn't know.
pub(super) struct Handles<'b> {
    data: Data<'b, 'static>,
    signature: &'b Signature,
    fds: &'b Brought,
}

impl<'b> Handles<'b> {
    pub(super) fn new(body: &'b Body, fds: &'b Brought) -> R<Self> {
        let stand_ins = fds
            .numbers
            .iter()
            .map(|_| File::open("/dev/null").map(OwnedFd::from))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|e| err(E_FAILED, format!("/dev/null: {e}")))?;
        let data = body.data();
        Ok(Handles {
            data: Data::new_borrowed_fds(data.bytes(), data.context(), stand_ins),
            signature: body.signature(),
            fds,
        })
    }

    pub(super) fn args<'s, T: DynamicDeserialize<'s>>(&'s self) -> R<T> {
        self.data
            .deserialize_for_dynamic_signature(self.signature)
            .map(|(args, _)| args)
            .map_err(|e| err(E_INVALID_ARGS, e.to_string()))
    }

    fn index(&self, stand_in: &Fd<'_>) -> Option<usize> {
        let mut stand_ins = self.data.fds().iter().map(|f| f.as_raw_fd());
        stand_ins.position(|f| f == stand_in.as_raw_fd())
    }

    /// The process of a pidfd, if it still runs.
    pub(super) fn pid(&self, stand_in: &Fd<'_>) -> Option<u32> {
        self.fds.pid(self.index(stand_in)?)
    }

    /// Have the descriptor sent over `sock`, with `data`. Doesn't wait for that.
    pub(super) fn send(
        &self,
        stand_in: &Fd<'_>,
        sock: BorrowedFd<'_>,
        data: &[u8],
    ) -> io::Result<()> {
        let number = self.index(stand_in).and_then(|i| self.fds.numbers.get(i));
        match (&self.fds.keeper, number) {
            (Some(k), Some(&n)) => k.ask(n, data, Some(sock)),
            _ => Err(ErrorKind::NotFound.into()),
        }
    }
}

/// The caller may wait until its pipes are closed: not left to the end of a
/// keeper that stays.
impl Drop for Handles<'_> {
    fn drop(&mut self) {
        if let Some(k) = &self.fds.keeper {
            for &n in &self.fds.numbers {
                let _ = k.ask(n, &[], None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream as StdStream;
    use zbus::zvariant::{OwnedFd as DBusFd, Value};
    use zbus::MessageStream;

    const CALL: &str = "StartTransientUnit";

    /// Sends messages as a bus does.
    struct Peer(StdStream);

    impl Peer {
        fn new() -> (Self, Reader) {
            let (ours, theirs) = StdStream::pair().unwrap();
            theirs.set_nonblocking(true).unwrap();
            let (stream, _) = UnixStream::from_std(theirs).unwrap().into_split();
            let reader = Reader {
                stream,
                arrived: Arrived::default(),
                staying: None,
                max_keepers: usize::MAX,
                max_held: MAX_HELD,
                max_hung: usize::MAX,
            };
            (Peer(ours), reader)
        }

        fn send(&mut self, m: &Message, fds: &[BorrowedFd<'_>]) {
            self.send_raw(m.data(), fds)
        }

        fn send_raw(&mut self, bytes: &[u8], fds: &[BorrowedFd<'_>]) {
            // One message's descriptors come with its first byte.
            let numbers: Vec<RawFd> = fds.iter().map(|f| f.as_raw_fd()).collect();
            let mut control = [0u64; 130];
            let size = size_of_val(&numbers[..]) as u32;
            let mut iov = libc::iovec {
                iov_base: bytes.as_ptr() as *mut _,
                iov_len: bytes.len(),
            };
            let sent = unsafe {
                let mut msg: libc::msghdr = zeroed();
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                if size > 0 {
                    msg.msg_control = control.as_mut_ptr().cast();
                    msg.msg_controllen = libc::CMSG_SPACE(size) as _;
                    let c = libc::CMSG_FIRSTHDR(&msg);
                    (*c).cmsg_level = libc::SOL_SOCKET;
                    (*c).cmsg_type = libc::SCM_RIGHTS;
                    (*c).cmsg_len = libc::CMSG_LEN(size) as _;
                    let to = libc::CMSG_DATA(c).cast::<RawFd>();
                    std::ptr::copy_nonoverlapping(numbers.as_ptr(), to, numbers.len());
                }
                libc::sendmsg(self.0.as_raw_fd(), &msg, 0)
            };
            assert_eq!(sent, bytes.len() as isize);
        }
    }

    impl Reader {
        /// The next message, read as zbus does, with its descriptors.
        async fn message(&mut self) -> (Vec<u8>, Vec<OwnedFd>) {
            let mut buf = vec![0; 16];
            let mut fds = Vec::new();
            let mut at = 0;
            while at < buf.len() {
                let (n, more) = self.read(&mut buf[at..]).await.unwrap();
                at += n;
                fds.extend(more);
                if at == 16 {
                    let word = |i: usize| u32::from_ne_bytes(buf[i..i + 4].try_into().unwrap());
                    let len = 16 + word(12).next_multiple_of(8) + word(4);
                    buf.resize(len as usize, 0);
                }
            }
            (buf, fds)
        }
    }

    fn call_of<B: serde::Serialize + zbus::zvariant::DynamicType>(member: &str, b: &B) -> Message {
        Message::method_call("/a", member)
            .unwrap()
            .sender(":1.7")
            .unwrap()
            .build(b)
            .unwrap()
    }

    /// A call with one descriptor, for which another one may be sent: the
    /// Message has a duplicate of its own.
    fn call_with_fd(member: &str) -> Message {
        let null = File::open("/dev/null").unwrap();
        call_of(member, &(Fd::from(null.as_fd()),))
    }

    /// Closing it takes 30 s, unless a signal comes.
    fn lingering() -> (std::net::TcpStream, std::net::TcpStream) {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (peer, _) = l.accept().unwrap();
        let on = libc::linger {
            l_onoff: 1,
            l_linger: 30,
        };
        let r = unsafe {
            libc::setsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&raw const on).cast(),
                size_of_val(&on) as _,
            )
        };
        assert_eq!(r, 0);
        s.set_nonblocking(true).unwrap();
        while s.write(&[0; 65536]).is_ok() {}
        (s, peer)
    }

    fn link(pid: u32, fd: RawFd) -> Option<String> {
        let link = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()?;
        Some(link.to_str()?.to_string())
    }

    /// Whether this process has the file open.
    fn open_here(name: &str) -> bool {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .any(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.as_os_str() == name))
    }

    fn pidfd(pid: u32) -> OwnedFd {
        unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
            assert!(fd >= 0);
            OwnedFd::from_raw_fd(fd as RawFd)
        }
    }

    /// A message that zbus skips leaves nothing behind.
    #[tokio::test]
    async fn a_skipped_call_brings_nothing() {
        let (mut peer, mut reader) = Peer::new();
        let good = Message::method_call("/a", CALL)
            .unwrap()
            .interface("a.bcd")
            .unwrap()
            .sender(":1.7")
            .unwrap()
            .build(&(Fd::from(peer.0.try_clone().unwrap().as_fd()),))
            .unwrap();
        let mut raw = good.data().to_vec();
        let at = raw.windows(5).position(|w| w == b"a.bcd").unwrap();
        for bad in [false, true] {
            if bad {
                raw[at + 2] = b'.';
            }
            let (r, _w) = std::io::pipe().unwrap();
            peer.send_raw(&raw, &[r.as_fd()]);
            reader.message().await;
            assert_eq!(lock(&reader.arrived.0).len(), usize::from(!bad));
            lock(&reader.arrived.0).clear();
        }
    }

    #[tokio::test]
    async fn no_message_has_descriptors() {
        let (r, _w) = std::io::pipe().unwrap();
        for from in ["org.freedesktop.DBus", ":1.7"] {
            let (ours, theirs) = StdStream::pair().unwrap();
            theirs.set_nonblocking(true).unwrap();
            let (socket, _) = socket(UnixStream::from_std(theirs).unwrap());
            let conn = Builder::authenticated_socket(socket, zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .await
                .unwrap();
            let mut messages = MessageStream::from(&conn);
            let m = Message::signal("/a", "a.b", "C")
                .unwrap()
                .sender(from)
                .unwrap()
                .build(&(Fd::from(r.as_fd()),))
                .unwrap();
            Peer(ours).send(&m, &[r.as_fd()]);
            let got = messages.next().await.unwrap().unwrap();
            assert!(got.body().deserialize::<(DBusFd,)>().is_err(), "{from}");
        }
    }

    /// As the reply to GetConnectionCredentials, with a pidfd that others have.
    #[tokio::test]
    async fn a_keeper_gets_the_buss_own() {
        let (mut peer, mut reader) = Peer::new();
        // The keeper stays, to be looked at.
        reader.max_keepers = 0;
        let null = File::open("/dev/null").unwrap();
        let creds = HashMap::from([("ProcessFD", Value::from(Fd::from(null.as_fd())))]);
        let asked = call_of("GetConnectionCredentials", &(":1.7",));
        let m = Message::method_return(&asked.header())
            .unwrap()
            .sender("org.freedesktop.DBus")
            .unwrap()
            .build(&creds)
            .unwrap();
        let (fd, _other) = StdStream::pair().unwrap();
        let name = link(std::process::id(), fd.as_raw_fd()).unwrap();
        peer.send(&m, &[fd.as_fd()]);
        drop(fd);
        let (bytes, fds) = reader.message().await;
        assert_eq!(bytes, m.data().bytes());
        assert!(fds.is_empty() && !open_here(&name));
        let keeper = reader.staying.as_ref().unwrap().pid as u32;
        assert!((0..9).any(|n| link(keeper, n).as_ref() == Some(&name)));
    }

    #[tokio::test]
    async fn no_close_is_waited_for() {
        let (mut peer, mut reader) = Peer::new();
        let next = call_of("Next", &());
        let mut held = Vec::new();
        let t = Instant::now();
        // Not wanted, and wanted by a call that is then dropped.
        for member in ["Nope", CALL] {
            let (s, p) = lingering();
            let name = link(std::process::id(), s.as_raw_fd()).unwrap();
            let m = call_with_fd(member);
            peer.send(&m, &[s.as_fd(), s.as_fd()]);
            peer.send(&next, &[]);
            drop(s);
            let (bytes, fds) = reader.message().await;
            assert_eq!(bytes, m.data().bytes());
            assert!(fds.is_empty() && !open_here(&name));
            assert_eq!(reader.message().await.0, next.data().bytes());
            let brought = reader.arrived.take(&m);
            assert_eq!(brought.numbers.len(), if member == CALL { 2 } else { 0 });
            held.push(p);
        }
        assert!(lock(&reader.arrived.0).is_empty());
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }

    #[test]
    fn a_keeper_leaves_init_t() {
        let to = keeper_context;
        assert_eq!(
            to("system_u:system_r:init_t:s0").as_deref(),
            Some("system_u:system_r:unconfined_service_t:s0")
        );
        // The daemon of a sandbox.
        assert_eq!(to("unconfined_u:unconfined_r:unconfined_t:s0"), None);
    }

    /// Keepers that don't end, as when a close hangs: these are stopped.
    struct Hung(Vec<libc::pid_t>);

    impl Hung {
        fn add(&mut self, pid: libc::pid_t) {
            assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
            self.0.push(pid);
        }
    }

    impl Drop for Hung {
        fn drop(&mut self) {
            for &pid in &self.0 {
                unsafe { libc::kill(pid, libc::SIGCONT) };
            }
        }
    }

    #[tokio::test]
    async fn hung_keepers_are_limited() {
        let (mut peer, mut reader) = Peer::new();
        reader.max_keepers = 8;
        let me = pidfd(std::process::id());
        let mut hung = Hung(Vec::new());
        let t = Instant::now();
        for _ in 0..200 {
            let m = call_with_fd(CALL);
            peer.send(&m, &[me.as_fd()]);
            assert_eq!(reader.message().await.0, m.data().bytes());
            // Each call is still served.
            let brought = reader.arrived.take(&m);
            assert_eq!(brought.pid(0), Some(std::process::id()));
            if reader.staying.is_none() {
                hung.add(brought.keeper.as_ref().unwrap().pid);
            }
        }
        // The eighth stays, or an earlier one: other tests have keepers too.
        assert!(hung.0.len() < 8, "{:?}", hung.0);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let pids = hung.0.clone();
        drop(hung);
        while pids.iter().any(|p| lock(&CHILDREN).ending.contains(p)) {
            assert!(t.elapsed() < Duration::from_secs(20));
            tokio::time::sleep(REAP).await;
            keepers();
        }
    }

    /// As when SELinux denies them: the kernel closes them in recvmsg().
    #[tokio::test]
    async fn refused_ones_are_read_elsewhere() {
        let (mut peer, mut reader) = Peer::new();
        reader.max_keepers = 0;
        reader.staying = Some(refused().await);
        let (s, _p) = lingering();
        let m = call_with_fd(CALL);
        let next = call_of("Next", &());
        let t = Instant::now();
        for _ in 0..3 {
            peer.send(&m, &[s.as_fd()]);
            peer.send(&next, &[]);
        }
        drop(s);
        for _ in 0..3 {
            assert_eq!(reader.message().await.0, m.data().bytes());
            assert_eq!(reader.message().await.0, next.data().bytes());
            assert!(reader.arrived.take(&m).numbers.is_empty());
        }
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert_eq!(peek_offset(peer_sock(&reader)).unwrap(), -1);
    }

    #[tokio::test]
    async fn refused_ones_wait_for_the_limit() {
        let (mut peer, mut reader) = Peer::new();
        reader.max_keepers = 0;
        reader.max_hung = 32;
        reader.staying = Some(refused().await);
        let others: Vec<_> = (0..32).map(|_| Keeper::start().unwrap()).collect();
        let m = call_with_fd(CALL);
        peer.send(&m, &[peer.0.try_clone().unwrap().as_fd()]);
        let sock = peer_sock(&reader);
        let end_later = async {
            tokio::time::sleep(REAP * 2).await;
            // Nobody has read them.
            assert_eq!(
                peek_offset(sock).unwrap(),
                m.data().bytes().len().min(16) as i32
            );
            drop(others);
        };
        let both = async { tokio::join!(reader.message(), end_later) };
        let ((bytes, _), _) = timeout(Duration::from_secs(30), both).await.unwrap();
        assert_eq!(bytes, m.data().bytes());
    }

    /// A keeper that the kernel gives no descriptor.
    async fn refused() -> Arc<Keeper> {
        let keeper = Keeper::start().unwrap();
        // Once it answers, it has set its own limit.
        let (a, _b) = StdStream::pair().unwrap();
        (&_b).write_all(b"x").unwrap();
        keeper.peek(a.as_fd(), 1).await.unwrap();
        let lim = libc::rlimit {
            rlim_cur: 2,
            rlim_max: 2,
        };
        let r = unsafe { libc::prlimit(keeper.pid, libc::RLIMIT_NOFILE, &lim, null_mut()) };
        assert_eq!(r, 0);
        Arc::new(keeper)
    }

    fn peer_sock(r: &Reader) -> RawFd {
        let stream: &UnixStream = r.stream.as_ref();
        stream.as_raw_fd()
    }

    #[tokio::test]
    async fn many_pending_calls_share_a_keeper() {
        let (mut peer, mut reader) = Peer::new();
        reader.max_keepers = 0;
        let me = pidfd(std::process::id());
        let mut pending = Vec::new();
        for _ in 0..300 {
            let m = call_with_fd(CALL);
            peer.send(&m, &[me.as_fd()]);
            reader.message().await;
            pending.push(reader.arrived.take(&m));
        }
        let pid = |b: &Brought| b.keeper.as_ref().unwrap().pid;
        assert!(pending.iter().all(|b| pid(b) == pid(&pending[0])));
        assert!(pending.iter().all(|b| b.pid(0) == Some(std::process::id())));
        // Before its table is full there is another one.
        reader.max_held = 100;
        for _ in 0..2 {
            let m = call_with_fd(CALL);
            peer.send(&m, &[me.as_fd()]);
            reader.message().await;
            pending.push(reader.arrived.take(&m));
        }
        assert_eq!(pid(&pending[300]), pid(&pending[0]));
        assert_ne!(pid(&pending[301]), pid(&pending[0]));
        // With fewer keepers none stays.
        reader.max_keepers = usize::MAX;
        peer.send(&call_of("Next", &()), &[]);
        reader.message().await;
        assert!(reader.staying.is_none());
    }

    #[tokio::test]
    async fn only_a_pidfd_has_a_pid() {
        let (mut peer, mut reader) = Peer::new();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let (me, gone) = (pidfd(std::process::id()), pidfd(child.id()));
        child.wait().unwrap();
        let (r, _w) = std::io::pipe().unwrap();
        let epoll = unsafe { OwnedFd::from_raw_fd(libc::epoll_create1(libc::EPOLL_CLOEXEC)) };
        let all = [me.as_fd(), gone.as_fd(), r.as_fd(), epoll.as_fd()];
        let m = call_with_fd("GetUnitByPIDFD");
        peer.send(&m, &all);
        let (bytes, _) = reader.message().await;
        assert_eq!(bytes, m.data().bytes());
        let b = reader.arrived.take(&m);
        let pids: Vec<_> = (0..5).map(|i| b.pid(i)).collect();
        let mine = Some(std::process::id());
        assert_eq!(pids, [mine, None, None, None, None]);
        assert_eq!(b.pid_arg(&m.body()).ok(), Some(mine));
        // Without a descriptor, or with another argument.
        assert!(Brought::default().pid_arg(&m.body()).is_err());
        assert!(b
            .pid_arg(&call_of("GetUnitByPIDFD", &(0u32,)).body())
            .is_err());
    }

    #[tokio::test]
    async fn stdio_goes_to_the_store() {
        let dir = std::env::temp_dir().join(format!("uinitconverter-recv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sock = dir.join("s");
        crate::fake_store::serve(&sock, || ());
        let (mut peer, mut reader) = Peer::new();
        reader.max_keepers = 0;
        let (mut r, w) = std::io::pipe().unwrap();
        let me = pidfd(std::process::id());
        let null = File::open("/dev/null").unwrap();
        let out = Value::from(Fd::from(null.as_fd()));
        let props = vec![
            ("PIDFDs", Value::from(vec![Fd::from(me.as_fd())])),
            ("StandardOutputFileDescriptor", out),
        ];
        let m = call_of(CALL, &(props,));
        peer.send(&m, &[me.as_fd(), w.as_fd()]);
        drop(w);
        reader.message().await;
        let (brought, body) = (reader.arrived.take(&m), m.body());
        let fds = Handles::new(&body, &brought).ok().unwrap();
        let (props,): (Vec<(String, Value<'_>)>,) = fds.args().ok().unwrap();
        let Value::Array(a) = &props[0].1 else {
            panic!("{props:?}")
        };
        let Ok(Some(Value::Fd(fd))) = a.get::<Value<'_>>(0) else {
            panic!("{a:?}")
        };
        assert_eq!(fds.pid(&fd), Some(std::process::id()));
        let Value::Fd(fd) = &props[1].1 else {
            panic!("{props:?}")
        };
        let state = crate::daemon::stored::State::default();
        let send = |s: BorrowedFd<'_>, data: &[u8]| fds.send(fd, s, data);
        state.put(&sock, "a#stdio", "out", send, 3).await.unwrap();
        drop(props);
        drop(fds);
        // The keeper stays, but doesn't keep the pipe open.
        assert!(reader.staying.is_some());
        let stored = crate::fdstore::get(&sock, "a#stdio");
        assert_eq!(stored.len(), 1);
        File::from(stored[0].1.try_clone().unwrap())
            .write_all(b"hello")
            .unwrap();
        drop(stored);
        crate::fdstore::del(&sock, "a#stdio", None);
        let read = tokio::task::spawn_blocking(move || {
            let mut text = String::new();
            r.read_to_string(&mut text).map(|_| text)
        });
        let text = timeout(Duration::from_secs(5), read).await.unwrap();
        assert_eq!(text.unwrap().unwrap(), "hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_keeper_holds_the_connection_and_ends_with_us() {
        let (a, _b) = StdStream::pair().unwrap();
        let name = link(std::process::id(), a.as_raw_fd());
        let k = Keeper::start().unwrap();
        k.ask(HOLD, &[], Some(a.as_fd())).unwrap();
        let pid = k.pid;
        let t = Instant::now();
        while link(pid as u32, 1) != name {
            assert!(t.elapsed() < Duration::from_secs(5));
            tokio::time::sleep(TICK).await;
        }
        drop(k);
        while lock(&CHILDREN).ending.contains(&pid) {
            assert!(t.elapsed() < Duration::from_secs(5));
            tokio::time::sleep(TICK).await;
            keepers();
        }
    }
}
