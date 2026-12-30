//! DevicePolicy= / DeviceAllow=: the rules and their program.

use super::*;

pub const DEV_BLOCK: u32 = 1;
pub const DEV_CHAR: u32 = 2;
pub const ACC_MKNOD: u32 = 1;
pub const ACC_READ: u32 = 2;
pub const ACC_WRITE: u32 = 4;
pub(super) const ACC_ALL: u32 = ACC_MKNOD | ACC_READ | ACC_WRITE;

/// One allowed device: a type, and a major/minor unless any matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevRule {
    pub ty: u32,
    pub major: Option<u32>,
    pub minor: Option<u32>,
    pub access: u32,
}

/// What DevicePolicy=closed (and auto with a DeviceAllow= list) adds, as
/// systemd's cgroup_apply_devices().
const AUTO_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
    "/dev/ptmx",
    "/run/systemd/inaccessible/chr",
    "/run/systemd/inaccessible/blk",
];

pub(super) fn parse_access(s: &str) -> Option<u32> {
    let mut acc = 0;
    for c in s.chars() {
        acc |= match c {
            'r' => ACC_READ,
            'w' => ACC_WRITE,
            'm' => ACC_MKNOD,
            _ => return None,
        };
    }
    (acc != 0).then_some(acc)
}

fn node_rule(path: &str, access: u32) -> io::Result<DevRule> {
    let md = fs::metadata(path)?;
    let ty = if md.file_type().is_char_device() {
        DEV_CHAR
    } else if md.file_type().is_block_device() {
        DEV_BLOCK
    } else {
        return Err(io::Error::other("not a device node"));
    };
    let rdev = md.rdev();
    Ok(DevRule {
        ty,
        major: Some(libc::major(rdev)),
        minor: Some(libc::minor(rdev)),
        access,
    })
}

/// "char-NAME"/"block-NAME": every major whose /proc/devices name matches the
/// glob NAME; "*" is the whole type.
pub fn class_rules(ty: u32, name: &str, access: u32, proc_devices: &str) -> Vec<DevRule> {
    if name == "*" {
        return vec![DevRule {
            ty,
            major: None,
            minor: None,
            access,
        }];
    }
    let header = if ty == DEV_CHAR {
        "Character devices:"
    } else {
        "Block devices:"
    };
    let Ok(pattern) = CString::new(name) else {
        return Vec::new();
    };
    let mut out: Vec<DevRule> = Vec::new();
    let mut in_section = false;
    for line in proc_devices.lines() {
        let line = line.trim();
        if line.ends_with(':') {
            in_section = line == header;
            continue;
        }
        let Some((major, dev)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let (Ok(major), Ok(dev)) = (major.parse::<u32>(), CString::new(dev.trim())) else {
            continue;
        };
        if in_section && unsafe { libc::fnmatch(pattern.as_ptr(), dev.as_ptr(), 0) } == 0 {
            let r = DevRule {
                ty,
                major: Some(major),
                minor: None,
                access,
            };
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

/// The allow list for DevicePolicy=/DeviceAllow= (everything else is denied),
/// or None when no program is needed: policy auto without DeviceAllow=.
/// PrivateDevices= turns auto into closed, as in systemd.
pub fn device_rules(unit: &Unit, sec: &str, msgs: &mut Vec<String>) -> Option<Vec<DevRule>> {
    let allow = unit.get_all(sec, "DeviceAllow");
    let mut policy = unit
        .get(sec, "DevicePolicy")
        .unwrap_or_else(|| "auto".into());
    // As systemd: only the word is ignored, not DeviceAllow= and
    // PrivateDevices= with it.
    if !matches!(policy.as_str(), "auto" | "closed" | "strict") {
        msgs.push(format!("DevicePolicy={policy} unknown, taken as auto"));
        policy = "auto".into();
    }
    if policy == "auto" && sec == "Service" && unit.get_bool("Service", "PrivateDevices", false) {
        policy = "closed".into();
    }
    if policy == "auto" && allow.is_empty() {
        return None;
    }
    let proc_devices = fs::read_to_string("/proc/devices").unwrap_or_default();
    let mut rules = Vec::new();
    if policy != "strict" {
        rules.extend(
            AUTO_DEVICES
                .iter()
                .filter_map(|p| node_rule(p, ACC_ALL).ok()),
        );
        rules.extend(class_rules(
            DEV_CHAR,
            "pts",
            ACC_READ | ACC_WRITE,
            &proc_devices,
        ));
    }
    for entry in allow {
        let mut words = entry.split_whitespace();
        let Some(spec) = words.next() else { continue };
        let access = match words.next() {
            None => ACC_ALL,
            Some(a) => match parse_access(a) {
                Some(acc) => acc,
                None => {
                    msgs.push(format!("DeviceAllow={entry}: bad access \"{a}\", ignored"));
                    continue;
                }
            },
        };
        if spec.starts_with("/dev/") || spec.starts_with("/run/systemd/inaccessible/") {
            match node_rule(spec, access) {
                Ok(r) => rules.push(r),
                // Units list devices that may not exist here (/dev/kvm).
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => msgs.push(format!("DeviceAllow={spec}: {e}, ignored")),
            }
        } else if let Some(name) = spec.strip_prefix("char-") {
            rules.extend(class_rules(DEV_CHAR, name, access, &proc_devices));
        } else if let Some(name) = spec.strip_prefix("block-") {
            rules.extend(class_rules(DEV_BLOCK, name, access, &proc_devices));
        } else {
            msgs.push(format!(
                "DeviceAllow={spec}: not a /dev path or char-/block- class, ignored"
            ));
        }
    }
    Some(rules)
}

/// Allow what matches a rule, deny the rest. The context is struct
/// bpf_cgroup_dev_ctx { u32 access_type (access << 16 | type); u32 major; u32 minor; }.
pub fn device_program(rules: &[DevRule]) -> Result<Vec<Insn>, String> {
    let mut a = Asm::default();
    a.op(LDX_MEM_W, 2, 1, 0, 0);
    a.op(ALU_AND_K, 2, 0, 0, 0xffff); // r2 = type
    a.op(LDX_MEM_W, 3, 1, 0, 0);
    a.op(ALU_RSH_K, 3, 0, 0, 16); // r3 = requested access
    a.op(LDX_MEM_W, 4, 1, 4, 0); // r4 = major
    a.op(LDX_MEM_W, 5, 1, 8, 0); // r5 = minor
    for r in rules {
        let next = a.label();
        if r.access != ACC_ALL {
            // Requested access must be a subset of the allowed one.
            a.op(ALU_MOV_X, 1, 3, 0, 0);
            a.op(ALU_AND_K, 1, 0, 0, (!r.access & ACC_ALL) as i32);
            a.jump(JMP_JNE_K, 1, 0, next);
        }
        a.jump(JMP_JNE_K, 2, r.ty as i32, next);
        if let Some(m) = r.major {
            a.jump(JMP_JNE_K, 4, m as i32, next);
        }
        if let Some(m) = r.minor {
            a.jump(JMP_JNE_K, 5, m as i32, next);
        }
        a.ret(1);
        a.bind(next);
    }
    a.ret(0);
    a.finish()
}
