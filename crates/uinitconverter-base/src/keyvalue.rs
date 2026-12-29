//! Reads KEY=VALUE files in the format of os-release(5): /etc/os-release and
//! uinitconverter.conf. EnvironmentFile= has rules of its own (envfile.rs in
//! uinitconverter-exec).
//!
//! A value goes to the end of the line, or is in double or single quotes. In
//! double quotes a backslash takes the special meaning from `"`, `$`, `\` and
//! a backtick. A line that is no assignment (a comment, say) is skipped. No
//! variables are expanded and quoted strings are not joined.

use std::io;
use std::path::Path;

use crate::util;

const MAX: u64 = 1 << 20;

pub fn load(path: &Path) -> io::Result<Vec<(String, String)>> {
    Ok(parse(&util::read_regular(path, MAX)?))
}

pub fn parse(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let assignment = line
            .split_once('=')
            .map(|(k, v)| (k.trim(), v.trim()))
            .filter(|(k, _)| is_name(k));
        rest = after;
        let Some((key, value)) = assignment else {
            continue;
        };
        let value = match value.chars().next() {
            Some(q @ ('"' | '\'')) => {
                // It may go on in the next lines: from the quote to the end.
                let from = value.as_ptr() as usize - text.as_ptr() as usize + 1;
                let Some((v, len)) = quoted(&text[from..], q) else {
                    continue;
                };
                let end = &text[from + len..];
                rest = end.split_once('\n').map_or("", |(_, next)| next);
                v
            }
            _ => value.to_string(),
        };
        out.push((key.to_string(), value));
    }
    out
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The string up to the closing `quote`, and the bytes it takes with that
/// quote. None: it is never closed.
fn quoted(s: &str, quote: char) -> Option<(String, usize)> {
    let mut value = String::new();
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            if !matches!(c, '"' | '$' | '\\' | '`') {
                value.push('\\');
            }
            value.push(c);
            escaped = false;
        } else if c == quote {
            return Some((value, i + c.len_utf8()));
        } else if c == '\\' && quote == '"' {
            escaped = true;
        } else {
            value.push(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str, want: &[(&str, &str)]) {
        let got = parse(text);
        let got: Vec<_> = got.iter().map(|(k, v)| (&**k, &**v)).collect();
        assert_eq!(got, want, "{text:?}");
    }

    #[test]
    fn os_release() {
        check(
            "NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=45\nVERSION_CODENAME=\"\"\n\
             ANSI_COLOR='0;38;2;60;110;180'\nVARIANT_ID=workstation",
            &[
                ("NAME", "Fedora Linux"),
                ("ID", "fedora"),
                ("VERSION_ID", "45"),
                ("VERSION_CODENAME", ""),
                ("ANSI_COLOR", "0;38;2;60;110;180"),
                ("VARIANT_ID", "workstation"),
            ],
        );
    }

    #[test]
    fn plain_values() {
        check(
            "\n# JOURNAL=yes\n  #BUS=x\nJOURNAL = no \r\nLOG_USER=\nno assignment\n=x\n\
             POWEROFF_CMD=touch /a b=c\nX=it's \"so\" # not a comment\n",
            &[
                ("JOURNAL", "no"),
                ("LOG_USER", ""),
                ("POWEROFF_CMD", "touch /a b=c"),
                ("X", "it's \"so\" # not a comment"),
            ],
        );
    }

    #[test]
    fn quoted_values() {
        check(
            "A= \"a=b\\\"\\$\\`\\\\ \\n é\"  # comment\nB='\\\"'\nTOOLS=\"x=/x\n y=/y\"\nC=1\n",
            &[
                ("A", "a=b\"$`\\ \\n é"),
                ("B", "\\\""),
                ("TOOLS", "x=/x\n y=/y"),
                ("C", "1"),
            ],
        );
    }

    /// Only the line with the mistake is lost.
    #[test]
    fn unclosed_quote() {
        check("A=\"x\nB=1\nC='\n", &[("B", "1")]);
    }
}
