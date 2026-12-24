//! Users and groups by name or ID.

use super::*;

pub struct UserInfo {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

pub fn lookup_user(name: &str) -> Option<UserInfo> {
    if let Ok(uid) = name.parse::<u32>() {
        return lookup_uid(uid);
    }
    let c = CString::new(name).ok()?;
    unsafe { passwd_to_info(libc::getpwnam(c.as_ptr())) }
}

pub fn lookup_uid(uid: u32) -> Option<UserInfo> {
    unsafe { passwd_to_info(libc::getpwuid(uid)) }
}

unsafe fn passwd_to_info(pw: *mut libc::passwd) -> Option<UserInfo> {
    if pw.is_null() {
        return None;
    }
    let pw = &*pw;
    let s = |p: *const libc::c_char| {
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    Some(UserInfo {
        name: s(pw.pw_name),
        uid: pw.pw_uid,
        gid: pw.pw_gid,
        home: s(pw.pw_dir),
        shell: s(pw.pw_shell),
    })
}

pub fn lookup_group(name: &str) -> Option<u32> {
    if let Ok(gid) = name.parse::<u32>() {
        return Some(gid);
    }
    let c = CString::new(name).ok()?;
    unsafe {
        let gr = libc::getgrnam(c.as_ptr());
        (!gr.is_null()).then(|| (*gr).gr_gid)
    }
}
