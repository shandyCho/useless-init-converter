//! Readiness helpers that outlive exec(): Type=notify, Type=dbus and Type=exec.

use super::*;
use crate::supervisor;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

/// Whom forward_signal() signals: a pidfd, so that never another process
/// gets it that has the PID by then; the PID itself only without one.
static FORWARD_PID: AtomicI32 = AtomicI32::new(0);
static FORWARD_FD: AtomicI32 = AtomicI32::new(-1);

/// Forward signals to `pid` from now on; 0: to nobody.
pub(super) fn forward_to(pid: i32) {
    FORWARD_PID.store(0, SeqCst);
    let old = FORWARD_FD.swap(-1, SeqCst);
    if old >= 0 {
        unsafe { libc::close(old) };
    }
    if pid <= 0 {
        return;
    }
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    // Gone already: nobody.
    if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return;
    }
    FORWARD_FD.store(fd, SeqCst);
    FORWARD_PID.store(pid, SeqCst);
}

pub(super) static WOKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) extern "C" fn wake_signal(_: libc::c_int) {
    WOKEN.store(true, SeqCst);
}

/// KillSignal=, and whether a signal that ends the service has come: see
/// Runner::forward_signals() and remain().
pub(super) static KILL_SIGNAL: AtomicI32 = AtomicI32::new(libc::SIGTERM);
pub(super) static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) extern "C" fn forward_signal(sig: libc::c_int) {
    if [libc::SIGTERM, libc::SIGINT, libc::SIGQUIT].contains(&sig)
        || sig == KILL_SIGNAL.load(SeqCst)
    {
        TOLD.store(true, SeqCst);
    }
    let pid = FORWARD_PID.load(SeqCst);
    let fd = FORWARD_FD.load(SeqCst);
    let none = std::ptr::null::<libc::siginfo_t>();
    if pid > 0 && fd >= 0 {
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, sig, none, 0) };
    } else if pid > 0 {
        unsafe { libc::kill(pid, sig) };
    }
}

/// A oneshot's `up` was told to stop (SIGTERM): see Runner::stop_on_sigterm().
pub(super) static UP_STOPPED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) extern "C" fn stop_up(sig: libc::c_int) {
    UP_STOPPED.store(true, SeqCst);
    forward_signal(sig);
}

/// How long after TimeoutStartSec= a start that EXTEND_TIMEOUT_USEC= extends
/// still holds up s6-rc, whose lock every other start and stop needs. The
/// service goes on starting; only the wait for it ends.
const S6_RC_WAIT_USEC: u64 = 600_000_000;

/// How many messages are read after the main process has exited.
const AFTER_DEATH_MAX: u32 = 1000;

/// How many messages' descriptors may be waiting to be closed.
const CLOSERS_MAX: usize = 16;

/// Read the waiting message in a process of its own, which gives its
/// descriptors to `f` and ends with them: closing one can take as long as its
/// sender likes, and the helper keeps the start's limits. Returns that
/// process once `f` is done.
fn take_elsewhere(
    sock: i32,
    notify: Option<i32>,
    f: impl FnOnce(&[std::os::fd::OwnedFd]),
) -> std::io::Result<i32> {
    use std::io::Read;
    let (mut done, held) = std::io::pipe()?;
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if pid == 0 {
        // It can stay for long: without the service's readiness and socket.
        if let Some(n) = notify {
            unsafe { libc::close(n) };
        }
        let got = crate::fdstore::recv(sock);
        unsafe { libc::close(sock) };
        if let Ok((_, fds, _)) = &got {
            f(fds);
        }
        drop(held);
        unsafe { libc::_exit(0) };
    }
    drop(held);
    let _ = done.read(&mut [0]);
    Ok(pid)
}

/// Whether the process of a pidfd has exited.
pub(super) fn exited(pidfd: i32) -> bool {
    let mut p = libc::pollfd {
        fd: pidfd,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, 0) > 0 && p.revents != 0 }
}

/// The Type=notify helper: receives on NOTIFY_SOCKET for as long as the
/// service runs, relays READY=1 to s6 and records STATUS=, MAINPID=,
/// RELOADING=1, EXTEND_TIMEOUT_USEC= and FDSTORE=. It re-executes the runner
/// (`notify-helper`, internal) with these on its command line.
pub struct NotifyHelper {
    /// The bound notify socket.
    fd: i32,
    /// s6's readiness pipe.
    notify: Option<i32>,
    main_pid: u32,
    unit_uid: Option<u32>,
    /// NotifyAccess=all (see notify_sender_ok).
    access_all: bool,
    timeout_us: Option<u64>,
    st_dir: PathBuf,
    store: PathBuf,
    unit_id: String,
    fdstore_max: usize,
    notify_reload: bool,
    /// The socket's path (or @abstract name), removed at the end. Crosses
    /// exec() in the environment: every user can read a command line.
    path: String,
    /// The unit has ExecStartPost=.
    post: bool,
    config: PathBuf,
}

