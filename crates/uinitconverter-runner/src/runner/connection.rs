//! Accept=yes sockets: `accept` binds the socket and execs s6-ipcserverd
//! (unix) or s6-tcpserverd (TCP) on it; that forks `connection` for every
//! client, which runs one instance of the socket's template
//! (`<prefix>@<n>-<pid>-<uid>.service`, or with the addresses for TCP) with
//! the connection, the way systemd's socket unit does.

use super::*;
use crate::acceptspec;
use std::net::{SocketAddr, TcpStream};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

fn socket_state(cfg: &Config, id: &str) -> UnitState {
    let st = crate::state::for_unit(&cfg.run_dir, id);
    st.ensure();
    st
}

fn load_socket(cfg: &Config, name: &str) -> Result<Unit, String> {
    let sock = crate::snapshot::Units::get_settled(cfg, name).1.unit;
    if !sock.is_loaded() {
        return Err(format!("unit {name}: {}", sock.load_state.as_str()));
    }
    if !acceptspec::is_accept(&sock) {
        return Err(format!("{}: not an Accept=yes socket", sock.id));
    }
    Ok(sock)
}

/// The run script of an Accept=yes socket. Only returns on failure.
pub fn accept_main(cfg: &Config, name: &str) -> i32 {
    let sock = match load_socket(cfg, name) {
        Ok(s) => s,
        Err(e) => {
            log(name, &e);
            return 1;
        }
    };
    let id = sock.id.clone();
    let st = socket_state(cfg, &id);
    st.stamp(keys::INACTIVE_EXIT);
    st.clear(keys::START_FAILED);
    // As a service whose start failed (main.rs's setup_failed): recorded,
    // ready for s6 and waiting, so the daemon reports it failed and s6
    // doesn't restart it every second (a port sshd.service holds, say).
    let fail = |e: &str| -> i32 {
        log(&id, e);
        st.set(keys::RESULT, result::RESOURCES);
        st.set(keys::START_FAILED, e);
        st.stamp(keys::INACTIVE_ENTER);
        ready_and_wait()
    };
    let tmpl = crate::snapshot::Units::get_settled(cfg, &acceptspec::template(&sock))
        .1
        .unit;
    if let Some(why) = acceptspec::unsupported(&sock, &tmpl) {
        return fail(&why);
    }
    // Connections still running from an earlier run of the socket keep
    // their files; only the ones whose instance is gone are dropped.
    let conns = st.dir.join(acceptspec::CONNECTIONS_DIR);
    let _ = fs::create_dir_all(&conns);
    if let Ok(rd) = fs::read_dir(&conns) {
        for e in rd.flatten() {
            if acceptspec::runner(&cfg.run_dir, &e.path()).is_none() {
                let _ = fs::remove_file(e.path());
                let name = e.file_name().to_string_lossy().into_owned();
                let _ = fs::remove_dir_all(crate::state::for_unit(&cfg.run_dir, &name).dir);
            }
        }
    }
    let slice = |s: &str| crate::snapshot::Units::look(cfg, |u| u.get(s)).unit;
    match cgroup::enter(&sock, std::process::id(), None, &slice) {
        Ok(dir) => st.set(keys::CGROUP, &dir.display().to_string()),
        Err(e) => {
            if unsafe { libc::geteuid() } == 0 {
                log(&id, &format!("cgroup: {e}"));
            }
        }
    }

    let socks = std::slice::from_ref(&sock);
    if let Err(e) = socket::wait_for_devices(socks, socket::device_deadline(&sock)) {
        return fail(&e);
    }
    // As systemd: the socket carries the label of the template's program.
    let label = tmpl
        .file
        .get_all("Service", "ExecStart")
        .first()
        .and_then(|l| execcmd::parse(l, &tmpl).ok())
        .and_then(|c| c.into_iter().next())
        .and_then(|c| crate::selinux::exec_label(&execcmd::resolve_path(&c.path)?));
    crate::selinux::set_socket_label(label.as_deref());
    let bound = socket::bind_all(&sock);
    crate::selinux::set_socket_label(None);
    let fd = match bound {
        Ok(mut b) if b.len() == 1 => b.remove(0).fd,
        // bind_inet leaves out an IPv6 address the kernel can't serve.
        Ok(b) if b.is_empty() => return fail("no socket bound (IPv6 not available?)"),
        Ok(_) => return fail("expected exactly one socket"),
        Err(e) => return fail(&e),
    };

    let ((c, lc), _) = acceptspec::limits(&sock);
    let server = acceptspec::listener(&sock)
        .map(|l| l.server())
        .unwrap_or("s6-ipcserverd");
    st.set(keys::RESULT, result::SUCCESS);
    st.stamp(keys::ACTIVE_ENTER);
    unsafe {
        libc::dup2(fd, 0);
        libc::close(fd);
        // Ready: clients wait in the backlog until the server accepts.
        if libc::fcntl(3, libc::F_GETFD) >= 0 {
            libc::write(3, b"\n".as_ptr() as *const libc::c_void, 1);
            libc::close(3);
        }
    }
    let runner = cfg.runner.display().to_string();
    let mut argv: Vec<String> = vec![
        tools::path(server),
        "-c".into(),
        c.to_string(),
        "-C".into(),
        lc.to_string(),
        "--".into(),
        runner,
        "connection".into(),
    ];
    argv.extend(cfg.runner_args().split_whitespace().map(String::from));
    argv.push("--".into());
    argv.push(id.clone());
    let err = exec_argv(&argv);
    fail(&format!("exec {}: {err}", argv[0]))
}

