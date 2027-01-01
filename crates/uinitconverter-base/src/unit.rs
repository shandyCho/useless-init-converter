//! systemd unit file parser.
//!
//! Keeps every assignment in file order (fragment first, then drop-ins), so
//! list-valued settings can honour systemd's "empty assignment resets" rule.

use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct UnitFile {
    /// (section, key, value) in the order they were read.
    pub entries: Vec<(String, String, String)>,
}

/// The settings in [Unit] that list units. No quotes or escapes there: the
/// `\x2d` of `srv-a\x2db.mount` belongs to the name.
const UNIT_NAMES: [&str; 12] = [
    "After",
    "Before",
    "BindsTo",
    "Conflicts",
    "JoinsNamespaceOf",
    "OnFailure",
    "OnSuccess",
    "PartOf",
    "Requires",
    "Requisite",
    "Upholds",
    "Wants",
];

/// Those in [Install]: quotes, but no escapes. systemd can't read an escaped
/// name in Also= either, so that one is as any list.
const INSTALL_NAMES: [&str; 4] = ["Alias", "RequiredBy", "UpheldBy", "WantedBy"];

impl UnitFile {
    pub fn parse_file(&mut self, path: &Path) -> io::Result<()> {
        let text = fs::read_to_string(path)?;
        self.parse_str(&text);
        Ok(())
    }

    pub fn parse_str(&mut self, text: &str) {
        let mut section = String::new();
        let mut pending: Option<String> = None;

        for raw in text.lines() {
            let line = raw.trim_start();
            if line.starts_with('#') || line.starts_with(';') {
                // Comments are skipped, inside a continuation too, and are
                // never continued themselves (a trailing '\' is part of it).
                continue;
            }
            let mut line = match pending.take() {
                Some(mut p) => {
                    p.push(' ');
                    p.push_str(line);
                    p
                }
                None => line.to_string(),
            };
            if line.ends_with('\\') && !line.ends_with("\\\\") {
                line.pop();
                pending = Some(line);
                continue;
            }
            self.parse_line(&mut section, &line);
        }
        if let Some(line) = pending {
            self.parse_line(&mut section, &line);
        }
    }

    fn parse_line(&mut self, section: &mut String, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            return;
        }
        if line.starts_with('[') && line.ends_with(']') {
            *section = line[1..line.len() - 1].trim().to_string();
            return;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = current_name(section, k.trim());
            self.entries
                .push((section.clone(), k.to_string(), v.trim().to_string()));
        }
    }

    /// What DynamicUser=yes implies in systemd, as assignments of its own at
    /// the end, so every reader finds it and nothing weaker wins. Fedora's
    /// wsdd.service and fwupd-refresh.service rely on it. Once all of a unit's
    /// files are read; a second call adds nothing.
    pub fn imply_dynamic_user(&mut self) {
        if self.get_bool("Service", "DynamicUser") != Some(true) {
            return;
        }
        for (key, want) in DYNAMIC_USER {
            let had = self.get("Service", key).unwrap_or("no");
            let stricter = match *key {
                "ProtectHome" => parse_bool(had) != Some(false),
                "PrivateTmp" => had == "disconnected",
                _ => false,
            };
            if had != *want && !stricter {
                self.entries
                    .push(("Service".into(), key.to_string(), want.to_string()));
            }
        }
    }

    /// Last assignment of a scalar setting. An empty assignment resets to default.
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|(s, k, _)| s == section && k == key)
            .map(|(_, _, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }

    /// All assignments of a list setting, honouring empty-assignment resets.
    pub fn get_all(&self, section: &str, key: &str) -> Vec<&str> {
        let mut out = Vec::new();
        for (s, k, v) in &self.entries {
            if s == section && k == key {
                if v.is_empty() {
                    out.clear();
                } else {
                    out.push(v.as_str());
                }
            }
        }
        out
    }

    /// List setting split into whitespace-separated (optionally quoted) words.
    /// Names of units keep their escapes, as with systemd.
    pub fn get_words(&self, section: &str, key: &str) -> Vec<String> {
        let values = self.get_all(section, key).into_iter();
        if section == "Unit" && UNIT_NAMES.contains(&key) {
            let names = values.flat_map(str::split_whitespace);
            return names.map(String::from).collect();
        }
        if section == "Install" && INSTALL_NAMES.contains(&key) {
            let names = values.flat_map(str::split_whitespace);
            return names.map(|n| n.trim_matches(['"', '\'']).into()).collect();
        }
        values
            .flat_map(|v| split_words(v).unwrap_or_default())
            .collect()
    }

    pub fn get_bool(&self, section: &str, key: &str) -> Option<bool> {
        self.get(section, key).and_then(parse_bool)
    }

    pub fn keys_in(&self, section: &str) -> Vec<&str> {
        let mut keys: Vec<&str> = self
            .entries
            .iter()
            .filter(|(s, _, _)| s == section)
            .map(|(_, k, _)| k.as_str())
            .collect();
        keys.dedup();
        keys
    }

    pub fn sections(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (s, _, _) in &self.entries {
            if !out.contains(&s.as_str()) {
                out.push(s);
            }
        }
        out
    }
}

