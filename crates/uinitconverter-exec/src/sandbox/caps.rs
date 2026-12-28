//! Capabilities: CapabilityBoundingSet=, AmbientCapabilities= and
//! NoNewPrivileges= (also where another setting implies it).

use super::*;

const CAP_NAMES: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "DAC_READ_SEARCH",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
    "SETPCAP",
    "LINUX_IMMUTABLE",
    "NET_BIND_SERVICE",
    "NET_BROADCAST",
    "NET_ADMIN",
    "NET_RAW",
    "IPC_LOCK",
    "IPC_OWNER",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_CHROOT",
    "SYS_PTRACE",
    "SYS_PACCT",
    "SYS_ADMIN",
    "SYS_BOOT",
    "SYS_NICE",
    "SYS_RESOURCE",
    "SYS_TIME",
    "SYS_TTY_CONFIG",
    "MKNOD",
    "LEASE",
    "AUDIT_WRITE",
    "AUDIT_CONTROL",
    "SETFCAP",
    "MAC_OVERRIDE",
    "MAC_ADMIN",
    "SYSLOG",
    "WAKE_ALARM",
    "BLOCK_SUSPEND",
    "AUDIT_READ",
    "PERFMON",
    "BPF",
    "CHECKPOINT_RESTORE",
];

pub fn last_cap() -> u32 {
    fs::read_to_string("/proc/sys/kernel/cap_last_cap")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(40)
}

fn cap_number(name: &str) -> Option<u32> {
    // As systemd: in any case, or as a number.
    let n = name.trim().to_ascii_uppercase();
    if let Ok(c) = n.parse() {
        return (c <= last_cap().min(63)).then_some(c);
    }
    let n = n.strip_prefix("CAP_").unwrap_or(&n);
    CAP_NAMES.iter().position(|c| *c == n).map(|p| p as u32)
}

/// Parse a capability-set setting; None if never set.
pub fn parse_capset(unit: &Unit, key: &str) -> Option<u64> {
    let values = unit.get_all("Service", key);
    if values.is_empty() {
        return None;
    }
    let all: u64 = if last_cap() >= 63 {
        u64::MAX
    } else {
        (1u64 << (last_cap() + 1)) - 1
    };
    let mut set: Option<u64> = None;
    for v in values {
        let (invert, list) = match v.strip_prefix('~') {
            Some(r) => (true, r),
            None => (false, v.as_str()),
        };
        let mut bits = 0u64;
        for w in list.split_whitespace() {
            if let Some(c) = cap_number(w) {
                bits |= 1 << c;
            }
        }
        set = Some(if invert {
            set.unwrap_or(all) & !bits
        } else {
            set.unwrap_or(0) | bits
        });
    }
    set
}

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// CapabilityBoundingSet= minus what the sandboxing settings imply, as
/// systemd's unit_patch_contexts(). None: leave the bounding set alone.
pub fn bounding_set(unit: &Unit) -> Option<u64> {
    let on = |key: &str| unit.get_bool("Service", key, false);
    let mut drop = 0u64;
    let cap = |n: &str| 1u64 << cap_number(n).unwrap_or(63);
    if on("PrivateDevices") {
        drop |= cap("MKNOD") | cap("SYS_RAWIO");
    }
    if on("ProtectKernelModules") {
        drop |= cap("SYS_MODULE");
    }
    if on("ProtectKernelLogs") {
        drop |= cap("SYSLOG");
    }
    if on("ProtectClock") {
        drop |= cap("SYS_TIME") | cap("WAKE_ALARM");
    }
    let set = parse_capset(unit, "CapabilityBoundingSet").or_else(|| {
        // A lone `CapabilityBoundingSet=` is not "never set": systemd.exec(5)
        // resets the bounding set to the empty set (upower, systemd-localed).
        unit.file
            .keys_in("Service")
            .contains(&"CapabilityBoundingSet")
            .then_some(0)
    });
    if drop == 0 {
        return set;
    }
    let all: u64 = if last_cap() >= 63 {
        u64::MAX
    } else {
        (1u64 << (last_cap() + 1)) - 1
    };
    Some(set.unwrap_or(all) & !drop)
}

/// NoNewPrivileges= as systemd's context_has_no_new_privileges(): set, or
/// implied by a sandboxing setting for a service without CAP_SYS_ADMIN.
/// systemd asks the effective set of the child, which the bounding set does
/// not change before exec: a root service keeps it even when its
/// CapabilityBoundingSet= leaves it out (chronyd, NetworkManager), and a
/// User= service has it only as an ambient capability. Setting no_new_privs
/// for those would also block their SELinux domain transition.
pub fn no_new_privileges(unit: &Unit, runs_as_root: bool) -> bool {
    if unit.get_bool("Service", "NoNewPrivileges", false) {
        return true;
    }
    let sys_admin = 1u64 << cap_number("SYS_ADMIN").unwrap_or(21);
    let ambient = parse_capset(unit, "AmbientCapabilities").unwrap_or(0)
        & bounding_set(unit).unwrap_or(u64::MAX);
    let has_sys_admin = runs_as_root || ambient & sys_admin != 0;
    if has_sys_admin {
        return false;
    }
    let on = |key: &str| unit.get_bool("Service", key, false);
    [
        "LockPersonality",
        "MemoryDenyWriteExecute",
        "PrivateDevices",
        "ProtectClock",
        "ProtectKernelTunables",
        "ProtectKernelModules",
        "ProtectKernelLogs",
        "RestrictRealtime",
        "RestrictSUIDSGID",
    ]
    .iter()
    .any(|k| on(k))
        || protect_hostname(unit) == ProtectHostname::Yes
        || !unit.get_all("Service", "SystemCallFilter").is_empty()
        || !unit
            .get_all("Service", "SystemCallArchitectures")
            .is_empty()
        || !unit
            .get_all("Service", "RestrictAddressFamilies")
            .is_empty()
        || crate::seccomp::parse_namespaces(&unit.get_all("Service", "RestrictNamespaces"))
            .is_some()
}