fn exec_argv(argv: &[String]) -> String {
    let c: Vec<CString> = argv.iter().map(|a| cstr(a)).collect();
    let mut p: Vec<*const libc::c_char> = c.iter().map(|a| a.as_ptr()).collect();
    p.push(std::ptr::null());
    unsafe { libc::execvp(p[0], p.as_ptr()) };
    errno()
}

/// The finish script: the server stopped (a stop) or died (s6 restarts it).
pub fn accept_finish(cfg: &Config, name: &str) -> i32 {
    let Ok(sock) = load_socket(cfg, name) else {
        return 0;
    };
    let st = socket_state(cfg, &sock.id);
    socket::remove_paths(&sock);
    st.stamp(keys::ACTIVE_EXIT);
    st.stamp(keys::INACTIVE_ENTER);
    0
}

/// Peer pid and uid of a unix connection.
fn peer_cred(fd: i32) -> Option<(i32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0 && cred.pid > 0).then_some((cred.pid, cred.uid))
}

/// Local and remote address of a TCP connection; None for a unix one.
fn inet_addrs(fd: BorrowedFd) -> Option<(SocketAddr, SocketAddr)> {
    let conn = TcpStream::from(fd.try_clone_to_owned().ok()?);
    Some((conn.local_addr().ok()?, conn.peer_addr().ok()?))
}

/// systemd's n_accepted: this connection's number, counted under a lock.
fn next_number(st: &UnitState) -> u64 {
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        // Whoever can open it can hold the lock.
        .mode(0o600)
        .open(st.dir.join(acceptspec::LOCK));
    if let Ok(f) = &lock {
        // An older version's was everybody's to read.
        let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
    }
    let fd = lock.as_ref().map(std::os::fd::AsRawFd::as_raw_fd).ok();
    if let Some(fd) = fd {
        unsafe { libc::flock(fd, libc::LOCK_EX) };
    }
    let n = st.get_u64(acceptspec::ACCEPTED);
    st.set(acceptspec::ACCEPTED, &(n + 1).to_string());
    n
}

/// The cgroup this process is in (cgroup2's "0::/path").
fn own_cgroup() -> Option<PathBuf> {
    let s = fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = s.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(Path::new(cgroup::CGROUP_ROOT).join(rel.trim_start_matches('/')))
}

/// What s6-ipcserverd or s6-tcpserverd runs for each client: the
/// connection is on stdin and stdout.
pub fn connection_main(cfg: &Config, name: &str) -> i32 {
    // The connection goes out of the way; stdout is the log again (the
    // runner logs to stderr, which the server inherited from s6).
    let conn = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 100) };
    unsafe {
        libc::dup2(2, 1);
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if null >= 0 {
            libc::dup2(null, 0);
            libc::close(null);
        }
    }
    if conn < 0 {
        log(name, &format!("connection fd: {}", errno()));
        return 1;
    }
    let sock = match load_socket(cfg, name) {
        Ok(s) => s,
        Err(e) => {
            log(name, &e);
            return 1;
        }
    };
    // Its server can still run from a version that opened such a socket.
    if let Some(why) = acceptspec::refused(&sock) {
        log(name, &why);
        return 1;
    }
    let sst = socket_state(cfg, &sock.id);
    let n = next_number(&sst);
    let tmpl = acceptspec::template(&sock);
    // SAFETY: open until close_conn(), after the run.
    let inet = inet_addrs(unsafe { BorrowedFd::borrow_raw(conn) });
    let instance = match inet {
        Some((local, remote)) => acceptspec::instance_name_inet(&tmpl, n, local, remote),
        None => acceptspec::instance_name(&tmpl, n, peer_cred(conn)),
    };
    let mut r = match Runner::for_connection(cfg.clone(), &instance) {
        Ok(r) => r,
        Err(e) => {
            log(&instance, &e);
            return 1;
        }
    };
    // As systemd sets them for IP connections (IPv4-mapped as IPv4).
    if let Some((_, remote)) = inet {
        r.setenv(
            "REMOTE_ADDR",
            &acceptspec::plain_ip(remote.ip()).to_string(),
        );
        r.setenv("REMOTE_PORT", &remote.port().to_string());
    }
    r.st.set_process(keys::RUNNER, std::process::id());
    let mark = sst.dir.join(acceptspec::CONNECTIONS_DIR).join(&instance);
    let _ = fs::write(&mark, std::process::id().to_string());
    r.conn = Some(conn);
    // systemd's varlink services (journalctl, systemd-storage-fs, ...)
    // serve varlink only when the fd is named "varlink".
    if let Some(n) = sock
        .get("Socket", "FileDescriptorName")
        .filter(|n| !n.is_empty())
    {
        r.conn_name = n;
    }
    let origin = own_cgroup();
    let ok = r.run_connection();
    // Also those of a connection that ended before its cleanup (a condition).
    r.remove_private_tmp();
    // Out of the instance's cgroup, so it can go.
    if let (Some(dir), Some(back)) = (r.cgroup_dir(), origin) {
        if dir != back
            && fs::write(back.join("cgroup.procs"), std::process::id().to_string()).is_ok()
        {
            cgroup::remove(&dir);
        }
    }
    let _ = fs::remove_dir_all(&r.st.dir);
    let _ = fs::remove_file(&mark);
    i32::from(!ok)
}

