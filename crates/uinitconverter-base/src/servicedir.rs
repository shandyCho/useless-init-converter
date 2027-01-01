//! The files of an s6 service directory that run a unit: what gen writes
//! into the s6-rc source and what the daemon writes for an on-demand
//! instance are the same files, so they are made here. The scripts are
//! execline (rule 1), one command line each into the runner or the timers.

use std::path::Path;

use crate::config::{runner_cmd, timers_cmd, Config};
use crate::index::unit_arg;
use crate::loader::Unit;
use crate::{tools, util};

/// What s6 needs of a unit's timeouts (milliseconds, 0 = none) and stop
/// signal; gen's database and the daemon's dynamic instances both use it.
///
/// The runner enforces TimeoutStartSec= (S) and TimeoutStopSec= (T) itself;
/// all but kill_ms are backstops above the longest it takes. One T holds for
/// a list of commands, which ends at most 5 s after it (SIGKILL), and what
/// is left in the cgroup gets 2 s before and after ExecStopPost=.
#[derive(Debug, Clone, Default)]
pub struct Timings {
    /// s6-rc's timeout-up. Of a oneshot: with its stop, which follows at
    /// once without RemainAfterExit= or after a failure.
    pub up_ms: u64,
    /// timeout-down, and the daemon's own limit for a stop. Of a longrun:
    /// the main process, then `finish`. Above kill_ms: at equal values s6-rc
    /// gave up a service just when s6-supervise killed it.
    pub down_ms: u64,
    /// timeout-kill: T.
    pub kill_ms: u64,
    /// timeout-down of a longrun's UNIT.stop: ExecStop=.
    pub stop_atom_ms: u64,
    /// timeout-finish: ExecStopPost= and RestartSec=. s6-supervise kills a
    /// longer `finish` and starts the service again, whatever Restart= says.
    pub finish_ms: u64,
    pub down_signal: Option<String>,
    /// s6-supervise's max-death-tally, when StartLimitBurst= is beyond the
    /// 100 deaths it records by default (the runner counts them, see
    /// supervisor::recent_deaths).
    pub max_death_tally: Option<u32>,
}

impl Timings {
    pub fn of(unit: &Unit) -> Timings {
        let start = unit.start_timeout_usec();
        let restart_sec = unit
            .get("Service", "RestartSec")
            .and_then(|v| crate::unit::parse_timespan_usec(&v, 1_000_000))
            .unwrap_or(100_000);
        let down_signal = unit
            .get("Service", "KillSignal")
            .and_then(|s| util::signal_number(&s))
            .filter(|&s| s != libc::SIGTERM)
            // s6-supervise reads down-signal with skalibs' sig0_scan(), which
            // takes a number too (SIGRTMIN+n has no name there).
            .map(|s| match util::signal_name(s) {
                n if n.parse::<i32>().is_ok() => n,
                n => format!("SIG{n}"),
            });
        // Type=notify: none. EXTEND_TIMEOUT_USEC= can push the start past
        // any fixed backstop (s6-rc would then bring the service down), and
        // the notify helper enforces the timeout, extended or not, and
        // releases s6-rc either way.
        let notify = matches!(
            unit.get("Service", "Type").as_deref(),
            Some("notify" | "notify-reload")
        );
        let stop = unit.stop_timeout_usec();
        let oneshot = unit.utype() == "service" && unit.service_type() == "oneshot";
        // Mounts and swaps have no commands of their own.
        let mount = matches!(unit.utype(), "mount" | "swap");
        Timings {
            up_ms: match () {
                _ if notify => 0,
                _ if oneshot => limit(&[start, stop, stop], 20),
                _ => limit(&[start], 15),
            },
            down_ms: match () {
                _ if mount => limit(&[stop], 0),
                _ if oneshot => limit(&[stop, stop], 20),
                _ => limit(&[stop, stop], 15),
            },
            kill_ms: limit(&[stop], 0),
            stop_atom_ms: limit(&[stop], 10),
            finish_ms: limit(&[restart_sec, stop], 15),
            down_signal,
            max_death_tally: unit
                .get("Unit", "StartLimitBurst")
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|&b| b >= 100)
                .map(|b| b.saturating_add(1).min(4096)),
        }
    }
}

/// The sum of `usec` and `secs` in milliseconds; 0 (none) if one of them is
/// infinite. At most 32 bits: s6-rc-compile refuses the whole database
/// otherwise.
fn limit(usec: &[u64], secs: u64) -> u64 {
    if usec.contains(&u64::MAX) {
        return 0;
    }
    let sum = usec
        .iter()
        .fold(secs * 1_000_000, |a, &b| a.saturating_add(b));
    (sum / 1000).clamp(1, u32::MAX as u64)
}

