//! Random input for what any local user may send. The same seed gives the same
//! input; RANDOM_SEED=N tries another, and a failure names the case's own.

use super::*;

/// SplitMix64: enough for tests, and no dependency.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn bytes(&mut self, max: usize) -> Vec<u8> {
        (0..self.below(max + 1))
            .map(|_| self.next() as u8)
            .collect()
    }

    /// Pieces the parsers look for, between noise.
    fn soup(&mut self, pieces: &[&[u8]], max: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..self.below(max + 1) {
            if self.below(200) == 0 {
                // Longer than anything may get.
                out.extend([b'x'; 20_000]);
            }
            match self.below(8) {
                0 => out.extend(self.bytes(12)),
                // A size: small, or near the ends of the number's range.
                1 => {
                    let near = [0, 1 << 31, 1 << 32, 1 << 63, u64::MAX - 20][self.below(5)];
                    out.extend((near + self.below(20) as u64).to_le_bytes());
                }
                _ => out.extend(pieces[self.below(pieces.len())]),
            }
        }
        out
    }
}

/// `f` with `n` cases, each with a seed of its own.
fn cases(n: u64, f: impl Fn(&mut Random)) {
    let seed = std::env::var("RANDOM_SEED").map_or(1, |s| s.parse::<u64>().unwrap());
    for case in 0..n {
        let own = seed.wrapping_mul(1 << 32).wrapping_add(case);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut Random(own))));
        assert!(r.is_ok(), "RANDOM_SEED={seed}, case {case}");
    }
}

const NATIVE: &[&[u8]] = &[
    b"MESSAGE=",
    b"MESSAGE",
    b"MESSAGE\n",
    b"PRIORITY=",
    b"SYSLOG_FACILITY=",
    b"SYSLOG_PID=",
    b"SYSLOG_IDENTIFIER=",
    b"SYSLOG_IDENTIFIER\n",
    b"=",
    b"\n",
    b"\n\n",
    b"\0",
    b"0",
    b"7",
    b"8",
    b"23",
    b"24",
    b"-1",
    b"4294967295",
    b"4294967296",
    b" ",
    b"text",
    b"a:b [1]",
    b"\xc3",
    b"\x1b[0m",
    b"\xe2\x80\xa8",
];
const STREAM: &[&[u8]] = &[
    b"<",
    b">",
    b"<0>",
    b"<7>",
    b"<8>",
    b"<30>",
    b"<007>",
    b"<256>",
    b"<+1>",
    b"<<1>",
    b"<1",
    b"\n",
    b"1",
    b"6",
    b"ident",
    b"a.service",
    b" ",
    b"\0",
    b"\r",
    b"\xff",
];

/// What goes to syslog: one header that nothing in the entry can break up or
/// make longer than a datagram may be.
fn check(e: &Entry) {
    let out = format_syslog(e);
    let rest = out.strip_prefix(b"<").unwrap();
    let end = rest.iter().position(|&b| b == b'>').unwrap();
    let pri: u8 = std::str::from_utf8(&rest[..end]).unwrap().parse().unwrap();
    assert!((8..=191).contains(&pri) && pri == e.pri, "{pri}");
    let rest = &rest[end + 1..];
    let colon = rest.iter().position(|&b| b == b':').unwrap();
    let tag = std::str::from_utf8(&rest[..colon]).unwrap();
    assert!(
        !tag.chars().any(|c| c.is_whitespace() || c.is_control()),
        "{tag:?}"
    );
    let ident = match e.pid {
        Some(pid) => tag.strip_suffix(&format!("[{pid}]")).unwrap(),
        None => tag,
    };
    assert!(!ident.is_empty(), "no name: {e:?}");
    let msg = rest[colon + 1..].strip_prefix(b" ").unwrap();
    assert!(e.msg.starts_with(msg));
    assert!(
        out.len() <= MSG_MAX + 4 * IDENT_MAX + 32,
        "{} bytes",
        out.len()
    );
}

/// Any bytes: no panic, and only a proper line for syslog comes of them.
#[test]
fn any_native_message() {
    cases(50_000, |r| {
        let data = r.soup(NATIVE, 40);
        let fields = parse_native(&data);
        let size: usize = fields.iter().map(|(_, v)| v.len()).sum();
        assert!(size <= data.len());
        if let Some(e) = native_entry(&fields) {
            check(&e);
        }
    });
}

