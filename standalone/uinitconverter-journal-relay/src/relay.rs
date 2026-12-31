//! initconvert-journal-relay: journald's two client sockets for JOURNAL=no,
//! forwarding what arrives to syslog (/dev/log, rsyslog under s6).
//!
//! Without journald nothing listens on /run/systemd/journal, and some
//! programs refuse to run then: dbus-broker-launch exits when it cannot
//! connect to the native socket, so `systemd --user` has no session bus and
//! GNOME's greeter fails. systemd --user also connects its units' stdout and
//! stderr to the stream socket and falls back to /dev/null without it.
//!
//! - `socket` (SOCK_DGRAM): the native protocol, `KEY=VALUE\n` fields or
//!   `KEY\n<le64 size><data>\n` for binary ones. An entry too large for a
//!   datagram comes as an empty one with a memfd holding the fields: received
//!   only where the kernel can't refuse file descriptors (refuse_fds()).
//! - `stdout` (SOCK_STREAM): a header of seven lines (identifier, unit,
//!   priority, level prefix, forward to syslog, kmsg, console), then one
//!   log line per line, optionally with a `<N>` priority prefix.
//!
//! Only MESSAGE, PRIORITY, SYSLOG_FACILITY, SYSLOG_IDENTIFIER and SYSLOG_PID
//! survive; other fields are dropped. Messages are dropped too when syslog
//! is not up or does not keep up: the relay must never block its clients. How
//! many were is told once it does again. The sockets are open to every user,
//! so each one but root has a share of the streams (USER_STREAMS_MAX) and of
//! the messages (BURST in INTERVAL).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::net::sockopt;

/// Longest log line read from a stream (journald's LINE_MAX); longer lines
/// are split.
const LINE_MAX: u64 = 48 * 1024;
/// Largest native datagram read; journald clients switch to a memfd above
/// the socket's send buffer size, so this is rarely reached.
const DGRAM_MAX: usize = 256 * 1024;
/// Largest MESSAGE forwarded.
const MSG_MAX: usize = 16 * 1024;
/// Characters of the sender's name that are forwarded: with a longer one the
/// message could be too large for syslog's socket, and be counted as lost.
const IDENT_MAX: usize = 128;
/// Largest memfd read.
const MEMFD_MAX: u64 = 1024 * 1024;

/// Stream connections served at once (journald's STDOUT_STREAMS_MAX), and
/// the stack of each one's thread (a BufReader and two line buffers).
const STREAMS_MAX: usize = 4096;
const STREAM_STACK: usize = 128 * 1024;
/// One user's part of them, and that of all users but root.
const USER_STREAMS_MAX: usize = STREAMS_MAX / 4;
const USERS_STREAMS_MAX: usize = STREAMS_MAX - STREAMS_MAX / 8;

/// A stream's header: its longest line (an identifier; a unit's name has 255
/// bytes at most), and the time a client may take for one.
const HEADER_LINE_MAX: u64 = 1024;
const HEADER_WAIT: Duration = Duration::from_secs(10);

/// The messages of one user but root that go on in one interval, as journald
/// limits a service's (RateLimitBurst=).
const BURST: u32 = 5000;
const INTERVAL: Duration = Duration::from_secs(30);

/// SO_PASSRIGHTS of asm-generic/socket.h (Linux 6.16), not in libc yet.
const SO_PASSRIGHTS: libc::c_int = 83;

const LOG_USER: u8 = 1 << 3;
const LOG_INFO: u8 = 6;

pub struct Relay {
    dir: PathBuf,
    syslog: PathBuf,
    out: UnixDatagram,
    limits: Mutex<Limits>,
    /// Whom to become (uid, gid) once the sockets are bound.
    user: Option<(u32, u32)>,
}

/// What each user but root sent in its interval, and what was lost.
#[derive(Default)]
struct Limits {
    users: HashMap<u32, (Instant, u32)>,
    /// Messages that syslog had no room for.
    lost: u32,
}

