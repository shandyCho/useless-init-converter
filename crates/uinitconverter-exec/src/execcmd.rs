//! ExecStart=-style command lines: prefixes, word splitting, $VAR expansion.

use crate::loader::{expand_specifiers, Unit};
use crate::unit::split_marked;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecCommand {
    pub path: String,
    /// Unexpanded argv (argv[0] included).
    pub argv: Vec<String>,
    /// '-' prefix: failure is ignored.
    pub ignore_failure: bool,
    /// '+': run with full privileges (no User=, no sandboxing).
    pub privileged: bool,
    /// '!': keep sandboxing, but skip the User=/Group= switch. Not for '!!',
    /// which has an effect only on kernels without ambient capabilities.
    pub no_setuid: bool,
    /// ':' prefix: no environment variable substitution.
    pub no_env_expand: bool,
}

/// The commands of one Exec*= line of `unit`, as written in the file
/// (`unit.file`, not `unit.get_all()`). As systemd does, the words, ";" and
/// the prefixes are read first and the specifiers expanded in each word after
/// that: whatever an instance name decodes to (%I) stays within its word.
/// A ";" that is quoted or escaped is an argument (`find -exec ... \;`).
pub fn parse(value: &str, unit: &Unit) -> Result<Vec<ExecCommand>, String> {
    let words = split_marked(value)?;
    let mut cmds = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for (w, plain) in words {
        if plain && w == ";" {
            if !cur.is_empty() {
                cmds.push(build(std::mem::take(&mut cur), unit)?);
            }
        } else {
            cur.push(w);
        }
    }
    if !cur.is_empty() {
        cmds.push(build(cur, unit)?);
    }
    Ok(cmds)
}