impl NotifyHelper {
    pub(super) fn to_args(&self) -> Vec<String> {
        let opt = |v: Option<String>| v.unwrap_or_else(|| "-".into());
        let mut a = vec![
            "notify-helper".to_string(),
            "--fd".into(),
            self.fd.to_string(),
            "--notify-fd".into(),
            opt(self.notify.map(|f| f.to_string())),
            "--main-pid".into(),
            self.main_pid.to_string(),
            "--uid".into(),
            opt(self.unit_uid.map(|u| u.to_string())),
            "--timeout-us".into(),
            opt(self.timeout_us.map(|t| t.to_string())),
            "--state".into(),
            self.st_dir.display().to_string(),
            "--store".into(),
            self.store.display().to_string(),
            "--fdstore-max".into(),
            self.fdstore_max.to_string(),
            "--config-file".into(),
            self.config.display().to_string(),
        ];
        if self.access_all {
            a.push("--access-all".into());
        }
        if self.notify_reload {
            a.push("--reload".into());
        }
        if self.post {
            a.push("--post".into());
        }
        // Last, so `pgrep -f '... --unit NAME$'` finds it.
        a.push("--unit".into());
        a.push(self.unit_id.clone());
        a
    }

    pub fn from_args(args: &[String]) -> Result<NotifyHelper, String> {
        let mut h = NotifyHelper {
            fd: -1,
            notify: None,
            main_pid: 0,
            unit_uid: None,
            access_all: false,
            timeout_us: None,
            st_dir: PathBuf::new(),
            store: PathBuf::new(),
            unit_id: String::new(),
            fdstore_max: 0,
            notify_reload: false,
            path: String::new(),
            post: false,
            config: PathBuf::new(),
        };
        let mut it = args.iter();
        while let Some(k) = it.next() {
            if k == "--access-all" {
                h.access_all = true;
                continue;
            }
            if k == "--reload" {
                h.notify_reload = true;
                continue;
            }
            if k == "--post" {
                h.post = true;
                continue;
            }
            let v = it.next().ok_or_else(|| format!("{k} needs a value"))?;
            let num = |v: &str| v.parse::<u64>().map_err(|_| format!("{k}: bad number {v}"));
            let opt = |v: &str| if v == "-" { Ok(None) } else { num(v).map(Some) };
            match k.as_str() {
                "--fd" => h.fd = num(v)? as i32,
                "--notify-fd" => h.notify = opt(v)?.map(|f| f as i32),
                "--main-pid" => h.main_pid = num(v)? as u32,
                "--uid" => h.unit_uid = opt(v)?.map(|u| u as u32),
                "--timeout-us" => h.timeout_us = opt(v)?,
                "--state" => h.st_dir = PathBuf::from(v),
                "--store" => h.store = PathBuf::from(v),
                "--fdstore-max" => h.fdstore_max = num(v)? as usize,
                "--config-file" => h.config = PathBuf::from(v),
                "--unit" => h.unit_id = v.clone(),
                _ => return Err(format!("unknown option {k}")),
            }
        }
        if h.fd < 0 || h.main_pid == 0 || h.unit_id.is_empty() {
            return Err("--fd, --main-pid and --unit are required".into());
        }
        Ok(h)
    }

    /// exec() the runner as `notify-helper`; returns only on failure.
    pub(super) fn exec(&self) {
        // The installed path, so ps shows initconvert-runner; after an
        // update replaced it, /proc/self/exe still is this binary.
        let exe = std::env::current_exe()
            .ok()
            .filter(|p| !p.to_string_lossy().ends_with(" (deleted)"))
            .unwrap_or_else(|| PathBuf::from("/proc/self/exe"));
        let mut argv: Vec<CString> = vec![cstr("initconvert-runner")];
        argv.extend(self.to_args().iter().map(|a| cstr(a)));
        let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let path = cstr(&exe.display().to_string());
        std::env::set_var("NOTIFY_SOCKET", &self.path);
        unsafe {
            for fd in [Some(self.fd), self.notify].into_iter().flatten() {
                libc::fcntl(fd, libc::F_SETFD, 0);
            }
            libc::execv(path.as_ptr(), ptrs.as_ptr());
        }
        std::env::remove_var("NOTIFY_SOCKET");
        eprintln!(
            "uinitconverter[{}]: notify helper: exec {}: {}",
            self.unit_id,
            exe.display(),
            errno()
        );
    }

