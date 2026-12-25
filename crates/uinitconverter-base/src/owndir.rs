//! Directories that root makes below a path a service's user may own
//! (StateDirectory=passim passim/data: the first is the user's, the second
//! is made inside it). Opened one component at a time, so a symlink the
//! user put there doesn't lead root elsewhere.

use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path};

use rustix::fs::{fstat, mkdirat, open, openat, Mode, OFlags};
use rustix::io::Errno;

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

/// Only root or this process's user can change what `dir` contains.
fn ours(dir: impl AsFd) -> bool {
    fstat(dir).is_ok_and(|st| {
        (st.st_uid == 0 || st.st_uid == rustix::process::geteuid().as_raw())
            && st.st_mode & 0o022 == 0
    })
}

/// Make `rel` below `base` (0755) and open it. A symlink is followed where
/// only root could have put it (/var/lib/NAME moved to another disk by the
/// admin); one in a directory of someone else's is an error.
pub fn make(base: &Path, rel: &Path) -> Result<OwnedFd, String> {
    let mut path = base.to_path_buf();
    let fail = |p: &Path, e: Errno| format!("{}: {e}", p.display());
    let mut dir = open(base, DIR, Mode::empty()).map_err(|e| fail(base, e))?;
    for c in rel.components() {
        let name = match c {
            Component::Normal(n) => n,
            Component::CurDir | Component::RootDir => continue,
            _ => return Err(format!("{}: not below {}", rel.display(), base.display())),
        };
        path.push(name);
        match mkdirat(&dir, name, Mode::from_raw_mode(0o755)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(fail(&path, e)),
        }
        let next = match openat(&dir, name, DIR | OFlags::NOFOLLOW, Mode::empty()) {
            // O_DIRECTORY with O_NOFOLLOW: ENOTDIR for a symlink.
            Err(Errno::LOOP | Errno::NOTDIR) if ours(&dir) => {
                openat(&dir, name, DIR, Mode::empty())
            }
            Err(Errno::LOOP | Errno::NOTDIR) => {
                return Err(format!(
                    "{}: not a directory, or a symlink in a directory that isn't root's",
                    path.display()
                ))
            }
            r => r,
        };
        dir = next.map_err(|e| fail(&path, e))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

    #[test]
    fn follows_only_symlinks_in_our_own_directories() {
        let d = std::env::temp_dir().join(format!("uinitconverter-owndir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("target")).unwrap();
        fs::create_dir_all(d.join("base/svc")).unwrap();
        fs::set_permissions(d.join("base"), fs::Permissions::from_mode(0o755)).unwrap();
        let ino = |fd: &OwnedFd| fstat(fd).unwrap().st_ino;
        let base = d.join("base");

        let fd = make(&base, Path::new("a/b")).unwrap();
        assert_eq!(ino(&fd), fs::metadata(base.join("a/b")).unwrap().ino());

        // The admin's symlink, in a directory only we can write.
        let target = fs::metadata(d.join("target")).unwrap().ino();
        symlink(d.join("target"), base.join("moved")).unwrap();
        assert_eq!(ino(&make(&base, Path::new("moved")).unwrap()), target);

        // In a directory others can write (as one of another user's).
        symlink(d.join("target"), base.join("svc/data")).unwrap();
        fs::set_permissions(base.join("svc"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(make(&base, Path::new("svc/data")).is_err());
        assert!(make(&base, Path::new("svc/data/x")).is_err());
        assert!(!d.join("target/x").exists());

        assert!(make(&base, Path::new("../target")).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
