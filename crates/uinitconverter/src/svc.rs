//! What the hand-written s6 services in /etc/uinitconverter/s6 do before
//! their program runs (rule 6: their run scripts held this as shell; each
//! `run` is now `exec initconvert svc NAME`). Every path ends in an exec, so
//! s6-supervise keeps supervising the program itself; skarnet's tools stay
//! in the chain where they did (s6-ipcserver-socketbinder binds a socket,
//! s6-notifyoncheck reports udevd's readiness, s6-svdt says how often it died).

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command};

use uinitconverter_base::config::{Config, DEFAULT_CONFIG as CONF, DEFAULT_RUN_DIR, LIBEXEC};
use uinitconverter_base::util::recent_deaths;

fn say(name: &str, msg: &str) {
    eprintln!("{name}: {msg}");
}

/// exec PROG ARGS; only returns (exits 111) when it can't.
fn exec(prog: &str, args: &[&str]) -> ! {
    let e = Command::new(prog).args(args).exec();
    eprintln!("initconvert svc: can't run {prog}: {e}");
    exit(111)
}

fn runner_confine(unit: &str, cmd: &[&str]) -> ! {
    let mut a = vec![uinitconverter_base::config::runner_cmd::CONFINE, unit, "--"];
    a.extend_from_slice(cmd);
    exec(&format!("{LIBEXEC}/initconvert-runner"), &a)
}

fn has(prog: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
        .unwrap_or(false)
}