/// A logger's run script: s6-log into LOG_DIR/ID (`notify`: readiness on fd
/// 3, s6-rc's loggers). A missing LOG_DIR is made closed to other users
/// (s6-log's files are readable by all), as `initconvert init` makes it.
///
/// `user` (Config::logger_user): s6-log runs as that user, who owns ID's
/// directory, also one that an older version's logger filled as root. The user
/// can't enter LOG_DIR, so s6-log starts in the directory and logs to `.`.
pub fn logger_run(log_dir: &Path, user: Option<&str>, id: &str, notify: bool) -> String {
    let logdir = util::el_quote(&log_dir.join(id).display().to_string());
    let top = util::el_quote(&log_dir.display().to_string());
    let s6log = util::el_quote(&tools::path("s6-log"));
    let d3 = if notify { " -d3" } else { "" };
    let (switch, target) = match user {
        Some(user) => {
            let user = util::el_quote(user);
            let setuidgid = util::el_quote(&tools::path("s6-setuidgid"));
            // `execline cd`: the cd in PATH is bash's, which runs no program.
            let switch = format!(
                "if {{ chown -hR {user} {logdir} }}\nexecline cd {logdir}\n{setuidgid} {user}\n"
            );
            (switch, ".")
        }
        None => (String::new(), logdir.as_str()),
    };
    format!(
        "{}if {{ mkdir -p -m 0750 {top} }}\nif {{ mkdir -p {logdir} }}\n{switch}{s6log}{d3} n10 s1000000 T {target}\n",
        util::EXECLINE
    )
}

/// A script that passes its arguments on to `words`: s6 runs `finish` with
/// the exit code, the signal, the service name and the process group. In
/// execline, unless a word holds a `$` (execline would substitute it):
/// then, and only then, a shell script.
pub fn passing_args(words: &[&str]) -> String {
    if words.iter().all(|w| util::el_plain(w)) {
        let w: Vec<String> = words.iter().map(|w| util::el_quote(w)).collect();
        format!("{}{} $@\n", util::EXECLINE_ARGS, w.join(" "))
    } else {
        let w: Vec<String> = words.iter().map(|w| util::sh_quote(w)).collect();
        format!("#!/bin/sh\nexec {} \"$@\"\n", w.join(" "))
    }
}

/// `words` as one execline command line (an s6-rc oneshot's `up`/`down`).
pub fn command_line(words: &[&str]) -> String {
    let w: Vec<String> = words.iter().map(|w| util::el_quote(w)).collect();
    format!("{}\n", w.join(" "))
}

/// A script that runs `words`.
pub fn script(words: &[&str]) -> String {
    format!("{}{}", util::EXECLINE, command_line(words))
}

/// The words of a tool's command line for a unit: the tool, its command,
/// `--config PATH` if needed, the command's options, then the unit
/// (index::unit_arg's two words).
pub fn tool_words(cfg: &Config, tool: &Path, cmd: &str, opts: &[&str], id: &str) -> Vec<String> {
    let mut w = vec![tool.display().to_string(), cmd.to_string()];
    if let Some(path) = cfg.runner_args().strip_prefix(" --config ") {
        w.push("--config".into());
        w.push(path.into());
    }
    w.extend(opts.iter().map(|o| o.to_string()));
    w.extend(unit_arg(id).split(' ').map(String::from));
    w
}

pub fn refs(w: &[String]) -> Vec<&str> {
    w.iter().map(String::as_str).collect()
}