impl Limits {
    /// Whether a message of `uid` goes on, and how many of its last interval
    /// didn't.
    fn take(&mut self, uid: Option<u32>, now: Instant) -> (bool, u32) {
        let Some(uid) = uid.filter(|&u| u != 0) else {
            return (true, 0);
        };
        let ended = |since: &Instant| now.duration_since(*since) >= INTERVAL;
        if self.users.len() >= 1024 && !self.users.contains_key(&uid) {
            self.users.retain(|_, (since, _)| !ended(since));
        }
        let (since, count) = self.users.entry(uid).or_insert((now, 0));
        let mut over = 0;
        if ended(since) {
            over = count.saturating_sub(BURST);
            (*since, *count) = (now, 0);
        }
        *count = count.saturating_add(1);
        (*count <= BURST, over)
    }
}

/// The streams being served, by user.
#[derive(Default)]
struct Streams(Mutex<HashMap<u32, usize>>);

impl Streams {
    fn begin(self: &Arc<Self>, uid: u32) -> Option<Stream> {
        let mut by_user = self.0.lock().unwrap();
        let all: usize = by_user.values().sum();
        let own = by_user.get(&uid).copied().unwrap_or(0);
        let room = if uid == 0 {
            all < STREAMS_MAX
        } else {
            all < USERS_STREAMS_MAX && own < USER_STREAMS_MAX
        };
        if !room {
            return None;
        }
        by_user.insert(uid, own + 1);
        Some(Stream(self.clone(), uid))
    }
}

/// A stream's place, for as long as it is kept.
struct Stream(Arc<Streams>, u32);

impl Drop for Stream {
    fn drop(&mut self) {
        let mut by_user = self.0 .0.lock().unwrap();
        if let Some(n) = by_user.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                by_user.remove(&self.1);
            }
        }
    }
}

/// One message on its way to syslog.
#[derive(Debug, PartialEq)]
pub struct Entry {
    /// Facility and level, as in `<PRI>`.
    pub pri: u8,
    pub ident: Option<String>,
    pub pid: Option<u32>,
    pub msg: Vec<u8>,
}

/// The fields of one native protocol entry.
pub fn parse_native(mut data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let Some(nl) = data.iter().position(|&b| b == b'\n') else {
            break;
        };
        let line = &data[..nl];
        if let Some(eq) = line.iter().position(|&b| b == b'=') {
            out.push((
                String::from_utf8_lossy(&line[..eq]).into_owned(),
                line[eq + 1..].to_vec(),
            ));
            data = &data[nl + 1..];
        } else {
            // Binary field: name, newline, little-endian 64-bit size, data, newline.
            let rest = &data[nl + 1..];
            if rest.len() < 8 {
                break;
            }
            let size = u64::from_le_bytes(rest[..8].try_into().unwrap());
            let Some(end) = usize::try_from(size)
                .ok()
                .and_then(|s| s.checked_add(8))
                .filter(|&e| e < rest.len())
            else {
                break;
            };
            out.push((
                String::from_utf8_lossy(line).into_owned(),
                rest[8..end].to_vec(),
            ));
            data = &rest[end + 1..];
        }
    }
    out
}

/// The entry to forward from native fields, or None without a MESSAGE.
pub fn native_entry(fields: &[(String, Vec<u8>)]) -> Option<Entry> {
    let get = |k: &str| {
        fields
            .iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_slice())
    };
    let num = |k: &str| {
        get(k)
            .and_then(|v| std::str::from_utf8(v).ok())
            .and_then(|v| v.trim().parse::<u32>().ok())
    };
    let msg = get("MESSAGE")?.to_vec();
    let level = num("PRIORITY")
        .filter(|&p| p <= 7)
        .unwrap_or(LOG_INFO as u32) as u8;
    let facility = num("SYSLOG_FACILITY")
        .filter(|&f| f > 0 && f <= 23)
        .map(|f| (f as u8) << 3)
        .unwrap_or(LOG_USER);
    Some(Entry {
        pri: facility | level,
        ident: get("SYSLOG_IDENTIFIER").map(|v| String::from_utf8_lossy(v).into_owned()),
        pid: num("SYSLOG_PID"),
        msg,
    })
}

/// A stream connection's header.
#[derive(Debug, Default, PartialEq)]
pub struct StreamHeader {
    pub ident: String,
    pub unit: String,
    pub level: u8,
    pub level_prefix: bool,
}

