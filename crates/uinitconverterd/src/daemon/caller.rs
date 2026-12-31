//! Who is calling: message arguments and replies, credentials, authorization.

use super::*;

/// Calls in progress, by user: a call keeps its message, and the ones that
/// wait for polkit, a job or a lock add up.
#[derive(Default)]
pub struct Calls(Mutex<HashMap<Option<u32>, Held>>);

/// How many calls, and the bytes of their messages.
#[derive(Clone, Copy, Default)]
struct Held {
    calls: usize,
    bytes: usize,
}

/// For one user, except root and the daemon's own.
const CALLS_MAX: usize = 256;

/// Of these calls together. The longest that any user may send, a list of
/// units, has 2 MB (LISTS_BODY_MAX).
const BYTES_MAX: usize = 16 << 20;

impl Calls {
    /// None if the user has too many already, or this one of `len` bytes would
    /// be too much.
    fn begin(self: &Arc<Self>, uid: Option<u32>, len: usize) -> Option<Call> {
        let mut calls = self.0.lock().unwrap();
        let mut held = calls.get(&uid).copied().unwrap_or_default();
        let free = uid == Some(0) || uid == Some(unsafe { libc::getuid() });
        if !free && (held.calls >= CALLS_MAX || held.bytes.saturating_add(len) > BYTES_MAX) {
            return None;
        }
        held.calls += 1;
        held.bytes += len;
        calls.insert(uid, held);
        Some(Call(self.clone(), uid, len))
    }
}

pub(super) struct Call(Arc<Calls>, Option<u32>, usize);

impl Drop for Call {
    fn drop(&mut self) {
        let mut calls = self.0 .0.lock().unwrap();
        if let Some(held) = calls.get_mut(&self.1) {
            held.calls -= 1;
            held.bytes -= self.2;
            if held.calls == 0 {
                calls.remove(&self.1);
            }
        }
    }
}

/// Whether a process sees only its own user's processes in its /proc: that
/// of the host with hidepid=, or of a service with ProtectProc=.
pub(super) fn has_hidepid(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).map_or(true, |m| hidepid(&m))
}

fn hidepid(mountinfo: &str) -> bool {
    // The last one mounted there is what it sees.
    let proc = mountinfo
        .lines()
        .rfind(|l| l.split(' ').nth(4) == Some("/proc"));
    let options = proc.and_then(|l| l.rsplit(' ').next()).unwrap_or_default();
    options
        .split(',')
        .filter_map(|o| o.strip_prefix("hidepid="))
        .any(|v| !matches!(v, "0" | "off"))
}

impl Daemon {
    /// The call's place among its user's, for as long as it is kept.
    pub(super) async fn begin_call(&self, c: &Peer, msg: &Message) -> R<Call> {
        let uid = self.caller_uid(c, msg).await;
        self.calls.begin(uid, msg.data().len()).ok_or_else(|| {
            err(
                E_LIMITS,
                format!(
                    "More than {CALLS_MAX} calls or {BYTES_MAX} bytes of this user are in progress"
                ),
            )
        })
    }