/// What DynamicUser=yes implies in systemd and the runner applies.
pub const DYNAMIC_USER: &[(&str, &str)] = &[
    ("NoNewPrivileges", "yes"),
    ("PrivateTmp", "yes"),
    ("ProtectHome", "read-only"),
    ("ProtectSystem", "strict"),
    ("RestrictSUIDSGID", "yes"),
];

/// The name systemd documents for a setting it still accepts by its old one.
/// Here, so that every reader of a unit knows only one name and the last
/// assignment counts, whichever name it has. Fedora's intel_lpmd.service
/// sets StartLimitInterval=.
fn current_name<'a>(section: &str, key: &'a str) -> &'a str {
    match (section, key) {
        ("Unit", "StartLimitInterval") => "StartLimitIntervalSec",
        _ => key,
    }
}

pub fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "yes" | "true" | "on" | "y" | "t" => Some(true),
        "0" | "no" | "false" | "off" | "n" | "f" => Some(false),
        _ => None,
    }
}

/// Split a value into words using systemd's quoting rules: whitespace separates
/// words, single and double quotes group, C-style escapes are processed outside
/// single quotes.
pub fn split_words(s: &str) -> Result<Vec<String>, String> {
    Ok(split_marked(s)?.into_iter().map(|(w, _)| w).collect())
}

/// split_words(), and for each word whether it was written as it is, without
/// quotes and escapes: only then ";" separates the commands of an Exec line.
pub fn split_marked(s: &str) -> Result<Vec<(String, bool)>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut plain = true;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push((std::mem::take(&mut cur), plain));
                    (in_word, plain) = (false, true);
                }
            }
            '"' => {
                (in_word, plain) = (true, false);
                loop {
                    match chars.next() {
                        None => return Err(format!("unterminated double quote in: {s}")),
                        Some('"') => break,
                        Some('\\') => cunescape_one(&mut chars, &mut cur)?,
                        Some(c) => cur.push(c),
                    }
                }
            }
            '\'' => {
                (in_word, plain) = (true, false);
                loop {
                    match chars.next() {
                        None => return Err(format!("unterminated single quote in: {s}")),
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                    }
                }
            }
            '\\' => {
                (in_word, plain) = (true, false);
                cunescape_one(&mut chars, &mut cur)?;
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push((cur, plain));
    }
    Ok(words)
}

fn cunescape_one(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
) -> Result<(), String> {
    let c = chars.next().ok_or("trailing backslash")?;
    match c {
        'n' => out.push('\n'),
        't' => out.push('\t'),
        'r' => out.push('\r'),
        'a' => out.push('\x07'),
        'b' => out.push('\x08'),
        'f' => out.push('\x0c'),
        'v' => out.push('\x0b'),
        's' => out.push(' '),
        'x' => {
            let hex: String = (0..2).filter_map(|_| chars.next()).collect();
            let b = u8::from_str_radix(&hex, 16).map_err(|_| format!("bad \\x escape: {hex}"))?;
            out.push(b as char);
        }
        '0'..='7' => {
            let mut oct = String::from(c);
            for _ in 0..2 {
                if let Some(&d) = chars.peek() {
                    if ('0'..='7').contains(&d) {
                        oct.push(d);
                        chars.next();
                    }
                }
            }
            let b = u8::from_str_radix(&oct, 8).map_err(|_| "bad octal escape")?;
            out.push(b as char);
        }
        // Covers \\ \" \' \$ and a backslash before whitespace.
        c => out.push(c),
    }
    Ok(())
}

/// Parse a systemd time span ("90", "5s", "1min 30s", "infinity") into microseconds.
pub fn parse_timespan_usec(v: &str, default_unit_usec: u64) -> Option<u64> {
    let v = v.trim();
    if v == "infinity" {
        return Some(u64::MAX);
    }
    let mut total: u64 = 0;
    let mut rest = v;
    let mut any = false;
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let num_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_end == 0 {
            return None;
        }
        let num: f64 = rest[..num_end].parse().ok()?;
        rest = rest[num_end..].trim_start();
        let unit_end = rest
            .find(|c: char| !c.is_alphabetic())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        rest = &rest[unit_end..];
        let mult: f64 = match unit {
            "" => default_unit_usec as f64,
            "us" | "usec" | "µs" | "μs" => 1.0,
            "ms" | "msec" => 1e3,
            "s" | "sec" | "second" | "seconds" => 1e6,
            "m" | "min" | "minute" | "minutes" => 60e6,
            "h" | "hr" | "hour" | "hours" => 3600e6,
            "d" | "day" | "days" => 86400e6,
            "w" | "week" | "weeks" => 604800e6,
            // systemd's USEC_PER_MONTH and USEC_PER_YEAR (30.44 and 365.25 days).
            "M" | "month" | "months" => 2629800e6,
            "y" | "year" | "years" => 31557600e6,
            _ => return None,
        };
        total = total.saturating_add((num * mult) as u64);
        any = true;
    }
    any.then_some(total)
}