/// The files of a longrun's directory that s6-rc's source format and a
/// plain s6 service directory share: (name, contents, executable).
/// `on_demand`: the runner binds the sockets and waits for activity before
/// the first start (see Planned::on_demand).
pub fn longrun_files(
    cfg: &Config,
    id: &str,
    t: &Timings,
    on_demand: bool,
) -> Vec<(&'static str, String, bool)> {
    let words = |tool: &Path, cmd: &str| tool_words(cfg, tool, cmd, &[], id);
    if id.ends_with(".timer") || id.ends_with(".path") {
        let sub = if id.ends_with(".timer") {
            timers_cmd::TIMER_RUN
        } else {
            timers_cmd::PATH_RUN
        };
        return vec![
            ("run", script(&refs(&words(&cfg.timer_runner, sub))), true),
            ("notification-fd", "3\n".into(), false),
        ];
    }
    // Accept=yes: s6-ipcserverd on the bound socket, one connection
    // instance per client. SIGTERM stops accepting; running connections
    // go on, as systemd's instances are units of their own.
    if id.ends_with(".socket") {
        return vec![
            (
                "run",
                script(&refs(&words(&cfg.runner, runner_cmd::ACCEPT))),
                true,
            ),
            (
                "finish",
                passing_args(&refs(&words(&cfg.runner, runner_cmd::ACCEPT_FINISH))),
                true,
            ),
            ("notification-fd", "3\n".into(), false),
        ];
    }
    let lazy: &[&str] = if on_demand { &["--on-demand"] } else { &[] };
    let run_words = tool_words(cfg, &cfg.runner, runner_cmd::RUN, lazy, id);
    let mut out = vec![
        ("run", script(&refs(&run_words)), true),
        (
            "finish",
            passing_args(&refs(&words(&cfg.runner, runner_cmd::FINISH))),
            true,
        ),
        ("notification-fd", "3\n".into(), false),
        ("timeout-up", format!("{}\n", t.up_ms), false),
        ("timeout-down", format!("{}\n", t.down_ms), false),
        ("timeout-kill", format!("{}\n", t.kill_ms), false),
        ("timeout-finish", format!("{}\n", t.finish_ms), false),
    ];
    if let Some(n) = t.max_death_tally {
        out.push(("max-death-tally", format!("{n}\n"), false));
    }
    if let Some(sig) = &t.down_signal {
        out.push(("down-signal", format!("{sig}\n"), false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logger_runs_as_its_user() {
        let run = |user| logger_run(Path::new("/var/log/x"), user, "a b.service", true);
        assert_eq!(
            run(None),
            "#!/usr/bin/execlineb -P\nif { mkdir -p -m 0750 /var/log/x }\n\
             if { mkdir -p \"/var/log/x/a b.service\" }\n\
             s6-log -d3 n10 s1000000 T \"/var/log/x/a b.service\"\n"
        );
        assert_eq!(
            run(Some("log")),
            "#!/usr/bin/execlineb -P\nif { mkdir -p -m 0750 /var/log/x }\n\
             if { mkdir -p \"/var/log/x/a b.service\" }\n\
             if { chown -hR log \"/var/log/x/a b.service\" }\n\
             execline cd \"/var/log/x/a b.service\"\ns6-setuidgid log\n\
             s6-log -d3 n10 s1000000 T .\n"
        );
    }

    #[test]
    fn time_limits() {
        let t = |id: &str, text: &str| {
            let mut file = crate::unit::UnitFile::default();
            file.parse_str(text);
            let t = Timings::of(&Unit {
                id: id.into(),
                names: vec![id.into()],
                fragment: None,
                dropins: Vec::new(),
                load_state: crate::loader::LoadState::Loaded,
                load_error: None,
                file,
            });
            (t.up_ms, t.down_ms, t.kill_ms, t.stop_atom_ms, t.finish_ms)
        };
        let run = "ExecStart=/bin/x\nTimeoutStartSec=30\nTimeoutStopSec=7\n";
        assert_eq!(
            t("a.service", &format!("[Service]\n{run}RestartSec=3\n")),
            (45_000, 29_000, 7000, 17_000, 25_000)
        );
        // The stop runs inside `up`.
        assert_eq!(
            t("a.service", &format!("[Service]\nType=oneshot\n{run}")),
            (64_000, 34_000, 7000, 17_000, 22_100)
        );
        // Infinite: none, each on its own.
        let inf = "[Service]\nExecStart=/bin/x\nTimeoutStopSec=infinity\nTimeoutStartSec=5\n";
        assert_eq!(t("a.service", inf), (20_000, 0, 0, 0, 0));
        let never = format!("[Service]\n{run}RestartSec=infinity\n");
        assert_eq!(t("a.service", &never).4, 0);
        // s6-rc-compile reads 32 bits.
        let max = u32::MAX as u64;
        let long = "[Service]\nExecStart=/bin/x\nTimeoutSec=60d\n";
        assert_eq!(t("a.service", long), (max, max, max, max, max));
        let mount = t("m.mount", "[Mount]\nWhat=/x\nWhere=/m\n");
        assert_eq!((mount.0, mount.1), (105_000, 90_000));
    }

    /// The generated scripts are execline; only a `$` in a word of a script
    /// that passes its arguments on makes it a shell script.
    #[test]
    fn generated_scripts_are_execline() {
        assert_eq!(
            script(&["/usr/libexec/x/runner", "run", "--", "a.service"]),
            "#!/usr/bin/execlineb -P\n/usr/libexec/x/runner run -- a.service\n"
        );
        assert_eq!(
            command_line(&["/opt/my tools/runner", "up", "--config", "/etc/a\"b"]),
            "\"/opt/my tools/runner\" up --config \"/etc/a\\\"b\"\n"
        );
        assert_eq!(
            passing_args(&["/r", "finish", "--", "a.service"]),
            "#!/usr/bin/execlineb -S0\n/r finish -- a.service $@\n"
        );
        assert_eq!(
            passing_args(&["/opt/$x/r", "finish"]),
            "#!/bin/sh\nexec '/opt/$x/r' finish \"$@\"\n"
        );
    }
}
