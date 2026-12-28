//! .mount and .swap units: oneshots that call mount(8)/swapon(8). Their state
//! is read from the kernel (mountinfo, /proc/swaps), not from s6-rc.

use std::fs;
use std::path::Path;
use std::process::Command;

use rustix::fs::Mode;

use crate::loader::Unit;
use crate::owndir;
use crate::tools;
use crate::util;

/// Mount point of a .mount unit: Where=, or derived from the unit name.
pub fn where_of(unit: &Unit) -> String {
    if let Some(w) = unit.get("Mount", "Where") {
        return w;
    }
    let stem = unit.id.trim_end_matches(".mount");
    if stem == "-" {
        "/".into()
    } else {
        format!("/{}", util::unit_name_unescape(stem))
    }
}

/// Mount points currently mounted (octal escapes in mountinfo decoded).
pub fn mounted_points() -> Vec<String> {
    // Bytes: one mount point that isn't UTF-8 must not hide all the others.
    points(&String::from_utf8_lossy(
        &fs::read("/proc/self/mountinfo").unwrap_or_default(),
    ))
}

/// The kernel writes a space, tab or newline in a name as an octal escape, but
/// not Unicode's other spaces: a user's mount on "a<U+00A0>b" isn't one on "a".
fn points(mountinfo: &str) -> Vec<String> {
    mountinfo
        .split('\n')
        .filter_map(|l| l.split(' ').nth(4))
        .map(decode_octal)
        .collect()
}

/// Every mount point, in the kernel's order, and whether that mount itself is
/// read-only (not its file system).
pub fn mounts_read_only() -> Vec<(std::path::PathBuf, bool)> {
    let info = fs::read("/proc/self/mountinfo").unwrap_or_default();
    String::from_utf8_lossy(&info)
        .split('\n')
        .filter_map(|l| {
            let mut f = l.split(' ').skip(4);
            let (at, options) = (f.next()?, f.next()?);
            let ro = options.split(',').any(|o| o == "ro");
            Some((decode_octal(at).into(), ro))
        })
        .collect()
}

fn decode_octal(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() {
            // From the bytes: a str slice could split a character.
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 4])
                .ok()
                .and_then(|o| u8::from_str_radix(o, 8).ok())
            {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn is_mounted(where_: &str) -> bool {
    let w = where_.trim_end_matches('/');
    let w = if w.is_empty() { "/" } else { w };
    mounted_points().iter().any(|m| m == w)
}

pub fn swap_active(what: &str) -> bool {
    let real = fs::canonicalize(what)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| what.to_string());
    fs::read_to_string("/proc/swaps")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next())
        .any(|d| d == real || d == what)
}

fn run(cmd: &mut Command) -> i32 {
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("uinitconverter: {cmd:?}: {e}");
            1
        }
    }
}

pub fn mount_up(unit: &Unit) -> i32 {
    let where_ = where_of(unit);
    if is_mounted(&where_) {
        return 0;
    }
    let Some(what) = unit.get("Mount", "What") else {
        eprintln!("uinitconverter: {}: What= is missing", unit.id);
        return 1;
    };
    let mode = unit
        .get("Mount", "DirectoryMode")
        .and_then(|m| u32::from_str_radix(&m, 8).ok())
        .map(Mode::from_raw_mode);
    // mount(8) follows symlinks, and is_mounted() finds only the real path.
    if let Err(e) = owndir::make_canonical(Path::new(&where_), mode) {
        eprintln!(
            "uinitconverter: {}: not mounted: Where={where_}: {e}",
            unit.id
        );
        return 1;
    }
    let mut cmd = Command::new(tools::path("mount"));
    if let Some(t) = unit.get("Mount", "Type") {
        cmd.arg("-t").arg(t);
    }
    if unit.get_bool("Mount", "SloppyOptions", false) {
        cmd.arg("-s");
    }
    // x-systemd.* options are meaningless to mount(8).
    let opts: Vec<String> = unit
        .get("Mount", "Options")
        .unwrap_or_default()
        .split(',')
        .filter(|o| !o.is_empty() && !o.starts_with("x-systemd.") && *o != "nofail")
        .map(String::from)
        .collect();
    if !opts.is_empty() {
        cmd.arg("-o").arg(opts.join(","));
    }
    cmd.arg(&what).arg(&where_);
    run(&mut cmd)
}

