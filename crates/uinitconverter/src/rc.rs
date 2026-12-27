//! s6-linux-init's stage 2 and shutdown scripts, and init-selinux, in Rust
//! (rule 6). The skel's rc.init, rc.shutdown and rc.shutdown.final are one
//! line of execline each, `initconvert rc init|shutdown|shutdown-final`;
//! /usr/sbin/init-selinux is a link to initconvert (argv0 dispatch).

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Command};
use std::time::{Duration, Instant};

use uinitconverter_base::config::{self, Config};
use uinitconverter_base::index::stop_atom;
use uinitconverter_base::util::{
    lock_holder, proc_argv, s6_control, starting_oneshots, svstatus, SvRead,
};

use crate::early::{cmdline, output, quiet, run, user_sessions};

use config::DEFAULT_STATE_DIR as STATE;
const LIVE: &str = "/run/s6-rc";
const LOG_DIR: &str = "/var/log/uinitconverter";
const SHUTDOWN_MARK: &str = "uinitconverter: shutdown starts";
/// dist's first early step (dist/s6/mount-api): /proc, /sys, /dev and /run
/// mounted, /run relabelled.
const MOUNT_API: &str = "mount-api";
/// How long the boot waits for config::BEFORE_NETWORK's services in all. A
/// firewall loads its rules within a second or a few; systemd's 90 s for a
/// start are long for a whole boot to wait.
const BEFORE_NETWORK_LIMIT: Duration = Duration::from_secs(30);

fn kmsg(msg: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = f.write_all(msg.as_bytes());
    }
}

fn console(msg: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().write(true).open("/dev/console") {
        let _ = writeln!(f, "{msg}");
    }
}

fn exec(prog: &str, args: &[String]) -> ! {
    let e = Command::new(prog).args(args).exec();
    eprintln!("initconvert rc: can't run {prog}: {e}");
    exit(111)
}

/// Run PROG with a time limit, as `timeout -s KILL SECS`: its exit code,
/// 137 when it was killed at the limit, None when it couldn't start.
fn run_limited(secs: u64, prog: &str, args: &[&str]) -> Option<i32> {
    limited(secs, Command::new(prog).args(args))
}