fn build(mut words: Vec<String>, unit: &Unit) -> Result<ExecCommand, String> {
    let mut cmd = ExecCommand::default();
    let first = words.remove(0);
    let mut argv0_from_next = false;
    let mut bangs = 0;
    let mut rest = first.as_str();
    loop {
        if let Some(r) = rest.strip_prefix('-') {
            cmd.ignore_failure = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('@') {
            argv0_from_next = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('+') {
            cmd.privileged = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('!') {
            bangs += 1;
            rest = r;
        } else if let Some(r) = rest.strip_prefix(':') {
            cmd.no_env_expand = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('|') {
            rest = r;
        } else {
            break;
        }
    }
    cmd.no_setuid = bangs == 1;
    cmd.path = expand_specifiers(rest, unit);
    if cmd.path.is_empty() {
        return Err("empty executable path".into());
    }
    for w in &mut words {
        *w = expand_specifiers(w, unit);
    }
    if argv0_from_next {
        if words.is_empty() {
            return Err("'@' prefix requires argv[0]".into());
        }
        cmd.argv = words;
    } else {
        cmd.argv = std::iter::once(cmd.path.clone()).chain(words).collect();
    }
    Ok(cmd)
}

/// Resolve a bare command name the way systemd does (fixed search path).
/// None: not found there, or a relative path. execve() would take either from
/// the current directory, the service's WorkingDirectory=.
pub fn resolve_path(path: &str) -> Option<String> {
    if path.starts_with('/') {
        return Some(path.to_string());
    }
    if path.contains('/') {
        return None;
    }
    for dir in [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ] {
        let p = format!("{dir}/{path}");
        if std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }
    None
}

/// The words of a variable's value where a word is "$VAR", as systemd's
/// replace_env_argv() splits it: quotes group, a backslash (in quotes too)
/// keeps the next character as it is, and an open quote ends with the value.
fn value_words(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut quote = None;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => cur.get_or_insert_default().extend(chars.next()),
            '\'' | '"' if quote.is_none() => {
                quote = Some(c);
                cur.get_or_insert_default();
            }
            c if quote == Some(c) => quote = None,
            ' ' | '\t' | '\n' | '\r' if quote.is_none() => out.extend(cur.take()),
            c => cur.get_or_insert_default().push(c),
        }
    }
    out.extend(cur);
    out
}

/// Expand $VAR and ${VAR} in argv. A word that is exactly "$VAR" becomes the
/// value's words (value_words()); other references substitute within their word.
pub fn expand_argv(argv: &[String], lookup: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out = Vec::new();
    for w in argv {
        if let Some(name) = w.strip_prefix('$') {
            if !name.is_empty()
                && !name.starts_with('{')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if let Some(v) = lookup(name) {
                    out.extend(value_words(&v));
                }
                continue;
            }
        }
        out.push(expand_str(w, lookup));
    }
    out
}

pub fn expand_str(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' && i + 1 < b.len() {
            if b[i + 1] == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if b[i + 1] == b'{' {
                if let Some(end) = s[i + 2..].find('}') {
                    let name = &s[i + 2..i + 2 + end];
                    out.push_str(&lookup(name).unwrap_or_default());
                    i += 3 + end;
                    continue;
                }
            }
            let start = i + 1;
            let mut j = start;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                j += 1;
            }
            if j > start {
                out.push_str(&lookup(&s[start..j]).unwrap_or_default());
                i = j;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let u = crate::test_unit("");
        let c = &parse("-@/usr/bin/foo foo-argv0 --x", &u).unwrap()[0];
        assert!(c.ignore_failure);
        assert_eq!(c.path, "/usr/bin/foo");
        assert_eq!(c.argv, vec!["foo-argv0", "--x"]);
        let c = &parse("+/bin/true", &u).unwrap()[0];
        assert!(c.privileged);
        let c = &parse("!/bin/true", &u).unwrap()[0];
        assert!(c.no_setuid && !c.privileged);
        let c = &parse("-!/bin/true", &u).unwrap()[0];
        assert!(c.no_setuid && c.ignore_failure);
    }

    /// "!!" keeps the User= switch: the kernel has ambient capabilities.
    #[test]
    fn double_bang_keeps_user() {
        let u = crate::test_unit("");
        for line in [
            "!!/bin/true --x",
            "-!!/bin/true --x",
            "!!-/bin/true --x",
            "!-!/bin/true --x",
        ] {
            let c = &parse(line, &u).unwrap()[0];
            assert!(!c.no_setuid && !c.privileged, "{line}");
            assert_eq!(c.path, "/bin/true", "{line}");
            assert_eq!(c.argv, vec!["/bin/true", "--x"], "{line}");
        }
        // Each command of a line has its own prefixes.
        let cmds = parse("!!/bin/a ; !/bin/b", &u).unwrap();
        assert!(!cmds[0].no_setuid && cmds[1].no_setuid);
    }

    /// Only a ";" on its own separates commands, as in systemd.
    #[test]
    fn a_quoted_semicolon_is_an_argument() {
        let u = crate::test_unit("");
        for w in ["\";\"", "';'", "\\;", "\\x3b"] {
            let c = parse(&format!("/bin/find . {w} +/bin/sh"), &u).unwrap();
            assert_eq!(c.len(), 1, "{w}");
            assert_eq!(c[0].argv, ["/bin/find", ".", ";", "+/bin/sh"], "{w}");
            assert!(!c[0].privileged);
        }
        let c = parse("/bin/a \"x\" ; +/bin/b", &u).unwrap();
        assert!(c.len() == 2 && c[1].privileged);
        // Not a word of its own.
        assert_eq!(parse("/bin/a ;; b", &u).unwrap()[0].argv.len(), 3);
    }

    #[test]
    fn no_command_from_the_current_directory() {
        assert_eq!(resolve_path("/x/y").as_deref(), Some("/x/y"));
        assert!(resolve_path("sh").unwrap().starts_with('/'));
        for p in ["uinitconverter-none", "./sh", "bin/sh", "../usr/bin/sh"] {
            assert_eq!(resolve_path(p), None, "{p}");
        }
    }

    #[test]
    fn an_instance_stays_within_its_word() {
        let parse_as = |instance: &str, line: &str| {
            let mut u = crate::test_unit("");
            u.id = format!("backup@{instance}.service");
            parse(line, &u)
        };
        // %I: "x ; +/bin/sh -c id"
        let inst = r"x\x20\x3b\x20\x2b\x2fbin\x2fsh\x20\x2dc\x20id";
        for line in ["/bin/b %I --end", "/bin/b \"%I\" --end"] {
            let c = parse_as(inst, line).unwrap();
            assert_eq!(c.len(), 1, "{line}");
            assert_eq!(c[0].argv, vec!["/bin/b", "x ; +/bin/sh -c id", "--end"]);
            assert!(!c[0].privileged);
        }
        // A decoded quote neither closes the unit's nor opens one.
        let c = parse_as(r"a\x22\x20b\x27", "/bin/b \"%I\"").unwrap();
        assert_eq!(c[0].argv, vec!["/bin/b", "a\" b'"]);
        // A word that is only ";" after the expansion separates nothing, and
        // %i keeps its escapes.
        let c = parse_as(r"\x3b", "/bin/b %I %i /bin/c").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].argv, vec!["/bin/b", ";", r"\x3b", "/bin/c"]);
        // The prefixes are the unit file's.
        let c = parse_as(r"\x2bx", "-%I %%i").unwrap();
        assert!(c[0].ignore_failure && !c[0].privileged);
        assert_eq!(c[0].path, "+x");
        assert_eq!(c[0].argv, vec!["+x", "%i"]);
        // The unit file's own ";" still separates.
        let c = parse_as("x", "/bin/b %i ; +/bin/c %i").unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].argv, vec!["/bin/c", "x"]);
        assert!(c[1].privileged);
    }

    /// What systemd 262's `systemd-run --user -E V=... printf '[%s]' '$V'` printed.
    #[test]
    fn a_value_is_split_as_systemd_does() {
        for (value, words) in [
            // Fedora's /etc/default/earlyoom.
            (
                "-r 0 --prefer '^(Web Content|Isolated Web Co)$'",
                &["-r", "0", "--prefer", "^(Web Content|Isolated Web Co)$"][..],
            ),
            (r#"a\ b "c\"d" '' """#, &["a b", "c\"d", "", ""]),
            (r"'x\.y' \.z \x41 a'b c'd", &["x.y", ".z", "x41", "ab cd"]),
            ("it's open", &["its open"]),
            ("tab\tsep ", &["tab", "sep"]),
            ("", &[]),
        ] {
            assert_eq!(value_words(value), words, "{value}");
        }
    }

    #[test]
    fn expansion() {
        let env = |k: &str| match k {
            "OPTS" => Some("-a -b".to_string()),
            "ONE" => Some("x y".to_string()),
            _ => None,
        };
        let argv: Vec<String> = ["/bin/d", "$OPTS", "${ONE}", "pre${ONE}", "$MISSING", "$$"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            expand_argv(&argv, &env),
            vec!["/bin/d", "-a", "-b", "x y", "prex y", "$"]
        );
    }
}
