//! Giving up root once everything that needs it is open. (Each standalone
//! project that does this has its own copy: no shared code.)

use std::ffi::CString;
use std::io::{Error, Result};

/// The user to change to: `name` (--user), or `default`, which the package
/// creates. None: stay what we are, as we aren't root, or as `default`
/// doesn't exist (said on stderr: a missing user must not stop the boot).
pub fn target(
    name: Option<&str>,
    default: &str,
) -> std::result::Result<Option<(u32, u32)>, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Ok(None);
    }
    let wanted = name.unwrap_or(default);
    match ids(wanted) {
        Some((0, _)) => Ok(None),
        Some(ids) => Ok(Some(ids)),
        None if name.is_some() => Err(format!("--user {wanted}: no such user")),
        None => {
            eprintln!("initconvert-journal-relay: no user {wanted}, running as root");
            Ok(None)
        }
    }
}

fn ids(name: &str) -> Option<(u32, u32)> {
    let c = CString::new(name).ok()?;
    // SAFETY: a valid C string; the result is read before the next call.
    unsafe { libc::getpwnam(c.as_ptr()).as_ref() }.map(|p| (p.pw_uid, p.pw_gid))
}

/// Become (uid, gid) for good, with no other groups. On libc, not rustix:
/// this changes every thread of the process, rustix's calls only their own.
pub fn become_user((uid, gid): (u32, u32)) -> Result<()> {
    // SAFETY: plain system calls; setgroups reads no list when it is empty.
    unsafe {
        if libc::setgroups(0, std::ptr::null()) != 0
            || libc::setresgid(gid, gid, gid) != 0
            || libc::setresuid(uid, uid, uid) != 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
        {
            return Err(Error::last_os_error());
        }
        if libc::setresuid(0, 0, 0) == 0 {
            return Err(Error::other("still able to become root"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_by_name() {
        assert_eq!(ids("root"), Some((0, 0)));
        assert_eq!(ids("no-such-user"), None);
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(target(Some("no-such-user"), "root"), Ok(None));
            return;
        }
        assert_eq!(target(None, "no-such-user"), Ok(None));
        assert!(target(Some("no-such-user"), "root").is_err());
        assert_eq!(target(Some("root"), "nobody"), Ok(None));
        assert_eq!(target(None, "nobody"), Ok(ids("nobody")));
    }
}