    /// The receive loop; `after_ready` runs once READY=1 came (ExecStartPost=).
    pub(super) fn run(&self, after_ready: &dyn Fn(u32)) {
        let (fd, notify, main_pid, unit_uid) = (self.fd, self.notify, self.main_pid, self.unit_uid);
        let (store, unit_id, fdstore_max) = (&self.store, &self.unit_id, self.fdstore_max);
        let st = UnitState::new(self.st_dir.clone());
        let invocation = st.get(keys::INVOCATION).unwrap_or_default();
        // Present only with a helper that counts reloads, so cmd_reload
        // doesn't wait on a service started by an older binary.
        if self.notify_reload {
            st.set(
                keys::RELOADS_DONE,
                &st.get_u64(keys::RELOADS_DONE).to_string(),
            );
        }
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, main_pid as i32, 0) } as i32;
        let (mut ready, mut reloading, mut refused) = (false, false, false);
        let mut after_death = 0;
        let notify = std::cell::Cell::new(notify);
        let release = |reason: Option<&str>| {
            if let Some(r) = reason {
                st.set(keys::START_FAILED, r);
            }
            if let Some(nfd) = notify.take() {
                unsafe {
                    libc::write(nfd, b"\n".as_ptr() as *const libc::c_void, 1);
                    libc::close(nfd);
                }
            }
        };
        let mut deadline = self
            .timeout_us
            .map(|t| util::now_monotonic_usec().saturating_add(t));
        let mut s6_until = deadline.map(|d| d.saturating_add(S6_RC_WAIT_USEC));
        // take_elsewhere()'s processes. With too many, messages wait.
        let mut closers: Vec<i32> = Vec::new();
        loop {
            closers
                .retain(|&p| unsafe { libc::waitpid(p, std::ptr::null_mut(), libc::WNOHANG) == 0 });
            let mut pfds = [
                libc::pollfd {
                    fd: if closers.len() < CLOSERS_MAX { fd } else { -1 },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: pidfd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if pidfd >= 0 { 2 } else { 1 };
            let wait = match (ready, deadline) {
                _ if pidfd < 0 => 1000,
                // Up to the next ms: 0 would poll without a pause before it.
                (false, Some(d)) => d
                    .min(s6_until.unwrap_or(d))
                    .saturating_sub(util::now_monotonic_usec())
                    .div_ceil(1000)
                    .min(i32::MAX as u64) as i32,
                // -1 blocks until a message arrives or the service exits.
                _ => -1,
            };
            let wait = match wait {
                w if closers.is_empty() => w,
                -1 => 1000,
                w => w.min(1000),
            };
            unsafe { libc::poll(pfds.as_mut_ptr(), nfds, wait) };
            let died = if pidfd >= 0 {
                pfds[1].revents != 0
            } else {
                (unsafe { libc::kill(main_pid as i32, 0) }) < 0
            };
            // The start's limits, whatever is in the socket: any user can
            // keep sending, and no message puts them off but the service's.
            let now = util::now_monotonic_usec();
            if !ready && deadline.is_some_and(|d| now >= d) {
                // TimeoutStartSec=: fail the start and terminate the service.
                st.set(keys::RESULT, result::TIMEOUT);
                release(Some("start timeout"));
                let same = || pidfd < 0 || !exited(pidfd);
                util::signal_checked(main_pid, libc::SIGTERM, same);
                ready = true;
            } else if !ready && s6_until.is_some_and(|d| now >= d) {
                eprintln!("uinitconverter[{unit_id}]: still starting (EXTEND_TIMEOUT_USEC=): the units ordered after it don't wait any longer");
                release(None);
                s6_until = None;
            }
            after_death += u32::from(died);
            // What the service sent before it exited still counts, within reason.
            let waiting = pfds[0].revents & libc::POLLIN != 0;
            if waiting && after_death <= AFTER_DEATH_MAX {
                // It stays in the queue until its descriptors are dealt with.
                let Ok((data, with_fds, cred)) = crate::fdstore::peek(fd) else {
                    continue;
                };
                // The current main process: PAMName='s child, or a MAINPID=.
                let current = st.process(keys::MAIN_PID).unwrap_or(main_pid);
                let cgroup = st.get(keys::CGROUP);
                // As systemd: a NUL only at the end. No D-Bus string takes one.
                let data = data.strip_suffix(b"\0").unwrap_or(&data);
                let mut msg = String::new();
                if !notify_sender_ok(cred, current, self.access_all, unit_uid, cgroup.as_deref()) {
                    // Once: whoever knows the path can send here.
                    if !refused {
                        eprintln!(
                            "uinitconverter[{unit_id}]: notify message from PID {} refused (NotifyAccess={})",
                            cred.map_or(0, |c| c.pid),
                            if self.access_all { "all" } else { "main" }
                        );
                        refused = true;
                    }
                } else if data.contains(&0) {
                    eprintln!("uinitconverter[{unit_id}]: notify message with a NUL byte ignored");
                } else {
                    msg = String::from_utf8_lossy(data).into_owned();
                }
                let mut fdname = "stored".to_string();
                let (mut store_fds, mut remove) = (false, false);
                for line in msg.lines() {
                    if line == "READY=1" && !ready {
                        ready = true;
                        release(None);
                        after_ready(main_pid);
                    } else if line == "RELOADING=1" {
                        reloading = true;
                    } else if line == "READY=1" && reloading {
                        reloading = false;
                        st.set(
                            keys::RELOADS_DONE,
                            &(st.get_u64(keys::RELOADS_DONE) + 1).to_string(),
                        );
                    } else if line == "STOPPING=1" {
                        // The daemon sees the state change and stops the
                        // unit; BindsTo=/PartOf= units follow (gnome-session
                        // monitor's logout).
                        st.set(keys::STOPPING, &invocation);
                    } else if let Some(s) = line.strip_prefix("STATUS=") {
                        st.set(keys::STATUS_TEXT, s);
                    } else if let (Some(n), false) =
                        (line.strip_prefix("EXTEND_TIMEOUT_USEC="), ready)
                    {
                        // As systemd: the start timeout ends no earlier
                        // than N usec from now (MariaDB's crash recovery
                        // sends it); the daemon's wait reads it too.
                        if let (Some(d), Ok(n)) = (deadline.as_mut(), n.parse::<u64>()) {
                            let until = util::now_monotonic_usec().saturating_add(n);
                            if until > *d {
                                *d = until;
                                st.set(keys::EXTEND_UNTIL, &until.to_string());
                            }
                        }
                    } else if let Some(p) = line.strip_prefix("MAINPID=") {
                        let sender_uid = cred.map(|c| c.uid).unwrap_or(u32::MAX);
                        let p_start = p.parse().ok().and_then(util::start_time);
                        match p.parse::<u32>() {
                            Ok(p) if main_pid_ok(p, sender_uid, main_pid, st.get(keys::CGROUP).as_deref()) => {
                                st.set_process_at(keys::MAIN_PID, p, p_start)
                            }
                            _ => eprintln!("uinitconverter[{unit_id}]: MAINPID={p} is not a process of the unit, refused"),
                        }
                    } else if let Some(n) = line.strip_prefix("FDNAME=") {
                        // systemd's fdname_is_valid(): printable ASCII
                        // without ':', at most 255 bytes; else "stored".
                        if n.len() <= 255
                            && n.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b':')
                        {
                            fdname = n.to_string();
                        } else {
                            eprintln!("uinitconverter[{unit_id}]: invalid FDNAME=, ignored");
                        }
                    } else if line == "FDSTORE=1" {
                        store_fds = true;
                    } else if line == "FDSTOREREMOVE=1" {
                        remove = true;
                    }
                }
                // Not past the start's deadline, which this loop enforces.
                let until = deadline.filter(|_| !ready).map(|d| {
                    let left = d.saturating_sub(util::now_monotonic_usec());
                    std::time::Instant::now() + std::time::Duration::from_micros(left)
                });
                let put_all = |fds: &[std::os::fd::OwnedFd]| {
                    use std::os::fd::AsFd;
                    for f in fds.iter().filter(|_| store_fds) {
                        let (f, max) = (f.as_fd(), fdstore_max);
                        let put = crate::fdstore::put_until;
                        if let Err(e) = put(store, unit_id, &fdname, f, max, until) {
                            eprintln!("uinitconverter[{unit_id}]: FDSTORE: {e}");
                        }
                    }
                };
                if !with_fds {
                    let _ = crate::fdstore::recv(fd);
                } else {
                    match take_elsewhere(fd, notify.get(), put_all) {
                        Ok(pid) => closers.push(pid),
                        // The message is still there.
                        Err(e) => {
                            eprintln!("uinitconverter[{unit_id}]: notify message: {e}");
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            continue;
                        }
                    }
                }
                if remove {
                    crate::fdstore::del_until(store, unit_id, Some(&fdname), until);
                }
                continue;
            }
            if died {
                if !ready {
                    // Ended by a stop: no failed start. (In the service
                    // directory, as the runner.)
                    let failed = supervisor::wanted_up();
                    release(failed.then_some("exited before sending READY=1"));
                }
                break;
            }
        }
        remove_notify_socket(&self.path);
    }
}

