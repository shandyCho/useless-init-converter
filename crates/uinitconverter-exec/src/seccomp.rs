//! SystemCallFilter=, SystemCallErrorNumber= and SystemCallArchitectures=.
//! The filter is built like systemd builds it, with systemd's own syscall
//! groups (syscall-groups.txt) and libseccomp, loaded at run time so that
//! uinitconverter has no build or install dependency on it.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};

use crate::loader::Unit;

mod libseccomp;
mod restrictions;

pub use libseccomp::preload;
use libseccomp::*;
pub use restrictions::*;

const GROUPS: &str = include_str!("syscall-groups.txt");

/// What a matching (or, for an allow list, non-matching) syscall gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Kill,
    Errno(i32),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Filter {
    /// true: only the listed syscalls are allowed; false: they are denied.
    pub allow_list: bool,
    /// Syscall name -> per-entry action (deny lists only; `name:EPERM`).
    pub syscalls: BTreeMap<String, Option<Action>>,
    /// SystemCallErrorNumber= (default: kill the process).
    pub action: Action,
    /// SystemCallArchitectures=, as libseccomp arch names; empty = all.
    pub archs: Vec<String>,
}

fn groups() -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut map: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut cur: Option<&str> = None;
    for line in GROUPS.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            cur = Some(t);
            map.entry(t).or_default();
        } else if let Some(g) = cur {
            map.entry(g).or_default().push(t);
        }
    }
    map
}

/// Expand a name or @group into syscall names (groups nest).
fn expand(
    name: &str,
    groups: &BTreeMap<&str, Vec<&str>>,
    out: &mut Vec<String>,
    depth: u32,
) -> Result<(), String> {
    if !name.starts_with('@') {
        out.push(name.to_string());
        return Ok(());
    }
    let members = groups
        .get(name)
        .ok_or_else(|| format!("unknown system call group {name}"))?;
    if depth > 8 {
        return Err(format!("system call group {name} nests too deeply"));
    }
    for m in members {
        expand(m, groups, out, depth + 1)?;
    }
    Ok(())
}

fn errno_by_name(name: &str) -> Option<i32> {
    extern "C" {
        fn strerrorname_np(errnum: c_int) -> *const c_char;
    }
    (1..4096).find(|&e| {
        let p = unsafe { strerrorname_np(e) };
        !p.is_null() && unsafe { CStr::from_ptr(p) }.to_bytes() == name.as_bytes()
    })
}

/// SystemCallErrorNumber= and the `:ERRNO` suffix: an errno name, a number or "kill".
pub fn parse_action(v: &str) -> Result<Action, String> {
    if v == "kill" {
        return Ok(Action::Kill);
    }
    let n = match v.parse::<i32>() {
        Ok(n) => n,
        Err(_) => errno_by_name(v).ok_or_else(|| format!("unknown errno {v}"))?,
    };
    if !(1..4096).contains(&n) {
        return Err(format!("errno {v} out of range"));
    }
    Ok(Action::Errno(n))
}

/// systemd architecture names (SystemCallArchitectures=) to libseccomp's.
fn seccomp_arch(name: &str) -> String {
    let native = crate::loader::systemd_arch();
    let n = if name == "native" { native } else { name };
    match n {
        "x86-64" => "x86_64",
        "arm64" => "aarch64",
        "mips64-le" => "mipsel64",
        "mips-le" => "mipsel",
        "ppc64-le" => "ppc64le",
        other => other,
    }
    .to_string()
}