impl StreamHeader {
    pub fn from_lines(lines: &[String]) -> StreamHeader {
        let line = |i: usize| {
            lines
                .get(i)
                .map(|s| s.trim_end_matches('\n').to_string())
                .unwrap_or_default()
        };
        StreamHeader {
            ident: line(0),
            unit: line(1),
            level: line(2).parse().ok().filter(|&l| l <= 7).unwrap_or(LOG_INFO),
            level_prefix: line(3) == "1",
        }
    }

    /// The entry for one line (newline already removed), or None if empty.
    pub fn entry(&self, mut line: &[u8], pid: Option<u32>) -> Option<Entry> {
        let mut pri = LOG_USER | self.level;
        if self.level_prefix {
            if let Some((p, rest)) = level_prefix(line) {
                pri = LOG_USER | p;
                line = rest;
            }
        }
        if line.is_empty() {
            return None;
        }
        let ident = [&self.ident, &self.unit]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned();
        Some(Entry {
            pri,
            ident,
            pid,
            msg: line.to_vec(),
        })
    }
}

/// A leading `<N>` and the rest. As journald's syslog_parse_priority()
/// without facility for stdout streams: a level only (0 to 7); `<30>` and
/// the like stay part of the message, and the facility is LOG_USER.
fn level_prefix(line: &[u8]) -> Option<(u8, &[u8])> {
    let rest = line.strip_prefix(b"<")?;
    let end = rest
        .iter()
        .position(|&b| b == b'>')
        .filter(|&e| (1..=3).contains(&e))?;
    let digits = &rest[..end];
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let p: u8 = std::str::from_utf8(digits)
        .ok()?
        .parse()
        .ok()
        .filter(|&p| p <= 7)?;
    Some((p, &rest[end + 1..]))
}

/// The datagram for /dev/log: `<PRI>IDENT[PID]: MESSAGE`. syslog adds the
/// time when it receives it.
pub fn format_syslog(e: &Entry) -> Vec<u8> {
    // One word, which also a name of blanks only isn't.
    let word = |s: &str| {
        let word: String = s
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_control() && *c != ':')
            .take(IDENT_MAX)
            .collect();
        (!word.is_empty()).then_some(word)
    };
    let ident = (e.ident.as_deref().and_then(word))
        .or_else(|| word(&comm(e.pid?)?))
        .unwrap_or_else(|| "unknown".into());
    let mut out = format!("<{}>{ident}", e.pri).into_bytes();
    if let Some(pid) = e.pid {
        out.extend_from_slice(format!("[{pid}]").as_bytes());
    }
    out.extend_from_slice(b": ");
    let msg = e.msg.strip_suffix(b"\n").unwrap_or(&e.msg);
    out.extend_from_slice(&msg[..msg.len().min(MSG_MAX)]);
    out
}

fn comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.is_empty())
}

/// On libc, not rustix: the kernel reports pid 0 for a peer outside our PID
/// namespace, and rustix's UCred holds a non-zero Pid. So does scm.rs.
fn peer_cred(s: &UnixStream) -> Option<libc::ucred> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0).then_some(cred)
}

/// Remove a stale socket file before binding; refuse anything else, and a
/// socket someone still listens on (journald, if it runs after all).
fn unlink_socket(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => {
            let live = UnixStream::connect(path).is_ok()
                || UnixDatagram::unbound().is_ok_and(|d| d.connect(path).is_ok());
            if live {
                return Err(format!("{}: in use (is journald running?)", path.display()));
            }
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))
        }
        Ok(_) => Err(format!("{}: exists and is not a socket", path.display())),
        Err(_) => Ok(()),
    }
}

/// The sockets passed as systemd does (LISTEN_FDS=2, LISTEN_PID): one
/// datagram and one stream socket, told apart by their type.
fn passed_sockets() -> Result<Option<(UnixDatagram, UnixListener)>, String> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let var = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
    if var("LISTEN_PID") != Some(std::process::id()) {
        return Ok(None);
    }
    if var("LISTEN_FDS") != Some(2) {
        return Err("LISTEN_FDS: expected 2 sockets".into());
    }
    let (mut dgram, mut stream) = (None, None);
    for fd in [3, 4] {
        // SAFETY: ours by the protocol, and nothing here has opened one yet.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let _ = rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC);
        rustix::io::ioctl_fionbio(&fd, false).map_err(|e| format!("a passed socket: {e}"))?;
        match sockopt::socket_type(&fd) {
            Ok(rustix::net::SocketType::DGRAM) => dgram = Some(UnixDatagram::from(fd)),
            Ok(rustix::net::SocketType::STREAM) => stream = Some(UnixListener::from(fd)),
            _ => {}
        }
    }
    dgram
        .zip(stream)
        .map(Some)
        .ok_or_else(|| "LISTEN_FDS: expected a datagram and a stream socket".into())
}