fn limited(secs: u64, cmd: &mut Command) -> Option<i32> {
    let mut c = cmd.spawn().ok()?;
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Ok(Some(s)) = c.try_wait() {
            return Some(s.code().unwrap_or(128 + 9));
        }
        if Instant::now() >= end {
            let _ = c.kill();
            let _ = c.wait();
            return Some(137);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The database to boot: the boot link, or with uinitconverter.db=previous
/// the one installed before (if it exists).
fn boot_db(cmdline: &str) -> String {
    let previous = format!("{STATE}/compiled.previous");
    if cmdline
        .split_whitespace()
        .any(|w| w == "uinitconverter.db=previous")
        && Path::new(&previous).exists()
    {
        return previous;
    }
    format!("{STATE}/compiled")
}

/// Stage 2 (rc.init RUNLEVEL): the database to boot, s6-rc-init, mount-api,
/// then the runlevel script. Kernel command line option: uinitconverter.db=previous
/// boots the database installed before the last one. Nothing is
/// regenerated here; unit files changed while the system was down (e.g.
/// from a systemd boot) are picked up by the next daemon-reload.
fn init(args: &[String]) -> ! {
    let mut rl = args.first().cloned().unwrap_or_else(|| "default".into());
    // The initramfs mounts / read-only; the database lives in /var/lib.
    quiet("mount", &["-o", "remount,rw", "/"]);
    // /var (or /var/lib) can be a filesystem of its own, such as Fedora
    // Cloud's btrfs "var" subvolume, which the initramfs leaves alone: mount
    // it from fstab before s6-rc-init reads the database. mount-fs's
    // `mount -a` skips it then.
    for m in ["/var", "/var/lib", STATE] {
        if quiet("findmnt", &["--fstab", "-n", m])
            && !quiet("mountpoint", &["-q", m])
            && run("mount", &[m]) != Some(0)
        {
            eprintln!("rc.init: mount {m} failed");
        }
    }
    // The database itself, not the link: a reload that installs a database
    // for the next boot only (it would restart a running service)
    // switches the link, and the live state must keep the database it runs.
    let link = boot_db(&cmdline());
    let db = fs::canonicalize(&link)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(link);
    match run(
        "s6-rc-init",
        &["-c", &db, "-l", "/run/s6-rc", "/run/service"],
    ) {
        Some(0) => {}
        r => exit(r.unwrap_or(111)),
    }
    // For root only, as after a reload (uinitconverter-gen's private()).
    let _ = fs::set_permissions("/run/s6-rc/lock", fs::Permissions::from_mode(0o600));
    // The API file systems and /run's labels first, in a change of their
    // own: systemd's PID 1 sets them up before any unit, and s6-rc orders
    // only by dependency, which units with DefaultDependencies=no don't
    // have on the sysinit bundle (rpc-statd-notify's sm-notify created its
    // pid file in a /run not yet relabelled, work_history part 258).
    if run("s6-rc", &["-v2", "-u", "change", MOUNT_API]) != Some(0) {
        eprintln!("rc.init: s6-rc change {MOUNT_API} failed");
    }
    // Offline updates (dnf system-upgrade / dnf offline): like systemd's
    // system-update generator, boot into system-update.target instead.
    if fs::symlink_metadata("/system-update").is_ok()
        || fs::symlink_metadata("/etc/system-update").is_ok_and(|m| m.file_type().is_symlink())
    {
        eprintln!("rc.init: /system-update exists, booting the offline update");
        rl = "system-update".into();
    } else {
        start_before_network(Path::new(LIVE), &rl, BEFORE_NETWORK_LIMIT);
        // The shutdown ended those changes: no other one after them.
        if Config::defaults().shutting_down() {
            exit(0);
        }
    }
    exec("/etc/s6-linux-init/current/scripts/runlevel", &[rl])
}

/// The services to start before network-pre.target (firewalls), in changes of
/// their own before RUNLEVEL's, one per step of config::BEFORE_NETWORK. Their
/// order gives no s6-rc dependency: with one, stopping the firewall would stop
/// the network. Only those RUNLEVEL's bundle has: what the set disables stays
/// down. After `limit`, for all steps, the boot goes on, and RUNLEVEL's change
/// starts the rest of them beside the network.
fn start_before_network(live: &Path, runlevel: &str, limit: Duration) {
    let l = live.to_string_lossy();
    let db = |args: &[&str]| {
        let out = lines_of("s6-rc-db", &[&["-l", &l], args].concat());
        if out.is_none() {
            eprintln!("rc.init: s6-rc-db {} failed", args.join(" "));
        }
        out.unwrap_or_default()
    };
    // No steps in a database made before these bundles existed, and no
    // sysinit.target when the set masks something in it.
    let mut bundles = db(&["list", "bundles"]);
    bundles.sort();
    let mut early: Vec<&str> = bundles.iter().map(String::as_str).collect();
    early.retain(|b| *b == "sysinit.target");
    let cfg = Config::load(None).unwrap_or_else(|_| Config::defaults());
    let daemon = cfg.daemon_service;
    // initconvertd makes changes of its own once it is up, and the runlevel
    // script's fails when s6-rc's lock is taken.
    let without_daemon = |n: &String| {
        // With `n` itself; without it s6-rc-db failed.
        let needs = db(&[&["all-dependencies", n], &early[..]].concat());
        let ok = needs.contains(n) && !needs.contains(&daemon);
        if !ok {
            eprintln!(
                "rc.init: {n} not started before the network: it or sysinit.target needs {daemon} (or s6-rc-db failed)"
            );
        }
        ok
    };
    let started = db(&["contents", runlevel]);
    let steps = bundles.iter();
    let steps = steps.filter(|b| b.starts_with(config::BEFORE_NETWORK));
    let mut steps: Vec<_> = steps.map(|b| db(&["contents", b])).collect();
    for names in &mut steps {
        names.retain(|n| started.contains(n) && without_daemon(n));
    }
    steps.retain(|names| !names.is_empty());
    if steps.is_empty() {
        return;
    }
    let change = |opts: &[&str], names: &[&str]| {
        let args = [&["-l", &l, "-v2"], opts, &["-u", "change"], names].concat();
        run("s6-rc", &args) == Some(0)
    };
    // The early steps in a change without the limit, which would end a slow
    // mount: nearly every service waits for them anyway.
    change(&[], &early);
    let end = Instant::now() + limit;
    let mut late = false;
    for names in &steps {
        if Config::defaults().shutting_down() {
            return;
        }
        // 0 is no limit for s6-rc.
        let left = end.saturating_duration_since(Instant::now()).as_millis();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        late |= left == 0 || !change(&["-t", &left.to_string()], &names);
    }
    if !late {
        return;
    }
    let (names, ms) = (steps.concat().join(" "), limit.as_millis());
    eprintln!(
        "rc.init: not all up (one failed, or the limit of {ms} ms), the boot goes on: {names}"
    );
    // At the limit a oneshot's command gets SIGTERM, and SIGKILL 5 s later.
    // Its next start is not to run beside that.
    let end = Instant::now() + Duration::from_secs(10);
    while !starting_oneshots(live).is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Shutdown (rc.shutdown): every s6-rc service down, dependencies respected.
/// The marker stops initconvertd from starting units beside this change
/// (D-Bus activations during shutdown). The kernel log line marks where
/// this shutdown starts for shutdown-final.
/// s6-linux-init-shutdownd waits for this without a time limit, so a stop
/// that never finishes would keep the machine up for good. After 3 minutes
/// s6-rc gives up (exit 2) and shutdownd kills what is left, as systemd
/// ends a shutdown its unit stop timeouts couldn't. s6-rc starts its -t
/// clock only once it has the lock, and -b waits for the lock with no
/// limit: a change that never ends (the boot's, or a start initconvertd
/// began before the marker, of a unit with TimeoutStartSec=infinity) would
/// hold it for good. So the whole call is bounded (137: killed).
/// First initconvertd stops the on-demand instances (user@UID, ...), which
/// s6-rc doesn't know: they are ordered after s6-rc services such as logind
/// (stopped after it, each user@'s PAM close waited 45 s). Bounded too;
/// what it leaves, initconvertd stops again when s6-rc takes it down.
/// The call that asks initconvertd to stop the on-demand instances now
/// (StopInstances, refused outside a shutdown): one dbus-send on the system
/// bus, or on `bus`. The reply comes when they are down, so the D-Bus
/// timeout is longer than any caller's own limit.
fn stop_instances_cmd(bus: Option<&str>) -> Command {
    let mut c = Command::new(uinitconverter_base::tools::path("dbus-send"));
    match bus {
        Some(a) => c.arg(format!("--bus={a}")),
        None => c.arg("--system"),
    };
    c.args([
        "--print-reply",
        "--reply-timeout=600000",
        "--dest=org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
    ]);
    c.arg(format!(
        "{}.StopInstances",
        uinitconverter_base::config::UINITCONVERTER_IFACE
    ));
    c.stdout(std::process::Stdio::null());
    c
}

/// `initconvert rc stop-instances [--bus ADDRESS]`: what the shutdown does
/// first, on its own (the sandbox suite runs it against its own bus).
fn stop_instances(args: &[String]) -> ! {
    let bus = match args {
        [] => None,
        [o, a] if o == "--bus" => Some(a.as_str()),
        _ => {
            eprintln!("{USAGE}");
            exit(100)
        }
    };
    let err = stop_instances_cmd(bus).exec();
    eprintln!("initconvert: dbus-send: {err}");
    exit(111)
}

/// Whether an s6-rc command line is a change that starts services: -u is
/// s6-rc's default, -d and -D stop.
fn is_start(argv: &[String]) -> bool {
    let prog = argv.first().map(|a| a.rsplit('/').next().unwrap_or(a));
    let Some(end) = argv.iter().position(|a| a == "change") else {
        return false;
    };
    prog == Some("s6-rc")
        && !argv[1..end].iter().any(|a| match a.strip_prefix("--") {
            Some(long) => matches!(long, "down" | "all-down"),
            None => a.starts_with('-') && a.contains(['d', 'D']),
        })
}

/// End the change that is starting services, as systemd's shutdown cancels
/// start jobs. It holds s6-rc's lock until its last service is ready, and
/// `s6-rc -Da change` would wait for that: with a start that never ends, the
/// 180 s passed and every service was killed without a stop (work_history
/// part 282). On SIGTERM s6-rc starts nothing more, sends the services it
/// waits for `s6-svc -d` and exits; it waits for its oneshots, so those are
/// ended too. Stops and s6-rc-update keep the lock until they are done.
fn stop_starts(live: &Path) {
    let lock = live.join("lock");
    let end = Instant::now() + Duration::from_secs(30);
    let mut told = Vec::new();
    let holder = || lock_holder(&lock).map(|p| (p as u32, proc_argv(p as u32)));
    while let Some(change) = holder().filter(|(_, argv)| is_start(argv)) {
        if Instant::now() >= end {
            kmsg("uinitconverter: a start still holds s6-rc's lock after 30 s\n");
            return;
        }
        for (p, argv) in [vec![change], starting_oneshots(live)].concat() {
            if !told.contains(&p) {
                told.push(p);
                eprintln!("initconvert rc: ending {}", argv.join(" "));
                // SAFETY: a signal to a process just looked up.
                unsafe { libc::kill(p as i32, libc::SIGTERM) };
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A program's output lines, None if it failed or took more than 10 s.
fn lines_of(prog: &str, args: &[&str]) -> Option<Vec<String>> {
    let out = Command::new("timeout")
        .args(["10", prog])
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let out = String::from_utf8_lossy(&out.stdout);
    Some(out.lines().map(String::from).collect())
}

/// What a start that held the lock kept out of s6-rc's state: services
/// initconvertd started beside it, and the .stop oneshots (ExecStop=) of
/// services started by name, which initconvertd brings up once the lock is
/// free. Those that are ready are recorded as up, so that `s6-rc -Da change`
/// stops them in order and with their ExecStop=. The others, the service
/// whose start was ended among them, are stopped here: s6-rc has them down,
/// and would stop what they need under them. Loggers last. Each has its own
/// kill timeout; 90 s bounds them all.
fn settle_started(live: &Path) {
    let dirs = live.join("servicedirs");
    let l = live.to_string_lossy();
    let Some(up) = lines_of("s6-rc", &["-l", &l, "-b", "-a", "list"]) else {
        return;
    };
    let status = |n: &str| match svstatus(&dirs.join(n)) {
        SvRead::Status(s) => Some(s),
        _ => None,
    };
    // A process, or one about to be started again.
    let runs = |n: &String| status(n).is_some_and(|s| s.pid != 0 || s.wanted_up);
    let (ready, mut rest): (Vec<String>, Vec<String>) = fs::read_dir(&dirs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with("s6rc-") && !up.contains(n) && runs(n))
        .partition(|n| {
            status(n).is_some_and(|s| {
                s.up && s.wanted_up && (s.ready || !dirs.join(n).join("notification-fd").exists())
            })
        });
    // Recording must start nothing: all they depend on is up or recorded too.
    let (mut record, lacking): (Vec<String>, Vec<String>) = ready.iter().cloned().partition(|n| {
        lines_of("s6-rc-db", &["-l", &l, "all-dependencies", n])
            .is_some_and(|deps| deps.iter().all(|d| up.contains(d) || ready.contains(d)))
    });
    rest.extend(lacking);
    let atoms = lines_of("s6-rc-db", &["-l", &l, "list", "oneshots"]).unwrap_or_default();
    let stops: Vec<String> = up
        .iter()
        .chain(&record)
        .map(|n| stop_atom(n))
        .filter(|a| atoms.contains(a) && !up.contains(a))
        .collect();
    record.extend(stops);
    if !record.is_empty() {
        eprintln!("initconvert rc: recording in s6-rc: {}", record.join(" "));
        let mut args = vec!["-l", &l, "-b", "-t", "8000", "-u", "change"];
        args.extend(record.iter().map(String::as_str));
        if lines_of("s6-rc", &args).is_none() {
            eprintln!("initconvert rc: that failed");
        }
    }
    let end = Instant::now() + Duration::from_secs(90);
    let (loggers, services): (Vec<_>, Vec<_>) = rest.into_iter().partition(|n| n.ends_with(".log"));
    for mut left in [services, loggers] {
        for n in &left {
            eprintln!("initconvert rc: stopping {n}, not up in s6-rc");
            s6_control(&dirs.join(n).join("supervise/control"), b"d");
        }
        while !left.is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            left.retain(runs);
        }
    }
}

/// Every s6-rc service down, within 180 s for both steps (the second gets at
/// least 10). First all that initconvertd doesn't need (-p, prune), then it
/// and the rest. systemd's PID 1 answers the bus until the end; stopped
/// beside the bus's users, initconvertd was gone when NetworkManager, while
/// stopping, called its dispatcher, and the bus held that call for 25 s
/// (work_history part 287). s6-rc can't know that order. -u starts nothing
/// here: with initconvertd up, all it needs is up.
fn stop_services(live: &Path) -> i32 {
    let l = live.to_string_lossy();
    let end = Instant::now() + Duration::from_secs(180);
    let change = |args: &[&str]| {
        let left = end.saturating_duration_since(Instant::now()).as_secs();
        let left = left.max(10);
        let ms = (left * 1000).to_string();
        let args = [&["-l", &l, "-v2", "-t", &ms, "-b"], args].concat();
        run_limited(left, "s6-rc", &args).unwrap_or(111)
    };
    let daemon = Config::load(None)
        .unwrap_or_else(|_| Config::defaults())
        .daemon_service;
    let up = lines_of("s6-rc", &["-l", &l, "-b", "-a", "list"]);
    if up.is_some_and(|up| up.contains(&daemon)) {
        change(&["-u", "-p", "change", &daemon]);
    }
    change(&["-Da", "change"])
}

fn shutdown() -> ! {
    let run = Path::new(config::DEFAULT_RUN_DIR);
    let _ = fs::create_dir_all(run);
    let _ = fs::write(run.join(config::SHUTTING_DOWN), "");
    kmsg(&format!("{SHUTDOWN_MARK}\n"));
    // No new unprivileged logins from here (systemd-user-sessions' stop).
    user_sessions(true);
    let live = Path::new(LIVE);
    stop_starts(live);
    match limited(120, &mut stop_instances_cmd(None)) {
        Some(0) => {}
        Some(137) => kmsg("uinitconverter: on-demand instances still not down after 120 s\n"),
        _ => kmsg("uinitconverter: asking initconvertd to stop the on-demand instances failed\n"),
    }
    settle_started(live);
    let rc = stop_services(live);
    match rc {
        0 => {}
        2 | 137 => kmsg("uinitconverter: services still not down after 180 s, killing the rest\n"),
        r => kmsg(&format!("uinitconverter: s6-rc change exited {r}\n")),
    }
    exit(rc)
}

/// The kernel log from this shutdown's marker on; all of it without one.
fn from_marker(dmesg: &str) -> &str {
    dmesg
        .find(SHUTDOWN_MARK)
        .map(|i| &dmesg[dmesg[..i].rfind('\n').map(|n| n + 1).unwrap_or(0)..])
        .unwrap_or(dmesg)
}

/// After all processes are killed, right before the machine halts
/// (rc.shutdown.final): keep what this shutdown printed. s6's catch-all log
/// (copied to the console) is on tmpfs, and SELinux denials go only to the
/// kernel log once auditd is down. Root-only: they hold every service's
/// stderr. All archives, not only the newest: the kill also hits the
/// catch-all s6-log, and the restarted one archives the interrupted
/// "current" as @*.u and starts an empty one. The archives sort by time
/// (TAI64N names).
fn shutdown_final() -> ! {
    // SAFETY: umask takes a mode and can't fail.
    unsafe { libc::umask(0o077) };
    // s6-linux-init-umountall ran just before. A separate /var (or
    // /var/log) is unmounted by now: mount it again from fstab for the
    // two files.
    let mut mounted = None;
    for mp in ["/var/log", "/var"] {
        if quiet("findmnt", &["--fstab", "-n", mp]) && !quiet("mountpoint", &["-q", mp]) {
            if quiet("mount", &[mp]) {
                mounted = Some(mp);
            }
            break;
        }
    }
    // It can't unmount the root filesystem, so it remounted it read-only,
    // which works unless a process still has a file open for writing. Make
    // the filesystem writable for these two files and read-only again
    // afterwards. With more than 99 mount points it gives up at once ("too
    // many mount points") and leaves everything mounted read-write: finish
    // its job below.
    let writable = |p: &str| {
        let c = std::ffi::CString::new(p).unwrap();
        // SAFETY: a valid C string.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    };
    let umountall_failed = writable("/");
    let dir = Path::new(LOG_DIR);
    let mut remounted = None;
    if dir.is_dir() && !writable(LOG_DIR) {
        let mp = output("findmnt", &["-no", "TARGET", "-T", LOG_DIR])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/".into());
        if quiet("mount", &["-o", "remount,rw", &mp]) {
            remounted = Some(mp);
        }
    }
    if dir.is_dir() && !writable(LOG_DIR) {
        console(&format!(
            "uinitconverter: {LOG_DIR} is read-only, the shutdown logs are not kept"
        ));
    } else if dir.is_dir() {
        let mut names: Vec<_> = fs::read_dir("/run/uncaught-logs")
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with('@'))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names.push("current".into());
        let mut text = Vec::new();
        for n in names {
            if let Ok(b) = fs::read(Path::new("/run/uncaught-logs").join(n)) {
                text.extend(b);
            }
        }
        let _ = fs::write(dir.join("last-shutdown-console.log"), text);
        let dmesg = output("dmesg", &[]).unwrap_or_default();
        let _ = fs::write(dir.join("last-shutdown-kernel.log"), from_marker(&dmesg));
        // SAFETY: sync takes no arguments.
        unsafe { libc::sync() };
    }
    if let Some(mp) = remounted {
        quiet("mount", &["-o", "remount,ro", &mp]);
    }
    if let Some(mp) = mounted {
        quiet("umount", &[mp]);
    }
    if umountall_failed {
        // What s6-linux-init-umountall does: unmount everything, the busy
        // ones (the root) read-only. umount -a leaves proc, sysfs and devpts
        // alone.
        console("uinitconverter: filesystems still mounted read-write, unmounting them");
        // SAFETY: as above.
        unsafe { libc::sync() };
        quiet("umount", &["-a", "-r"]);
        quiet("mount", &["-o", "remount,ro", "/"]);
    }
    exit(0)
}

fn raise(res: libc::__rlimit_resource_t, soft: Option<u64>, hard: Option<u64>) -> bool {
    let mut l = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a valid rlimit struct for get and set.
    unsafe {
        if libc::getrlimit(res, &mut l) != 0 {
            return false;
        }
        if let Some(h) = hard {
            l.rlim_max = h;
        }
        if let Some(s) = soft {
            l.rlim_cur = s;
        }
        libc::setrlimit(res, &l) == 0
    }
}

/// PID 1 with init=/usr/sbin/init-selinux: load the SELinux policy (systemd
/// normally does this as PID 1), then exec s6-linux-init so it starts in
/// init_t (its init is labelled init_exec_t).
pub fn init_selinux(args: &[String]) -> ! {
    if !quiet("mountpoint", &["-q", "/proc"]) {
        quiet("mount", &["-t", "proc", "proc", "/proc"]);
    }
    if !quiet("mountpoint", &["-q", "/sys"]) {
        quiet("mount", &["-t", "sysfs", "sysfs", "/sys"]);
    }
    // The kernel starts PID 1 at 1024:4096 and every service inherits it.
    // systemd gives services a hard limit of 524288 (soft stays 1024), and
    // programs like cups raise their own soft limit up to it. Not worth
    // failing a boot over.
    if !raise(libc::RLIMIT_NOFILE, None, Some(524288)) {
        eprintln!("init-selinux: can't raise the hard RLIMIT_NOFILE");
    }
    // The kernel starts PID 1 with no core dumps (soft 0) and every service
    // inherits it; systemd sets unlimited, and then systemd-coredump does
    // the limiting. Survives the exec into init_t only through the policy
    // module's rlimitinh rule.
    if !raise(libc::RLIMIT_CORE, Some(libc::RLIM_INFINITY), None) {
        eprintln!("init-selinux: can't raise the soft RLIMIT_CORE");
    }
    if run("/usr/sbin/load_policy", &["-i"]) != Some(0) {
        eprintln!("init-selinux: policy load failed");
        let enforcing = fs::read_to_string("/etc/selinux/config")
            .unwrap_or_default()
            .lines()
            .any(|l| l.starts_with("SELINUX=enforcing"));
        if enforcing {
            exec("/bin/sh", &[]);
        }
    }
    exec("/etc/s6-linux-init/current/bin/init", args)
}

const USAGE: &str =
    "usage: initconvert rc init RUNLEVEL | start-before-network RUNLEVEL LIMIT_MS [--live DIR] | shutdown | shutdown-final | stop-starts [--live DIR] | stop-services [--live DIR] | stop-instances [--bus ADDRESS]";

/// `[--live DIR]`: another live directory (the sandbox suite's).
fn live_arg(args: &[String]) -> &Path {
    match args {
        [] => Path::new(LIVE),
        [o, dir] if o == "--live" => Path::new(dir),
        _ => {
            eprintln!("{USAGE}");
            exit(100)
        }
    }
}

pub fn main(args: &[String]) -> ! {
    match args.first().map(String::as_str).unwrap_or("") {
        "init" => init(&args[1..]),
        "start-before-network" if args.len() > 2 => {
            let limit = args[2].parse().map(Duration::from_millis);
            let limit = limit.unwrap_or(BEFORE_NETWORK_LIMIT);
            start_before_network(live_arg(&args[3..]), &args[1], limit);
            exit(0)
        }
        "shutdown" => shutdown(),
        "stop-starts" => {
            let live = live_arg(&args[1..]);
            stop_starts(live);
            settle_started(live);
            exit(0)
        }
        "stop-services" => exit(stop_services(live_arg(&args[1..]))),
        "stop-instances" => stop_instances(&args[1..]),
        "shutdown-final" => shutdown_final(),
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
    fn marker_cut() {
        let d = "[1] boot\n[9] uinitconverter: shutdown starts\n[10] x\n";
        assert_eq!(
            from_marker(d),
            "[9] uinitconverter: shutdown starts\n[10] x\n"
        );
        assert_eq!(from_marker("[1] a\n"), "[1] a\n");
    }

    #[test]
    fn starts_told_from_stops() {
        let is = |s: &str| is_start(&s.split(' ').map(String::from).collect::<Vec<_>>());
        assert!(is("s6-rc -v2 -up change default"));
        assert!(is("/usr/bin/s6-rc -l /run/s6-rc -b -u change a.service"));
        assert!(is("s6-rc change a.service"));
        assert!(is("s6-rc -u change dbus-d"));
        // start_before_network()'s.
        assert!(is("s6-rc -l /run/s6-rc -v2 -u change sysinit.target"));
        assert!(is(
            "s6-rc -l /run/s6-rc -v2 -t 30000 -u change firewalld.service"
        ));
        assert!(!is("s6-rc -v2 -t 180000 -bDa change"));
        assert!(!is("s6-rc -l /run/s6-rc -b -d change a.service"));
        assert!(!is("s6-rc --down change a"));
        assert!(!is("s6-rc -a list"));
        assert!(!is("s6-rc-update -l /run/s6-rc db"));
        assert!(!is(""));
    }

    #[test]
    fn previous_needs_the_link() {
        // No such link on the build machine: the boot link stays.
        assert_eq!(
            boot_db("ro uinitconverter.db=previous"),
            if Path::new(&format!("{STATE}/compiled.previous")).exists() {
                format!("{STATE}/compiled.previous")
            } else {
                format!("{STATE}/compiled")
            }
        );
        assert_eq!(boot_db("ro quiet"), format!("{STATE}/compiled"));
    }

    #[test]
    fn limited_run() {
        assert_eq!(run_limited(5, "true", &[]), Some(0));
        assert_eq!(run_limited(1, "sleep", &["5"]), Some(137));
        assert_eq!(run_limited(5, "/nonexistent", &[]), None);
    }
}
