//! Without journald (JOURNAL=no): journald's client sockets in
//! /run/systemd/journal, which initconvert-journal-relay (a separate project)
//! forwards to the syslog.
//!
//! Programs connect to them once and keep that connection, dbus-broker-launch
//! for one. So the sockets outlive the relay, as journald's do with systemd:
//! they are bound here, a copy stays in the fd store, and each start of the
//! relay gets them as LISTEN_FDS. A socket without a reader is worse than none,
//! as its queue (net.unix.max_dgram_qlen messages) fills and every program that
//! logs then waits. A relay that can't run is therefore replaced by a reader
//! that discards, and `finish` drops the sockets of a service that is to stay
//! down.

use std::fs;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::{Duration, Instant};

use uinitconverter_base::config::{Config, DEFAULT_RUN_DIR, LIBEXEC};
use uinitconverter_base::fdstore;
use uinitconverter_base::util::{lookup_user, recent_deaths, wanted_up};

/// The sockets' key in the fd store. No unit has this name: units end in
/// their type.
const KEY: &str = "journal-relay#sockets";
const NATIVE: &str = "socket";
const STREAMS: &str = "stdout";
/// The relay's own user (its package creates it).
const USER: &str = "uinitconverter-relay";
/// For everything a start asks the store, and for each try when it doesn't
/// answer.
const STORE_WAIT: Duration = Duration::from_secs(2);
/// So many deaths within this time (usec): the relay can't run.
const DEATHS: usize = 3;
const DEATHS_USEC: u64 = 10_000_000;
/// How long to discard messages before the relay is tried again.
const DISCARD_SECS: u32 = 60;
/// Linux 6.16; not in the libc crate. The same number on x86_64 and aarch64.
const SO_PASSRIGHTS: libc::c_int = 83;

fn say(msg: &str) {
    super::say("journal-relay", msg);
}

/// Where everything is; the tests have their own.
struct Setup {
    dir: PathBuf,
    store: PathBuf,
    /// The relay and its own arguments.
    relay: Vec<String>,
}

impl Setup {
    /// ARGS: nothing, or STORE DIR RELAY [ARG...].
    fn new(args: &[String]) -> Setup {
        if let [store, dir, relay @ ..] = args {
            return Setup {
                dir: dir.into(),
                store: store.into(),
                relay: relay.to_vec(),
            };
        }
        let run_dir = Config::load(None)
            .map(|c| c.run_dir)
            .unwrap_or_else(|_| DEFAULT_RUN_DIR.into());
        Setup {
            dir: "/run/systemd/journal".into(),
            store: run_dir.join("fdstore"),
            relay: vec![format!("{LIBEXEC}/initconvert-journal-relay")],
        }
    }
}

/// The native (datagram) and the stream socket.
struct Sockets {
    native: OwnedFd,
    streams: OwnedFd,
}

/// Remove a socket file that nothing listens on; journald may run after all.
fn remove_stale(path: &Path) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => {
            let live = UnixStream::connect(path).is_ok()
                || UnixDatagram::unbound().is_ok_and(|d| d.connect(path).is_ok());
            if live {
                return Err(format!("{}: in use (is journald running?)", path.display()));
            }
            fs::remove_file(path).map_err(err)
        }
        Ok(_) => Err(format!("{}: exists and is not a socket", path.display())),
        Err(_) => Ok(()),
    }
}