/// Turn `option` (SO_PASSRIGHTS) off: the kernel then refuses a message with
/// file descriptors in its sender's sendmsg() (EPERM), and none gets here.
fn refuse_fds(sock: &UnixDatagram, option: libc::c_int) -> std::io::Result<()> {
    let off: libc::c_int = 0;
    let r = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            &off as *const _ as *const libc::c_void,
            std::mem::size_of_val(&off) as libc::socklen_t,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// A message of the relay's own.
fn own(msg: String) -> Entry {
    Entry {
        pri: 5 << 3 | 4,
        ident: Some("initconvert-journal-relay".into()),
        pid: Some(std::process::id()),
        msg: msg.into_bytes(),
    }
}

impl Relay {
    pub fn new(dir: &Path, syslog: &Path) -> Result<Relay, String> {
        let out = UnixDatagram::unbound().map_err(|e| e.to_string())?;
        out.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Relay {
            dir: dir.to_path_buf(),
            syslog: syslog.to_path_buf(),
            out,
            limits: Mutex::default(),
            user: None,
        })
    }

    /// Forward an entry of the user `uid`, unless it had too many.
    fn send(&self, e: &Entry, uid: Option<u32>) {
        let mut limits = self.limits.lock().unwrap();
        let (goes, over) = limits.take(uid, Instant::now());
        if over > 0 {
            let uid = uid.unwrap_or_default();
            let what = format!("{over} messages of user {uid} left out, more than {BURST} in 30 s");
            self.forward(&mut limits, &own(what));
        }
        if goes {
            self.forward(&mut limits, e);
        }
    }

    fn forward(&self, limits: &mut Limits, e: &Entry) {
        // Not up yet, gone, or full: drop.
        let sent = |e: &Entry| self.out.send_to(&format_syslog(e), &self.syslog).is_ok();
        if !sent(e) {
            limits.lost = limits.lost.saturating_add(1);
        } else if limits.lost > 0 {
            let what = format!("{} messages lost: syslog had no room for them", limits.lost);
            if sent(&own(what)) {
                limits.lost = 0;
            }
        }
    }

    /// Bind both sockets, unless they were passed (mode 0666, like
    /// journald's), then serve them in threads.
    pub fn start(self) -> Result<(), String> {
        self.start_with(SO_PASSRIGHTS)
    }

    /// start(), with the socket option that refuses file descriptors (the
    /// tests give one that no kernel has).
    fn start_with(self, passrights: libc::c_int) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let sock_path = self.dir.join("socket");
        let stdout_path = self.dir.join("stdout");
        // Bound by who started the relay, and bound already in its last run.
        let passed = passed_sockets()?;
        let ours = passed.is_none();
        let (dgram, passed_listener) = match passed {
            Some((d, l)) => (d, Some(l)),
            None => {
                unlink_socket(&sock_path)?;
                unlink_socket(&stdout_path)?;
                (UnixDatagram::unbound().map_err(|e| e.to_string())?, None)
            }
        };
        // Before the bind: nobody can have sent anything yet. An error is
        // ENOPROTOOPT before Linux 6.16. Any other one is treated the same:
        // without the relay no message at all would arrive, and programs that
        // need its sockets wouldn't start.
        if let Err(e) = refuse_fds(&dgram, passrights) {
            eprintln!(
                "initconvert-journal-relay: the kernel can't refuse file descriptors \
                 (SO_PASSRIGHTS, Linux 6.16): {e}; a local user can block {}",
                sock_path.display()
            );
        }
        // Whose message it is: the kernel notes that when it is sent.
        let _ = sockopt::set_socket_passcred(&dgram, true);
        if ours {
            rustix::net::SocketAddrUnix::new(&sock_path)
                .and_then(|a| rustix::net::bind(&dgram, &a))
                .map_err(|e| format!("{}: {e}", sock_path.display()))?;
        }
        let listener = match passed_listener {
            Some(l) => l,
            None => UnixListener::bind(&stdout_path)
                .map_err(|e| format!("{}: {e}", stdout_path.display()))?,
        };
        for p in [&sock_path, &stdout_path] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o666))
                .map_err(|e| format!("{}: {e}", p.display()))?;
        }
        let _ = sockopt::set_socket_recv_buffer_size(&dgram, 8 << 20);

        // Before anything a client sent is read.
        if let Some(ids) = self.user {
            crate::user::become_user(ids).map_err(|e| format!("giving up root: {e}"))?;
        }

        let relay = Arc::new(self);
        let r = relay.clone();
        std::thread::spawn(move || loop {
            let Ok((data, fds, cred)) = crate::scm::recv_max(dgram.as_raw_fd(), DGRAM_MAX) else {
                continue;
            };
            let data = match fds.into_iter().next() {
                Some(fd) if data.is_empty() => read_from_start(std::fs::File::from(fd)),
                _ => data,
            };
            if let Some(mut e) = native_entry(&parse_native(&data)) {
                e.pid = e.pid.or(cred.filter(|c| c.pid > 0).map(|c| c.pid as u32));
                r.send(&e, cred.map(|c| c.uid));
            }
        });
        std::thread::spawn(move || {
            let streams = Arc::new(Streams::default());
            let mut told: Option<Instant> = None;
            for conn in listener.incoming() {
                let Ok(conn) = conn else {
                    // Out of fds: it stays so until a stream ends.
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                let Some(cred) = peer_cred(&conn) else {
                    continue;
                };
                // As journald's STDOUT_STREAMS_MAX: one thread per stream,
                // but not without bound (the socket is world-writable).
                let Some(stream) = streams.begin(cred.uid) else {
                    if told.is_none_or(|t| t.elapsed() >= INTERVAL) {
                        told = Some(Instant::now());
                        eprintln!(
                            "initconvert-journal-relay: too many stdout streams, refusing one of user {}",
                            cred.uid
                        );
                    }
                    continue;
                };
                let r = relay.clone();
                let _ = std::thread::Builder::new()
                    .stack_size(STREAM_STACK)
                    .spawn(move || {
                        r.serve_stream(conn, cred);
                        drop(stream);
                    });
            }
        });
        Ok(())
    }

    fn serve_stream(&self, conn: UnixStream, cred: libc::ucred) {
        let pid = (cred.pid > 0).then_some(cred.pid as u32);
        let mut reader = BufReader::new(conn);
        let mut header = Vec::new();
        let mut line = Vec::new();
        let _ = reader.get_ref().set_read_timeout(Some(HEADER_WAIT));
        while header.len() < 7 {
            line.clear();
            let mut limited = (&mut reader).take(HEADER_LINE_MAX);
            match limited.read_until(b'\n', &mut line) {
                Ok(_) if line.ends_with(b"\n") => {
                    header.push(String::from_utf8_lossy(&line).into_owned())
                }
                _ => return,
            }
        }
        if reader.get_ref().set_read_timeout(None).is_err() {
            return;
        }
        let header = StreamHeader::from_lines(&header);
        loop {
            line.clear();
            match (&mut reader).take(LINE_MAX).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let l = line.strip_suffix(b"\n").unwrap_or(&line);
                    if let Some(e) = header.entry(l, pid) {
                        self.send(&e, Some(cred.uid));
                    }
                }
            }
        }
    }
}