/// The numbers that count, and of a field that comes twice the last one.
#[test]
fn numbers_in_range() {
    // As text, and what it means if it counts.
    let level: &[(&str, Option<u8>)] = &[
        ("0", Some(0)),
        ("7", Some(7)),
        (" 3 ", Some(3)),
        ("8", None),
        ("256", None),
        ("-1", None),
        ("4294967296", None),
        ("", None),
        ("x", None),
    ];
    let facility: &[(&str, Option<u8>)] = &[
        ("1", Some(1)),
        ("23", Some(23)),
        ("0", None),
        ("24", None),
        ("32", None),
        ("-1", None),
        ("", None),
    ];
    cases(5000, |r| {
        let mut data = b"MESSAGE=first\nMESSAGE=m\n".to_vec();
        let (mut l, mut f) = (None, None);
        for _ in 0..r.below(5) {
            let (name, (text, means), last) = match r.below(2) {
                0 => ("PRIORITY", level[r.below(level.len())], &mut l),
                _ => ("SYSLOG_FACILITY", facility[r.below(facility.len())], &mut f),
            };
            data.extend(format!("{name}={text}\n").as_bytes());
            *last = means;
        }
        let e = native_entry(&parse_native(&data)).unwrap();
        assert_eq!((e.pri >> 3, e.pri & 7), (f.unwrap_or(1), l.unwrap_or(6)));
        assert_eq!(e.msg, b"m");
        check(&e);
    });
}

/// What a client writes is what is read, whichever way each field is
/// written; cut anywhere, the whole fields before that are left.
#[test]
fn native_fields_come_back() {
    cases(20_000, |r| {
        let names = ["MESSAGE", "PRIORITY", "SYSLOG_IDENTIFIER", "X", "가"];
        let (mut data, mut fields, mut ends) = (Vec::new(), Vec::new(), vec![0]);
        for _ in 0..r.below(8) {
            let name = names[r.below(names.len())];
            let value = r.bytes(60);
            data.extend(name.as_bytes());
            if value.contains(&b'\n') || r.below(2) == 0 {
                data.push(b'\n');
                data.extend((value.len() as u64).to_le_bytes());
            } else {
                data.push(b'=');
            }
            data.extend(&value);
            data.push(b'\n');
            ends.push(data.len());
            fields.push((name.to_string(), value));
        }
        assert_eq!(parse_native(&data), fields);
        let cut = r.below(data.len() + 1);
        let whole = ends.iter().filter(|&&e| e != 0 && e <= cut).count();
        assert_eq!(parse_native(&data[..cut]), fields[..whole], "cut at {cut}");
    });
}

/// A stream's header and lines.
#[test]
fn any_stream_line() {
    cases(50_000, |r| {
        let mut lines: Vec<String> = (0..r.below(9))
            .map(|_| String::from_utf8_lossy(&r.soup(STREAM, 4)).into_owned())
            .collect();
        if lines.len() > 3 && r.below(2) == 0 {
            lines[3] = "1\n".into();
        }
        let header = StreamHeader::from_lines(&lines);
        assert!(header.level <= 7);
        let line = r.soup(STREAM, 8);
        let pid = (r.below(2) == 0).then(|| r.next() as u32);
        let Some(e) = header.entry(&line, pid) else {
            return;
        };
        check(&e);
        // Only a whole prefix goes, and only if the header says so.
        assert!(line.ends_with(&e.msg));
        let prefix = &line[..line.len() - e.msg.len()];
        assert!(prefix.is_empty() || header.level_prefix);
        assert!(prefix.is_empty() || (prefix.starts_with(b"<") && prefix.ends_with(b">")));
    });
}

/// A running relay gets the same from a socket, and still serves the next one.
#[test]
fn a_relay_outlives_it() {
    use std::io::Write;
    let (dir, syslog) = tests::started("random", SO_PASSRIGHTS);
    let native = UnixDatagram::unbound().unwrap();
    native.connect(dir.join("socket")).unwrap();
    let mut open = Vec::new();
    // Below BURST, which the messages of one user count to.
    cases(2000, |r| {
        let _ = native.send(&r.soup(NATIVE, 40));
    });
    cases(300, |r| {
        let mut s = UnixStream::connect(dir.join("stdout")).unwrap();
        let _ = s.write_all(&r.soup(STREAM, 60));
        s.set_nonblocking(true).unwrap();
    });
    for _ in 0..20 {
        let mut s = UnixStream::connect(dir.join("stdout")).unwrap();
        s.write_all(b"half a head").unwrap();
        open.push(s);
    }
    syslog.set_nonblocking(true).unwrap();
    let mut buf = vec![0; 65536];
    let until = Instant::now() + Duration::from_secs(10);
    let (mut a, mut b) = (false, false);
    while !(a && b) {
        assert!(Instant::now() < until, "native {a}, stream {b}");
        native
            .send(b"SYSLOG_IDENTIFIER=after\nMESSAGE=native\n")
            .unwrap();
        let mut s = UnixStream::connect(dir.join("stdout")).unwrap();
        s.write_all(b"after\n\n6\n0\n0\n0\n0\nstream\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        while let Ok(n) = syslog.recv(&mut buf) {
            let line = String::from_utf8_lossy(&buf[..n]).into_owned();
            a |= line.contains(">after[") && line.ends_with(": native");
            b |= line.contains(">after[") && line.ends_with(": stream");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
