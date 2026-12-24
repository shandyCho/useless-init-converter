//! System settings: machine-id, hostname, console, tmpfiles, sysusers, sysctl,
//! resolv.conf and /run/nologin.

use super::*;

/// systemd-tmpfiles' SuccessExitStatus= (DATAERR, CANTCREAT) counts as fine.
pub(super) fn tmpfiles(args: &[&str], what: &str) {
    match run("/usr/bin/systemd-tmpfiles", args) {
        Some(0 | 65 | 73) => {}
        r => warn(&format!("{what} exited {}", code(r))),
    }
}

/// In place of systemd-machine-id-setup (rule 2): dbus's dbus-uuidgen
/// writes the same 32 hex digits when /etc/machine-id is missing or empty.
pub(super) fn machine_id() {
    let id = "/etc/machine-id";
    if fs::metadata(id).map(|m| m.len() > 0).unwrap_or(false) {
        return;
    }
    if !quiet("dbus-uuidgen", &["--ensure=/etc/machine-id"]) {
        warn("dbus-uuidgen --ensure=/etc/machine-id failed");
    }
}

/// The first line of /etc/hostname that isn't a comment, else localhost.
fn hostname_from(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("localhost")
        .to_string()
}

pub(super) fn hostname() {
    let h = hostname_from(&fs::read_to_string("/etc/hostname").unwrap_or_default());
    // SAFETY: the buffer and its length.
    if unsafe { libc::sethostname(h.as_ptr().cast(), h.len()) } != 0 {
        warn(&format!("sethostname {h} failed"));
    }
}

/// /etc/vconsole.conf's settings (KEY=VALUE, optionally quoted), with
/// vconsole.keymap=, vconsole.keymap_toggle=, vconsole.font=,
/// vconsole.font_map= and vconsole.font_unimap= on the kernel command line
/// taking precedence, as systemd-vconsole-setup reads them.
fn vconsole_settings(conf: &str, cmdline: &str) -> BTreeMap<String, String> {
    let mut s = BTreeMap::new();
    for l in conf.lines() {
        let l = l.trim();
        if l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            s.insert(k.trim().to_string(), v.to_string());
        }
    }
    for w in cmdline.split_whitespace() {
        let w = w.strip_prefix("rd.").unwrap_or(w);
        if let Some((k, v)) = w.strip_prefix("vconsole.").and_then(|r| r.split_once('=')) {
            s.insert(k.to_uppercase(), v.to_string());
        }
    }
    s.retain(|_, v| !v.is_empty());
    s
}

/// In place of systemd-vconsole-setup (rule 2): kbd's loadkeys and setfont
/// with /etc/vconsole.conf's keymap and font, the consoles in UTF-8 mode.
/// udev's 90-vconsole.rules asks systemd-vconsole-setup.service for each new
/// console; this runs once the boot's udev settle is done, for tty1-tty12.
pub(super) fn vconsole() {
    if !Path::new("/dev/tty0").exists() {
        return;
    }
    let s = vconsole_settings(
        &fs::read_to_string("/etc/vconsole.conf").unwrap_or_default(),
        &cmdline(),
    );
    let ttys: Vec<String> = (1..=12)
        .map(|n| format!("/dev/tty{n}"))
        .filter(|t| Path::new(t).exists())
        .collect();
    let utf8 = has("kbd_mode");
    for t in &ttys {
        if utf8 {
            quiet("kbd_mode", &["-u", "-C", t]);
        }
        // ESC % G: the console's UTF-8 mode.
        let _ = fs::OpenOptions::new()
            .write(true)
            .open(t)
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"\x1b%G"));
    }
    if let Some(k) = s.get("KEYMAP") {
        let mut a = vec!["-q", "-C", "/dev/tty1", "-u", k.as_str()];
        if let Some(t) = s.get("KEYMAP_TOGGLE") {
            a.push(t);
        }
        if run("loadkeys", &a) != Some(0) {
            warn(&format!("loadkeys {k} failed"));
        }
    }
    if let Some(f) = s.get("FONT") {
        for t in &ttys {
            let mut a = vec!["-C", t.as_str(), f.as_str()];
            if let Some(m) = s.get("FONT_MAP") {
                a.extend(["-m", m]);
            }
            if let Some(u) = s.get("FONT_UNIMAP") {
                a.extend(["-u", u]);
            }
            if !quiet("setfont", &a) {
                warn(&format!("setfont {f} on {t} failed"));
                break;
            }
        }
    }
}

