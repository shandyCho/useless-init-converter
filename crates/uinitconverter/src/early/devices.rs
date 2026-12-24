//! Devices: udev's coldplug, modules-load.d, and the rfkill and backlight
//! state kept across boots.

use super::*;

pub(super) fn udev_trigger() {
    run("udevadm", &["trigger", "--type=subsystems", "--action=add"]);
    run("udevadm", &["trigger", "--type=devices", "--action=add"]);
    if run("udevadm", &["settle", "--timeout=60"]) != Some(0) {
        warn("udevadm settle timed out");
    }
}

/// The modules to load: *.conf in the directories, /etc overriding /run
/// overriding /usr/lib by file name (as systemd-modules-load), files in name
/// order, comments (# or ;) and blank lines left out.
pub(super) fn modules_to_load(dirs: &[&Path]) -> Vec<String> {
    let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
    for d in dirs {
        let Ok(rd) = fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.ends_with(".conf") {
                files.entry(n).or_insert_with(|| e.path());
            }
        }
    }
    let mut out = Vec::new();
    for p in files.values() {
        for l in fs::read_to_string(p).unwrap_or_default().lines() {
            let m = l.split(['#', ';']).next().unwrap_or("").trim();
            if !m.is_empty() {
                out.push(m.to_string());
            }
        }
    }
    out
}

pub(super) fn modules_load() {
    let dirs = [
        Path::new("/etc/modules-load.d"),
        Path::new("/run/modules-load.d"),
        Path::new("/usr/lib/modules-load.d"),
    ];
    for m in modules_to_load(&dirs) {
        run("modprobe", &["-b", &m]);
    }
}

/// udev's ID_PATH of a sysfs device.
fn id_path(dev: &Path) -> Option<String> {
    let props = output(
        "udevadm",
        &["info", "-q", "property", "-p", &dev.to_string_lossy()],
    )?;
    props
        .lines()
        .find_map(|l| l.strip_prefix("ID_PATH="))
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn read_trim(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn state_dir(dir: &str) {
    let _ = fs::create_dir_all(dir);
    restorecon(&[dir]);
}

/// In place of systemd-rfkill (socket-activated by udev for /dev/rfkill):
/// restore each radio's soft block at boot, save it at shutdown. The state
/// lives in systemd-rfkill's files (/var/lib/systemd/rfkill/ID_PATH:TYPE,
/// "0" or "1"), so the systemd boot entry shares it. Devices that appear
/// after the boot's udev settle keep their state.
pub(super) fn rfkill(save: bool) {
    let dir = "/var/lib/systemd/rfkill";
    let Ok(rd) = fs::read_dir("/sys/class/rfkill") else {
        return;
    };
    if save {
        state_dir(dir);
    } else {
        if restore_state_off(&cmdline()) {
            return;
        }
        if !has("rfkill") {
            warn("rfkill (util-linux) not found");
            return;
        }
    }
    for e in rd.flatten() {
        let d = e.path();
        let Some(kind) = read_trim(&d.join("type")) else {
            continue;
        };
        let name = e.file_name().to_string_lossy().into_owned();
        let label = format!(
            "rfkill: {name} ({})",
            read_trim(&d.join("name")).unwrap_or_default()
        );
        // systemd-rfkill skips devices without ID_PATH too.
        let Some(path) = id_path(&d) else {
            warn(&format!("{label}: no ID_PATH from udev, skipped"));
            continue;
        };
        let f = Path::new(dir).join(format!("{path}:{kind}"));
        let idx = name.trim_start_matches("rfkill");
        if save {
            let soft = read_trim(&d.join("soft")).unwrap_or_default();
            if fs::write(&f, format!("{soft}\n")).is_err() {
                warn(&format!("saving {} failed", f.display()));
            } else {
                warn(&format!("{label}: saved {soft} to {}", f.display()));
            }
        } else {
            let op = match read_trim(&f).as_deref() {
                Some("1") => "block",
                Some("0") => "unblock",
                _ => {
                    warn(&format!("{label}: no saved state in {}", f.display()));
                    continue;
                }
            };
            if run("rfkill", &[op, idx]) != Some(0) {
                warn(&format!("rfkill {op} {name}"));
            } else {
                let soft = read_trim(&d.join("soft")).unwrap_or_default();
                warn(&format!(
                    "{label}: {op} from {}, soft now {soft}",
                    f.display()
                ));
            }
        }
    }
}

/// systemd-backlight's file name for a device: ID_PATH (or nothing),
/// subsystem and name, as in /var/lib/systemd/backlight.
pub(super) fn backlight_file(id_path: Option<&str>, subsystem: &str, name: &str) -> String {
    match id_path {
        Some(p) => format!("{p}:{subsystem}:{name}"),
        None => format!("{subsystem}:{name}"),
    }
}

/// The brightness to restore: the saved value within 0..=max, and, for a
/// screen, at least 5% of max (as systemd-backlight, so a saved 0 doesn't
/// leave the screen black).
pub(super) fn backlight_value(saved: u64, max: u64, screen: bool) -> u64 {
    let v = saved.min(max);
    if screen {
        v.max(max.div_ceil(20).max(1))
    } else {
        v
    }
}

/// In place of systemd-backlight@.service (rule 2): restore each screen
/// backlight and keyboard light at boot and save it at shutdown, in
/// systemd-backlight's files (/var/lib/systemd/backlight), so the systemd
/// boot entry shares them.
pub(super) fn backlight(save: bool) {
    let dir = "/var/lib/systemd/backlight";
    if save {
        state_dir(dir);
    } else if restore_state_off(&cmdline()) {
        return;
    }
    for (subsystem, filter) in [("backlight", None), ("leds", Some("::kbd_backlight"))] {
        let Ok(rd) = fs::read_dir(format!("/sys/class/{subsystem}")) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if filter.is_some_and(|f| !name.contains(f)) {
                continue;
            }
            let d = e.path();
            let f = Path::new(dir).join(backlight_file(id_path(&d).as_deref(), subsystem, &name));
            if save {
                let cur = read_trim(&d.join("brightness")).unwrap_or_default();
                if !cur.is_empty() && fs::write(&f, format!("{cur}\n")).is_err() {
                    warn(&format!("saving {} failed", f.display()));
                }
                continue;
            }
            let (Some(saved), Some(max)) = (
                read_trim(&f).and_then(|s| s.parse::<u64>().ok()),
                read_trim(&d.join("max_brightness")).and_then(|s| s.parse::<u64>().ok()),
            ) else {
                continue;
            };
            let v = backlight_value(saved, max, subsystem == "backlight");
            if fs::write(d.join("brightness"), v.to_string()).is_err() {
                warn(&format!("restoring the brightness of {name} failed"));
            }
        }
    }
}