impl Filter {
    /// Merge SystemCallFilter= lines the way systemd does: the first line
    /// decides between allow list (which then includes @default) and deny
    /// list (`~`); later lines of the other kind remove entries.
    pub fn parse(
        lines: &[String],
        errno: Option<&str>,
        archs: &[String],
    ) -> Result<Option<Filter>, String> {
        let groups = groups();
        let action = match errno {
            Some(v) if !v.is_empty() => parse_action(v)?,
            _ => Action::Kill,
        };
        let mut filter: Option<Filter> = None;
        for line in lines {
            let (invert, rest) = match line.strip_prefix('~') {
                Some(r) => (true, r),
                None => (false, line.as_str()),
            };
            let first = filter.is_none();
            let f = filter.get_or_insert_with(|| Filter {
                allow_list: !invert,
                syscalls: BTreeMap::new(),
                action,
                archs: Vec::new(),
            });
            if first && f.allow_list {
                let mut names = Vec::new();
                expand("@default", &groups, &mut names, 0)?;
                for n in names {
                    f.syscalls.insert(n, None);
                }
            }
            for word in rest.split_whitespace() {
                let (name, entry_action) = match word.split_once(':') {
                    Some((n, e)) => (n, Some(parse_action(e)?)),
                    None => (word, None),
                };
                // As systemd's seccomp_parse_syscall_filter(): an unknown
                // group is ignored, not fatal to the start.
                if name.starts_with('@') && !groups.contains_key(name) {
                    eprintln!("uinitconverter: SystemCallFilter=: unknown system call group {name}, ignoring");
                    continue;
                }
                // `~name:errno` in an allow list keeps the entry, answered
                // with that errno instead of the default action.
                let add =
                    invert != f.allow_list || (invert && f.allow_list && entry_action.is_some());
                let mut names = Vec::new();
                expand(name, &groups, &mut names, 0)?;
                for n in names {
                    if add {
                        f.syscalls.insert(
                            n,
                            if f.allow_list && !invert {
                                None
                            } else {
                                entry_action
                            },
                        );
                    } else {
                        f.syscalls.remove(&n);
                    }
                }
            }
        }
        let archs: Vec<String> = archs.iter().map(|a| seccomp_arch(a)).collect();
        if filter.is_none() && !archs.is_empty() {
            // Only an architecture restriction: an empty deny list.
            filter = Some(Filter {
                allow_list: false,
                syscalls: BTreeMap::new(),
                action,
                archs: Vec::new(),
            });
        }
        if let Some(f) = filter.as_mut() {
            f.archs = archs;
        }
        Ok(filter)
    }

    pub fn from_unit(unit: &Unit) -> Result<Option<Filter>, String> {
        let lines = unit.get_all("Service", "SystemCallFilter");
        let archs = unit.get_words("Service", "SystemCallArchitectures");
        Filter::parse(
            &lines,
            unit.get("Service", "SystemCallErrorNumber").as_deref(),
            &archs,
        )
    }

    /// Load the filter into this process (right before execve).
    pub fn apply(&self) -> Result<(), String> {
        // Like systemd without seccomp support: run the service unfiltered.
        let lib = match Lib::open() {
            Ok(l) => l,
            Err(e) => {
                eprintln!("uinitconverter: {e}; SystemCallFilter= skipped");
                return Ok(());
            }
        };
        let act = |a: Action| match a {
            Action::Kill => SCMP_ACT_KILL_PROCESS,
            Action::Errno(e) => SCMP_ACT_ERRNO | (e as u32 & 0xffff),
        };
        let default = if self.allow_list {
            act(self.action)
        } else {
            SCMP_ACT_ALLOW
        };
        let ctx = unsafe { (lib.init)(default) };
        if ctx.is_null() {
            return Err("seccomp_init failed".into());
        }
        let r = self.fill(&lib, ctx, act);
        unsafe { (lib.release)(ctx) };
        r
    }