/// One fd per stream: the usual soft limit (1024) is below STREAMS_MAX.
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

/// One thread per stream: the limit doesn't count for root, but for `user`,
/// and the default depends on the memory.
fn raise_thread_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let enough = STREAMS_MAX as u64 + 64;
    let now = getrlimit(Resource::Nproc);
    let raised = |limit: Option<u64>| limit.map(|l| l.max(enough));
    let _ = setrlimit(
        Resource::Nproc,
        Rlimit {
            current: raised(now.current),
            maximum: raised(now.maximum),
        },
    );
}

/// Serve until killed, as `user` if there is one.
pub fn serve_forever(
    dir: &Path,
    syslog: &Path,
    ready_fd: Option<RawFd>,
    user: Option<(u32, u32)>,
) -> i32 {
    raise_fd_limit();
    if user.is_some() {
        raise_thread_limit();
    }
    let started = Relay::new(dir, syslog).and_then(|r| Relay { user, ..r }.start());
    if let Err(e) = started {
        eprintln!("initconvert-journal-relay: {e}");
        return 1;
    }
    if let Some(fd) = ready_fd {
        // s6 readiness notification (notification-fd).
        unsafe {
            libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(fd);
        }
    }
    loop {
        std::thread::park();
    }
}

/// The entry in a memfd (sd_journal_sendv() uses one for an entry too big
/// for a datagram), read from the start as journald does: the sender wrote
/// it with writev(), so the shared file offset is at its end. Regular files
/// only, as journald: reading a pipe whose writer stays open would block
/// this socket's only thread, and every sender once the socket's queue is
/// full (the socket is world-writable). None arrives after refuse_fds().
fn read_from_start(mut f: std::fs::File) -> Vec<u8> {
    if !f
        .metadata()
        .map(|m| m.file_type().is_file())
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let _ = f.seek(SeekFrom::Start(0));
    let _ = f.take(MEMFD_MAX).read_to_end(&mut buf);
    buf
}

