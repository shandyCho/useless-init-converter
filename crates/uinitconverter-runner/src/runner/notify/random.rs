//! Random messages to the notify helper, which any local user may send. The
//! real loop gets them from a real sender; what it did is compared with a
//! plain reading of the same messages. The same seed gives the same messages;
//! RANDOM_SEED=N tries others, and a failure names the round.

use super::*;
use std::io::Write;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixDatagram;
use std::process::{Command, Stdio};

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

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// Lines the helper knows, nearly knows and doesn't know. No MAINPID= of a
    /// process that exists but the sender's: root may name any.
    fn message(&mut self, sender: u32) -> Vec<u8> {
        let own = format!("MAINPID={sender}");
        let lines: [&[u8]; 34] = [
            b"READY=1",
            b"READY=1 ",
            b"READY=0",
            b"READY=11",
            b" READY=1",
            b"RELOADING=1",
            b"RELOADING=1",
            b"RELOADING=",
            b"STOPPING=1",
            b"STOPPING=0",
            b"STATUS=",
            b"STATUS=up",
            b"STATUS=a=b\tc",
            b"STATUS=\xff\xfe",
            b"STATUS=\xea\xb0\x80",
            b"status=x",
            b"EXTEND_TIMEOUT_USEC=1",
            b"EXTEND_TIMEOUT_USEC=18446744073709551615",
            b"EXTEND_TIMEOUT_USEC=18446744073709551616",
            b"EXTEND_TIMEOUT_USEC=-1",
            own.as_bytes(),
            b"MAINPID=0",
            b"MAINPID=1",
            b"MAINPID=-1",
            b"MAINPID=4294967295",
            b"MAINPID=4294967296",
            b"MAINPID=",
            b"FDNAME=a",
            b"FDNAME=a:b",
            b"FDSTORE=1",
            b"FDSTOREREMOVE=1",
            b"BARRIER=1",
            b"=",
            b"",
        ];
        let mut out = Vec::new();
        for _ in 0..self.below(7) {
            out.extend(lines[self.below(lines.len())]);
            out.extend(if self.one_in(12) { &b"\r\n"[..] } else { b"\n" });
        }
        if self.one_in(2) {
            out.pop();
        }
        for _ in 0..if self.one_in(5) { self.below(4) } else { 0 } {
            let at = self.below(out.len() + 1);
            let noise = self.next() as u8;
            out.insert(at, if self.one_in(3) { 0 } else { noise });
        }
        if self.one_in(8) {
            out.push(0);
        }
        // Longer than what is read of a message.
        if self.one_in(40) {
            let at = self.below(out.len() + 1);
            out.splice(at..at, [b'x'; 9000]);
        }
        out
    }
}

/// What the messages of one service say.
#[derive(Debug, Default, PartialEq)]
struct Said {
    ready: bool,
    reloads: u64,
    stopping: bool,
    status: Option<String>,
    extended: bool,
    main_pid: bool,
}

impl Said {
    fn read(messages: &[Vec<u8>], sender: u32) -> Said {
        let (mut said, mut reloading) = (Said::default(), false);
        let own = format!("MAINPID={sender}");
        for m in messages {
            let m = &m[..m.len().min(8192)];
            let m = m.strip_suffix(b"\0").unwrap_or(m);
            if m.contains(&0) {
                continue;
            }
            for line in String::from_utf8_lossy(m).lines() {
                match line {
                    "READY=1" if !said.ready => said.ready = true,
                    "READY=1" if reloading => {
                        reloading = false;
                        said.reloads += 1;
                    }
                    "RELOADING=1" => reloading = true,
                    "STOPPING=1" => said.stopping = true,
                    "EXTEND_TIMEOUT_USEC=18446744073709551615" => said.extended |= !said.ready,
                    l if l == own => said.main_pid = true,
                    l => {
                        if let Some(s) = l.strip_prefix("STATUS=") {
                            said.status = Some(s.into());
                        }
                    }
                }
            }
        }
        said
    }

    fn recorded(st: &UnitState, ready: bool, sender: u32) -> Said {
        Said {
            ready,
            reloads: st.get_u64(keys::RELOADS_DONE),
            stopping: st.has(keys::STOPPING),
            status: fs::read_to_string(st.path(keys::STATUS_TEXT)).ok(),
            extended: st.has(keys::EXTEND_UNTIL),
            main_pid: st.get(keys::MAIN_PID) == Some(sender.to_string()),
        }
    }
}

