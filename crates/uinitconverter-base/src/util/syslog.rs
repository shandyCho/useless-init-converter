//! Messages to syslog and to the notify socket.

use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixDatagram;

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::io::fcntl_dupfd_cloexec;
use rustix::net::{send, SendFlags};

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

/// The runner's log (its stderr as it is now, and the socket `syslog`) for a
/// process that is turning into a service's command: once the service's
/// descriptors are in place, stderr can be a client's socket, and so can the
/// one that glibc's syslog() takes for its own. These two are from 100 up, as
/// the runner's others, and close-on-exec. A line that would have to wait, or
/// raise SIGPIPE, is dropped: the command starts either way.
pub fn kept_log(syslog: Option<&Path>) -> impl Fn(&str, &str) {
    let keep = |fd: BorrowedFd| fcntl_dupfd_cloexec(fd, 100).ok();
    let stderr = keep(io::stderr().as_fd());
    let syslog = syslog.and_then(|path| {
        let s = UnixDatagram::unbound().ok()?;
        s.connect(path).ok()?;
        keep(s.as_fd())
    });
    move |unit, msg| {
        if let Some(fd) = &stderr {
            let mut p = [PollFd::new(fd, PollFlags::OUT)];
            let _ = poll(&mut p, Some(&Timespec::default()));
            if p[0].revents() == PollFlags::OUT {
                let line = format!("uinitconverter[{unit}]: {msg}\n");
                let _ = rustix::io::write(fd, line.as_bytes());
            }
        }
        if let Some(fd) = &syslog {
            let pri = libc::LOG_DAEMON | libc::LOG_ERR;
            let line = format!("<{pri}>initconvert-runner: {unit}: {msg}");
            let flags = SendFlags::DONTWAIT | SendFlags::NOSIGNAL;
            let _ = send(fd, line.as_bytes(), flags);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    /// In a child process with `stderr`, once its descriptors 2 and 3 are
    /// `service`: `lines` lines. Its exit code is the number of descriptors
    /// from 100 up, or 99 if one of them isn't close-on-exec.
    fn log_in_child(
        stderr: &impl AsRawFd,
        syslog: &Path,
        service: &UnixDatagram,
        lines: u32,
    ) -> i32 {
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: this process's own descriptors.
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::dup2(stderr.as_raw_fd(), 2);
                let log = kept_log(Some(syslog));
                libc::dup2(service.as_raw_fd(), 2);
                libc::dup2(2, 3);
                for n in 0..lines {
                    log("a.service", &format!("line {n}"));
                }
                let flags = (100..110).map(|fd| libc::fcntl(fd, libc::F_GETFD));
                let open: Vec<i32> = flags.filter(|&f| f >= 0).collect();
                let cloexec = open.iter().all(|&f| f == libc::FD_CLOEXEC);
                libc::_exit(if cloexec { open.len() as i32 } else { 99 });
            }
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status), "{status:#x}");
        libc::WEXITSTATUS(status)
    }

    #[test]
    fn kept_log_leaves_the_services_descriptors_alone() {
        let path = std::env::temp_dir().join(format!("uinitconverter-log-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let dev_log = UnixDatagram::bind(&path).unwrap();
        let (client, service) = UnixDatagram::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let (mut r, w) = io::pipe().unwrap();
        // More than the pipe and the socket take: it doesn't wait for them.
        assert_eq!(log_in_child(&w, &path, &service, 5000), 2);
        let mut buf = [0; 64];
        let n = dev_log.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"<27>initconvert-runner: a.service: line 0");
        let n = io::Read::read(&mut r, &mut buf).unwrap();
        assert!(buf[..n].starts_with(b"uinitconverter[a.service]: line 0\n"));
        // Nobody reads the pipe any more, nor the socket: no SIGPIPE.
        drop((r, dev_log));
        assert_eq!(log_in_child(&w, &path, &service, 2), 1);
        assert!(client.recv(&mut buf).is_err());
        let _ = fs::remove_file(&path);
    }
}