/// Remove a notify socket and the directory it has to itself.
pub(super) fn remove_notify_socket(path: &str) {
    let _ = fs::remove_file(path);
    if let Some(own) = Path::new(path).parent() {
        let _ = fs::remove_dir(own);
    }
}

/// `initconvert-runner notify-helper ...` (started by `run`, see
/// NotifyHelper). Only the fds it was given stay open: the runner's
/// LISTEN_FDS are the service's.
pub fn notify_helper_main(args: &[String]) -> i32 {
    let mut h = match NotifyHelper::from_args(args) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("initconvert-runner notify-helper: {e}");
            return 2;
        }
    };
    h.path = std::env::var("NOTIFY_SOCKET").unwrap_or_default();
    // Not for ExecStartPost=.
    std::env::remove_var("NOTIFY_SOCKET");
    let keep = [Some(h.fd), h.notify];
    let open: Vec<i32> = fs::read_dir("/proc/self/fd")
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    for fd in open {
        if fd > 2 && !keep.contains(&Some(fd)) {
            unsafe { libc::close(fd) };
        }
    }
    for fd in [Some(h.fd), h.notify].into_iter().flatten() {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let st = UnitState::new(h.st_dir.clone());
    // It reads what the service sends, and needs one right beyond root's own
    // files: SIGTERM to another user's process when the start times out.
    let least = || util::keep_capabilities(util::CapabilitySet::KILL);
    if !h.post {
        least();
    }
    h.run(&|pid| {
        if !h.post {
            st.stamp(keys::ACTIVE_ENTER);
            return;
        }
        // ExecStartPost= needs the whole runner: in a child, so this
        // process stays small.
        let child = unsafe { libc::fork() };
        if child == 0 {
            let code = match Config::load(Some(&h.config))
                .and_then(|cfg| Runner::new(cfg, &h.unit_id, true))
            {
                Ok(r) => {
                    r.after_ready(pid);
                    0
                }
                Err(e) => {
                    eprintln!("uinitconverter[{}]: ExecStartPost=: {e}", h.unit_id);
                    st.stamp(keys::ACTIVE_ENTER);
                    1
                }
            };
            unsafe { libc::_exit(code) };
        }
        if child < 0 {
            st.stamp(keys::ACTIVE_ENTER);
        } else {
            wait_pid(child);
        }
        least();
    });
    0
}

/// Run `f` in a grandchild that is not our child (so the service never has
/// to reap it).
pub(super) fn double_fork<F: FnOnce()>(f: F) -> Result<(), String> {
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(format!("fork: {}", errno()));
    }
    if pid == 0 {
        unsafe { libc::setsid() };
        let pid2 = unsafe { libc::fork() };
        if pid2 == 0 {
            f();
            unsafe { libc::_exit(0) };
        }
        unsafe { libc::_exit(0) };
    }
    wait_pid(pid);
    Ok(())
}