fn restorecon(path: &str) {
    if has("restorecon") {
        let _ = Command::new("restorecon")
            .arg(path)
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// The last KEY= in uinitconverter.conf text: the leading word of letters
/// and dashes of its value, quotes dropped (as the run scripts' sed did).
fn conf_word(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter_map(|l| l.trim_start().strip_prefix(key)?.strip_prefix('='))
        .last()
        .map(|v| {
            v.trim_start()
                .trim_start_matches('"')
                .chars()
                .take_while(|c| c.is_ascii_alphabetic() || *c == '-')
                .collect::<String>()
        })
        .filter(|v| !v.is_empty())
}

fn cmdline_value(cmdline: &str, key: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .filter_map(|w| w.strip_prefix(key)?.strip_prefix('='))
        .last()
        .map(str::to_string)
}

fn cmdline() -> String {
    fs::read_to_string("/proc/cmdline").unwrap_or_default()
}

fn oom_score_adj(v: i32) {
    let _ = fs::write("/proc/self/oom_score_adj", v.to_string());
}

/// s6-ipcserver-socketbinder's command line to bind SOCKET for everyone and run
/// PROG with it as systemd's socket activation passes it: on fd 3, with
/// LISTEN_FDS=1 and LISTEN_PID (getpid's, which PROG becomes), and /dev/null
/// as stdin. BOUND are the words in between, with the socket still on fd 0:
/// nothing, or `foreground` and its block (a blank before each word of the
/// block, an empty word at its end).
fn activated<'a>(
    options: &[&'a str],
    socket: &'a str,
    bound: &[&'a str],
    prog: &[&'a str],
) -> Vec<&'a str> {
    [
        &["s6-ipcserver-socketbinder"],
        options,
        &["-a", "0666", socket],
        bound,
        &["fdmove", "3", "0", "redirfd", "-r", "0", "/dev/null"],
        &["export", "LISTEN_FDS", "1", "getpid", "LISTEN_PID"],
        prog,
    ]
    .concat()
}

/// The system bus. BUS= in uinitconverter.conf (initconvert init --bus=)
/// picks it, uinitconverter.bus=daemon|broker on the kernel command line
/// overrides that for one boot.
///  - daemon (default): the reference dbus-daemon; --systemd-activation makes
///    it ask uinitconverter to start services with SystemdService=.
///  - broker: dbus-broker, as on the systemd boot. dbus-broker-launch starts
///    services through StartUnit/StartTransientUnit on uinitconverter's
///    org.freedesktop.systemd1. If it can't run, this falls back to
///    dbus-daemon rather than boot without a bus.
fn dbus() -> ! {
    let conf = fs::read_to_string(CONF).unwrap_or_default();
    let bus = cmdline_value(&cmdline(), "uinitconverter.bus").or_else(|| conf_word(&conf, "BUS"));
    let _ = fs::create_dir_all("/run/dbus");
    let _ = fs::create_dir_all(DEFAULT_RUN_DIR);
    // systemd creates it for dbus.socket with its file_contexts label
    // (system_dbusd_var_run_t); the socket inherits it, and confined services
    // may only connect to a socket with that label.
    restorecon("/run/dbus");
    if bus.as_deref() == Some("broker") {
        // A launcher that keeps exiting (s6 runs this again each time) gives
        // way to dbus-daemon after three tries in this boot.
        let died = recent_deaths(u64::MAX).unwrap_or(0);
        let why = if !has("dbus-broker-launch") {
            Some("dbus-broker is not installed".to_string())
        } else if died >= 3 {
            Some(format!(
                "dbus-broker-launch exited {died} times in this boot"
            ))
        } else {
            // dbus-broker-launch exits at once without journald's socket
            // (journald, or journal-relay with JOURNAL=no).
            let s = Path::new("/run/systemd/journal/socket");
            let mut i = 0;
            while !s.exists() && i < 100 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                i += 1;
            }
            (!s.exists()).then(|| "no /run/systemd/journal/socket after 10 s".to_string())
        };
        match why {
            None => {
                // As dbus.socket + dbus-broker.service: the socket is bound
                // first (clients wait in its backlog, so the bus counts as
                // ready now) and passed as fd 3 with LISTEN_FDS; fd 3 was the
                // readiness pipe. OOMScoreAdjust= of dbus-broker.service;
                // confine applies the rest of it (cgroup, LimitNOFILE=,
                // ProtectSystem=, PrivateTmp=, PrivateDevices=). If that
                // fails, this exits and the tries above lead to dbus-daemon.
                let _ = fs::remove_file("/run/dbus/system_bus_socket");
                oom_score_adj(-900);
                runner_confine(
                    "dbus-broker.service",
                    &activated(
                        &[],
                        "/run/dbus/system_bus_socket",
                        // Ready.
                        &["foreground", " fdmove", " 1", " 3", " echo", ""],
                        &["dbus-broker-launch", "--scope", "system", "--audit"],
                    ),
                );
            }
            Some(why) => say(
                "dbus",
                &format!("dbus-daemon instead of dbus-broker: {why}"),
            ),
        }
    }
    exec(
        "dbus-daemon",
        &[
            "--system",
            "--nofork",
            "--nopidfile",
            "--systemd-activation",
            "--print-address=3",
        ],
    )
}

/// The syslog daemon that stands in for journald under s6 (JOURNAL=no).
/// SYSLOG= in uinitconverter.conf (initconvert init --syslog=) picks it.
/// Each uses its own configuration under /etc/uinitconverter, written by
/// initconvert init, so the systemd boot, where journald owns /dev/log, is
/// unaffected.
///  - rsyslog (default): rsyslogd binds /dev/log itself (imuxsock). It runs
///    with rsyslog.service's sandbox, umask and limits; if those can't be
///    applied it doesn't start, and s6 tries again.
///  - syslog-ng: with /run/systemd/system present (uinitconverter's
///    sd_booted() flag) syslog-ng refuses a plain /dev/log, so it is bound
///    here and passed as fd 3 with LISTEN_FDS, as systemd's syslog.socket
///    would (see /etc/uinitconverter/syslog-ng.conf).
fn syslog() -> ! {
    let conf = fs::read_to_string(CONF).unwrap_or_default();
    let syslog = conf_word(&conf, "SYSLOG");
    // syslog starts before tmpfiles-setup, and rsyslog.service's
    // ProtectHome= only covers a /run/user that already exists. Same mode as
    // tmpfiles' line; created from init_t it needs its label set.
    if !Path::new("/run/user").is_dir() {
        use std::os::unix::fs::DirBuilderExt;
        let _ = fs::DirBuilder::new().mode(0o755).create("/run/user");
        restorecon("/run/user");
    }
    let rsyslog = || -> ! {
        runner_confine(
            "rsyslog.service",
            &[
                "rsyslogd",
                "-n",
                "-iNONE",
                "-f",
                "/etc/uinitconverter/rsyslog.conf",
            ],
        )
    };
    match syslog.as_deref().unwrap_or("rsyslog") {
        "syslog-ng" => {
            let ng = ["-F", "-f", "/etc/uinitconverter/syslog-ng.conf"];
            if Path::new("/run/systemd/system").is_dir() {
                std::env::set_var("UINITCONVERTER_DEVLOG", "systemd-syslog()");
                let prog = [&["syslog-ng"], &ng[..]].concat();
                let a = activated(&["-m", "-b0"], "/dev/log", &[], &prog);
                exec(a[0], &a[1..]);
            }
            std::env::set_var("UINITCONVERTER_DEVLOG", "unix-dgram(\"/dev/log\")");
            exec("syslog-ng", &ng)
        }
        "rsyslog" => rsyslog(),
        other => {
            say(
                "syslog",
                &format!("SYSLOG={other} in uinitconverter.conf: expected rsyslog or syslog-ng; using rsyslog"),
            );
            rsyslog()
        }
    }
}

/// systemd-udevd runs fine without systemd as PID 1. s6-notifyoncheck execs
/// into it (so s6's stop signal reaches udevd itself) and signals readiness
/// once the control socket exists. It runs with systemd-udevd.service's
/// cgroup, sandbox and filters. The boot needs udevd, so after three deaths
/// within two minutes, or with uinitconverter.udev=plain on the kernel command
/// line, it runs without them. A later restart (a systemd update) has the
/// sandbox again.
fn udevd() -> ! {
    let mut plain = cmdline()
        .split_whitespace()
        .any(|w| w == "uinitconverter.udev=plain")
        .then(|| "uinitconverter.udev=plain".to_string());
    let died = recent_deaths(120_000_000).unwrap_or(0);
    if died >= 3 {
        plain = Some(format!("udevd exited {died} times within two minutes"));
    }
    // OOMScoreAdjust= of systemd-udevd.service; set here for both ways of starting.
    oom_score_adj(-1000);
    let cmd = [
        "s6-notifyoncheck",
        "-w",
        "50",
        "-n",
        "0",
        "-c",
        "test -S /run/udev/control",
        "/usr/lib/systemd/systemd-udevd",
    ];
    match plain {
        None => runner_confine("systemd-udevd.service", &cmd),
        Some(why) => {
            say(
                "udevd",
                &format!("without systemd-udevd.service's sandbox: {why}"),
            );
            exec(cmd[0], &cmd[1..])
        }
    }
}

/// systemd-coredumpd.service and systemd-coredump-register.service in one s6
/// service: without a listener every core dump is thrown away. Fedora's
/// default, systemd-coredump.socket, has Accept=yes on a socket only systemd
/// can serve this way. Runs with the unit's sandbox; if that can't be
/// applied it doesn't start, and s6 tries again. Without the kernel support
/// (or the program) it stays down, and core_pattern stays what it was.
fn coredump() -> ! {
    const PROG: &str = "/usr/lib/systemd/systemd-coredump";
    const SOCK: &str = "/run/systemd/coredumpd/kernel";
    let usable = Command::new(PROG)
        .arg("--check-requirements")
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !usable {
        say(
            "coredump",
            "no kernel core dump socket or no systemd-coredump; not starting",
        );
        let _ = Command::new("s6-svc").args(["-O", "."]).status();
        exit(0);
    }
    let _ = fs::remove_file(SOCK);
    // What systemd-coredump-register.service does once the socket exists.
    // Not its systemd-sysctl --save: a plain write is all that init_t needs.
    // Crashes before this keep going to core_pattern's old handler, which
    // drops them. A grandchild, so the manager has no child to reap.
    unsafe {
        let child = libc::fork();
        if child == 0 {
            if libc::fork() == 0 {
                register_core_pattern(SOCK);
            }
            libc::_exit(0);
        }
        if child > 0 {
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
    }
    runner_confine("systemd-coredumpd.service", &[PROG, "--manager"])
}

/// Wait up to 10 s for the manager's socket, then point core_pattern at it.
fn register_core_pattern(sock: &str) -> ! {
    use std::os::unix::fs::FileTypeExt;
    let is_socket = || fs::metadata(sock).is_ok_and(|m| m.file_type().is_socket());
    for _ in 0..100 {
        if is_socket() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !is_socket() {
        say("coredump", "no socket after 10 s, core_pattern not set");
    } else if fs::write("/proc/sys/kernel/core_pattern", format!("@@{sock}\n")).is_err() {
        say("coredump", "can't set core_pattern");
    }
    exit(0)
}

/// earlyoom replaces systemd-oomd under s6: earlyoom.service's own command
/// (with /etc/default/earlyoom), user, capabilities, sandbox, Nice= and
/// OOMScoreAdjust=. If they can't be applied it doesn't start, and s6 tries
/// again.
fn earlyoom() -> ! {
    runner_confine("earlyoom.service", &[])
}

/// Ready on fd 3, then idle: an optional standalone tool that isn't there.
fn ready_and_pause(name: &str, msg: &str, ready: bool) -> ! {
    say(name, msg);
    if ready {
        notify_ready();
    }
    exec("sleep", &["infinity"])
}

fn notify_ready() {
    // SAFETY: fd 3 is the notification pipe; a write of one byte.
    unsafe {
        libc::write(3, b"\n".as_ptr().cast(), 1);
    }
}

/// Without journald (JOURNAL=no): journald's client sockets in
/// /run/systemd/journal, forwarded to the syslog. dbus-broker-launch, the
/// session bus of systemd --user, refuses to start without them.
/// uinitconverter-journal-relay is a separate project, required by init for
/// JOURNAL=no; if it is missing anyway, ready and idle so the boot goes on.
fn journal_relay() -> ! {
    let bin = format!("{LIBEXEC}/initconvert-journal-relay");
    if !Path::new(&bin).exists() {
        ready_and_pause(
            "journal-relay",
            "initconvert-journal-relay is not installed: no journald sockets",
            true,
        );
    }
    exec(&bin, &["--ready-fd", "3"])
}

/// FDSTORE= fds and listening sockets held apart from initconvertd, so they
/// survive its restarts: initconvert-fdstore, or another server at its path
/// (docs/fdstore-protocol.md). init doesn't go on without one; if it was
/// removed since, ready and idle, so the boot goes on.
fn fdstore() -> ! {
    let bin = format!("{LIBEXEC}/initconvert-fdstore");
    if !Path::new(&bin).exists() {
        ready_and_pause(
            "uinitconverter-fdstore",
            "initconvert-fdstore is not installed: no sockets or fds are kept for services",
            true,
        );
    }
    // Where initconvertd and the runner look for it: RUN_DIR/fdstore.
    let run_dir = Config::load(None)
        .map(|c| c.run_dir)
        .unwrap_or_else(|_| DEFAULT_RUN_DIR.into());
    let _ = std::fs::create_dir_all(&run_dir);
    let sock = run_dir.join("fdstore");
    exec(
        &bin,
        &["--socket", &sock.to_string_lossy(), "--ready-fd", "3"],
    )
}

/// s6-rc-update (daemon-reload) and s6-svlink wait for a new supervisor's
/// start event; this unblocks them when it came before they listened (an s6
/// race: the wait has no end and holds s6-rc's lock).
/// initconvert-linkwatch is a separate, optional project: without it, idle.
fn linkwatch() -> ! {
    let bin = format!("{LIBEXEC}/initconvert-linkwatch");
    if !Path::new(&bin).exists() {
        ready_and_pause(
            "uinitconverter-linkwatch",
            "initconvert-linkwatch is not installed",
            false,
        );
    }
    exec(&bin, &[])
}

const USAGE: &str =
    "usage: initconvert svc dbus|syslog|udevd|coredump|earlyoom|journal-relay|fdstore|linkwatch";

pub fn main(args: &[String]) -> ! {
    match args.first().map(String::as_str).unwrap_or("") {
        "dbus" => dbus(),
        "syslog" => syslog(),
        "udevd" => udevd(),
        "coredump" => coredump(),
        "earlyoom" => earlyoom(),
        "journal-relay" => journal_relay(),
        "fdstore" => fdstore(),
        "linkwatch" => linkwatch(),
        _ => {
            eprintln!("{USAGE}");
            exit(100)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf_words() {
        let c = "BUS=daemon\n  BUS= broker # x\nBUS_ADDRESS=y\nSYSLOG=\"syslog-ng\"\n";
        assert_eq!(conf_word(c, "BUS").as_deref(), Some("broker"));
        assert_eq!(conf_word(c, "SYSLOG").as_deref(), Some("syslog-ng"));
        assert_eq!(conf_word(c, "JOURNAL"), None);
        assert_eq!(
            cmdline_value("ro uinitconverter.bus=broker quiet", "uinitconverter.bus").as_deref(),
            Some("broker")
        );
    }

    /// The execline words do what socket activation needs: the socket on fd 3,
    /// /dev/null on 0, BOUND run before with the old fd 3 still there.
    #[test]
    fn a_socket_is_passed_as_systemd_does() {
        if !has("s6-ipcserver-socketbinder") || !has("getpid") {
            eprintln!("skipped: no s6 or execline");
            return;
        }
        let d = std::env::temp_dir().join(format!("uinitconverter-act-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let sock = d.join("s").to_string_lossy().into_owned();
        let show = r#"[ "$LISTEN_PID" = $$ ] && echo "$LISTEN_FDS"; readlink /proc/$$/fd/0 /proc/$$/fd/3; cat ready"#;
        let a = activated(
            &[],
            &sock,
            &["foreground", " fdmove", " 1", " 3", " echo", " bound", ""],
            &["sh", "-c", show],
        );
        // fd 3 is a file here, a pipe under s6-supervise.
        let out = Command::new("sh")
            .args(["-c", r#"exec 3>ready; exec "$@""#, "sh"])
            .args(a)
            .current_dir(&d)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let l: Vec<&str> = text.lines().collect();
        assert_eq!(l.len(), 4, "{out:?}");
        assert_eq!((l[0], l[1], l[3]), ("1", "/dev/null", "bound"));
        assert!(l[2].starts_with("socket:"), "{text}");
        let _ = fs::remove_dir_all(&d);
    }
}