const NOLOGIN: &str = "/run/nologin";

/// In place of systemd-user-sessions.service: unprivileged logins are
/// allowed once tmpfiles has run (it creates /run/nologin at boot,
/// tmpfiles.d/systemd-nologin.conf) and refused again when the shutdown
/// starts (rc.shutdown runs `early user-sessions-stop`; pam_nologin reads
/// the file).
pub(crate) fn user_sessions(stop: bool) {
    if stop {
        let msg = "System is going down, unprivileged users are not permitted to log in anymore. For technical details, see pam_nologin(8).\n";
        if fs::write(NOLOGIN, msg).is_err() {
            warn("can't create /run/nologin");
        }
    } else if let Err(e) = fs::remove_file(NOLOGIN) {
        if e.kind() != std::io::ErrorKind::NotFound {
            warn(&format!("can't remove /run/nologin: {e}"));
        }
    }
}

pub(super) fn tmpfiles_setup() {
    // Like systemd-tmpfiles-setup.service: SuccessExitStatus=DATAERR CANTCREAT
    tmpfiles(
        &["--create", "--remove", "--boot", "--exclude-prefix=/dev"],
        "systemd-tmpfiles",
    );
    // tmpfiles.d/systemd-nologin.conf just made /run/nologin; logins open
    // here, in place of systemd-user-sessions (no service of its own: one
    // that units depend on would be new at an update, and s6-rc-update
    // restarts what gains a dependency on a new service: gdm with the
    // session, work_history part 220). rc.shutdown writes it again.
    user_sessions(false);
}

pub(super) fn sysusers() {
    let r = run("/usr/bin/systemd-sysusers", &[]);
    if r != Some(0) {
        warn(&format!("systemd-sysusers exited {}", code(r)));
    }
}

pub(super) fn sysctl() {
    let r = run("/usr/sbin/sysctl", &["-q", "--system"]);
    if r != Some(0) {
        warn(&format!("sysctl --system exited {}", code(r)));
    }
}

const NO_RESOLVED_CONF: &str =
    "# Written at boot by uinitconverter's \"resolv\" s6 service (RESOLVED=no).
# rc-manager=symlink: Fedora's resolvconf is resolvectl, i.e. resolved.
[main]
dns=default
rc-manager=symlink
";

/// RESOLVED=no (initconvert init --resolved=no): systemd-resolved does not
/// run on this boot. NetworkManager handles DNS itself, and the stub file
/// /etc/resolv.conf links to points at NetworkManager's copy. All of it is
/// in /run, so the systemd boot keeps using resolved.
pub(super) fn resolv() {
    let nm = "/run/NetworkManager";
    let _ = fs::create_dir_all(format!("{nm}/conf.d"));
    let conf = format!("{nm}/conf.d/99-uinitconverter-no-resolved.conf");
    if fs::write(&conf, NO_RESOLVED_CONF).is_err() {
        warn(&format!("can't write {conf}"));
    }
    if let Some(t) = output("readlink", &["-m", "/etc/resolv.conf"]) {
        let t = t.trim();
        if t.starts_with("/run/systemd/resolve/") {
            if let Some(parent) = Path::new(t).parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::remove_file(t);
            if symlink(format!("{nm}/resolv.conf"), t).is_err() {
                warn(&format!("can't link {t}"));
            }
        }
    }
    restorecon(&["-R", nm, "/run/systemd/resolve"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_first_line() {
        assert_eq!(hostname_from("# c\n\nbox\nother\n"), "box");
        assert_eq!(hostname_from(""), "localhost");
    }

    #[test]
    fn vconsole_conf_and_cmdline() {
        let s = vconsole_settings(
            "KEYMAP=us\nFONT=\"eurlatgr\"\n# FONT_MAP=x\nKEYMAP_TOGGLE=\n",
            "quiet vconsole.keymap=de rd.vconsole.font_unimap=uni",
        );
        assert_eq!(s.get("KEYMAP").map(String::as_str), Some("de"));
        assert_eq!(s.get("FONT").map(String::as_str), Some("eurlatgr"));
        assert_eq!(s.get("FONT_UNIMAP").map(String::as_str), Some("uni"));
        assert!(!s.contains_key("FONT_MAP"));
        assert!(!s.contains_key("KEYMAP_TOGGLE"));
    }
}