/// The runner's own context with the type of its notify sockets
/// (user:role:type:level, the level may hold colons itself).
pub(super) fn notify_socket_label(own: &str) -> Option<String> {
    let mut f = own.splitn(4, ':');
    let (u, r, _, l) = (f.next()?, f.next()?, f.next()?, f.next());
    Some(match l {
        Some(l) => format!("{u}:{r}:uinitconverter_notify_t:{l}"),
        None => format!("{u}:{r}:uinitconverter_notify_t"),
    })
}

/// May this sender talk to a unit's notify socket? As systemd, the current
/// main process, and with NotifyAccess=all any process of the unit (children
/// may notify via systemd-notify). Every other value is `main`: systemd
/// forces `none` to it for Type=notify, and `exec` adds the control
/// processes, which get no NOTIFY_SOCKET here.
pub(super) fn notify_sender_ok(
    cred: Option<libc::ucred>,
    main_pid: u32,
    access_all: bool,
    unit_uid: Option<u32>,
    cgroup: Option<&str>,
) -> bool {
    let Some(c) = cred else { return false };
    if c.pid as u32 == main_pid {
        return true;
    }
    // A child that exited before its cgroup is read has only its uid left:
    // root's or the unit's.
    access_all
        && in_unit_cgroup(c.pid as u32, main_pid, cgroup)
            .unwrap_or(c.uid == 0 || Some(c.uid) == unit_uid)
}

/// Whether `pid` runs in the unit's cgroup `cgroup` (without one, in the
/// main process's); None if it is gone.
fn in_unit_cgroup(pid: u32, main_pid: u32, cgroup: Option<&str>) -> Option<bool> {
    let cg = |pid: u32| fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
    let own = cg(pid)?;
    Some(match cgroup {
        // Subgroups too (Delegate=yes).
        Some(dir) => own
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .is_some_and(|rel| {
                let full = format!("{}{rel}", cgroup::CGROUP_ROOT);
                full == dir || full.starts_with(&format!("{dir}/"))
            }),
        None => cg(main_pid).is_some_and(|main| main == own),
    })
}

/// MAINPID=: systemd's service_is_suitable_main_pid(), an existing process
/// in the unit's cgroup (not the helper); a root sender may name any.
pub(super) fn main_pid_ok(pid: u32, sender_uid: u32, main_pid: u32, cgroup: Option<&str>) -> bool {
    if pid <= 1 || pid == std::process::id() || !Path::new(&format!("/proc/{pid}")).exists() {
        return false;
    }
    if sender_uid == 0 {
        return true;
    }
    in_unit_cgroup(pid, main_pid, cgroup) == Some(true)
}