    fn fill(&self, lib: &Lib, ctx: *mut c_void, act: impl Fn(Action) -> u32) -> Result<(), String> {
        unsafe {
            // Without CAP_SYS_ADMIN the kernel requires no_new_privs; systemd
            // likewise implies NoNewPrivileges= then.
            (lib.attr_set)(ctx, SCMP_FLTATR_CTL_NNP, u32::from(!have_sys_admin()));
            (lib.attr_set)(ctx, SCMP_FLTATR_ACT_BADARCH, SCMP_ACT_KILL_PROCESS);
            let native = (lib.arch_native)();
            let wanted: Vec<u32> = if self.archs.is_empty() {
                // Filter the secondary ABIs too, as systemd does.
                let extra: &[&str] = match std::env::consts::ARCH {
                    "x86_64" => &["x86", "x32"],
                    "aarch64" => &["arm"],
                    _ => &[],
                };
                extra
                    .iter()
                    .map(|a| lib.arch(a))
                    .filter(|&t| t != 0)
                    .collect()
            } else {
                self.archs
                    .iter()
                    .map(|a| lib.arch(a))
                    .filter(|&t| t != 0)
                    .collect()
            };
            for &t in &wanted {
                if t != native {
                    (lib.arch_add)(ctx, t);
                }
            }
            if !self.archs.is_empty() && !wanted.contains(&native) {
                (lib.arch_remove)(ctx, native);
            }
            for (name, entry) in &self.syscalls {
                let c = CString::new(name.as_str()).unwrap_or_default();
                let nr = (lib.resolve_name)(c.as_ptr());
                if nr == NR_SCMP_ERROR {
                    continue; // unknown to this libseccomp, as systemd does
                }
                let a = match (self.allow_list, entry) {
                    (true, None) => SCMP_ACT_ALLOW,
                    (_, e) => act(e.unwrap_or(self.action)),
                };
                (lib.rule_add_array)(ctx, a, nr, 0, std::ptr::null());
            }
            let r = (lib.load)(ctx);
            if r < 0 {
                return Err(format!(
                    "seccomp_load: {}",
                    std::io::Error::from_raw_os_error(-r)
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allow_list_includes_default() {
        let f = Filter::parse(&lines(&["@basic-io ioctl"]), Some("EPERM"), &[])
            .unwrap()
            .unwrap();
        assert!(f.allow_list);
        assert_eq!(f.action, Action::Errno(libc::EPERM));
        for s in ["read", "write", "ioctl", "execve", "exit_group"] {
            assert!(f.syscalls.contains_key(s), "{s}");
        }
        assert!(!f.syscalls.contains_key("mlock"));
    }

    #[test]
    fn fwupd_filter_blocks_mlock() {
        let l = lines(&["@basic-io @file-system @io-event @ipc @network-io @process @sync @signal @timer @chown ioctl uname fadvise64 sysinfo madvise mremap splice vmsplice copy_file_range"]);
        let f = Filter::parse(&l, Some("EPERM"), &lines(&["native"]))
            .unwrap()
            .unwrap();
        assert!(!f.syscalls.contains_key("mlock"));
        assert!(f.syscalls.contains_key("openat") && f.syscalls.contains_key("clone"));
        assert_eq!(f.archs, vec![seccomp_arch("native")]);
        if cfg!(target_arch = "x86_64") {
            assert_eq!(f.archs, vec!["x86_64".to_string()]);
        }
    }

    #[test]
    fn deny_list_and_removal() {
        let f = Filter::parse(&lines(&["~@clock kill:EACCES", "clock_settime"]), None, &[])
            .unwrap()
            .unwrap();
        assert!(!f.allow_list);
        assert_eq!(f.action, Action::Kill);
        assert_eq!(
            f.syscalls.get("kill"),
            Some(&Some(Action::Errno(libc::EACCES)))
        );
        assert!(f.syscalls.contains_key("settimeofday"));
        assert!(!f.syscalls.contains_key("clock_settime"));
    }

    #[test]
    fn allow_list_removal_and_reset() {
        let f = Filter::parse(&lines(&["@system-service", "~@resources"]), None, &[])
            .unwrap()
            .unwrap();
        assert!(!f.syscalls.contains_key("setpriority"));
        assert!(f.syscalls.contains_key("read"));
        // get_all() already applies "SystemCallFilter=" resets; nothing left means no filter.
        assert_eq!(Filter::parse(&[], Some("EPERM"), &[]).unwrap(), None);
    }

    #[test]
    fn allow_list_errno_entries_and_unknown_groups() {
        let f = Filter::parse(
            &lines(&[
                "@system-service @no-such-group",
                "~setpriority:EPERM ~@clock",
            ]),
            None,
            &[],
        )
        .unwrap()
        .unwrap();
        assert!(f.allow_list);
        // Kept, answered with EPERM (systemd's allow list with an errno).
        assert_eq!(
            f.syscalls.get("setpriority"),
            Some(&Some(Action::Errno(libc::EPERM)))
        );
        assert!(!f.syscalls.contains_key("clock_settime"));
        assert_eq!(f.syscalls.get("read"), Some(&None));
    }

    #[test]
    fn address_families() {
        let (allow, set) = parse_address_families(&lines(&["AF_UNIX AF_INET AF_INET6"])).unwrap();
        assert!(allow);
        assert_eq!(set.into_iter().collect::<Vec<_>>(), vec![1, 2, 10]);
        let (allow, set) =
            parse_address_families(&lines(&["~AF_PACKET AF_NETLINK", "AF_NETLINK"])).unwrap();
        assert!(!allow);
        assert_eq!(set.into_iter().collect::<Vec<_>>(), vec![17]);
        let (allow, set) = parse_address_families(&lines(&["none"])).unwrap();
        assert!(allow && set.is_empty());
        assert_eq!(parse_address_families(&[]), None);
    }

    #[test]
    fn namespaces() {
        let all = all_namespaces();
        assert_eq!(parse_namespaces(&lines(&["yes"])), Some(0));
        assert_eq!(parse_namespaces(&lines(&["no"])), None);
        assert_eq!(
            parse_namespaces(&lines(&["net mnt"])),
            Some((libc::CLONE_NEWNET | libc::CLONE_NEWNS) as u64)
        );
        assert_eq!(
            parse_namespaces(&lines(&["~user"])),
            Some(all & !(libc::CLONE_NEWUSER as u64))
        );
        assert_eq!(
            parse_namespaces(&lines(&["~cgroup user pid net uts mnt ipc time"])),
            Some(0)
        );
    }

    #[test]
    fn errors() {
        // Ignored, as systemd: an allow list of @default alone.
        assert!(Filter::parse(&lines(&["@nope"]), None, &[])
            .unwrap()
            .unwrap()
            .syscalls
            .contains_key("execve"));
        assert!(parse_action("ENOTANERRNO").is_err());
        assert_eq!(parse_action("13").unwrap(), Action::Errno(13));
        assert_eq!(parse_action("kill").unwrap(), Action::Kill);
    }
}

#[cfg(test)]
mod load_tests {
    use super::*;
    use crate::test_unit;

    /// Load a deny list in a child and check that the syscall gets EPERM.
    #[test]
    fn deny_list_takes_effect() {
        if unsafe { libc::dlopen(c"libseccomp.so.2".as_ptr(), libc::RTLD_NOW) }.is_null() {
            eprintln!("libseccomp.so.2 not available, skipping");
            return;
        }
        let f = Filter::parse(&["~getppid".to_string()], Some("EPERM"), &[])
            .unwrap()
            .unwrap();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = match f.apply() {
                Err(_) => 2,
                Ok(()) => {
                    let r = unsafe { libc::syscall(libc::SYS_getppid) };
                    let e = std::io::Error::last_os_error().raw_os_error();
                    if r == -1 && e == Some(libc::EPERM) {
                        0
                    } else {
                        1
                    }
                }
            };
            unsafe { libc::_exit(code) };
        }
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, 0) };
        assert!(libc::WIFEXITED(st), "child died: {st}");
        assert_eq!(
            libc::WEXITSTATUS(st),
            0,
            "1 = getppid not blocked, 2 = apply failed"
        );
    }

    /// RestrictAddressFamilies=AF_UNIX and RestrictNamespaces=yes in a child.
    #[cfg(target_arch = "x86_64")]
    /// bolt's CHECK row: one SystemCallFilter= filter here where systemd loads
    /// one per ABI. That one filter must still cover all three ABIs.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn one_deny_filter_covers_every_abi() {
        if unsafe { libc::dlopen(c"libseccomp.so.2".as_ptr(), libc::RTLD_NOW) }.is_null() {
            eprintln!("libseccomp.so.2 not available, skipping");
            return;
        }
        // The arguments don't matter: the filter answers before the kernel reads them.
        fn int80(nr: i64) -> i64 {
            let mut r = nr;
            unsafe {
                std::arch::asm!("int 0x80", inout("rax") r, lateout("r8") _, lateout("r9") _,
                    lateout("r10") _, lateout("r11") _);
            }
            r
        }
        const I386_GETPID: i64 = 20;
        const I386_UMOUNT2: i64 = 52;
        const X32_BIT: libc::c_long = 0x4000_0000;
        let f = Filter::parse(&["~@mount".to_string()], Some("EXDEV"), &[])
            .unwrap()
            .unwrap();
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                let exdev = -(libc::EXDEV as i64);
                // Kernels can be built or booted without the 32-bit ABI.
                let compat = int80(I386_GETPID) > 0;
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                if f.apply().is_err() {
                    libc::_exit(10);
                }
                let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
                let before = status
                    .lines()
                    .find_map(|l| l.strip_prefix("Seccomp_filters:"))
                    .and_then(|v| v.trim().parse::<u32>().ok());
                // The test harness may already sit under filters of its own.
                if before.unwrap_or(0) < 1 {
                    libc::_exit(11);
                }
                if libc::syscall(libc::SYS_umount2, 0, 0) != -1
                    || *libc::__errno_location() != libc::EXDEV
                {
                    libc::_exit(12);
                }
                if compat && int80(I386_UMOUNT2) != exdev {
                    libc::_exit(13);
                }
                if libc::syscall(X32_BIT + libc::SYS_umount2, 0, 0) != -1
                    || *libc::__errno_location() != libc::EXDEV
                {
                    libc::_exit(14);
                }
                libc::_exit(if compat { 0 } else { 20 });
            }
        }
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, 0) };
        assert!(libc::WIFEXITED(st), "status {st}");
        let code = libc::WEXITSTATUS(st);
        assert!(code == 0 || code == 20, "child exit {code}");
        if code == 20 {
            eprintln!("no 32-bit ABI in this kernel: x86 not checked");
        }
    }

    #[test]
    fn protect_kernel_tunables_blocks_sysctl() {
        if unsafe { libc::dlopen(c"libseccomp.so.2".as_ptr(), libc::RTLD_NOW) }.is_null() {
            eprintln!("libseccomp.so.2 not available, skipping");
            return;
        }
        let unit = test_unit("[Service]\nProtectKernelTunables=yes\n");
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = (|| {
                if apply_restrictions(&unit).is_err() {
                    return 2;
                }
                // The kernel has no _sysctl: ENOSYS without the filter.
                if unsafe { libc::syscall(libc::SYS__sysctl, 0) } == 0
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM)
                {
                    return 3;
                }
                0
            })();
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }

    #[test]
    fn restrictions_take_effect() {
        if unsafe { libc::dlopen(c"libseccomp.so.2".as_ptr(), libc::RTLD_NOW) }.is_null() {
            eprintln!("libseccomp.so.2 not available, skipping");
            return;
        }
        let unit = test_unit("[Service]\nRestrictAddressFamilies=AF_UNIX\nRestrictNamespaces=yes\nRestrictRealtime=yes\n");
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = (|| {
                if apply_restrictions(&unit).is_err() {
                    return 2;
                }
                let errno = || std::io::Error::last_os_error().raw_os_error();
                let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
                if s >= 0 || errno() != Some(libc::EAFNOSUPPORT) {
                    return 3;
                }
                if unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM, 0) } < 0 {
                    return 4;
                }
                if unsafe { libc::unshare(libc::CLONE_NEWUSER) } == 0
                    || errno() != Some(libc::EPERM)
                {
                    return 5;
                }
                let p = libc::sched_param { sched_priority: 1 };
                if unsafe { libc::sched_setscheduler(0, libc::SCHED_FIFO, &p) } == 0
                    || errno() != Some(libc::EPERM)
                {
                    return 6;
                }
                // Its size is in the struct: EPERM comes before it is read.
                if unsafe { libc::syscall(libc::SYS_sched_setattr, 0, 0, 0) } == 0
                    || errno() != Some(libc::EPERM)
                {
                    return 7;
                }
                0
            })();
            unsafe { libc::_exit(code) };
        }
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, 0) };
        assert!(libc::WIFEXITED(st), "child died: {st}");
        assert_eq!(
            libc::WEXITSTATUS(st),
            0,
            "2 apply, 3 AF_INET, 4 AF_UNIX, 5 unshare, 6 SCHED_FIFO, 7 sched_setattr"
        );
    }

    /// The kernel takes the low 32 bits of an int argument, so the filters do.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn high_bits_of_an_int_argument_count_for_nothing() {
        if Lib::open().is_err() {
            eprintln!("no libseccomp, skipping");
            return;
        }
        let unit =
            test_unit("[Service]\nRestrictAddressFamilies=~AF_INET\nRestrictNamespaces=net\n");
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            let code = (|| {
                if apply_restrictions(&unit).is_err() {
                    return 2;
                }
                let errno = || std::io::Error::last_os_error().raw_os_error();
                const HIGH: libc::c_long = 1 << 32;
                for high in [0, HIGH] {
                    let inet = high | libc::AF_INET as libc::c_long;
                    let s = unsafe { libc::syscall(libc::SYS_socket, inet, libc::SOCK_DGRAM, 0) };
                    if s >= 0 || errno() != Some(libc::EAFNOSUPPORT) {
                        return 3;
                    }
                    // The filter's EPERM, not the kernel's EBADF.
                    if unsafe { libc::syscall(libc::SYS_setns, -1, high) } == 0
                        || errno() != Some(libc::EPERM)
                    {
                        return 4;
                    }
                }
                if unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM, 0) } < 0 {
                    return 5;
                }
                0
            })();
            unsafe { libc::_exit(code) };
        }
        let mut st = 0;
        unsafe { libc::waitpid(pid, &mut st, 0) };
        assert!(libc::WIFEXITED(st), "child died: {st}");
        let code = libc::WEXITSTATUS(st);
        assert_eq!(code, 0, "2 apply, 3 AF_INET, 4 setns, 5 AF_UNIX");
    }
}
