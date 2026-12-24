//! The bpf(2) calls: load a program, attach it to a cgroup, detach the
//! previous start's by name.

use super::*;

const BPF_PROG_LOAD: i32 = 5;
const BPF_PROG_ATTACH: i32 = 8;
const BPF_PROG_DETACH: i32 = 9;
const BPF_PROG_GET_FD_BY_ID: i32 = 13;
const BPF_OBJ_GET_INFO_BY_FD: i32 = 15;
pub(super) const BPF_PROG_QUERY: i32 = 16;
pub const PROG_TYPE_CGROUP_SKB: u32 = 8;
pub const PROG_TYPE_CGROUP_DEVICE: u32 = 15;
pub const ATTACH_INET_INGRESS: u32 = 0;
pub const ATTACH_INET_EGRESS: u32 = 1;
pub const ATTACH_DEVICE: u32 = 6;
const F_ALLOW_MULTI: u32 = 2;

/// union bpf_attr, filled by field offset.
#[repr(C, align(8))]
pub(super) struct Attr([u8; 128]);

impl Attr {
    pub(super) fn new() -> Attr {
        Attr([0; 128])
    }

    pub(super) fn set_u32(&mut self, off: usize, v: u32) {
        self.0[off..off + 4].copy_from_slice(&v.to_ne_bytes());
    }

    pub(super) fn set_u64(&mut self, off: usize, v: u64) {
        self.0[off..off + 8].copy_from_slice(&v.to_ne_bytes());
    }

    pub(super) fn get_u32(&self, off: usize) -> u32 {
        u32::from_ne_bytes(self.0[off..off + 4].try_into().unwrap())
    }
}

pub(super) fn sys_bpf(cmd: i32, attr: &mut Attr) -> io::Result<i32> {
    let r = unsafe { libc::syscall(libc::SYS_bpf, cmd, attr.0.as_mut_ptr(), attr.0.len()) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r as i32)
    }
}

/// BPF_PROG_LOAD. On failure, the verifier's last words go into the error.
pub fn load(
    prog_type: u32,
    attach_type: u32,
    name: &str,
    insns: &[Insn],
) -> Result<OwnedFd, String> {
    let code: Vec<u8> = insns.iter().flat_map(|i| i.encode()).collect();
    let attempt = |log: &mut [u8]| {
        let mut a = Attr::new();
        a.set_u32(0, prog_type);
        a.set_u32(4, insns.len() as u32);
        a.set_u64(8, code.as_ptr() as u64);
        a.set_u64(16, c"GPL".as_ptr() as u64);
        if !log.is_empty() {
            a.set_u32(24, 1);
            a.set_u32(28, log.len() as u32);
            a.set_u64(32, log.as_mut_ptr() as u64);
        }
        let n = name.len().min(15);
        a.0[48..48 + n].copy_from_slice(&name.as_bytes()[..n]);
        a.set_u32(68, attach_type);
        sys_bpf(BPF_PROG_LOAD, &mut a)
    };
    let fd = match attempt(&mut []) {
        Ok(fd) => fd,
        Err(e) => {
            let mut log = vec![0u8; 1 << 16];
            let _ = attempt(&mut log);
            let text =
                String::from_utf8_lossy(&log[..log.iter().position(|&b| b == 0).unwrap_or(0)])
                    .into_owned();
            let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail = tail[tail.len().saturating_sub(3)..].join(" | ");
            return Err(if tail.is_empty() {
                format!("load {name}: {e}")
            } else {
                format!("load {name}: {e}: {tail}")
            });
        }
    };
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn prog_name(prog: &OwnedFd) -> Option<String> {
    // struct bpf_prog_info: name[16] at offset 64.
    let mut info = [0u64; 32];
    let mut a = Attr::new();
    a.set_u32(0, prog.as_raw_fd() as u32);
    a.set_u32(4, std::mem::size_of_val(&info) as u32);
    a.set_u64(8, info.as_mut_ptr() as u64);
    sys_bpf(BPF_OBJ_GET_INFO_BY_FD, &mut a).ok()?;
    let bytes: Vec<u8> = info.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let name = &bytes[64..80];
    Some(
        String::from_utf8_lossy(&name[..name.iter().position(|&b| b == 0).unwrap_or(16)])
            .into_owned(),
    )
}

/// Detach the programs called `name` attached directly to the cgroup.
pub fn detach_named(cgroup: &OwnedFd, attach_type: u32, name: &str) -> io::Result<()> {
    let mut ids = [0u32; 64];
    let mut a = Attr::new();
    a.set_u32(0, cgroup.as_raw_fd() as u32);
    a.set_u32(4, attach_type);
    a.set_u64(16, ids.as_mut_ptr() as u64);
    a.set_u32(24, ids.len() as u32);
    sys_bpf(BPF_PROG_QUERY, &mut a)?;
    let count = (a.get_u32(24) as usize).min(ids.len());
    for &id in &ids[..count] {
        let mut g = Attr::new();
        g.set_u32(0, id);
        let Ok(fd) = sys_bpf(BPF_PROG_GET_FD_BY_ID, &mut g) else {
            continue;
        };
        let prog = unsafe { OwnedFd::from_raw_fd(fd) };
        if prog_name(&prog).as_deref() == Some(name) {
            let mut d = Attr::new();
            d.set_u32(0, cgroup.as_raw_fd() as u32);
            d.set_u32(4, prog.as_raw_fd() as u32);
            d.set_u32(8, attach_type);
            sys_bpf(BPF_PROG_DETACH, &mut d)?;
        }
    }
    Ok(())
}

pub fn attach(cgroup: &OwnedFd, prog: &OwnedFd, attach_type: u32) -> io::Result<()> {
    let mut a = Attr::new();
    a.set_u32(0, cgroup.as_raw_fd() as u32);
    a.set_u32(4, prog.as_raw_fd() as u32);
    a.set_u32(8, attach_type);
    a.set_u32(12, F_ALLOW_MULTI);
    sys_bpf(BPF_PROG_ATTACH, &mut a).map(|_| ())
}

pub fn open_cgroup(dir: &Path) -> io::Result<OwnedFd> {
    let c = CString::new(dir.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
