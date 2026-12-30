//! Socket activation: binding the unit's sockets, LISTEN_FDS, and waiting for the first client.

use super::*;

impl Runner {
    /// Socket units that hand fds to this service.
    pub(super) fn socket_units(&self) -> Vec<Unit> {
        crate::snapshot::Units::look(&self.cfg, |units| self.socket_units_in(units))
    }

    fn socket_units_in(&self, units: &crate::snapshot::Units<'_>) -> Vec<Unit> {
        let mut names = self.unit.get_words("Service", "Sockets");
        if names.is_empty() {
            let stem = self.unit.id.trim_end_matches(".service");
            let default = format!("{stem}.socket");
            let wanted = self.unit.get_words("Unit", "Requires").contains(&default)
                || self.unit.get_words("Unit", "Wants").contains(&default);
            if wanted
                || install::is_enabled(&self.cfg, &default)
                || socket::is_requested(&self.cfg.run_dir, &default)
            {
                names.push(default);
            }
            // Sockets that name this service with Service= (e.g.
            // systemd-logind-varlink.socket): the database's, and those
            // started by hand.
            for s in units.sockets_naming(&self.unit.names) {
                let n = s.unit.id;
                if !names.contains(&n)
                    && (install::is_enabled(&self.cfg, &n)
                        || socket::is_requested(&self.cfg.run_dir, &n))
                {
                    names.push(n);
                }
            }
        }
        names
            .into_iter()
            .map(|n| units.get(&n).unit)
            .filter(|u| u.is_loaded())
            .collect()
    }

    /// Bind the socket units' sockets and leave them with the fd store.
    pub(super) fn bind_sockets(
        &self,
        socks: &[Unit],
    ) -> Result<Vec<(String, std::os::fd::OwnedFd)>, String> {
        use std::os::fd::{AsFd, FromRawFd, OwnedFd};
        socket::wait_for_devices(socks, self.device_deadline)?;
        let store = self.cfg.run_dir.join("fdstore");
        let key = format!("{}#sockets", self.unit.id);
        // As systemd: the sockets carry the label of the service's domain.
        let label = self
            .main_command()
            .ok()
            .and_then(|m| crate::selinux::exec_label(&execcmd::resolve_path(&m.path)?));
        crate::selinux::set_socket_label(label.as_deref());
        let bound: Result<Vec<_>, String> = socks.iter().map(socket::bind_all).collect();
        crate::selinux::set_socket_label(None);
        let mut fds = Vec::new();
        for b in bound?.into_iter().flatten() {
            let owned = unsafe { OwnedFd::from_raw_fd(b.fd) };
            // Best effort: without the daemon we just rebind next time.
            let put = crate::fdstore::put_until(
                &store,
                &key,
                &b.name,
                owned.as_fd(),
                crate::fdstore::SOCKETS_MAX,
                self.deadline.get(),
            );
            if let (Err(e), true) = (put, self.is_late()) {
                // The next run must not get only those the store took.
                let _ = crate::fdstore::owe_del(&store, &key);
                return Err(e);
            }
            fds.push((b.name, owned));
        }
        Ok(fds)
    }

    /// Past the start's deadline. It holds for the fd store's answers too:
    /// s6-rc waits for the start, and with it every other change, and has no
    /// limit of its own for a Type=notify service.
    pub(super) fn is_late(&self) -> bool {
        self.deadline
            .get()
            .is_some_and(|d| std::time::Instant::now() >= d)
    }

    /// The sockets the fd store holds for the service. With BindToDevice=
    /// they are dropped, for bind_sockets() to bind them anew, when they are
    /// not the ones the socket units describe by now. Err, and dropped too,
    /// when one of the units must not be opened.
    fn held_sockets(&self, socks: &[Unit]) -> Result<Vec<(String, std::os::fd::OwnedFd)>, String> {
        let store = self.cfg.run_dir.join("fdstore");
        let key = format!("{}#sockets", self.unit.id);
        let until = self.deadline.get();
        let held = crate::fdstore::get_until(&store, &key, until)?;
        let refused = socks
            .iter()
            .find_map(|s| Some(format!("{}: {}", s.id, crate::acceptspec::refused(s)?)));
        if refused.is_none() {
            if socket::held_on_devices(socks, &held) {
                return Ok(held);
            }
            log(
                self.id(),
                "BindToDevice=: the held sockets are from other settings, binding them anew",
            );
        }
        crate::fdstore::del_until(&store, &key, None, until);
        if self.is_late() {
            // Not for the next run either.
            let _ = crate::fdstore::owe_del(&store, &key);
            return Err("the fd store does not answer".into());
        }
        refused.map_or(Ok(Vec::new()), Err)
    }

    /// After a real stop: RemoveOnStop= sockets lose their paths, and the
    /// service the sockets held for it, or its next run would listen where no
    /// client can reach it (cups.sock). initconvertd drops them for its own
    /// stops, but not for `s6-rc -d` or s6-rc-update.
    pub(super) fn close_sockets(&self) {
        let mut socks = self.socket_units();
        socks.retain(|s| s.get_bool("Socket", "RemoveOnStop", false));
        if socks.is_empty() {
            return;
        }
        socks.iter().for_each(socket::remove_paths);
        let store = self.cfg.run_dir.join("fdstore");
        crate::fdstore::del(&store, &format!("{}#sockets", self.unit.id), None);
    }

