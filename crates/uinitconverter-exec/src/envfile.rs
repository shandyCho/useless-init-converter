//! Parser for EnvironmentFile= and the files systemd reads the same way
//! (locale.conf, our manager.env).

use std::io;
use std::path::Path;

use crate::util;

/// More than exec() takes as arguments and environment together.
pub const MAX: u64 = 4 << 20;

pub fn load(path: &Path) -> io::Result<Vec<(String, String)>> {
    parse(&util::read_regular_bytes(path, MAX)?)
}

/// As systemd: a key or a value that isn't UTF-8 is an error for the whole
/// file; in a comment, or a line that sets nothing, any byte will do.
pub fn parse(text: &[u8]) -> io::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut chars = text.iter().copied().peekable();

    loop {
        // Skip leading whitespace and blank lines.
        while matches!(chars.peek(), Some(c) if c.is_ascii_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        if first == b'#' || first == b';' {
            for c in chars.by_ref() {
                if c == b'\n' {
                    break;
                }
            }
            continue;
        }

        let mut key = Vec::new();
        let mut ok = false;
        while let Some(&c) = chars.peek() {
            if c == b'=' {
                chars.next();
                ok = true;
                break;
            }
            if c == b'\n' {
                break;
            }
            key.push(c);
            chars.next();
        }
        let mut key = key.trim_ascii();
        if let Some(k) = key.strip_prefix(b"export ") {
            key = k.trim_ascii();
        }
        if !ok || key.is_empty() {
            // Malformed line: drop it.
            for c in chars.by_ref() {
                if c == b'\n' {
                    break;
                }
            }
            continue;
        }

        // systemd's parse_env_file_internal(): quotes open a quoted part only
        // where a value starts (PRE_VALUE: at the start or right after
        // another quoted part, whitespace skipped); inside an unquoted value
        // they are literal.
        let mut value = Vec::new();
        let mut pre = true;
        let mut trailing_ws = 0usize;
        while let Some(c) = chars.next() {
            match c {
                b'\n' => break,
                b' ' | b'\t' | b'\r' if pre => {}
                b'"' if pre => {
                    trailing_ws = 0;
                    while let Some(c) = chars.next() {
                        match c {
                            b'"' => break,
                            b'\\' => match chars.next() {
                                Some(b'\n') => {}
                                Some(e @ (b'"' | b'\\' | b'`' | b'$')) => value.push(e),
                                Some(e) => {
                                    value.push(b'\\');
                                    value.push(e);
                                }
                                None => {}
                            },
                            c => value.push(c),
                        }
                    }
                }
                b'\'' if pre => {
                    trailing_ws = 0;
                    for c in chars.by_ref() {
                        if c == b'\'' {
                            break;
                        }
                        value.push(c);
                    }
                }
                b'\\' => {
                    pre = false;
                    trailing_ws = 0;
                    match chars.next() {
                        Some(b'\n') | None => {}
                        Some(e) => value.push(e),
                    }
                }
                b' ' | b'\t' | b'\r' => {
                    value.push(c);
                    trailing_ws += 1;
                }
                c => {
                    pre = false;
                    value.push(c);
                    trailing_ws = 0;
                }
            }
        }
        value.truncate(value.len() - trailing_ws);
        out.push((utf8(key.to_vec(), "a key")?, utf8(value, "a value")?));
    }
    Ok(out)
}

fn utf8(bytes: Vec<u8>, what: &str) -> io::Result<String> {
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        let v = parse(b"# c\nA=1\nexport B = \"two words\"\nC='x y'  \nD=a\\\nb\n").unwrap();
        assert_eq!(
            v,
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "x y".into()),
                ("D".into(), "ab".into()),
            ]
        );
    }

    #[test]
    fn quotes_only_where_a_value_starts() {
        let v = parse(b"A=foo\"bar\"\nB=x 'y z'\nC=\"a\" 'b'c\nD= \"q\"\n").unwrap();
        assert_eq!(
            v,
            vec![
                ("A".into(), "foo\"bar\"".into()),
                ("B".into(), "x 'y z'".into()),
                ("C".into(), "abc".into()),
                ("D".into(), "q".into()),
            ]
        );
    }

    /// Tried with systemd 262: the comment's file is read, the value's isn't.
    #[test]
    fn bytes_that_are_not_utf8() {
        let ok = vec![("A".to_string(), "1".to_string()), ("C".into(), "é".into())];
        let text = [
            b"# caf\xe9\nA=1\nno\xff assignment\nC=".as_slice(),
            "é\n".as_bytes(),
        ];
        assert_eq!(parse(&text.concat()).unwrap(), ok);
        for bad in [b"A=1\nB=caf\xe9\n".as_slice(), b"A=1\n\xe9=1\n"] {
            assert_eq!(parse(bad).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }
}
