//! Starts and stops beside an s6-rc change that holds the lock (the boot's,
//! or another job's), and recording them in s6-rc's state afterwards.

use std::sync::atomic::Ordering;

use tokio::process::Command;

use super::s6::lock_held;
use super::Daemon;
use crate::index::{stop_atom, Kind};
use crate::loader::Unit;
use crate::tools;

/// Whether start_beside() may start a longrun with s6-svc: only while an
/// s6-rc change holds the lock (the boot's `s6-rc change`, or another of
/// our jobs), never during our own database update: s6-rc-update has just
/// stopped what it restarts and ends the old directories' supervisors at
/// its switch, so a service started there in the old database went down
/// again (colord and NetworkManager-dispatcher, work_history part 234).
fn beside_allowed(our_lock_free: bool, s6rc_lock_held: bool, reloading: bool) -> bool {
    !reloading && (!our_lock_free || s6rc_lock_held)
}

impl Daemon {
    /// beside_allowed() for this moment.
    fn may_start_beside(&self) -> bool {
        let our_lock_free = self.s6.lock.try_lock().is_ok();
        beside_allowed(
            our_lock_free,
            self.s6rc_lock_held(),
            self.s6.reloading.load(Ordering::SeqCst),
        )
    }

    /// Whether some process (the boot's `s6-rc change`, or one of ours) holds
    /// s6-rc's change lock.
    pub(super) fn s6rc_lock_held(&self) -> bool {
        lock_held(&self.cfg.live_dir.join("lock"))
    }