    /// The first start of an on-demand service: listen on its sockets
    /// (held by the fd store) and wait for activity, like systemd's socket
    /// unit in front of an inactive service. Not when s6 restarts one that
    /// ran (Restart=, s6-rc-update) or a job asked for the start; and
    /// without the fd store it just starts.
    pub(super) fn should_wait_on_demand(&self) -> bool {
        if !self.on_demand || self.st.has(keys::ACTIVATED) || self.st.take(keys::START_REQUESTED) {
            return false;
        }
        let socks = self.socket_units();
        if socks.is_empty() {
            return false;
        }
        self.deadline
            .set(self.start_timeout().map(|t| std::time::Instant::now() + t));
        let held = self.hold_sockets(&socks);
        self.deadline.set(None);
        held.unwrap_or_else(|e| {
            log(self.id(), &format!("on demand: {e}; starting it now"));
            false
        })
    }

    /// Whether the fd store holds the unit's sockets, bound now if need be.
    fn hold_sockets(&self, socks: &[Unit]) -> Result<bool, String> {
        let store = self.cfg.run_dir.join("fdstore");
        let key = format!("{}#sockets", self.unit.id);
        if self.held_sockets(socks)?.is_empty() {
            // Dropped here; the store keeps its own copies.
            self.bind_sockets(socks)?;
        }
        // A job may have asked while bind_sockets() waited for an interface.
        Ok(!self.st.take(keys::START_REQUESTED)
            && !crate::fdstore::get_until(&store, &key, self.deadline.get())?.is_empty())
    }

