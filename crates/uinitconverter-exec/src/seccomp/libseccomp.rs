//! libseccomp.so.2, loaded at run time, and its constants.

use super::*;

pub(super) const SCMP_ACT_KILL_PROCESS: u32 = 0x8000_0000;
pub(super) const SCMP_ACT_ERRNO: u32 = 0x0005_0000;
pub(super) const SCMP_ACT_ALLOW: u32 = 0x7fff_0000;
pub(super) const SCMP_FLTATR_ACT_BADARCH: c_int = 2;
pub(super) const SCMP_FLTATR_CTL_NNP: c_int = 3;
pub(super) const NR_SCMP_ERROR: c_int = -1;

/// The few libseccomp functions we need, from libseccomp.so.2.
pub(super) struct Lib {
    pub(super) init: unsafe extern "C" fn(u32) -> *mut c_void,
    pub(super) release: unsafe extern "C" fn(*mut c_void),
    pub(super) attr_set: unsafe extern "C" fn(*mut c_void, c_int, u32) -> c_int,
    pub(super) arch_native: unsafe extern "C" fn() -> u32,
    arch_resolve_name: unsafe extern "C" fn(*const c_char) -> u32,
    pub(super) arch_add: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    pub(super) arch_remove: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    pub(super) resolve_name: unsafe extern "C" fn(*const c_char) -> c_int,
    pub(super) rule_add_array:
        unsafe extern "C" fn(*mut c_void, u32, c_int, c_uint, *const c_void) -> c_int,
    pub(super) load: unsafe extern "C" fn(*mut c_void) -> c_int,
}

/// Before a chroot(): the lookup afterwards would be in the new root, which
/// may have no libseccomp, or one of the service's own. Loaded once, it is
/// what Lib::open() gets.
pub fn preload() {
    let _ = Lib::open();
}

impl Lib {
    pub(super) fn open() -> Result<Lib, String> {
        let h = unsafe { libc::dlopen(c"libseccomp.so.2".as_ptr(), libc::RTLD_NOW) };
        if h.is_null() {
            return Err(
                "SystemCallFilter= needs libseccomp.so.2, which could not be loaded".into(),
            );
        }
        let sym = |name: &CStr| -> Result<*mut c_void, String> {
            let p = unsafe { libc::dlsym(h, name.as_ptr()) };
            if p.is_null() {
                Err(format!("libseccomp: missing {}", name.to_string_lossy()))
            } else {
                Ok(p)
            }
        };
        // SAFETY: the signatures match libseccomp's <seccomp.h>.
        unsafe {
            Ok(Lib {
                init: std::mem::transmute(sym(c"seccomp_init")?),
                release: std::mem::transmute(sym(c"seccomp_release")?),
                attr_set: std::mem::transmute(sym(c"seccomp_attr_set")?),
                arch_native: std::mem::transmute(sym(c"seccomp_arch_native")?),
                arch_resolve_name: std::mem::transmute(sym(c"seccomp_arch_resolve_name")?),
                arch_add: std::mem::transmute(sym(c"seccomp_arch_add")?),
                arch_remove: std::mem::transmute(sym(c"seccomp_arch_remove")?),
                resolve_name: std::mem::transmute(sym(c"seccomp_syscall_resolve_name")?),
                rule_add_array: std::mem::transmute(sym(c"seccomp_rule_add_array")?),
                load: std::mem::transmute(sym(c"seccomp_load")?),
            })
        }
    }

    pub(super) fn arch(&self, name: &str) -> u32 {
        let c = CString::new(name).unwrap_or_default();
        unsafe { (self.arch_resolve_name)(c.as_ptr()) }
    }
}
