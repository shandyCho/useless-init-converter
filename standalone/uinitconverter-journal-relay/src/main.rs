//! initconvert-journal-relay: listens on journald's client sockets and
//! forwards what arrives to syslog, for systems that run without journald
//! (see relay.rs). Standalone: needs only a syslog daemon on /dev/log.

use std::path::PathBuf;
use std::process::exit;

mod relay;
mod scm;
mod user;

/// Who the relay runs as when it is started as root (sysusers.conf).
const USER: &str = "uinitconverter-relay";

const USAGE: &str = "\
usage: initconvert-journal-relay [--dir DIR] [--syslog PATH] [--ready-fd N] [--user NAME]

  --dir DIR       where to create journald's sockets (default /run/systemd/journal)
  --syslog PATH   the syslog socket to forward to (default /dev/log)
  --ready-fd N    write a newline to fd N once listening (s6 readiness)
  --user NAME     started as root: the user to run as once the sockets are
                  bound (default uinitconverter-relay, if it exists)
";

fn die(msg: &str) -> ! {
    eprintln!("initconvert-journal-relay: {msg}");
    exit(1)
}

fn main() {
    let mut dir = PathBuf::from("/run/systemd/journal");
    let mut syslog = PathBuf::from("/dev/log");
    let mut ready_fd = None;
    let mut name = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .unwrap_or_else(|| die(&format!("{a} needs a value")))
        };
        match a.as_str() {
            "--dir" => dir = PathBuf::from(val()),
            "--syslog" => syslog = PathBuf::from(val()),
            "--user" => name = Some(val()),
            "--ready-fd" => {
                ready_fd = Some(
                    val()
                        .parse()
                        .unwrap_or_else(|_| die("--ready-fd needs a number")),
                )
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            o => die(&format!("unknown option {o}")),
        }
    }
    let user = user::target(name.as_deref(), USER).unwrap_or_else(|e| die(&e));
    exit(relay::serve_forever(&dir, &syslog, ready_fd, user))
}