    pub(super) async fn all_dependencies(&self, id: &str) -> Option<Vec<String>> {
        let out = Command::new(tools::path("s6-rc-db"))
            .arg("-l")
            .arg(&self.cfg.live_dir)
            .args(["all-dependencies", id])
            .output()
            .await
            .ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && l != id)
                .collect()
        })
    }

    /// Start a longrun with s6-svc while another s6-rc change holds the lock.
    /// s6-rc keeps the lock for a whole change, including the wait for each
    /// service's readiness. At boot, upowerd and accounts-daemon (Type=dbus,
    /// in the default bundle) need polkit before they take their bus names,
    /// and polkit is D-Bus activated: its `s6-rc change` waited for the boot's
    /// change, which waited for them, until their 105 s start timeout. When
    /// every dependency is up, s6-rc would do nothing but `s6-svc -u` anyway;
    /// reconcile_beside() records the unit in s6-rc once the lock is free.
    pub(super) async fn start_beside(&self, id: &str, unit: &Unit) -> Option<&'static str> {
        // rc.shutdown is bringing everything down: do not start anything.
        if self.cfg.shutting_down() {
            return None;
        }
        if !self.may_start_beside() {
            return None;
        }
        let deps = self.all_dependencies(id).await?;
        let active = self.active_atoms().await;
        // With JOURNAL=no the service's s6-log is one of its dependencies,
        // and it is down for an on-demand unit. s6-rc would only `s6-svc -u`
        // it too, once its own dependencies (the fd holder) are up.
        let logger = format!("{id}.log");
        let missing: Vec<&String> = deps.iter().filter(|d| !active.contains(*d)).collect();
        let start_logger = match missing.as_slice() {
            [] => false,
            [l] if **l == logger => {
                let ldeps = self.all_dependencies(&logger).await?;
                if !ldeps.iter().all(|d| active.contains(d)) {
                    return None;
                }
                true
            }
            _ => return None,
        };
        eprintln!(
            "initconvertd: start {id}: s6-rc is busy with another change, starting it beside"
        );
        if start_logger {
            self.s6.beside.lock().unwrap().insert(logger.clone());
            let ready = Command::new(tools::path("s6-svc"))
                .args(["-wU", "-T", "10000", "-u"])
                .arg(self.scandir(&logger))
                .status()
                .await;
            if !ready.is_ok_and(|s| s.success()) {
                eprintln!("initconvertd: start {id}: logger {logger} did not come up");
                return Some("failed");
            }
        }
        self.s6.beside.lock().unwrap().insert(id.to_string());
        let began = self.began(id);
        self.svc_up(&self.scandir(id)).await;
        Some(self.wait_ready(id, unit, began, None).await)
    }

    /// start_beside() for each longrun of a bundle. At boot, udev wants
    /// bluetooth.target and sound.target while the boot's change waits for
    /// NetworkManager-wait-online, so their `s6-rc change` started bluetoothd
    /// only once the network was up. True when nothing is left for
    /// `s6-rc change`; otherwise it starts the rest (oneshots, longruns whose
    /// dependencies are not up, native s6 services).
    pub(super) async fn start_bundle_beside(&self, id: &str) -> bool {
        if !self.may_start_beside() {
            return false;
        }
        let active = self.active_atoms().await;
        // Unknown: s6-rc finds out itself.
        let Some(atoms) = self.bundle_atoms(id).await else {
            return false;
        };
        let mut left: Vec<String> = atoms.into_iter().filter(|a| !active.contains(a)).collect();
        // One member may need another: repeat while something starts.
        loop {
            let before = left.len();
            let mut rest = Vec::new();
            for atom in left {
                let started = match self.kind_of(&atom) {
                    Some(Kind::Longrun) => {
                        let (_, unit) = self.load_unit(&atom);
                        self.start_beside(&atom, &unit).await.is_some()
                    }
                    _ => false,
                };
                if !started {
                    rest.push(atom);
                }
            }
            left = rest;
            if left.is_empty() || left.len() == before {
                return left.is_empty();
            }
        }
    }

    /// Record the longruns start_beside() started as up in s6-rc, once no
    /// other change holds the lock. False: look again soon.
    pub(super) async fn reconcile_beside(&self) -> bool {
        if self.s6.beside.lock().unwrap().is_empty() {
            return true;
        }
        if self.s6rc_lock_held() {
            return false;
        }
        let _guard = self.s6.lock.lock().await;
        self.reconcile_beside_locked(false).await
    }

    /// The caller holds `s6_lock`. s6-rc waits for a service to be ready
    /// before it records it: one that starts is waited for only with `wait`,
    /// until its first try ends, one between two tries of Restart= never.
    /// They stay for a later pass. False: one is starting. The next try of
    /// the others changes their state files, which starts a pass.
    pub(super) async fn reconcile_beside_locked(&self, wait: bool) -> bool {
        let mut done = true;
        let ids: Vec<String> = self.s6.beside.lock().unwrap().iter().cloned().collect();
        for id in ids {
            // Stopped or given up since: s6-rc already considers it down.
            let began = self.began(&id);
            let mut sv = self.svstat(&id).await.unwrap_or_default();
            if wait && sv.up && !sv.ready {
                // Not by s6-rc: it would wait for the next try as well.
                let (_, unit) = self.load_unit(&id);
                self.wait_ready(&id, &unit, began, None).await;
                sv = self.svstat(&id).await.unwrap_or_default();
            }
            if sv.wanted_up {
                if !sv.up || !sv.ready {
                    done &= !sv.up;
                    continue;
                }
                // The service is up, so this only updates s6-rc's state.
                if let Err(e) = self.s6rc_locked(&["-u", "change"], &[id.clone()]).await {
                    eprintln!("initconvertd: recording {id} in s6-rc: {e}");
                }
            }
            self.s6.beside.lock().unwrap().remove(&id);
            self.forget_unit_state(&id);
        }
        done
    }

    /// Bring up the .stop oneshot (initconvert-gen) of each longrun s6-rc has
    /// up, so that s6-rc stopping it runs its ExecStop=. A unit started by
    /// name (our s6-rc changes, start_beside(), `s6 live start`) doesn't
    /// pull it in, nor does the boot when the set has it usable, and an
    /// s6-rc-update adds it down. Not while a change runs: one that stops
    /// the longrun takes the oneshot down first, and starting it again
    /// would bring the longrun back. Units with a job are left to it.
    /// False: something is left to do or couldn't be looked at.
    pub(super) async fn reconcile_stop_atoms(&self) -> bool {
        if self.cfg.shutting_down() {
            return true;
        }
        if self.s6rc_lock_held() {
            return false;
        }
        let atoms = self.atoms().await;
        if !atoms.iter().any(|a| a.ends_with(".stop")) {
            return true;
        }
        let Ok(_guard) = self.s6.lock.try_lock() else {
            return false;
        };
        let active = self.active_atoms_live().await;
        let mut names = Vec::new();
        let mut job_guards = Vec::new();
        let mut done = true;
        for a in &atoms {
            let Some(base) = a.strip_suffix(".stop") else {
                continue;
            };
            if stop_atom(base) != *a || !active.contains(base) || active.contains(a) {
                continue;
            }
            if let Ok(g) = self.unit_lock(base).try_lock_owned() {
                job_guards.push(g);
                names.push(a.clone());
            } else {
                done = false;
            }
        }
        if names.is_empty() {
            return done;
        }
        // Without -b: if a change took the lock since, fail and retry later
        // with the state it leaves.
        let out = Command::new(tools::path("s6-rc"))
            .arg("-l")
            .arg(&self.cfg.live_dir)
            .args(["-u", "change"])
            .args(&names)
            .output()
            .await;
        match out {
            Ok(o) if !o.status.success() && !self.s6rc_lock_held() => {
                eprintln!(
                    "initconvertd: starting {}: {}",
                    names.join(" "),
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            Err(e) => eprintln!("initconvertd: s6-rc: {e}"),
            _ => {}
        }
        // Looked at again: the change may not have started them all.
        false
    }

    /// Before starting a longrun that s6-rc has up and s6 is told to keep
    /// down: another s6-rc (`s6 set apply`) is stopping it, or has and didn't
    /// write that into its state yet. Waits for the old process, whose
    /// finish must still see a stop, and leaves the service to
    /// reconcile_beside(): that s6-rc writes it down as stopped although it
    /// runs again (bluetoothd, wanted by D-Bus at once; work_history part
    /// 340). One that gave up is down for good and up for s6-rc: only
    /// started.
    pub(super) async fn after_other_stop(&self, id: &str, unit: &Unit) {
        let ms = (unit.stop_timeout_usec() / 1000)
            .saturating_add(5000)
            .min(u32::MAX as u64);
        let _ = Command::new(tools::path("s6-svwait"))
            .args(["-D", "-t", &ms.to_string()])
            .arg(self.scandir(id))
            .status()
            .await;
        // In this order: with the lock free, what s6-rc says is final.
        if self.s6rc_lock_held() || !self.active_atoms_live().await.contains(id) {
            self.s6.beside.lock().unwrap().insert(id.to_string());
        }
    }

    /// Stop a longrun that start_beside() started and s6-rc does not know
    /// about yet (`s6-rc -d change` would do nothing). False if it is not one.
    pub(super) async fn stop_beside(&self, id: &str, unit: &Unit) -> bool {
        {
            let _guard = self.s6.lock.lock().await;
            if !self.s6.beside.lock().unwrap().remove(id) {
                return false;
            }
        }
        let usec = unit.stop_timeout_usec();
        let ms = (usec / 1000).saturating_add(5000).min(u32::MAX as u64);
        let stop = Command::new(tools::path("s6-svc"))
            .args(["-wD", "-T", &ms.to_string(), "-d"])
            .arg(self.scandir(id))
            .status();
        let _ = tokio::join!(stop, self.signal_rest_at_stop(id, unit, true));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beside_only_while_another_change_runs() {
        // Nothing holds a lock: s6-rc starts it.
        assert!(!beside_allowed(true, false, false));
        // The boot's `s6-rc change` holds s6-rc's lock, or another of our
        // jobs holds ours: start beside it.
        assert!(beside_allowed(true, true, false));
        assert!(beside_allowed(false, false, false));
        assert!(beside_allowed(false, true, false));
        // Our own reload (it holds our lock, s6-rc-update holds s6-rc's):
        // wait for it (work_history part 234).
        assert!(!beside_allowed(false, true, true));
        assert!(!beside_allowed(false, false, true));
    }
}
