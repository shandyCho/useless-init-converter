//! cgroup BPF settings: DevicePolicy=/DeviceAllow= (a BPF_PROG_TYPE_CGROUP_DEVICE
//! program) and IPAddressAllow=/IPAddressDeny= (BPF_PROG_TYPE_CGROUP_SKB on
//! ingress and egress). As in systemd's bpf-devices.c and bpf-firewall.c the
//! programs are assembled by hand, without libbpf. Unlike bpf-firewall.c the
//! address lists are compiled into the program instead of LPM-trie maps:
//! units list a handful of prefixes. The runner attaches the programs to the
//! unit's cgroup (BPF_F_ALLOW_MULTI) before anything runs there; they stay
//! attached until the next start replaces them. Programs carry systemd's
//! names (sd_devices, sd_fw_ingress, sd_fw_egress), which is also how a
//! start finds the previous start's programs to detach.

use std::ffi::CString;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

use crate::loader::Unit;

mod asm;
mod device;
mod firewall;
mod kernel;

pub use asm::*;
pub use device::*;
pub use firewall::*;
pub use kernel::*;

/// Replace the unit's programs on its cgroup with the ones its settings ask
/// for (none: just detach the previous start's). Returns messages to log;
/// like systemd, a program that cannot be attached does not fail the start.
/// An error: a list this can't make a program of, which systemd could.
pub fn apply(unit: &Unit, cgroup: &Path) -> Result<Vec<String>, String> {
    let sec = unit.type_section();
    let mut msgs = Vec::new();
    let devices = device_rules(unit, &sec, &mut msgs)
        .map(|r| device_program(&r))
        .transpose()
        .map_err(|e| format!("DeviceAllow=: {e}"))?;
    let allow = parse_prefixes(
        &unit.get_words(&sec, "IPAddressAllow"),
        "IPAddressAllow",
        &mut msgs,
    );
    let deny = parse_prefixes(
        &unit.get_words(&sec, "IPAddressDeny"),
        "IPAddressDeny",
        &mut msgs,
    );
    // Without a deny list nothing is dropped.
    let firewall = |ingress| {
        (!deny.is_empty())
            .then(|| firewall_program(&allow, &deny, ingress))
            .transpose()
            .map_err(|e| format!("IPAddressDeny=: {e}"))
    };
    let progs = [
        (
            "DevicePolicy=",
            PROG_TYPE_CGROUP_DEVICE,
            ATTACH_DEVICE,
            "sd_devices",
            devices,
        ),
        (
            "IPAddressDeny=",
            PROG_TYPE_CGROUP_SKB,
            ATTACH_INET_INGRESS,
            "sd_fw_ingress",
            firewall(true)?,
        ),
        (
            "IPAddressDeny=",
            PROG_TYPE_CGROUP_SKB,
            ATTACH_INET_EGRESS,
            "sd_fw_egress",
            firewall(false)?,
        ),
    ];
    let cg = match open_cgroup(cgroup) {
        Ok(fd) => fd,
        Err(e) => {
            if progs.iter().any(|p| p.4.is_some()) {
                msgs.push(format!("{}: {e}", cgroup.display()));
            }
            return Ok(msgs);
        }
    };
    for (setting, prog_type, attach_type, name, insns) in progs {
        let res = detach_named(&cg, attach_type, name);
        let Some(insns) = insns else { continue };
        let res = res
            .map_err(|e| format!("query {name}: {e}"))
            .and_then(|_| load(prog_type, attach_type, name, &insns))
            .and_then(|prog| {
                attach(&cg, &prog, attach_type).map_err(|e| format!("attach {name}: {e}"))
            });
        if let Err(e) = res {
            msgs.push(format!("{setting} not enforced: {e}"));
        }
    }
    Ok(msgs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_unit;
    use std::ffi::CStr;

    /// Runs the subset of eBPF these programs use. Pointers are tagged: the
    /// context lives at CTX, the stack below STACK.
    fn run(insns: &[Insn], ctx: &[u8], packet: &[u8]) -> u64 {
        const CTX: u64 = 0x1000_0000;
        const STACK: u64 = 0x2000_0000;
        let mut stack = [0u8; 512];
        let mut r = [0u64; 11];
        r[1] = CTX;
        r[10] = STACK;
        let mut pc = 0usize;
        let read32 = |stack: &[u8; 512], addr: u64| -> u32 {
            let b: [u8; 4] = if (CTX..CTX + ctx.len() as u64).contains(&addr) {
                let o = (addr - CTX) as usize;
                ctx[o..o + 4].try_into().unwrap()
            } else {
                let o = 512 - (STACK - addr) as usize;
                stack[o..o + 4].try_into().unwrap()
            };
            u32::from_ne_bytes(b)
        };
        for _ in 0..10_000 {
            let i = insns[pc];
            let (d, s) = (i.dst as usize, i.src as usize);
            let imm = i.imm as i64 as u64;
            let jump = |cond: bool| {
                if cond {
                    pc + 1 + i.off as usize
                } else {
                    pc + 1
                }
            };
            pc = match i.code {
                LDX_MEM_W => {
                    r[d] = read32(&stack, r[s].wrapping_add(i.off as i64 as u64)) as u64;
                    pc + 1
                }
                ALU64_MOV_X => {
                    r[d] = r[s];
                    pc + 1
                }
                ALU64_MOV_K => {
                    r[d] = imm;
                    pc + 1
                }
                ALU64_ADD_K => {
                    r[d] = r[d].wrapping_add(imm);
                    pc + 1
                }
                ALU_MOV_X => {
                    r[d] = r[s] as u32 as u64;
                    pc + 1
                }
                ALU_AND_K => {
                    r[d] = (r[d] as u32 & i.imm as u32) as u64;
                    pc + 1
                }
                ALU_RSH_K => {
                    r[d] = ((r[d] as u32) >> i.imm) as u64;
                    pc + 1
                }
                JMP_JA => jump(true),
                JMP_JEQ_K => jump(r[d] == imm),
                JMP_JNE_K => jump(r[d] != imm),
                JMP32_JNE_K => jump(r[d] as u32 != i.imm as u32),
                JMP_CALL => {
                    assert_eq!(i.imm, FUNC_SKB_LOAD_BYTES);
                    assert_eq!(r[1], CTX);
                    let (off, len) = (r[2] as usize, r[4] as usize);
                    let o = 512 - (STACK - r[3]) as usize;
                    r[0] = match packet.get(off..off + len) {
                        Some(b) => {
                            stack[o..o + len].copy_from_slice(b);
                            0
                        }
                        None => (-14i64) as u64,
                    };
                    pc + 1
                }
                JMP_EXIT => return r[0],
                c => panic!("opcode {c:#x}"),
            };
        }
        panic!("no exit");
    }

    /// The verifier refuses unreachable instructions and jumps out of range;
    /// the interpreter only follows the paths a test takes.
    fn assert_reachable(insns: &[Insn]) {
        let mut seen = vec![false; insns.len()];
        let mut todo = vec![0usize];
        while let Some(pc) = todo.pop() {
            assert!(pc < insns.len(), "jump out of range");
            if std::mem::replace(&mut seen[pc], true) {
                continue;
            }
            let i = insns[pc];
            let target = (pc as isize + 1 + i.off as isize) as usize;
            match i.code {
                JMP_EXIT => {}
                JMP_JA => todo.push(target),
                JMP_CALL => todo.push(pc + 1),
                c if c & 0x07 == 0x05 || c & 0x07 == 0x06 => todo.extend([pc + 1, target]),
                _ => todo.push(pc + 1),
            }
        }
        let dead: Vec<usize> = (0..insns.len()).filter(|&i| !seen[i]).collect();
        assert!(dead.is_empty(), "unreachable insns {dead:?}");
    }

    #[test]
    fn programs_have_no_dead_code() {
        let mut msgs = Vec::new();
        let lists = [
            "",
            "any",
            "localhost",
            "192.0.2.0/24 2001:db8::/32",
            "10.0.0.0/8 ::/0",
            "0.0.0.0/0",
        ];
        for allow in lists {
            for deny in lists.iter().filter(|d| !d.is_empty()) {
                let allow = parse_prefixes(&words(allow), "IPAddressAllow", &mut msgs);
                let deny = parse_prefixes(&words(deny), "IPAddressDeny", &mut msgs);
                for ingress in [true, false] {
                    assert_reachable(&firewall_program(&allow, &deny, ingress).unwrap());
                }
            }
        }
        assert!(msgs.is_empty(), "{msgs:?}");
        let rule = DevRule {
            ty: DEV_CHAR,
            major: Some(1),
            minor: None,
            access: ACC_READ,
        };
        assert_reachable(&device_program(&[]).unwrap());
        assert_reachable(
            &device_program(&[
                rule,
                DevRule {
                    minor: Some(3),
                    access: ACC_ALL,
                    ..rule
                },
            ])
            .unwrap(),
        );
    }

    /// A jump over more than an i16 holds is an error, not one to elsewhere.
    #[test]
    fn a_list_too_long_for_one_program() {
        let list = |n: u32| -> Vec<Prefix> {
            (0..n)
                .map(|i| Prefix::V4((i << 8).to_be_bytes(), 24))
                .collect()
        };
        let p = firewall_program(&[], &list(8000), true).unwrap();
        assert!(p.iter().all(|i| i.off >= -16));
        assert!(firewall_program(&[], &list(9000), true).is_err());
        assert!(firewall_program(&list(40000), &list(1), false).is_err());
    }

    fn dev_ctx(ty: u32, access: u32, major: u32, minor: u32) -> Vec<u8> {
        [(access << 16) | ty, major, minor]
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect()
    }

    #[test]
    fn device_program_allows_listed() {
        let rules = [
            DevRule {
                ty: DEV_CHAR,
                major: Some(1),
                minor: Some(3),
                access: ACC_READ | ACC_WRITE,
            },
            DevRule {
                ty: DEV_CHAR,
                major: Some(136),
                minor: None,
                access: ACC_ALL,
            },
        ];
        let p = device_program(&rules).unwrap();
        let check = |ty, acc, maj, min| run(&p, &dev_ctx(ty, acc, maj, min), &[]);
        assert_eq!(check(DEV_CHAR, ACC_READ, 1, 3), 1);
        assert_eq!(check(DEV_CHAR, ACC_READ | ACC_WRITE, 1, 3), 1);
        assert_eq!(check(DEV_CHAR, ACC_MKNOD, 1, 3), 0);
        assert_eq!(check(DEV_CHAR, ACC_READ, 1, 5), 0);
        assert_eq!(check(DEV_BLOCK, ACC_READ, 1, 3), 0);
        assert_eq!(check(DEV_CHAR, ACC_ALL, 136, 7), 1);
        assert_eq!(check(DEV_CHAR, ACC_READ, 137, 7), 0);
        // Empty list (DevicePolicy=strict alone): deny everything.
        assert_eq!(
            run(
                &device_program(&[]).unwrap(),
                &dev_ctx(DEV_CHAR, ACC_READ, 1, 3),
                &[]
            ),
            0
        );
    }

    fn skb(proto: u16) -> Vec<u8> {
        let mut c = vec![0u8; 64];
        c[16..20].copy_from_slice(&(proto.to_be() as u32).to_ne_bytes());
        c
    }

    fn ipv4(src: [u8; 4], dst: [u8; 4]) -> Vec<u8> {
        let mut p = vec![0u8; 20];
        p[0] = 0x45;
        p[12..16].copy_from_slice(&src);
        p[16..20].copy_from_slice(&dst);
        p
    }

    fn ipv6(src: &str, dst: &str) -> Vec<u8> {
        let mut p = vec![0u8; 40];
        p[0] = 0x60;
        p[8..24].copy_from_slice(&src.parse::<Ipv6Addr>().unwrap().octets());
        p[24..40].copy_from_slice(&dst.parse::<Ipv6Addr>().unwrap().octets());
        p
    }

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn firewall_deny_any_allow_localhost() {
        let mut msgs = Vec::new();
        let allow = parse_prefixes(
            &words("localhost 10.0.0.0/8 fe80::/64"),
            "IPAddressAllow",
            &mut msgs,
        );
        let deny = parse_prefixes(&words("any"), "IPAddressDeny", &mut msgs);
        assert!(msgs.is_empty(), "{msgs:?}");
        let egress = firewall_program(&allow, &deny, false).unwrap();
        let ingress = firewall_program(&allow, &deny, true).unwrap();
        let v4 = skb(0x0800);
        let v6 = skb(0x86dd);
        let far = [192, 0, 2, 1];
        let lo = [127, 0, 0, 1];
        assert_eq!(run(&egress, &v4, &ipv4(far, lo)), 1);
        assert_eq!(run(&egress, &v4, &ipv4(lo, far)), 0);
        assert_eq!(run(&egress, &v4, &ipv4(far, [10, 200, 3, 4])), 1);
        assert_eq!(run(&egress, &v4, &ipv4(far, [11, 0, 0, 1])), 0);
        assert_eq!(run(&ingress, &v4, &ipv4(lo, far)), 1);
        assert_eq!(run(&ingress, &v4, &ipv4(far, lo)), 0);
        assert_eq!(run(&egress, &v6, &ipv6("2001:db8::1", "::1")), 1);
        assert_eq!(run(&egress, &v6, &ipv6("::1", "2001:db8::1")), 0);
        assert_eq!(run(&egress, &v6, &ipv6("::1", "fe80::1234:5678")), 1);
        assert_eq!(run(&egress, &v6, &ipv6("::1", "fe80:0:0:1::1")), 0);
        assert_eq!(run(&ingress, &v6, &ipv6("::1", "2001:db8::1")), 1);
        // Not IP (ARP), and a truncated packet: pass.
        assert_eq!(run(&egress, &skb(0x0806), &[]), 1);
        assert_eq!(run(&egress, &v4, &[0x45; 10]), 1);
    }

    #[test]
    fn firewall_deny_one_family() {
        let mut msgs = Vec::new();
        let deny = parse_prefixes(&words("192.0.2.0/24"), "IPAddressDeny", &mut msgs);
        let p = firewall_program(&[], &deny, false).unwrap();
        assert_eq!(
            run(&p, &skb(0x0800), &ipv4([1, 1, 1, 1], [192, 0, 2, 77])),
            0
        );
        assert_eq!(
            run(&p, &skb(0x0800), &ipv4([1, 1, 1, 1], [192, 0, 3, 77])),
            1
        );
        assert_eq!(run(&p, &skb(0x86dd), &ipv6("::1", "2001:db8::1")), 1);
    }

    #[test]
    fn prefixes() {
        let mut msgs = Vec::new();
        let p = parse_prefixes(
            &words("10.1.2.3/8 ::1 any bogus 1.2.3.4/33 1.2.3.4/"),
            "IPAddressDeny",
            &mut msgs,
        );
        assert_eq!(
            p,
            [
                Prefix::V4([10, 0, 0, 0], 8),
                Prefix::V6("::1".parse::<Ipv6Addr>().unwrap().octets(), 128),
                Prefix::V4([0; 4], 0),
                Prefix::V6([0; 16], 0),
            ]
        );
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        assert_eq!(mask_bytes::<4>(12), [0xff, 0xf0, 0, 0]);
    }

    const PROC_DEVICES: &str = "Character devices:\n  1 mem\n  4 /dev/vc/0\n  4 tty\n  4 ttyS\n136 pts\n180 usb\n189 usb_device\n\nBlock devices:\n  7 loop\n259 blkext\n";

    #[test]
    fn device_classes() {
        let r = class_rules(DEV_CHAR, "usb*", ACC_READ, PROC_DEVICES);
        assert_eq!(
            r.iter().map(|r| r.major.unwrap()).collect::<Vec<_>>(),
            [180, 189]
        );
        let r = class_rules(DEV_CHAR, "tty*", ACC_READ, PROC_DEVICES);
        assert_eq!(r.len(), 1);
        assert!(class_rules(DEV_CHAR, "loop", ACC_READ, PROC_DEVICES).is_empty());
        assert_eq!(
            class_rules(DEV_BLOCK, "loop", ACC_READ, PROC_DEVICES)[0].major,
            Some(7)
        );
        assert_eq!(
            class_rules(DEV_BLOCK, "*", ACC_READ, PROC_DEVICES)[0].major,
            None
        );
        assert_eq!(parse_access("rw"), Some(ACC_READ | ACC_WRITE));
        assert_eq!(parse_access("rx"), None);
    }

    #[test]
    fn device_policies() {
        let mut msgs = Vec::new();
        assert!(device_rules(
            &test_unit("[Service]\nExecStart=/bin/true\n"),
            "Service",
            &mut msgs
        )
        .is_none());
        // polkit.service: strict, /dev/null only.
        let u = test_unit(
            "[Service]\nDeviceAllow=/dev/null rw\nDevicePolicy=strict\nPrivateDevices=yes\n",
        );
        let r = device_rules(&u, "Service", &mut msgs).unwrap();
        assert_eq!(
            r,
            [DevRule {
                ty: DEV_CHAR,
                major: Some(1),
                minor: Some(3),
                access: ACC_READ | ACC_WRITE
            }]
        );
        // PrivateDevices= alone: closed, so the pseudo devices.
        let u = test_unit("[Service]\nPrivateDevices=yes\n");
        let r = device_rules(&u, "Service", &mut msgs).unwrap();
        assert!(r.contains(&DevRule {
            ty: DEV_CHAR,
            major: Some(1),
            minor: Some(9),
            access: ACC_ALL
        }));
        // auto with a list: closed plus the list; an empty assignment resets.
        let u = test_unit("[Service]\nDeviceAllow=/dev/zero r\nDeviceAllow=\nDeviceAllow=/dev/does-not-exist rw\n");
        let r = device_rules(&u, "Service", &mut msgs).unwrap();
        assert!(!r.contains(&DevRule {
            ty: DEV_CHAR,
            major: Some(1),
            minor: Some(5),
            access: ACC_READ
        }));
        assert!(r.contains(&DevRule {
            ty: DEV_CHAR,
            major: Some(1),
            minor: Some(5),
            access: ACC_ALL
        }));
        assert!(msgs.is_empty(), "{msgs:?}");
        let u = test_unit("[Service]\nDeviceAllow=/dev/null rx\nDeviceAllow=sda rw\n");
        device_rules(&u, "Service", &mut msgs);
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        // A misspelt policy: the word is ignored, the rest is not.
        for rest in ["DeviceAllow=/dev/null rw\n", "PrivateDevices=yes\n", ""] {
            let mut rules = |policy: &str| {
                let text = format!("[Service]\nExecStart=/bin/true\n{policy}{rest}");
                msgs.clear();
                (
                    device_rules(&test_unit(&text), "Service", &mut msgs),
                    msgs.len(),
                )
            };
            let (without, _) = rules("");
            assert_eq!(without.is_none(), rest.is_empty());
            assert_eq!(rules("DevicePolicy=close\n"), (without, 1), "{rest}");
        }
    }

    /// Loads and attaches the programs to a scratch cgroup and checks them
    /// from a child inside it. Needs root and cgroup2:
    ///   tests/bpf-root.sh
    #[test]
    #[ignore]
    fn kernel_enforces() {
        let dir = Path::new(crate::cgroup::CGROUP_ROOT)
            .join(format!("uinitconverter-bpf-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        // Removed even when an assert fails (a cgroup with programs attached
        // can be removed once empty; the child is reaped before this runs).
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir(&self.0);
            }
        }
        let _scratch = Scratch(dir.clone());
        let unit = test_unit("[Service]\nDevicePolicy=strict\nDeviceAllow=/dev/null rw\nIPAddressDeny=any\nIPAddressAllow=localhost\n");
        // Twice: the second start must replace, not add to, the first's.
        assert_eq!(apply(&unit, &dir).unwrap(), Vec::<String>::new());
        assert_eq!(apply(&unit, &dir).unwrap(), Vec::<String>::new());
        let cg = open_cgroup(&dir).unwrap();
        for t in [ATTACH_DEVICE, ATTACH_INET_INGRESS, ATTACH_INET_EGRESS] {
            let mut ids = [0u32; 8];
            let mut a = Attr::new();
            a.set_u32(0, cg.as_raw_fd() as u32);
            a.set_u32(4, t);
            a.set_u64(16, ids.as_mut_ptr() as u64);
            a.set_u32(24, ids.len() as u32);
            sys_bpf(BPF_PROG_QUERY, &mut a).unwrap();
            assert_eq!(a.get_u32(24), 1, "attach type {t}");
        }

        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let _ = fs::write(dir.join("cgroup.procs"), "0");
            // 0 on success, else the errno.
            let errno = || io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            let open = |p: &CStr| {
                if unsafe { libc::open(p.as_ptr(), libc::O_RDONLY) } >= 0 {
                    0
                } else {
                    errno()
                }
            };
            let send = |addr: [u8; 4]| unsafe {
                let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
                let mut sa: libc::sockaddr_in = std::mem::zeroed();
                sa.sin_family = libc::AF_INET as libc::sa_family_t;
                sa.sin_port = 9u16.to_be();
                sa.sin_addr.s_addr = u32::from_ne_bytes(addr);
                let sp = &sa as *const libc::sockaddr_in as *const libc::sockaddr;
                let r = libc::sendto(
                    s,
                    b"x".as_ptr() as *const libc::c_void,
                    1,
                    0,
                    sp,
                    std::mem::size_of_val(&sa) as u32,
                );
                if r == 1 {
                    0
                } else {
                    errno()
                }
            };
            let bits = [
                open(c"/dev/null") == 0,
                open(c"/dev/zero") == libc::EPERM,
                send([127, 0, 0, 1]) == 0,
                send([192, 0, 2, 1]) == libc::EPERM,
            ];
            let code = bits
                .iter()
                .enumerate()
                .fold(0, |c, (i, ok)| if *ok { c } else { c | 1 << i });
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status));
        assert_eq!(
            libc::WEXITSTATUS(status),
            0,
            "failed checks (bits: null, zero, localhost, far)"
        );
    }
}
