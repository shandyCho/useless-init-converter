//! Unit names in paths and on the bus, and signal names.

/// systemd's bus_label_escape(): object path element for a unit name.
pub fn bus_label_escape(s: &str) -> String {
    if s.is_empty() {
        return "_".into();
    }
    let mut out = String::new();
    for (i, b) in s.bytes().enumerate() {
        if b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()) {
            out.push(b as char);
        } else {
            out.push_str(&format!("_{b:02x}"));
        }
    }
    out
}

/// `s` as one path component: unchanged if it is one, else bus-label
/// escaped (letters, digits and `_` only), so it can never be "..", an
/// absolute path or a subdirectory. Unit ids name directories (state,
/// cgroups); an invalid name from the bus must not leave them.
pub fn path_component(s: &str) -> std::borrow::Cow<'_, str> {
    if s.is_empty() || s == "." || s == ".." || s.contains('/') || s.contains('\0') {
        bus_label_escape(s).into()
    } else {
        s.into()
    }
}

/// Two hex digits as a byte.
fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let d = |c: u8| (c as char).to_digit(16);
    Some((d(hi)? * 16 + d(lo)?) as u8)
}

pub fn bus_label_unescape(s: &str) -> String {
    if s == "_" {
        return String::new();
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_' && i + 2 < b.len() {
            if let Some(v) = hex_byte(b[i + 1], b[i + 2]) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// systemd's unit_name_path_escape() (systemd-escape --path): "/" and
/// surrounding slashes dropped, "/" as "-", anything but [A-Za-z0-9:_.]
/// (and a leading ".") as \xNN.
pub fn unit_name_path_escape(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    if parts.is_empty() {
        return "-".into();
    }
    let mut out = String::new();
    for (i, b) in parts.join("/").bytes().enumerate() {
        match b {
            b'/' => out.push('-'),
            b'.' if i == 0 => out.push_str("\\x2e"),
            b if b.is_ascii_alphanumeric() || b":_.".contains(&b) => out.push(b as char),
            b => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

/// Unescape a unit name instance (systemd-escape --unescape).
pub fn unit_name_unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'-' {
            out.push(b'/');
        } else if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
            if let Some(v) = hex_byte(b[i + 2], b[i + 3]) {
                out.push(v);
                i += 4;
                continue;
            }
            out.push(b[i]);
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn signal_number(name: &str) -> Option<i32> {
    if let Ok(n) = name.parse::<i32>() {
        return Some(n);
    }
    let n = name.trim_start_matches("SIG");
    Some(match n {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "ILL" => libc::SIGILL,
        "TRAP" => libc::SIGTRAP,
        "ABRT" => libc::SIGABRT,
        "BUS" => libc::SIGBUS,
        "FPE" => libc::SIGFPE,
        "KILL" => libc::SIGKILL,
        "USR1" => libc::SIGUSR1,
        "SEGV" => libc::SIGSEGV,
        "USR2" => libc::SIGUSR2,
        "PIPE" => libc::SIGPIPE,
        "ALRM" => libc::SIGALRM,
        "TERM" => libc::SIGTERM,
        "CHLD" => libc::SIGCHLD,
        "CONT" => libc::SIGCONT,
        "STOP" => libc::SIGSTOP,
        "TSTP" => libc::SIGTSTP,
        "WINCH" => libc::SIGWINCH,
        "PWR" => libc::SIGPWR,
        _ => {
            if let Some(off) = n.strip_prefix("RTMIN+") {
                return off.parse::<i32>().ok().map(|o| libc::SIGRTMIN() + o);
            }
            return None;
        }
    })
}

pub fn signal_name(sig: i32) -> String {
    let names = [
        (libc::SIGHUP, "HUP"),
        (libc::SIGINT, "INT"),
        (libc::SIGQUIT, "QUIT"),
        (libc::SIGILL, "ILL"),
        (libc::SIGTRAP, "TRAP"),
        (libc::SIGABRT, "ABRT"),
        (libc::SIGBUS, "BUS"),
        (libc::SIGFPE, "FPE"),
        (libc::SIGKILL, "KILL"),
        (libc::SIGUSR1, "USR1"),
        (libc::SIGSEGV, "SEGV"),
        (libc::SIGUSR2, "USR2"),
        (libc::SIGPIPE, "PIPE"),
        (libc::SIGALRM, "ALRM"),
        (libc::SIGTERM, "TERM"),
        (libc::SIGCHLD, "CHLD"),
        (libc::SIGCONT, "CONT"),
        (libc::SIGSTOP, "STOP"),
        (libc::SIGTSTP, "TSTP"),
        (libc::SIGTTIN, "TTIN"),
        (libc::SIGTTOU, "TTOU"),
        (libc::SIGURG, "URG"),
        (libc::SIGXCPU, "XCPU"),
        (libc::SIGXFSZ, "XFSZ"),
        (libc::SIGVTALRM, "VTALRM"),
        (libc::SIGPROF, "PROF"),
        (libc::SIGWINCH, "WINCH"),
        (libc::SIGIO, "IO"),
        (libc::SIGPWR, "PWR"),
        (libc::SIGSYS, "SYS"),
    ];
    names
        .iter()
        .find(|(n, _)| *n == sig)
        .map(|(_, s)| s.to_string())
        .unwrap_or_else(|| sig.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn path_escape() {
        assert_eq!(
            unit_name_path_escape("/sys/devices/pci0000:00/a-b c"),
            "sys-devices-pci0000:00-a\\x2db\\x20c"
        );
        assert_eq!(unit_name_path_escape("/"), "-");
        assert_eq!(unit_name_path_escape("/.hidden//x/"), "\\x2ehidden-x");
        assert_eq!(
            unit_name_unescape(&unit_name_path_escape("/dev/sda1")),
            "dev/sda1"
        );
    }

    #[test]
    fn label() {
        assert_eq!(bus_label_escape("sshd.service"), "sshd_2eservice");
        assert_eq!(bus_label_escape("1foo"), "_31foo");
        assert_eq!(bus_label_unescape("sshd_2eservice"), "sshd.service");
        assert_eq!(unit_name_unescape("dev-sda1"), "dev/sda1");
        assert_eq!(unit_name_unescape("a\\x2db"), "a-b");
        // Not hex, and no character boundary after it.
        assert_eq!(unit_name_unescape("a\\x€b"), "a\\x€b");
        assert_eq!(bus_label_unescape("a_€b"), "a_€b");
    }

    #[test]
    fn one_component() {
        assert_eq!(path_component("user@0.service"), "user@0.service");
        assert_eq!(path_component("-.mount"), "-.mount");
        assert_eq!(path_component("...service"), "...service");
        for bad in ["../../etc/x.service", "/etc", "a/b.service", "..", ".", ""] {
            let c = path_component(bad);
            assert!(
                !c.contains('/') && c != ".." && c != "." && !c.is_empty(),
                "{bad} -> {c}"
            );
        }
        let st = crate::state::for_unit(Path::new("/run/x"), "../../../etc/y.service");
        assert_eq!(st.dir.parent(), Some(Path::new("/run/x/units")));
    }
}