    /// Sockets (kept open by the daemon across restarts) and FDSTORE=
    /// descriptors, arranged on fds 3.. for the final exec.
    pub(super) fn setup_listen_fds(&mut self) -> Result<(), String> {
        use std::os::fd::{IntoRawFd, OwnedFd};
        let store = self.cfg.run_dir.join("fdstore");
        let until = self.deadline.get();
        let mut fds: Vec<(String, OwnedFd)> = Vec::new();
        let socks = self.socket_units();
        if !socks.is_empty() {
            let held = self.held_sockets(&socks)?;
            fds = if held.is_empty() {
                self.bind_sockets(&socks)?
            } else {
                held
            };
        }
        let max: usize = self
            .unit
            .get("Service", "FileDescriptorStoreMax")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if max > 0 {
            fds.extend(crate::fdstore::get_until(&store, &self.unit.id, until)?);
        }
        if fds.is_empty() {
            return Ok(());
        }
        // Above the target range first: these, and s6's readiness pipe.
        let above = (3 + fds.len() as i32).max(100);
        let up = |fd: i32| match unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, above) } {
            n if n < 0 => Err(format!("{} descriptors to pass on: {}", above - 3, errno())),
            n => Ok(n),
        };
        if let Some(fd) = self.notify_fd.filter(|&fd| fd < above) {
            self.notify_fd = Some(up(fd)?);
            unsafe { libc::close(fd) };
        }
        let mut high = Vec::new();
        let mut names = Vec::new();
        for (name, f) in fds {
            let raw = f.into_raw_fd();
            let fd = up(raw)?;
            unsafe { libc::close(raw) };
            high.push(fd);
            names.push(name);
        }
        for (i, fd) in high.iter().enumerate() {
            unsafe {
                libc::dup2(*fd, 3 + i as i32);
                libc::close(*fd);
            }
        }
        self.setenv("LISTEN_FDS", &high.len().to_string());
        self.setenv("LISTEN_PID", &std::process::id().to_string());
        self.setenv("LISTEN_FDNAMES", &names.join(":"));
        Ok(())
    }

    /// The service exited on its own (systemd-rfkill after a few idle
    /// seconds): like systemd's socket unit, wait for activity on the sockets
    /// the daemon holds, then start it again. Ready for s6 meanwhile, and the
    /// daemon reports the unit inactive. SIGTERM (stop) ends the wait; the
    /// daemon starts it at once by removing SOCKET_WAIT and sending SIGUSR1
    /// (`s6-svc -1`). SIGUSR1 is blocked except inside ppoll(), so a wakeup
    /// between the check and the wait is not lost.
    pub(super) fn wait_for_sockets(&self) {
        use std::os::fd::AsRawFd;
        unsafe {
            let mut usr1: libc::sigset_t = std::mem::zeroed();
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut usr1);
            libc::sigaddset(&mut usr1, libc::SIGUSR1);
            libc::sigprocmask(libc::SIG_BLOCK, &usr1, &mut old);
            libc::signal(
                libc::SIGUSR1,
                wake_signal as *const () as libc::sighandler_t,
            );
            let mut during = old;
            libc::sigdelset(&mut during, libc::SIGUSR1);

            let store = self.cfg.run_dir.join("fdstore");
            let held = crate::fdstore::get(&store, &format!("{}#sockets", self.unit.id));
            let mut fds: Vec<libc::pollfd> = held
                .iter()
                .map(|(_, f)| libc::pollfd {
                    fd: f.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            // Nothing held (the daemon is not reachable): start it now.
            while !fds.is_empty() && self.st.has(keys::SOCKET_WAIT) {
                let r = libc::ppoll(
                    fds.as_mut_ptr(),
                    fds.len() as libc::nfds_t,
                    std::ptr::null(),
                    &during,
                );
                if r > 0
                    || (r < 0
                        && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR))
                {
                    break;
                }
            }
            // The daemon removed the key first: its SIGUSR1 may still be on
            // the way, and must not reach the service after exec.
            if !self.st.take(keys::SOCKET_WAIT) && !WOKEN.load(std::sync::atomic::Ordering::SeqCst)
            {
                let ts = libc::timespec {
                    tv_sec: 2,
                    tv_nsec: 0,
                };
                libc::sigtimedwait(&usr1, std::ptr::null_mut(), &ts);
            }
            libc::sigprocmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
            libc::signal(libc::SIGUSR1, libc::SIG_DFL);
        }
    }

    pub(super) fn has_held_sockets(&self) -> bool {
        if self.socket_units().is_empty() {
            return false;
        }
        let store = self.cfg.run_dir.join("fdstore");
        !crate::fdstore::get(&store, &format!("{}#sockets", self.unit.id)).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A Type=notify start has no limit in s6-rc, whose lock it holds: the
    /// runner gives up at the start's deadline when the store doesn't answer,
    /// and the next run doesn't get the sockets of the one that gave up.
    #[test]
    fn a_start_waits_for_the_store_until_its_deadline() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-runner-st-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(&units).unwrap();
        let listen = tmp.join("a.sock");
        fs::write(
            units.join("a.service"),
            "[Service]\nType=notify\nSockets=a.socket\nExecStart=/bin/true\n",
        )
        .unwrap();
        fs::write(
            units.join("a.socket"),
            format!("[Socket]\nListenStream={}\n", listen.display()),
        )
        .unwrap();
        // All in the test's directory: the defaults are the machine's own.
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.run_dir = tmp.join("run");
        cfg.live_dir = tmp.join("live");
        cfg.state_dir = tmp.join("state");
        let store = cfg.run_dir.join("fdstore");
        let (go, stop) = std::sync::mpsc::channel::<()>();
        crate::fake_store::serve(&store, move || {
            let _ = stop.recv();
        });
        let mut r = Runner::new(cfg, "a.service", true).unwrap();
        let socks = r.socket_units();
        assert_eq!(socks.len(), 1);
        // Stuck from here on, until `go` is dropped.
        drop(crate::fdstore::del_now(&store, "stuck").unwrap());

        let t = Instant::now();
        let soon = || Some(Instant::now() + Duration::from_millis(200));
        r.deadline.set(soon());
        assert_eq!(
            r.setup_listen_fds().unwrap_err(),
            "the fd store does not answer"
        );
        assert!(r.is_late());
        r.deadline.set(soon());
        assert!(r.bind_sockets(&socks).is_err());
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());

        drop(go);
        // The next run: what was asked for in vain above is done by now.
        r.deadline.set(None);
        assert_eq!(r.hold_sockets(&socks), Ok(true));
        assert_eq!(crate::fdstore::get(&store, "a.service#sockets").len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A socket unit with address lists on an IP socket: its service doesn't
    /// start, on demand or not, and a socket held from before the setting is
    /// closed. Loopback and port 0, should one be opened after all.
    #[test]
    fn a_service_does_not_start_with_a_refused_socket() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-runner-rs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("w.socket.d")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write(
            "w.service",
            "[Unit]\nRequires=w.socket\n[Service]\nExecStart=/bin/true\n",
        );
        write("w.socket", "[Socket]\nListenStream=127.0.0.1:0\n");
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units.clone()];
        cfg.run_dir = tmp.join("run");
        cfg.live_dir = tmp.join("live");
        cfg.state_dir = tmp.join("state");
        let store = cfg.run_dir.join("fdstore");
        crate::fake_store::serve(&store, || ());
        let held = || crate::fdstore::get(&store, "w.service#sockets").len();
        let mut r = Runner::new(cfg, "w.service", true).unwrap();
        assert_eq!(r.hold_sockets(&r.socket_units()), Ok(true));
        assert_eq!(held(), 1);

        write("w.socket.d/x.conf", "[Socket]\nIPAddressDeny=any\n");
        let why = "w.socket: [Socket] IPAddressDeny= can't be enforced on IP sockets: not opened";
        assert_eq!(r.setup_listen_fds().unwrap_err(), why);
        assert_eq!(held(), 0);
        // Nothing is held now, and nothing is bound anew.
        assert_eq!(r.hold_sockets(&r.socket_units()), Err(why.into()));
        assert_eq!(held(), 0);

        // Taken back: opened again.
        write("w.socket.d/y.conf", "[Socket]\nIPAddressDeny=\n");
        assert_eq!(r.hold_sockets(&r.socket_units()), Ok(true));
        let _ = fs::remove_dir_all(&tmp);
    }
}