#[cfg(test)]
mod random;

#[cfg(test)]
mod tests {
    use super::*;

    /// A running relay's directory, and the syslog socket it forwards to.
    pub(super) fn started(name: &str, passrights: libc::c_int) -> (PathBuf, UnixDatagram) {
        let dir = std::env::temp_dir().join(format!(
            "uinitconverter-relay-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let syslog = UnixDatagram::bind(&log).unwrap();
        syslog
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let relay = Relay::new(&dir, &log).unwrap();
        relay.start_with(passrights).unwrap();
        (dir, syslog)
    }

    /// The whole path: a client's datagram and stream reach syslog, with the
    /// sender's pid from the credentials (SO_PASSCRED set on the socket).
    #[test]
    fn relays_to_syslog_with_the_senders_pid() {
        let (dir, syslog) = started("e2e", SO_PASSRIGHTS);
        let me = std::process::id();
        let mut buf = [0u8; 256];

        let c = UnixDatagram::unbound().unwrap();
        c.send_to(b"SYSLOG_IDENTIFIER=t\nMESSAGE=hello\n", dir.join("socket"))
            .unwrap();
        let n = syslog.recv(&mut buf).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&buf[..n]),
            format!("<14>t[{me}]: hello")
        );

        use std::io::Write;
        let mut s = UnixStream::connect(dir.join("stdout")).unwrap();
        s.write_all(b"t2\n\n6\n0\n0\n0\n0\nline\n").unwrap();
        let n = syslog.recv(&mut buf).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&buf[..n]),
            format!("<14>t2[{me}]: line")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn users_have_a_share_of_the_streams() {
        let streams = Arc::new(Streams::default());
        let of = |uid, n| (0..n).map(|_| streams.begin(uid)).collect::<Vec<_>>();
        let first = of(1000, USER_STREAMS_MAX);
        assert!(first.iter().all(Option::is_some) && streams.begin(1000).is_none());
        let others: Vec<_> = (1..4).map(|u| of(1000 + u, USER_STREAMS_MAX)).collect();
        assert!(streams.begin(2000).is_none() && streams.begin(0).is_some());
        drop((first, others));
        assert!(streams.begin(1000).is_some());
        assert!(streams.0.lock().unwrap().is_empty());
    }

    #[test]
    fn users_have_a_share_of_the_messages() {
        let mut l = Limits::default();
        let now = Instant::now();
        for _ in 0..BURST {
            assert_eq!(l.take(Some(1000), now), (true, 0));
        }
        for _ in 0..3 {
            assert_eq!(l.take(Some(1000), now), (false, 0));
            assert_eq!(l.take(Some(0), now), (true, 0));
            assert_eq!(l.take(Some(1001), now), (true, 0));
        }
        assert_eq!(l.take(Some(1000), now + INTERVAL), (true, 3));
    }