impl Runner {
    /// ExecStartPre=, ExecStart= with the connection, ExecStartPost=,
    /// ExecStop=, then ExecStopPost= and the usual cleanup, all in the
    /// foreground. True when it succeeded.
    fn run_connection(&mut self) -> bool {
        if let Err(e) = self.enter_cgroup().and_then(|_| self.prepare_start()) {
            log(self.id(), &e);
            self.close_conn();
            return false;
        }
        match self.check_conditions() {
            Ok(true) => {}
            Ok(false) => {
                log(self.id(), "condition check failed, skipped");
                self.close_conn();
                return true;
            }
            Err(e) => {
                log(self.id(), &e);
                self.close_conn();
                return false;
            }
        }
        let oneshot = self.service_type() == "oneshot";
        self.st.stamp(keys::EXEC_MAIN_START);
        let mut failed: Option<Status> = None;
        self.deadline
            .set(self.start_timeout().map(|t| std::time::Instant::now() + t));
        if let Err(st) = self.run_list("ExecStartPre", &[]) {
            failed = Some(st);
        }
        if failed.is_none() {
            if !oneshot {
                // TimeoutStartSec= limits only the start, not the session.
                self.deadline.set(None);
            }
            self.conn_main.set(true);
            let r = self.run_list("ExecStart", &[]);
            self.conn_main.set(false);
            self.st.clear(keys::MAIN_PID);
            self.st.stamp(keys::EXEC_MAIN_EXIT);
            // The client sees the end of the connection now, not after
            // ExecStopPost=.
            self.close_conn();
            // As for a service's main process: SIGTERM (a stop), SIGHUP,
            // SIGINT and SIGPIPE are clean.
            if let Err(st) = r.or_else(|st| if self.is_clean(st) { Ok(()) } else { Err(st) }) {
                failed = Some(st);
            }
        }
        self.deadline.set(None);
        if failed.is_none() {
            if let Err(st) = self.run_list("ExecStartPost", &[]) {
                failed = Some(st);
            }
        }
        self.close_conn();
        if !self.st.has(keys::EXEC_MAIN_EXIT) {
            self.st.stamp(keys::EXEC_MAIN_EXIT);
        }
        let (result, status) = match failed {
            None => {
                let _ = self.run_list("ExecStop", &[]);
                (result::SUCCESS, Status::Exited(0))
            }
            Some(st) => {
                let result = if self.timed_out.get() {
                    result::TIMEOUT
                } else {
                    result_for(st)
                };
                (result, st)
            }
        };
        self.st.set(keys::RESULT, result);
        self.cleanup(result, status, false);
        self.on_result(failed.is_none());
        failed.is_none()
    }

    fn close_conn(&mut self) {
        if let Some(fd) = self.conn.take() {
            unsafe { libc::close(fd) };
        }
    }

    /// The connection for the process being started: ExecStart= only.
    pub(super) fn main_conn(&self) -> Option<i32> {
        self.conn.filter(|_| self.conn_main.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn addresses_of_a_tcp_connection_only() {
        for at in ["127.0.0.1:0", "[::1]:0", "[::]:0"] {
            // No IPv6 here: nothing to check.
            let Ok(l) = std::net::TcpListener::bind(at) else {
                continue;
            };
            let port = l.local_addr().unwrap().port();
            // To [::] over IPv4, as most clients of a socket unit.
            let to = if at == "[::]:0" { "127.0.0.1:0" } else { at };
            let mut to: SocketAddr = to.parse().unwrap();
            to.set_port(port);
            let client = TcpStream::connect(to).unwrap();
            let (conn, _) = l.accept().unwrap();
            let (local, remote) = inet_addrs(conn.as_fd()).unwrap();
            let me = client.local_addr().unwrap();
            assert_eq!(acceptspec::plain_ip(local.ip()), to.ip());
            assert_eq!(acceptspec::plain_ip(remote.ip()), me.ip());
            assert_eq!((local.port(), remote.port()), (port, me.port()));
            // Still the caller's to use.
            std::io::Write::write_all(&mut &conn, b"x").unwrap();
        }
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(inet_addrs(a.as_fd()).is_none());
    }
}