/// A Timeout*Sec= value. As in systemd, 0 disables the timeout like
/// "infinity" does (docker.service has TimeoutStartSec=0), so both give
/// u64::MAX.
pub fn parse_timeout_usec(v: &str) -> Option<u64> {
    parse_timespan_usec(v, 1_000_000).map(|u| if u == 0 { u64::MAX } else { u })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All readers see what DynamicUser=yes implies; a stricter value stays.
    #[test]
    fn dynamic_user_implies() {
        let implied = |text: &str| {
            let mut u = UnitFile::default();
            u.parse_str(&format!("[Service]\n{text}"));
            u.imply_dynamic_user();
            let n = u.entries.len();
            u.imply_dynamic_user();
            assert_eq!(n, u.entries.len());
            DYNAMIC_USER
                .iter()
                .map(|(k, _)| u.get("Service", k).unwrap_or("-").to_string())
                .collect::<Vec<_>>()
        };
        let all = ["yes", "yes", "read-only", "strict", "yes"];
        assert_eq!(implied("DynamicUser=yes\n"), all);
        let weaker = "NoNewPrivileges=no\nPrivateTmp=no\nProtectHome=no\n\
            ProtectSystem=full\nRestrictSUIDSGID=no\n";
        assert_eq!(implied(&format!("DynamicUser=yes\n{weaker}")), all);
        for home in ["yes", "true", "tmpfs"] {
            let own = format!("DynamicUser=1\nProtectHome={home}\nPrivateTmp=disconnected\n");
            assert_eq!(
                implied(&own),
                ["yes", "disconnected", home, "strict", "yes"]
            );
        }
        assert_eq!(implied("DynamicUser=no\n"), ["-"; 5]);
    }

    #[test]
    fn parse_and_reset() {
        let mut u = UnitFile::default();
        u.parse_str(
            "[Unit]\nDescription=Test \\\n  service\n# c\n[Service]\nEnvironment=A=1\nEnvironment=\nEnvironment=B=2 \"C=3 4\"\n",
        );
        assert_eq!(u.get("Unit", "Description"), Some("Test  service"));
        assert_eq!(u.get_words("Service", "Environment"), vec!["B=2", "C=3 4"]);
        u.parse_str("[Unit]\nAfter=srv-a\\x2db.mount  x.service\nRequiresMountsFor=\"/a b\"\n");
        assert_eq!(
            u.get_words("Unit", "After"),
            ["srv-a\\x2db.mount", "x.service"]
        );
        assert_eq!(u.get_words("Unit", "RequiresMountsFor"), ["/a b"]);
    }

    #[test]
    fn comments_are_not_continued() {
        let mut u = UnitFile::default();
        u.parse_str("[Service]\n# old: \\\nType=notify\nExecStart=/bin/a \\\n # inside\n  -x\n");
        assert_eq!(u.get("Service", "Type"), Some("notify"));
        assert_eq!(u.get("Service", "ExecStart"), Some("/bin/a  -x"));
    }

    #[test]
    fn old_names() {
        let get = |text: &str| {
            let mut u = UnitFile::default();
            u.parse_str(text);
            assert_eq!(u.get("Unit", "StartLimitInterval"), None);
            u.get("Unit", "StartLimitIntervalSec").map(str::to_string)
        };
        let (old, new) = ("StartLimitInterval=200\n", "StartLimitIntervalSec=5\n");
        assert_eq!(get(&format!("[Unit]\n{old}")).as_deref(), Some("200"));
        // A drop-in's assignment counts under either name.
        assert_eq!(get(&format!("[Unit]\n{old}{new}")).as_deref(), Some("5"));
        assert_eq!(get(&format!("[Unit]\n{new}{old}")).as_deref(), Some("200"));
        assert_eq!(get(&format!("[Unit]\n{new}StartLimitInterval=\n")), None);
        assert_eq!(get(&format!("[Service]\n{old}")), None);
    }

    #[test]
    fn words() {
        assert_eq!(
            split_words(r#"/bin/echo "a b" 'c\d' e\x41"#).unwrap(),
            vec!["/bin/echo", "a b", "c\\d", "eA"]
        );
    }

    #[test]
    fn timespans() {
        assert_eq!(parse_timespan_usec("90", 1_000_000), Some(90_000_000));
        assert_eq!(parse_timespan_usec("1min 30s", 1_000_000), Some(90_000_000));
        assert_eq!(parse_timespan_usec("500ms", 1_000_000), Some(500_000));
        assert_eq!(parse_timespan_usec("20µs", 1_000_000), Some(20));
        assert_eq!(
            parse_timespan_usec("1y 1M", 1_000_000),
            Some(31_557_600_000_000 + 2_629_800_000_000)
        );
        assert_eq!(parse_timeout_usec("0"), Some(u64::MAX));
        assert_eq!(parse_timeout_usec("infinity"), Some(u64::MAX));
        assert_eq!(parse_timeout_usec("90"), Some(90_000_000));
    }
}