    /// What syslog has no room for is counted, and told when it has again.
    #[test]
    fn lost_messages_are_told() {
        let (dir, syslog) = started("lost", SO_PASSRIGHTS);
        let relay = Relay::new(&dir, &dir.join("log")).unwrap();
        syslog.set_nonblocking(true).unwrap();
        let e = own("x".into());
        while relay.limits.lock().unwrap().lost < 2 {
            relay.send(&e, Some(0));
        }
        let mut buf = [0u8; 256];
        while syslog.recv(&mut buf).is_ok() {}
        relay.send(&e, Some(0));
        syslog.recv(&mut buf).unwrap();
        let n = syslog.recv(&mut buf).unwrap();
        let told = String::from_utf8_lossy(&buf[..n]);
        assert!(told.contains("2 messages lost"), "{told}");
        assert_eq!(relay.limits.lock().unwrap().lost, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_header_ends_the_stream() {
        use std::io::Write;
        let (dir, _syslog) = started("header", SO_PASSRIGHTS);
        let mut s = UnixStream::connect(dir.join("stdout")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&vec![b'x'; HEADER_LINE_MAX as usize + 1])
            .unwrap();
        // Closed with bytes unread: an end, or a reset.
        match s.read(&mut [0u8; 1]) {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A memfd holding `data`, its offset at the end, as after the sender's
    /// writev().
    fn memfd(data: &[u8]) -> std::fs::File {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        let fd = unsafe { libc::memfd_create(c"entry".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(data).unwrap();
        f
    }

    /// As sd_journal_sendv() sends an entry too big for a datagram.
    fn send_memfd(dir: &Path, data: &[u8]) -> rustix::io::Result<usize> {
        use rustix::net::*;
        use std::os::fd::AsFd;
        let f = memfd(data);
        let fds = [f.as_fd()];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        sendmsg_addr(
            UnixDatagram::unbound().unwrap(),
            &SocketAddrUnix::new(dir.join("socket")).unwrap(),
            &[],
            &mut control,
            SendFlags::empty(),
        )
    }

    #[test]
    fn a_sender_of_fds_gets_an_error() {
        let refused = refuse_fds(&UnixDatagram::unbound().unwrap(), SO_PASSRIGHTS);
        if refused.is_err_and(|e| e.raw_os_error() == Some(libc::ENOPROTOOPT)) {
            eprintln!("skipped: this kernel has no SO_PASSRIGHTS");
            return;
        }
        let (dir, syslog) = started("refused", SO_PASSRIGHTS);
        assert_eq!(
            send_memfd(&dir, b"SYSLOG_IDENTIFIER=t\nMESSAGE=big\n"),
            Err(rustix::io::Errno::PERM)
        );
        // What's sent without one still arrives, a long message cut.
        let c = UnixDatagram::unbound().unwrap();
        let long = "m".repeat(100 * 1024);
        for msg in ["next", &long] {
            let entry = format!("SYSLOG_IDENTIFIER=t\nMESSAGE={msg}\n");
            c.send_to(entry.as_bytes(), dir.join("socket")).unwrap();
            let mut buf = vec![0; 2 * MSG_MAX];
            let n = syslog.recv(&mut buf).unwrap();
            let cut = &msg[..msg.len().min(MSG_MAX)];
            let want = format!("<14>t[{}]: {cut}", std::process::id());
            assert!(buf[..n] == *want.as_bytes(), "{n} bytes");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A kernel before Linux 6.16 answers as this one does for an option it
    /// doesn't have: the relay starts, and takes an entry in a memfd.
    #[test]
    fn without_the_option_a_memfd_is_read() {
        let unknown = 0x7fff;
        let e = refuse_fds(&UnixDatagram::unbound().unwrap(), unknown).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOPROTOOPT));
        let (dir, syslog) = started("fallback", unknown);
        send_memfd(&dir, b"SYSLOG_IDENTIFIER=t\nMESSAGE=big\n").unwrap();
        let mut buf = [0u8; 256];
        let n = syslog.recv(&mut buf).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&buf[..n]),
            format!("<14>t[{}]: big", std::process::id())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The kernel doubles what it's given; the size must get there unchanged.
    #[test]
    fn the_receive_buffer_size_is_set() {
        let (a, _b) = UnixDatagram::pair().unwrap();
        sockopt::set_socket_recv_buffer_size(&a, 4096).unwrap();
        let (mut got, mut len) = (0 as libc::c_int, 4 as libc::socklen_t);
        let r = unsafe {
            libc::getsockopt(
                a.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &mut got as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        assert_eq!((r, got), (0, 8192));
    }

    #[test]
    fn the_peers_pid() {
        let (a, _b) = UnixStream::pair().unwrap();
        let pid = peer_cred(&a).map(|c| c.pid as u32);
        assert_eq!(pid, Some(std::process::id()));
    }

    /// The kernel reports pid 0 for a sender it has no pid for: here a
    /// datagram sent before the receiver set SO_PASSCRED. This is why scm.rs
    /// stays on libc: rustix's UCred holds a non-zero Pid.
    #[test]
    fn credentials_with_pid_zero_are_read() {
        let (a, b) = UnixDatagram::pair().unwrap();
        a.send(b"early").unwrap();
        sockopt::set_socket_passcred(&b, true).unwrap();
        a.send(b"late").unwrap();
        let (data, _, cred) = crate::scm::recv_max(b.as_raw_fd(), 64).unwrap();
        assert_eq!((data.as_slice(), cred.unwrap().pid), (&b"early"[..], 0));
        let (data, _, cred) = crate::scm::recv_max(b.as_raw_fd(), 2).unwrap();
        assert_eq!(data, b"la", "cut to the buffer");
        assert_eq!(cred.unwrap().pid, std::process::id() as i32);
    }

    #[test]
    fn memfd_from_start() {
        assert_eq!(read_from_start(memfd(b"MESSAGE=big\n")), b"MESSAGE=big\n");
        // Not a regular file: ignored at once, not read until EOF.
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(read_from_start(std::fs::File::from(std::os::fd::OwnedFd::from(a))).is_empty());
    }

    #[test]
    fn native_fields() {
        let mut d = b"PRIORITY=3\nSYSLOG_IDENTIFIER=dbus-broker-launch\nMESSAGE".to_vec();
        d.extend_from_slice(b"\n");
        d.extend_from_slice(&5u64.to_le_bytes());
        d.extend_from_slice(b"a\nb c\nCODE_LINE=12\n");
        let f = parse_native(&d);
        assert_eq!(f.len(), 4);
        assert_eq!(f[2], ("MESSAGE".into(), b"a\nb c".to_vec()));
        let e = native_entry(&f).unwrap();
        assert_eq!(e.pri, LOG_USER | 3);
        assert_eq!(e.ident.as_deref(), Some("dbus-broker-launch"));
        assert_eq!(
            format_syslog(&Entry { pid: Some(7), ..e }),
            b"<11>dbus-broker-launch[7]: a\nb c"
        );
        // A size running past the end stops the parse.
        let mut bad = b"MESSAGE\n".to_vec();
        bad.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(parse_native(&bad).is_empty());
        assert_eq!(native_entry(&parse_native(b"PRIORITY=3\n")), None);
        let e = native_entry(&parse_native(b"MESSAGE=x\nSYSLOG_FACILITY=4\nPRIORITY=9\n")).unwrap();
        assert_eq!(e.pri, (4 << 3) | LOG_INFO);
    }

    #[test]
    fn stream_lines() {
        let lines: Vec<String> = ["gnome-shell\n", "\n", "6\n", "1\n", "0\n", "0\n", "0\n"]
            .map(String::from)
            .to_vec();
        let h = StreamHeader::from_lines(&lines);
        assert_eq!(
            h,
            StreamHeader {
                ident: "gnome-shell".into(),
                unit: "".into(),
                level: 6,
                level_prefix: true
            }
        );
        assert_eq!(h.entry(b"<3>oops", Some(9)).unwrap().pri, LOG_USER | 3);
        // A facility is not taken from a stream: the prefix stays.
        let e = h.entry(b"<30>daemon", None).unwrap();
        assert_eq!(
            (e.pri, e.msg.as_slice()),
            (LOG_USER | 6, b"<30>daemon".as_slice())
        );
        assert_eq!(h.entry(b"<x>plain", None).unwrap().msg, b"<x>plain");
        assert_eq!(h.entry(b"", None), None);
        let e = h.entry(b"hello", Some(9)).unwrap();
        assert_eq!(format_syslog(&e), b"<14>gnome-shell[9]: hello");
    }
}
