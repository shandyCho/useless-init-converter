//! Early-boot steps for the s6 services in /etc/uinitconverter/s6 (their
//! `up`/`down` run `/usr/libexec/uinitconverter/early STEP`, a link to
//! initconvert). They replace the systemd units that only make sense with
//! systemd as PID 1 (systemd-remount-fs, systemd-modules-load, the API
//! filesystem mounts, ...) and the systemd programs other packages can do
//! (rule 2, work_history part 219): systemd-vconsole-setup (kbd),
//! systemd-machine-id-setup (dbus-uuidgen), systemd-user-sessions and
//! systemd-backlight. Ported from the dist/early shell script (rule 6).
//!
//! Every step exits 0: s6-rc treats a failed oneshot as a failed dependency
//! of everything after it, but these steps only degrade the system when they
//! fail (a sysctl key, one tmpfiles line). Failures are logged instead.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};

mod devices;
mod mounts;
mod settings;
mod zram;

use devices::*;
use mounts::*;
pub(crate) use settings::*;
use zram::*;

const USAGE: &str = "usage: early mount-api|mount-fs|umount-fs|udev-trigger|modules-load|hostname|tmpfiles|sysusers|sysctl|vconsole|rfkill|rfkill-save|backlight|backlight-save|user-sessions|user-sessions-stop|resolv|zram|zram-stop";

pub(crate) fn warn(msg: &str) {
    eprintln!("uinitconverter early: {msg}");
}

/// Run a program; its exit code, or None if it couldn't start or was killed.
pub(crate) fn run(prog: &str, args: &[&str]) -> Option<i32> {
    Command::new(prog)
        .args(args)
        .status()
        .ok()
        .and_then(|s| s.code())
}

/// Run a program quietly (no stdout/stderr): true if it exited 0.
pub(crate) fn quiet(prog: &str, args: &[&str]) -> bool {
    Command::new(prog)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A program's stdout, if it exited 0.
pub(crate) fn output(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub(crate) fn has(prog: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
        .unwrap_or(false)
}

pub(crate) fn cmdline() -> String {
    fs::read_to_string("/proc/cmdline").unwrap_or_default()
}

fn restore_state_off(cmdline: &str) -> bool {
    cmdline
        .split_whitespace()
        .any(|w| w == "systemd.restore_state=0")
}

pub(crate) fn restorecon(args: &[&str]) {
    if has("restorecon") {
        quiet("restorecon", args);
    }
}

fn code(r: Option<i32>) -> String {
    r.map(|c| c.to_string())
        .unwrap_or_else(|| "abnormally".into())
}

fn kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `early STEP`: run one step; always exit 0 (see the module doc), except
/// for an unknown step.
pub fn main(args: &[String]) -> ! {
    match args.first().map(String::as_str).unwrap_or("") {
        "mount-api" => mount_api(),
        "mount-fs" => mount_fs(),
        "umount-fs" => umount_fs(),
        "udev-trigger" => udev_trigger(),
        "modules-load" => modules_load(),
        "hostname" => hostname(),
        "tmpfiles" => tmpfiles_setup(),
        "sysusers" => sysusers(),
        "sysctl" => sysctl(),
        "vconsole" => vconsole(),
        "rfkill" => rfkill(false),
        "rfkill-save" => rfkill(true),
        "backlight" => backlight(false),
        "backlight-save" => backlight(true),
        "user-sessions" => user_sessions(false),
        "user-sessions-stop" => user_sessions(true),
        "resolv" => resolv(),
        "zram" => zram(false),
        "zram-stop" => zram(true),
        _ => {
            eprintln!("{USAGE}");
            exit(2);
        }
    }
    exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "uinitconverter-early-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn modules_load_order_and_overrides() {
        let t = tmp("modules");
        let (etc, usr) = (t.join("etc"), t.join("usr"));
        fs::create_dir_all(&etc).unwrap();
        fs::create_dir_all(&usr).unwrap();
        fs::write(usr.join("a.conf"), "tun\n# comment\n\nloop ; trailing\n").unwrap();
        fs::write(usr.join("b.conf"), "vhost_net\n").unwrap();
        // /etc's b.conf hides /usr/lib's.
        fs::write(etc.join("b.conf"), "uinput\n").unwrap();
        fs::write(etc.join("c.txt"), "ignored\n").unwrap();
        assert_eq!(modules_to_load(&[&etc, &usr]), ["tun", "loop", "uinput"]);
        let _ = fs::remove_dir_all(&t);
    }

    #[test]
    fn backlight_names_and_values() {
        assert_eq!(
            backlight_file(Some("pci-0000:00:02.0"), "backlight", "intel_backlight"),
            "pci-0000:00:02.0:backlight:intel_backlight"
        );
        assert_eq!(
            backlight_file(None, "leds", "tpacpi::kbd_backlight"),
            "leds:tpacpi::kbd_backlight"
        );
        // A screen never comes back black; within max either way.
        assert_eq!(backlight_value(0, 1000, true), 50);
        assert_eq!(backlight_value(700, 1000, true), 700);
        assert_eq!(backlight_value(5000, 1000, true), 1000);
        assert_eq!(backlight_value(0, 2, false), 0);
        assert_eq!(backlight_value(0, 7, true), 1);
    }

    #[test]
    fn restore_state_option() {
        assert!(restore_state_off("ro systemd.restore_state=0 quiet"));
        assert!(!restore_state_off("ro systemd.restore_state=1"));
    }
}
