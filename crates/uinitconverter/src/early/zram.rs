//! zram swap: zram-generator's units, set up without systemd.

use super::*;

/// A zram-generator swap unit's What=, Priority= and Options=.
fn swap_unit(text: &str) -> (Option<String>, Option<String>, Option<String>) {
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    (get("What="), get("Priority="), get("Options="))
}

/// In place of zram-generator, a systemd generator (nothing runs the
/// generators on the s6 boot): Fedora's compressed swap. The generator
/// itself decides, as at a systemd boot, which /dev/zramN to make from
/// zram-generator.conf (zram-generator-defaults: zram0, min(ram, 8192)),
/// the memory and systemd.zram= on the kernel command line, loads the
/// module and adds the devices. Its dev-zramN.swap units go where systemd
/// puts them (/run/systemd/generator, the one place its SELinux domain may
/// write) and are read here only; they are not in the unit path. Each
/// device is then set up as systemd-zram-setup@zramN does and swapped on
/// with the unit's priority and options.
pub(super) fn zram(stop: bool) {
    let zg = "/usr/lib/systemd/system-generators/zram-generator";
    if !Path::new(zg).exists() {
        return;
    }
    let out = "/run/systemd/generator";
    if !stop {
        let early = format!("{out}.early");
        let late = format!("{out}.late");
        for d in [out, &early, &late] {
            let _ = fs::create_dir_all(d);
        }
        restorecon(&[out, &early, &late]);
        let r = run(zg, &[out, &early, &late]);
        if r != Some(0) {
            warn(&format!("zram-generator exited {}", code(r)));
            return;
        }
    }
    let Ok(rd) = fs::read_dir(out) else { return };
    let mut units: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n.starts_with("dev-zram") && n.ends_with(".swap")
        })
        .collect();
    units.sort();
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    for u in units {
        let (Some(dev), prio, opts) = swap_unit(&fs::read_to_string(&u).unwrap_or_default()) else {
            continue;
        };
        let n = dev.rsplit('/').next().unwrap_or("").to_string();
        if n.is_empty() {
            continue;
        }
        if !stop {
            let r = run(zg, &["--setup-device", &n]);
            if r != Some(0) {
                warn(&format!(
                    "zram-generator --setup-device {n} exited {}",
                    code(r)
                ));
                continue;
            }
            let mut a: Vec<&str> = Vec::new();
            if let Some(p) = &prio {
                a.extend(["-p", p]);
            }
            if let Some(o) = &opts {
                a.extend(["-o", o]);
            }
            a.push(&dev);
            if run("swapon", &a) != Some(0) {
                warn(&format!("swapon {dev} failed"));
            }
        } else {
            if swaps
                .lines()
                .any(|l| l.split_whitespace().next() == Some(dev.as_str()))
                && run("swapoff", &[&dev]) != Some(0)
            {
                warn(&format!("swapoff {dev} failed"));
            }
            let r = run(zg, &["--reset-device", &n]);
            if r != Some(0) {
                warn(&format!(
                    "zram-generator --reset-device {n} exited {}",
                    code(r)
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zram_swap_unit_fields() {
        let (w, p, o) = swap_unit("[Swap]\nWhat=/dev/zram0\nPriority=100\nOptions=discard\n");
        assert_eq!(w.as_deref(), Some("/dev/zram0"));
        assert_eq!(p.as_deref(), Some("100"));
        assert_eq!(o.as_deref(), Some("discard"));
        assert_eq!(swap_unit("What=/dev/zram1\n").1, None);
    }
}