impl Runner {
    /// Type=simple/exec: ready once exec() succeeds (detected via a CLOEXEC pipe).
    pub(super) fn start_exec_helper(&mut self) -> Result<(), String> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
            return Err(format!("pipe: {}", errno()));
        }
        let (r, w) = (fds[0], fds[1]);
        let main_pid = std::process::id();
        let notify = self.notify_fd;
        double_fork(|| {
            unsafe { libc::close(w) };
            let mut buf = [0u8; 4];
            let n = unsafe { libc::read(r, buf.as_mut_ptr() as *mut libc::c_void, 4) };
            if n != 0 {
                // exec() failed: record it, still release s6-rc.
                self.st.set(keys::START_FAILED, "exec failed");
            }
            if let Some(fd) = notify {
                unsafe { libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1) };
            }
            if n == 0 {
                // This process's child, if it forked one.
                self.after_ready(self.st.process(keys::MAIN_PID).unwrap_or(main_pid));
            }
        })?;
        unsafe { libc::close(r) };
        EXEC_FAIL_PIPE.with(|c| c.set(Some(w)));
        Ok(())
    }

    /// The notify socket and its path, which no other user is shown: they may
    /// send to it (see below), and a message costs the helper time, and holds
    /// up the ones behind it, before its sender is known.
    fn bind_notify_socket(&self) -> Result<(i32, String), String> {
        let dir = self.cfg.run_dir.join("notify");
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::selinux::restorecon(&dir.display().to_string());
        let inv = self
            .st
            .get(keys::INVOCATION)
            .unwrap_or_else(|| std::process::id().to_string());
        let hidden = dir.join("hidden");
        let name = util::read_trimmed(Path::new("/proc/sys/kernel/random/uuid"))
            .ok_or("no random name for the notify socket")?
            .replace('-', "");
        let own = hidden.join(name);
        let path_s = own.join("s").display().to_string();

        // sun_path is 108 bytes; fall back to an abstract socket for long
        // paths. Its name can't be hidden: /proc/net/unix lists it.
        let path_s = if path_s.len() >= 100 {
            format!("@uinitconverter/notify/{inv}")
        } else {
            path_s
        };
        // Before there is anything: the finish script removes what it names.
        self.st.set_private(keys::NOTIFY_SOCKET, &path_s);
        let own_dir;
        let bind_at = if path_s.starts_with('@') {
            path_s.clone()
        } else {
            let err = |e| format!("{}: {e}", hidden.display());
            // Other users may enter these but not list them. `dir` may be
            // from an older version, 0755 and open in someone's process;
            // `hidden` never had another mode.
            let mut enter_only = fs::DirBuilder::new();
            enter_only.recursive(true).mode(0o711);
            enter_only.create(&hidden).map_err(err)?;
            crate::selinux::restorecon(&hidden.display().to_string());
            enter_only.create(&own).map_err(err)?;
            own_dir = fs::File::open(&own).map_err(err)?;
            // Through the descriptor: /proc/net/unix shows the name given to
            // bind(), whatever the socket's path is.
            format!("/proc/self/fd/{}/s", own_dir.as_raw_fd())
        };
        // As uinitconverter_notify_t (dist/selinux): a user manager in a
        // confined user's domain (user_t, staff_t) may not send to init_t's
        // datagram sockets. Without that type (no module, no SELinux) the
        // kernel refuses the label and the socket gets the default one.
        let label = crate::selinux::own_context().and_then(|c| notify_socket_label(&c));
        crate::selinux::set_socket_label(label.as_deref());
        let bound = socket::bind_unix(&bind_at, libc::SOCK_DGRAM, &self.unit);
        if label.is_some() {
            crate::selinux::set_socket_label(None);
        }
        let fd = bound.map_err(|e| format!("notify socket: {e}"))?;
        // World-writable, as systemd's notify socket: daemons such as chronyd
        // start as root, drop to their own user, and only then send READY=1.
        // Senders are checked by their credentials instead (notify_sender_ok).
        let on: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                &on as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as u32,
            );
        }
        if !path_s.starts_with('@') {
            let c = cstr(&path_s);
            unsafe { libc::chmod(c.as_ptr(), 0o666) };
        }
        Ok((fd, path_s))
    }

    /// Type=notify: bind NOTIFY_SOCKET and relay READY=1 to s6.
    pub(super) fn start_notify_helper(&mut self, main_pid: u32) -> Result<String, String> {
        let (fd, path_s) = self.bind_notify_socket()?;
        // Without User= the service runs as we do.
        let unit_uid = Some(
            self.user
                .as_ref()
                .map(|u| u.uid)
                .unwrap_or_else(|| unsafe { libc::geteuid() }),
        );

        let h = NotifyHelper {
            fd,
            notify: self.notify_fd,
            main_pid,
            unit_uid,
            access_all: self.unit.get("Service", "NotifyAccess").as_deref() == Some("all"),
            // None: no start timeout (TimeoutStartSec=infinity or 0).
            timeout_us: self
                .start_timeout()
                .map(|t| t.as_micros().min(u64::MAX as u128) as u64),
            st_dir: self.st.dir.clone(),
            store: self.cfg.run_dir.join("fdstore"),
            unit_id: self.unit.id.clone(),
            fdstore_max: self
                .unit
                .get("Service", "FileDescriptorStoreMax")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            notify_reload: self.service_type() == "notify-reload",
            path: path_s.clone(),
            post: !self.unit.get_all("Service", "ExecStartPost").is_empty(),
            config: self.cfg.config_path.clone(),
        };
        double_fork(|| {
            // A fresh image: a fork would keep all of the runner's memory
            // (~1.7 MiB) for as long as the service runs. Returns only if
            // the exec failed; then the loop runs here.
            h.exec();
            h.run(&|pid| self.after_ready(pid));
        })?;
        unsafe { libc::close(fd) };
        Ok(path_s)
    }

    /// Type=dbus: ready once BusName= appears on the system bus.
    pub(super) fn start_dbus_helper(&mut self, main_pid: u32) {
        let notify = self.notify_fd;
        let limit = self.start_timeout();
        let Some(bus_name) = self.unit.get("Service", "BusName") else {
            let _ = self.start_exec_helper();
            return;
        };
        let _ = double_fork(|| {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(_) => return,
            };
            let poll = std::time::Duration::from_millis(100);
            let ready = async {
                let name = zbus::names::BusName::try_from(bus_name.as_str())
                    .map_err(|_| "bad BusName=")?;
                // Without descriptors: closing one that another user sent
                // could hang this helper, and the start with it.
                let conn = crate::client::connect_bus(&self.cfg)
                    .await
                    .map_err(|_| "no bus")?;
                let proxy = zbus::fdo::DBusProxy::new(&conn)
                    .await
                    .map_err(|_| "no system bus")?;
                while !proxy.name_has_owner(name.clone()).await.unwrap_or(false) {
                    tokio::time::sleep(poll).await;
                }
                Ok(true)
            };
            let died = async {
                while unsafe { libc::kill(main_pid as i32, 0) } == 0 {
                    tokio::time::sleep(poll).await;
                }
            };
            let late = async {
                match limit {
                    Some(t) => tokio::time::sleep(t).await,
                    None => std::future::pending().await,
                }
            };
            // Ok(true) ready, Ok(false) died, Err timeout/bus error. A bus
            // that doesn't answer holds up neither of the last two.
            let outcome: Result<bool, &str> = rt.block_on(async {
                tokio::select! {
                    biased;
                    () = died => Ok(false),
                    r = ready => r,
                    () = late => Err("start timeout"),
                }
            });
            match outcome {
                Ok(true) => {}
                // Died before taking its name: as systemd, the exit status
                // decides (exit 0 ends it inactive with result success, and
                // its start job is done; see wait_ready()).
                Ok(false) => {}
                Err(why) => {
                    self.st.set(keys::START_FAILED, why);
                    if why == "start timeout" {
                        self.st.set(keys::RESULT, result::TIMEOUT);
                        unsafe { libc::kill(main_pid as i32, libc::SIGTERM) };
                    }
                }
            }
            if let Some(fd) = notify {
                unsafe { libc::write(fd, b"\n".as_ptr() as *const libc::c_void, 1) };
            }
            if outcome == Ok(true) {
                self.after_ready(main_pid);
            }
        });
    }
}