pub fn mount_down(unit: &Unit) -> i32 {
    let where_ = where_of(unit);
    if !is_mounted(&where_) {
        return 0;
    }
    let mut cmd = Command::new(tools::path("umount"));
    if unit.get_bool("Mount", "LazyUnmount", false) {
        cmd.arg("-l");
    }
    if unit.get_bool("Mount", "ForceUnmount", false) {
        cmd.arg("-f");
    }
    cmd.arg(&where_);
    run(&mut cmd)
}

pub fn swap_up(unit: &Unit) -> i32 {
    let Some(what) = unit.get("Swap", "What") else {
        return 1;
    };
    if swap_active(&what) {
        return 0;
    }
    let mut cmd = Command::new(tools::path("swapon"));
    if let Some(p) = unit.get("Swap", "Priority") {
        cmd.arg("-p").arg(p);
    }
    if let Some(o) = unit.get("Swap", "Options") {
        cmd.arg("-o").arg(o);
    }
    cmd.arg(&what);
    run(&mut cmd)
}

pub fn swap_down(unit: &Unit) -> i32 {
    let Some(what) = unit.get("Swap", "What") else {
        return 0;
    };
    if !swap_active(&what) {
        return 0;
    }
    run(Command::new(tools::path("swapoff")).arg(&what))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::LoadState;
    use crate::unit::UnitFile;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    #[test]
    fn octal() {
        assert_eq!(decode_octal("/mnt/a\\040b"), "/mnt/a b");
        assert_eq!(decode_octal("/mnt/\\é1"), "/mnt/\\é1");
    }

    #[test]
    fn mount_points_end_at_a_plain_space_only() {
        let info = "30 1 0:27 / /run rw - tmpfs tmpfs rw\n\
                    31 1 0:28 / /home/a\\040b rw - tmpfs none rw\n\
                    32 1 0:29 / /home/share\u{a0}x\r rw - fuse x rw\n";
        assert_eq!(points(info), ["/run", "/home/a b", "/home/share\u{a0}x\r"]);
    }

    /// With cp in mount(8)'s place: it puts What= (a file) into Where=.
    #[test]
    fn mounts_only_at_the_real_path() {
        let _l = tools::TEST_LOCK.lock().unwrap();
        tools::configure("mount=cp").unwrap();
        let tmp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let d = tmp.join(format!("uinitconverter-mount-up-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("dir/sub")).unwrap();
        fs::write(d.join("what"), "what").unwrap();
        fs::write(d.join("file"), "file").unwrap();
        fs::set_permissions(d.join("dir/sub"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink("dir", d.join("link")).unwrap();
        let up = |where_: &str| {
            let mut file = UnitFile::default();
            file.parse_str(&format!(
                "[Mount]\nWhat={0}/what\nWhere={0}/{where_}\nDirectoryMode=0711\n",
                d.display()
            ));
            mount_up(&Unit {
                id: "x.mount".into(),
                names: Vec::new(),
                fragment: None,
                dropins: Vec::new(),
                load_state: LoadState::Loaded,
                load_error: None,
                file,
            })
        };
        let mode = |p: &str| fs::metadata(d.join(p)).unwrap().mode() & 0o7777;

        // The last component, one on the way, what is missing behind it.
        for p in ["link", "link/sub", "link/new"] {
            assert_eq!(up(p), 1, "{p}");
        }
        assert_eq!(fs::read_dir(d.join("dir")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(d.join("dir/sub")).unwrap().count(), 0);

        for (p, m) in [("new/mnt", 0o711), ("dir/sub", 0o700)] {
            assert_eq!(up(p), 0, "{p}");
            assert_eq!(mode(p), m, "{p}");
            assert_eq!(fs::read_to_string(d.join(p).join("what")).unwrap(), "what");
        }
        // A bind mount's target can be a file.
        assert_eq!(up("file"), 0);
        assert_eq!(fs::read_to_string(d.join("file")).unwrap(), "what");

        tools::configure("").unwrap();
        fs::remove_dir_all(&d).unwrap();
    }
}