/// The service: sends what it reads on stdin (a length, then the bytes),
/// some with descriptors, and ends.
const SERVICE: &str = "
import os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM); s.connect(sys.argv[1])
d = sys.stdin.buffer.read(); fds = [os.open('/dev/null', os.O_RDONLY)] * 3; i = n = 0
while i < len(d):
    size = int.from_bytes(d[i:i + 4], 'little'); m = d[i + 4:i + 4 + size]; i += 4 + size; n += 1
    if n % 9 == 0 and m: socket.send_fds(s, [m], fds[:n % 3 + 1])
    else: s.send(m)
";

#[test]
fn any_messages() {
    let seed = std::env::var("RANDOM_SEED").map_or(1, |s| s.parse::<u64>().unwrap());
    let tmp = std::env::temp_dir().join(format!("nrandom-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    for round in 0..60 {
        let at = format!("RANDOM_SEED={seed}, round {round}");
        let mut r = Random(seed.wrapping_mul(1 << 32).wrapping_add(round));
        let own = tmp.join(round.to_string());
        fs::create_dir_all(&own).unwrap();
        let sock = UnixDatagram::bind(own.join("s")).unwrap();
        rustix::net::sockopt::set_socket_passcred(&sock, true).unwrap();
        let mut service = Command::new("python3")
            .args(["-c", SERVICE])
            .arg(own.join("s"))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let sender = service.id();
        // Short rounds: often without a READY=1, and the service has ended with
        // its messages (they fit in the queue) before the helper reads one.
        let short = r.one_in(2);
        let most = if short { 5 } else { 150 };
        let messages: Vec<_> = (0..r.below(most)).map(|_| r.message(sender)).collect();
        let mut input = Vec::new();
        for m in &messages {
            input.extend((m.len() as u32).to_le_bytes());
            input.extend(m);
        }
        let (mut ready, notify) = std::io::pipe().unwrap();
        let args = [
            "--fd",
            &sock.as_raw_fd().to_string(),
            "--notify-fd",
            &notify.into_raw_fd().to_string(),
            "--main-pid",
            &sender.to_string(),
            "--timeout-us",
            "600000000",
            "--state",
            &own.join("st").display().to_string(),
            "--store",
            &own.join("no-store").display().to_string(),
            "--fdstore-max",
            "9",
            "--unit",
            "a.service",
        ]
        .map(String::from);
        let helper = NotifyHelper::from_args(&args).unwrap();
        service.stdin.take().unwrap().write_all(&input).unwrap();
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, sender as i32, 0) } as i32;
        while short && !exited(pidfd) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        unsafe { libc::close(pidfd) };
        let after_ready = std::cell::Cell::new(0);
        let over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            // Someone else, who isn't the service, sends the same kind.
            s.spawn(|| {
                let other = UnixDatagram::unbound().unwrap();
                other.connect(own.join("s")).unwrap();
                other.set_nonblocking(true).unwrap();
                let mut r = Random(!round);
                while !over.load(SeqCst) {
                    let mut m = b"READY=1\nSTOPPING=1\nSTATUS=not the service\n".to_vec();
                    m.extend(r.message(sender));
                    let _ = other.send(&m);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            helper.run(&|_| after_ready.set(after_ready.get() + 1));
            over.store(true, SeqCst);
        });
        assert!(service.wait().unwrap().success(), "{at}: the sender");
        let st = UnitState::new(own.join("st"));
        let (said, times) = (Said::read(&messages, sender), after_ready.get());
        assert_eq!(Said::recorded(&st, times == 1, sender), said, "{at}");
        assert_eq!(times, u32::from(said.ready), "{at}: ExecStartPost=");
        // s6 is told once, also of a start that failed.
        let mut told = Vec::new();
        std::io::Read::read_to_end(&mut ready, &mut told).unwrap();
        assert_eq!(told, b"\n", "{at}");
        assert_eq!(st.has(keys::START_FAILED), !said.ready, "{at}");
    }
    fs::remove_dir_all(&tmp).unwrap();
}