#[cfg(test)]
mod random;

#[cfg(test)]
mod tests {
    use super::*;

    /// The notify socket's label keeps the runner's user, role and level
    /// (an MCS range has colons of its own).
    #[test]
    fn notify_socket_label_swaps_the_type() {
        assert_eq!(
            notify_socket_label("system_u:system_r:init_t:s0").as_deref(),
            Some("system_u:system_r:uinitconverter_notify_t:s0")
        );
        assert_eq!(
            notify_socket_label("system_u:system_r:init_t:s0-s0:c0.c1023").as_deref(),
            Some("system_u:system_r:uinitconverter_notify_t:s0-s0:c0.c1023")
        );
        assert_eq!(
            notify_socket_label("u:r:t").as_deref(),
            Some("u:r:uinitconverter_notify_t")
        );
        assert_eq!(notify_socket_label("garbage"), None);
    }

    /// NotifyAccess=: with `main` only the main process may notify, whatever
    /// the sender's uid or cgroup; with `all` the unit's processes too.
    #[test]
    fn notify_access() {
        let main = std::process::id();
        let ok = |pid: u32, uid: u32, all: bool, cgroup: Option<&str>| {
            let cred = libc::ucred {
                pid: pid as i32,
                uid,
                gid: uid,
            };
            notify_sender_ok(Some(cred), main, all, Some(1000), cgroup)
        };
        // A worker in the main process's cgroup.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let worker = child.id();
        for uid in [0, 1000, 65534] {
            assert!(ok(main, uid, false, None));
            assert!(!ok(worker, uid, false, None));
            assert!(ok(worker, uid, true, None));
            // Running, but not in the unit's cgroup.
            assert!(!ok(worker, uid, true, Some("/sys/fs/cgroup/no-such")));
        }
        let _ = child.kill();
        let _ = child.wait();
        // Exited since: with `all` its uid decides.
        assert!(ok(worker, 0, true, None) && ok(worker, 1000, true, None));
        assert!(!ok(worker, 65534, true, None));
        assert!(!ok(worker, 0, false, None) && !ok(worker, 1000, false, None));
        assert!(!notify_sender_ok(None, main, true, Some(1000), None));
    }