    pub(super) fn args<T>(msg: &Message) -> R<T>
    where
        T: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        msg.body()
            .deserialize::<T>()
            .map_err(|e| err(E_INVALID_ARGS, e.to_string()))
    }

    /// Whether a call's arguments have the types they should, without reading them.
    pub(super) fn signed(body: &zbus::message::Body, expected: &str) -> R<()> {
        if body.signature() == expected {
            return Ok(());
        }
        let got = body.signature();
        Err(err(
            E_INVALID_ARGS,
            format!("Signature mismatch: got `{got}`, expected `{expected}`."),
        ))
    }

    pub(super) async fn reply<B>(&self, c: &Peer, msg: &Message, body: &B) -> R<()>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        c.conn.reply(&msg.header(), body).await.map_err(zerr)
    }

    pub(super) async fn caller_uid(&self, c: &Peer, msg: &Message) -> Option<u32> {
        if c.uid.is_some() {
            return c.uid;
        }
        let hdr = msg.header();
        let sender = hdr.sender()?.to_string();
        if let Some(u) = self.uid_cache.lock().unwrap().get(&sender) {
            return Some(*u);
        }
        let proxy = zbus::fdo::DBusProxy::new(&c.conn).await.ok()?;
        let name = zbus::names::BusName::try_from(sender.clone()).ok()?;
        let uid = proxy.get_connection_unix_user(name).await.ok()?;
        let mut cache = self.uid_cache.lock().unwrap();
        // Unique names are never reused, but they pile up: keep it bounded.
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(sender, uid);
        Some(uid)
    }

    pub(super) async fn caller_pid(&self, c: &Peer, msg: &Message) -> Option<u32> {
        if c.pid.is_some() {
            return c.pid;
        }
        let hdr = msg.header();
        let sender = hdr.sender()?.to_string();
        let proxy = zbus::fdo::DBusProxy::new(&c.conn).await.ok()?;
        let name = zbus::names::BusName::try_from(sender).ok()?;
        proxy.get_connection_unix_process_id(name).await.ok()
    }

    pub(super) async fn require_privileged(&self, c: &Peer, msg: &Message) -> R<()> {
        self.authorize_with(
            c,
            msg,
            "org.freedesktop.systemd1.manage-units",
            HashMap::new(),
        )
        .await
    }

    /// manage-units for one unit, with the details systemd passes to polkit:
    /// rules such as `action.lookup("unit") == "foo.service"` match on them.
    pub(super) async fn require_unit(
        &self,
        c: &Peer,
        msg: &Message,
        unit: &str,
        verb: &str,
    ) -> R<()> {
        let details = HashMap::from([
            ("unit".to_string(), unit.to_string()),
            ("verb".to_string(), verb.to_string()),
            (
                "polkit.message".to_string(),
                format!("Authentication is required to {verb} '{unit}'."),
            ),
            ("polkit.gettext_domain".to_string(), "systemd".to_string()),
        ]);
        self.authorize_with(c, msg, "org.freedesktop.systemd1.manage-units", details)
            .await
    }

    pub(super) async fn authorize(&self, c: &Peer, msg: &Message, action: &str) -> R<()> {
        self.authorize_with(c, msg, action, HashMap::new()).await
    }

    /// Root and ALLOW_UIDS pass; other callers on the bus are checked with
    /// polkit using systemd's action IDs (the policy ships with systemd).
    pub(super) async fn authorize_with(
        &self,
        c: &Peer,
        msg: &Message,
        action: &str,
        details: HashMap<String, String>,
    ) -> R<()> {
        match self.caller_uid(c, msg).await {
            Some(0) => return Ok(()),
            Some(u) if self.cfg.allow_uids.contains(&u) => return Ok(()),
            None => return Err(err(E_ACCESS, "Access denied")),
            Some(_) => {}
        }
        // Peer-to-peer callers are root-only; polkit needs a bus name.
        let hdr = msg.header();
        let Some(sender) = hdr
            .sender()
            .map(|s| s.to_string())
            .filter(|_| c.uid.is_none())
        else {
            return Err(err(E_ACCESS, "Access denied"));
        };
        let interactive = hdr
            .primary()
            .flags()
            .contains(zbus::message::Flags::AllowInteractiveAuth);
        drop(hdr);
        let mut subject_details: HashMap<String, Value<'static>> = HashMap::new();
        subject_details.insert("name".into(), Value::from(sender));
        let subject = ("system-bus-name".to_string(), subject_details);
        let reply = c
            .conn
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "CheckAuthorization",
                &(subject, action, details, u32::from(interactive), ""),
            )
            .await;
        let Ok(reply) = reply else {
            // No polkit: fail closed.
            return Err(err(E_ACCESS, "Access denied"));
        };
        match reply
            .body()
            .deserialize::<((bool, bool, HashMap<String, String>),)>()
        {
            Ok(((true, _, _),)) => Ok(()),
            Ok(((false, true, _),)) => Err(err(
                "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
                "Interactive authentication required.",
            )),
            _ => Err(err(E_ACCESS, "Access denied")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_limited_per_user() {
        let calls = Arc::new(Calls::default());
        let user = Some(unsafe { libc::getuid() } + 1);
        let mut some: Vec<_> = (0..CALLS_MAX).map(|_| calls.begin(user, 1)).collect();
        assert!(some.iter().all(Option::is_some));
        assert!(calls.begin(user, 1).is_none() && calls.begin(None, 1).is_some());
        some.pop();
        assert!(calls.begin(user, 1).is_some());
        drop(some);
        assert!(calls.0.lock().unwrap().is_empty());
    }

    #[test]
    fn the_bytes_of_calls_are_limited_per_user() {
        let calls = Arc::new(Calls::default());
        let own = unsafe { libc::getuid() };
        let user = Some(own + 1);
        // Too long by itself: nothing is kept of it.
        assert!(calls.begin(user, BYTES_MAX + 1).is_none());
        assert!(calls.begin(user, usize::MAX).is_none());
        assert!(calls.0.lock().unwrap().is_empty());
        // The longest list that manager.rs reads, a few times over.
        let lists: Vec<_> = (0..4)
            .map(|_| calls.begin(user, manager::LISTS_BODY_MAX + 1024))
            .collect();
        assert!(lists.iter().all(Option::is_some));
        drop(lists);
        let most = calls.begin(user, BYTES_MAX);
        assert!(most.is_some() && calls.begin(user, 1).is_none());
        for free in [Some(0), Some(own)] {
            assert!(calls.begin(free, BYTES_MAX + 1).is_some());
        }
        assert!(calls.begin(Some(own + 2), BYTES_MAX).is_some());
        drop(most);
        assert!(calls.begin(user, BYTES_MAX).is_some());
        assert!(calls.0.lock().unwrap().is_empty());
    }

    #[test]
    fn hidepid_of_the_last_proc() {
        let open = "22 1 0:21 / /proc rw,nosuid shared:12 - proc proc rw\n";
        let hidden = "90 22 0:55 / /proc rw - proc proc rw,hidepid=invisible\n";
        assert!(!hidepid(open) && hidepid(&format!("{open}{hidden}")));
        assert!(!hidepid(&hidden.replace("invisible", "off")));
        assert!(!hidepid(&hidden.replace("/proc rw - ", "/srv/proc rw - ")));
    }
}