pub fn drop_bounding_set(keep: u64) -> Result<(), String> {
    for c in 0..=last_cap() {
        if keep & (1 << c) == 0
            && unsafe { libc::prctl(libc::PR_CAPBSET_DROP, c as libc::c_ulong, 0, 0, 0) } < 0
        {
            return Err(format!("PR_CAPBSET_DROP {c}: {}", errno()));
        }
    }
    Ok(())
}

/// After setuid(): set permitted/effective/inheritable to `caps` and raise them as ambient.
pub fn raise_ambient(caps: u64) -> Result<(), String> {
    let hdr = CapHeader {
        version: 0x2008_0522,
        pid: 0,
    };
    let lo = caps as u32;
    let hi = (caps >> 32) as u32;
    let data = [
        CapData {
            effective: lo,
            permitted: lo,
            inheritable: lo,
        },
        CapData {
            effective: hi,
            permitted: hi,
            inheritable: hi,
        },
    ];
    if unsafe { libc::syscall(libc::SYS_capset, &hdr as *const CapHeader, data.as_ptr()) } < 0 {
        return Err(format!("capset: {}", errno()));
    }
    for c in 0..=last_cap() {
        if caps & (1 << c) != 0
            && unsafe {
                libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
                    c as libc::c_ulong,
                    0,
                    0,
                )
            } < 0
        {
            return Err(format!("PR_CAP_AMBIENT_RAISE {c}: {}", errno()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implied_no_new_privileges() {
        // chronyd: root, SYS_ADMIN left out of the bounding set, seccomp, and
        // an explicit NoNewPrivileges=no after =yes.
        let chronyd = test_unit(
            "[Service]\nCapabilityBoundingSet=~CAP_SYS_ADMIN CAP_MKNOD\nNoNewPrivileges=yes\n\
             SystemCallFilter=~@mount\nRestrictAddressFamilies=AF_INET\nNoNewPrivileges=no\n",
        );
        assert!(!no_new_privileges(&chronyd, true));
        // NetworkManager: an allow list without SYS_ADMIN.
        let nm = test_unit(
            "[Service]\nCapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW\nRestrictRealtime=true\n",
        );
        assert!(!no_new_privileges(&nm, true));
        // Not root: implied, unless SYS_ADMIN stays as an ambient capability.
        assert!(no_new_privileges(&nm, false));
        let amb =
            test_unit("[Service]\nAmbientCapabilities=CAP_SYS_ADMIN\nRestrictRealtime=true\n");
        assert!(!no_new_privileges(&amb, false));
        let amb_dropped = test_unit(
            "[Service]\nAmbientCapabilities=CAP_SYS_ADMIN\nCapabilityBoundingSet=CAP_NET_RAW\nRestrictRealtime=true\n",
        );
        assert!(no_new_privileges(&amb_dropped, false));
        // No sandboxing setting: never implied; explicit =yes always wins.
        assert!(!no_new_privileges(&test_unit("[Service]\nUser=x\n"), false));
        assert!(no_new_privileges(
            &test_unit("[Service]\nNoNewPrivileges=yes\n"),
            true
        ));
    }

    #[test]
    fn empty_bounding_set() {
        // `CapabilityBoundingSet=` alone empties the set (upower, localed).
        assert_eq!(
            bounding_set(&test_unit("[Service]\nCapabilityBoundingSet=\n")),
            Some(0)
        );
        assert_eq!(
            bounding_set(&test_unit(
                "[Service]\nCapabilityBoundingSet=\nProtectKernelModules=yes\n"
            )),
            Some(0)
        );
        // Later assignments add to the reset set; never set leaves it alone.
        let net = 1u64 << cap_number("NET_ADMIN").unwrap();
        let reset = "[Service]\nCapabilityBoundingSet=CAP_SYS_ADMIN\nCapabilityBoundingSet=\nCapabilityBoundingSet=CAP_NET_ADMIN\n";
        assert_eq!(bounding_set(&test_unit(reset)), Some(net));
        assert_eq!(bounding_set(&test_unit("[Service]\nUser=x\n")), None);
    }

    /// systemd takes a name in any case, and a number.
    #[test]
    fn capability_names() {
        for n in ["CAP_NET_ADMIN", "cap_net_admin", "Cap_Net_Admin", "12"] {
            assert_eq!(cap_number(n), Some(12), "{n}");
            let u = test_unit(&format!("[Service]\nCapabilityBoundingSet=~{n}\n"));
            assert_eq!(bounding_set(&u).unwrap() & 1 << 12, 0, "{n}");
        }
        for n in ["CAP_NONE", "64", "-1", ""] {
            assert_eq!(cap_number(n), None, "{n}");
        }
    }
}