    /// Descriptors whose close() waits (here a TCP connection that lingers
    /// with unsent data) put off neither the start's limit nor the service's
    /// own messages.
    #[test]
    fn a_close_that_waits_holds_nothing_up() {
        use rustix::net::{self, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
        use std::io::Write;
        use std::os::fd::{AsFd, AsRawFd};
        use std::os::unix::net::UnixDatagram;
        use std::time::{Duration, Instant};
        let tmp = std::env::temp_dir().join(format!("nclose-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // A connection that nobody reads, full.
        let mut peers = Vec::new();
        let mut lingering = || {
            let c = std::net::TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
            peers.push(tcp.accept().unwrap());
            net::sockopt::set_socket_linger(&c, Some(Duration::from_secs(20))).unwrap();
            c.set_nonblocking(true).unwrap();
            while (&c).write(&[0; 65536]).is_ok() {}
            c.set_nonblocking(false).unwrap();
            c
        };
        // Whether the service sends READY=1 itself; how the start ends.
        for (says_ready, end) in [(false, Some("start timeout")), (true, None)] {
            let own = tmp.join(format!("{says_ready}"));
            fs::create_dir(&own).unwrap();
            let sock = UnixDatagram::bind(own.join("s")).unwrap();
            net::sockopt::set_socket_passcred(&sock, true).unwrap();
            // The refused sender: this process isn't the service.
            let client = UnixDatagram::unbound().unwrap();
            client.connect(own.join("s")).unwrap();
            for _ in 0..3 {
                let c = lingering();
                let mut space =
                    [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
                let mut control = SendAncillaryBuffer::new(&mut space);
                let fds = [c.as_fd()];
                assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
                let text = [std::io::IoSlice::new(b"READY=1")];
                net::sendmsg(&client, &text, &mut control, SendFlags::empty()).unwrap();
            }
            let says = if says_ready {
                "s.sendto(b'READY=1', sys.argv[1])"
            } else {
                "pass"
            };
            let mut service = std::process::Command::new("python3")
                .arg("-c")
                .arg(format!("import socket, sys, time; s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM); {says}; time.sleep(3)"))
                .arg(own.join("s"))
                .spawn()
                .unwrap();
            let (mut ready, notify) = std::io::pipe().unwrap();
            let args = [
                "--fd",
                &sock.as_raw_fd().to_string(),
                "--notify-fd",
                &std::os::fd::IntoRawFd::into_raw_fd(notify).to_string(),
                "--main-pid",
                &service.id().to_string(),
                "--timeout-us",
                "2000000",
                "--state",
                &own.display().to_string(),
                "--unit",
                "a.service",
            ]
            .map(String::from);
            let helper = NotifyHelper::from_args(&args).unwrap();
            let start = Instant::now();
            helper.run(&|_| ());
            let took = start.elapsed();
            let _ = service.wait();
            assert!(took < Duration::from_secs(8), "{took:?}");
            let mut newline = [0; 1];
            std::io::Read::read_exact(&mut ready, &mut newline).unwrap();
            let st = UnitState::new(own.clone());
            assert_eq!(st.get(keys::START_FAILED).as_deref(), end);
        }
        // Their closes end with the other side's.
        drop(peers);
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// Nothing that other users can read has the notify socket's path, and
    /// messages sent there arrive.
    #[test]
    fn the_notify_sockets_path_is_hidden() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!("nsock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("units")).unwrap();
        // Readable, as an older version left it.
        fs::create_dir_all(tmp.join("run/notify")).unwrap();
        fs::write(
            tmp.join("units/a.service"),
            "[Service]\nType=notify\nExecStart=/bin/true\n",
        )
        .unwrap();
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![tmp.join("units")];
        cfg.run_dir = tmp.join("run");
        cfg.live_dir = tmp.join("live");
        cfg.state_dir = tmp.join("state");
        let r = Runner::new(cfg, "a.service", true).unwrap();
        let state = r.st.path(keys::NOTIFY_SOCKET);
        // As an older version wrote it.
        r.st.set(keys::NOTIFY_SOCKET, "old");

        let (fd, path) = r.bind_notify_socket().unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let own = Path::new(&path).parent().unwrap();
        let hidden = own.parent().unwrap();
        assert_eq!(hidden, tmp.join("run/notify/hidden"));
        assert_eq!((mode(own), mode(hidden)), (0o711, 0o711));
        assert_eq!(mode(Path::new(&path)), 0o666);
        assert_eq!(fs::read_to_string(&state).unwrap(), path);
        assert_eq!(mode(&state), 0o600);
        let name = own.file_name().unwrap().to_str().unwrap();
        assert!(name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()));
        let shown = fs::read_to_string("/proc/net/unix").unwrap();
        assert!(!shown.contains(name) && !shown.contains(&*tmp.to_string_lossy()));

        let client = std::os::unix::net::UnixDatagram::unbound().unwrap();
        client.send_to(b"READY=1", &path).unwrap();
        let (data, _, cred) = crate::fdstore::recv(fd).unwrap();
        assert_eq!(data, b"READY=1");
        assert_eq!(cred.unwrap().pid as u32, std::process::id());

        // The next start gets another one, and each goes with its directory.
        let (fd2, path2) = r.bind_notify_socket().unwrap();
        assert_ne!(path, path2);
        remove_notify_socket(&path);
        assert!(!own.exists() && Path::new(&path2).exists());
        remove_notify_socket(&path2);
        assert_eq!(fs::read_dir(hidden).unwrap().count(), 0);
        unsafe { libc::close(fd) };
        unsafe { libc::close(fd2) };
        fs::remove_dir_all(&tmp).unwrap();
    }

    /// The notify helper's command line carries every field across exec(),
    /// but not the socket's path.
    #[test]
    fn notify_helper_args_round_trip() {
        let h = NotifyHelper {
            fd: 7,
            notify: None,
            main_pid: 1234,
            unit_uid: Some(0),
            access_all: true,
            timeout_us: None,
            st_dir: PathBuf::from("/run/u/units/a b.service"),
            store: PathBuf::from("/run/u/fdstore"),
            unit_id: "a b.service".into(),
            fdstore_max: 3,
            notify_reload: true,
            path: "@uinitconverter/notify/x".into(),
            post: false,
            config: PathBuf::from("/etc/u.conf"),
        };
        let args = h.to_args();
        assert_eq!(args[0], "notify-helper");
        // Every user can read these.
        assert!(!args.iter().any(|a| a.contains(&h.path)));
        assert_eq!(&args[args.len() - 2..], ["--unit", "a b.service"]);
        let g = NotifyHelper::from_args(&args[1..]).unwrap();
        assert_eq!(
            (
                g.fd,
                g.notify,
                g.main_pid,
                g.unit_uid,
                g.timeout_us,
                g.fdstore_max
            ),
            (7, None, 1234, Some(0), None, 3)
        );
        assert_eq!(
            (g.st_dir, g.store, g.config),
            (h.st_dir.clone(), h.store.clone(), h.config.clone())
        );
        assert_eq!(
            (g.unit_id.as_str(), g.path.as_str(), g.notify_reload, g.post),
            ("a b.service", "", true, false)
        );
        assert!(g.access_all);
        let mut a = args[1..].to_vec();
        a.retain(|x| x != "--reload" && x != "--access-all");
        a.extend([
            "--post".to_string(),
            "--notify-fd".into(),
            "9".into(),
            "--timeout-us".into(),
            "90000000".into(),
        ]);
        let g = NotifyHelper::from_args(&a).unwrap();
        assert_eq!(
            (g.notify, g.timeout_us, g.notify_reload, g.post),
            (Some(9), Some(90_000_000), false, true)
        );
        assert!(!g.access_all);
        assert!(NotifyHelper::from_args(&["--fd".into(), "x".into()]).is_err());
        assert!(NotifyHelper::from_args(&["--bogus".into(), "1".into()]).is_err());
        assert!(NotifyHelper::from_args(&[]).is_err());
    }
}