/// Bind a socket for root only: the relay opens it to everyone once it has
/// set its options, before which nobody else may send. The native one refuses
/// file descriptors from the start, as closing one can stop whoever reads (a
/// file on the sender's own FUSE mount); older kernels can't.
fn bind(path: &Path, name: &str) -> Result<OwnedFd, String> {
    remove_stale(path)?;
    // SAFETY: umask only swaps a number; nothing else runs in this process.
    let old = unsafe { libc::umask(0o177) };
    let sock = if name == NATIVE {
        UnixDatagram::bind(path).map(OwnedFd::from)
    } else {
        UnixListener::bind(path).map(OwnedFd::from)
    };
    unsafe { libc::umask(old) };
    let sock = sock.map_err(|e| format!("{}: {e}", path.display()))?;
    if name == NATIVE {
        let off: libc::c_int = 0;
        // SAFETY: a number of ours and its size.
        unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                SO_PASSRIGHTS,
                (&raw const off).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    Ok(sock)
}

/// What the store holds, and whether it answers. If it doesn't, this waits for
/// it: new sockets would leave the held ones, and the clients on them, without
/// a reader for good. Not at boot, when nothing is bound yet.
fn held(at: &Setup) -> (Vec<(String, OwnedFd)>, bool) {
    let mut told = false;
    loop {
        // No store at all is an answer too: what it held went with it.
        let e = match fdstore::get_until(&at.store, KEY, Some(Instant::now() + STORE_WAIT)) {
            Ok(held) => return (held, true),
            Err(e) => e,
        };
        if ![NATIVE, STREAMS].iter().any(|n| at.dir.join(n).exists()) {
            say(&format!("{e}: a restart will cut off who is connected"));
            return (Vec::new(), false);
        }
        if !told {
            say(&format!("{e}: waiting for the store"));
            told = true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The sockets the store holds, and new ones for those it doesn't, which it
/// gets to hold.
fn sockets(at: &Setup) -> Result<Sockets, String> {
    fs::create_dir_all(&at.dir).map_err(|e| format!("{}: {e}", at.dir.display()))?;
    let (mut held, answers) = held(at);
    let until = Some(Instant::now() + STORE_WAIT);
    let mut one = |name: &str| {
        let path = at.dir.join(name);
        let kept = held.iter().position(|(n, _)| n == name);
        match kept.map(|i| held.swap_remove(i).1) {
            Some(fd) if path.exists() => return Ok(fd),
            // Nobody can connect to it any more.
            Some(_) => fdstore::del_until(&at.store, KEY, Some(name), until),
            None => {}
        }
        let fd = bind(&path, name)?;
        if answers {
            if let Err(e) = fdstore::put_until(&at.store, KEY, name, fd.as_fd(), 2, until) {
                say(&format!("{e}: a restart will cut off who is connected"));
            }
        }
        Ok::<_, String>(fd)
    };
    Ok(Sockets {
        native: one(NATIVE)?,
        streams: one(STREAMS)?,
    })
}

/// A copy of `fd` from 10 on, away from 3 and 4; None if it isn't open.
fn above(fd: RawFd) -> Option<RawFd> {
    // SAFETY: fcntl with a number.
    let r = unsafe { libc::fcntl(fd, libc::F_DUPFD, 10) };
    (r >= 0).then_some(r)
}

/// `initconvert svc journal-relay`. s6's readiness pipe stays fd 3 for s6 (a
/// database of before is booted with this program too) and is moved here.
pub fn run(args: &[String]) -> ! {
    let at = Setup::new(args);
    let ready = above(3);
    let socks = sockets(&at).unwrap_or_else(|e| {
        say(&e);
        exit(1)
    });
    let installed = Path::new(&at.relay[0]).exists();
    if !installed {
        discard(&at, socks, ready, "the relay is not installed", 0);
    }
    if recent_deaths(DEATHS_USEC).is_some_and(|n| n >= DEATHS) {
        let why = format!("the relay ended {DEATHS} times within 10 s");
        discard(&at, socks, ready, &why, DISCARD_SECS);
    }
    let (Some(native), Some(streams)) = (
        above(socks.native.as_raw_fd()),
        above(socks.streams.as_raw_fd()),
    ) else {
        say("out of file descriptors");
        exit(1)
    };
    // SAFETY: 3 and 4 are the pipe's old place and nothing that is used below:
    // everything needed was copied above them.
    unsafe {
        libc::dup2(native, 3);
        libc::dup2(streams, 4);
        libc::close(native);
        libc::close(streams);
    }
    std::env::set_var("LISTEN_FDS", "2");
    std::env::set_var("LISTEN_PID", std::process::id().to_string());
    let ready = ready.map(|fd| fd.to_string());
    let mut a: Vec<&str> = at.relay[1..].iter().map(String::as_str).collect();
    if let Some(fd) = &ready {
        a.extend(["--ready-fd", fd]);
    }
    super::exec(&at.relay[0], &a)
}

/// In the relay's place: take what is sent and forget it, for `secs` seconds
/// (0: until stopped), as the relay's user. Without the stream socket: a
/// program that finds none does without, one that has a stream nobody reads
/// waits.
fn discard(at: &Setup, socks: Sockets, ready: Option<RawFd>, why: &str, secs: u32) -> ! {
    say(&format!("{why}: messages to journald's sockets are lost"));
    let until = Some(Instant::now() + STORE_WAIT);
    fdstore::del_until(&at.store, KEY, Some(STREAMS), until);
    drop(socks.streams);
    let _ = fs::set_permissions(at.dir.join(NATIVE), fs::Permissions::from_mode(0o666));
    // SAFETY: descriptors of this process, and one byte.
    unsafe {
        libc::dup2(socks.native.as_raw_fd(), 0);
        if let Some(fd) = ready {
            libc::write(fd, b"\n".as_ptr().cast(), 1);
            libc::close(fd);
        }
        libc::close(3);
    }
    let me = std::env::current_exe().unwrap_or_else(|_| "/proc/self/exe".into());
    let me = me.to_string_lossy();
    let secs = secs.to_string();
    let reader = [&*me, "svc", "journal-discard", &secs];
    // SAFETY: no arguments, no failure.
    if unsafe { libc::geteuid() } == 0 && lookup_user(USER).is_some() {
        super::exec("s6-setuidgid", &[&[USER], &reader[..]].concat())
    }
    super::exec(reader[0], &reader[1..])
}

/// `initconvert svc journal-discard SECS`: the reader, with the socket as its
/// standard input. SIGALRM ends it, and s6 tries the relay again.
pub fn discard_main(args: &[String]) -> ! {
    let secs = args.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut buf = [0u8; 256];
    // SAFETY: fd 0 and a buffer of ours. A message's descriptors are closed by
    // the kernel, as no room is given for them.
    unsafe {
        let flags = libc::fcntl(0, libc::F_GETFL);
        libc::fcntl(0, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        libc::alarm(secs);
        loop {
            // 0 is an empty message, not an end.
            if libc::read(0, buf.as_mut_ptr().cast(), buf.len()) < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    say(&e.to_string());
                    exit(1);
                }
            }
        }
    }
}

/// The service's `finish`: a relay that is to stay down leaves no socket
/// behind that nobody reads.
pub fn finish(args: &[String]) -> ! {
    if !wanted_up() {
        let until = Some(Instant::now() + 2 * STORE_WAIT);
        fdstore::del_until(&Setup::new(args).store, KEY, None, until);
    }
    exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a process of its own: bind() sets the umask, which the other tests'
    /// threads share.
    #[test]
    fn sockets_start_closed_and_refuse_descriptors() {
        let me = std::env::current_exe().unwrap();
        let test = "svc::journal_relay::tests::binds";
        let out = std::process::Command::new(me)
            .args(["--ignored", "--exact", test])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("1 passed"), "{said}");
    }

    #[test]
    #[ignore = "run by the test above"]
    fn binds() {
        let d = std::env::temp_dir().join(format!("uinitconverter-jr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        for name in [NATIVE, STREAMS] {
            let path = d.join(name);
            let first = bind(&path, name).unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
            assert!(bind(&path, name).unwrap_err().contains("in use"), "{name}");
            if name == NATIVE {
                let (mut on, mut len): (libc::c_int, libc::socklen_t) = (0, 4);
                // SAFETY: a number of ours and its size.
                let r = unsafe {
                    libc::getsockopt(
                        first.as_raw_fd(),
                        libc::SOL_SOCKET,
                        SO_PASSRIGHTS,
                        (&raw mut on).cast(),
                        &mut len,
                    )
                };
                // An older kernel doesn't know it.
                assert!(r != 0 || on == 0);
            }
            drop(first);
            // What a relay left behind is replaced.
            bind(&path, name).unwrap();
        }
        fs::remove_dir_all(&d).unwrap();
    }
}
