//! Messages to syslog and to the notify socket.

use super::*;

/// One line to syslog (journald's /dev/log), as root only: the sandbox runs
/// unprivileged and would otherwise write into the host's journal. glibc
/// drops the message when /dev/log is not there (before journald is up).
pub fn syslog_line(prio: libc::c_int, line: &str) {
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Ok(c) = CString::new(line) else { return };
    unsafe { libc::syslog(libc::LOG_DAEMON | prio, c"%s".as_ptr(), c.as_ptr()) };
}

/// Copy everything written to stderr, ours and our children's, to syslog
/// too. stderr is s6's catch-all log, which lives in /run and is lost at
/// power-off, the very case where the messages are needed. Root only.
pub fn tee_stderr_to_syslog(ident: &'static CStr) {
    use std::io::BufRead;
    use std::os::fd::FromRawFd;
    let (r, orig) = unsafe {
        if libc::geteuid() != 0 {
            return;
        }
        let mut fds = [0i32; 2];
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return;
        }
        let orig = libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3);
        if orig < 0 || libc::dup2(fds[1], 2) < 0 {
            libc::close(fds[0]);
            libc::close(fds[1]);
            if orig >= 0 {
                libc::close(orig);
            }
            return;
        }
        libc::close(fds[1]);
        libc::openlog(ident.as_ptr(), libc::LOG_PID, libc::LOG_DAEMON);
        (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(orig))
    };
    std::thread::spawn(move || {
        let mut orig = orig;
        let mut r = io::BufReader::new(r);
        let mut buf = Vec::new();
        // Bytes, not lines(): a line that is not UTF-8 (a child's output)
        // must not end this thread, or fd 2 becomes a pipe nobody reads:
        // every eprintln! then panics and every child dies of SIGPIPE.
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            let _ = orig.write_all(&buf);
            let _ = orig.write_all(b"\n");
            let line = String::from_utf8_lossy(&buf).replace('\0', "");
            let Ok(c) = CString::new(line) else { continue };
            unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), c.as_ptr()) };
        }
    });
}

/// sd_notify(3): send `msg` to $NOTIFY_SOCKET (a path, or @ for the
/// abstract namespace). Nothing when it is unset; errors are ignored.
pub fn sd_notify(msg: &str) {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let path = path.to_string_lossy().into_owned();
    let addr = match path.strip_prefix('@') {
        Some(name) => SocketAddr::from_abstract_name(name.as_bytes()),
        None => SocketAddr::from_pathname(&path),
    };
    let (Ok(addr), Ok(sock)) = (addr, UnixDatagram::unbound()) else {
        return;
    };
    // Logged: a lost READY=1 leaves the unit "activating" until its start
    // timeout, with nothing else to show why.
    if let Err(e) = sock.send_to_addr(msg.as_bytes(), &addr) {
        let first = msg.lines().next().unwrap_or_default();
        eprintln!("sd_notify {first} to {path}: {e}");
    }
}
