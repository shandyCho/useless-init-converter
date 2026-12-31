//! Directories that root makes, and files that root opens, below a path a
//! service's user may own (StateDirectory=passim passim/data: the first is
//! the user's, the second is made inside it; StandardOutput=append: into the
//! service's LogsDirectory=). Opened one component at a time, so a symlink
//! the user put there doesn't lead root elsewhere.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{
    chmod, fstat, fstatfs, mkdirat, open, openat, openat2, readlinkat, statx, symlinkat, AtFlags,
    FileType, Mode, OFlags, ResolveFlags, StatxFlags, CWD,
};
use rustix::io::Errno;

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

/// A place to look names up from; a symlink is opened itself.
const WALK: OFlags = OFlags::PATH.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

/// What make_new() makes a directory with, before its own mode: the sticky
/// bit and no permissions, which no other directory has. No umask changes it.
const NEW: Mode = Mode::SVTX;

/// statfs(2)'s flag of a mount with the option nosymfollow.
const ST_NOSYMFOLLOW: u64 = 0x2000;

/// Root or this process's user.
fn our_uid(uid: u32) -> bool {
    uid == 0 || uid == rustix::process::geteuid().as_raw()
}

/// Only root or this process's user can change what `dir` contains.
fn ours(dir: impl AsFd) -> bool {
    fstat(dir).is_ok_and(|st| our_uid(st.st_uid) && st.st_mode & 0o022 == 0)
}

/// `dir` is on a FUSE filesystem that a user mounted (fusermount): its daemon
/// is that user's and reports any owner and mode it likes.
fn users_fuse(dir: impl AsFd) -> bool {
    if fstatfs(&dir).is_ok_and(|fs| fs.f_type != libc::FUSE_SUPER_MAGIC) {
        return false;
    }
    let mounts = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    !statx(dir, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .is_ok_and(|st| mounted_by_root(&String::from_utf8_lossy(&mounts), st.stx_mnt_id))
}

/// ours(), as far as that can be believed.
fn only_ours(dir: &OwnedFd) -> bool {
    ours(dir) && !users_fuse(dir)
}

/// Whether `mountinfo` has the mount `id`, without a user_id= (the user who
/// mounted a FUSE filesystem) other than root's. virtiofs shows none.
fn mounted_by_root(mountinfo: &str, id: u64) -> bool {
    let id = id.to_string();
    mountinfo
        .lines()
        .find(|l| l.split(' ').next() == Some(&id))
        .and_then(|l| l.rsplit(' ').next())
        .is_some_and(|options| {
            options
                .split(',')
                .all(|o| !o.starts_with("user_id=") || o == "user_id=0")
        })
}

/// Make `rel` below `base` (0755) and open it. A symlink is followed where
/// only root could have put it (/var/lib/NAME moved to another disk by the
/// admin); one of someone else's, or in a directory of theirs, is an error.
/// Also whether `rel` itself is new.
pub fn make(base: &Path, rel: &Path) -> Result<(OwnedFd, bool), String> {
    let mut path = base.to_path_buf();
    let mut made = false;
    let fail = |p: &Path, e: Errno| format!("{}: {e}", p.display());
    let mut dir = open(base, DIR, Mode::empty()).map_err(|e| fail(base, e))?;
    for c in rel.components() {
        let name = match c {
            Component::Normal(n) => n,
            Component::CurDir | Component::RootDir => continue,
            _ => return Err(format!("{}: not below {}", rel.display(), base.display())),
        };
        path.push(name);
        made = match mkdirat(&dir, name, Mode::from_raw_mode(0o755)) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(e) => return Err(fail(&path, e)),
        };
        dir = enter(&dir, name).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok((dir, made))
}

/// Make the symlink `link` to `name`, both below `base`, relative as systemd
/// makes it, and what is missing above it. Anything but this very symlink in
/// its place is an error and stays.
pub fn make_link(base: &Path, name: &Path, link: &Path) -> Result<(), String> {
    let fail = |e: Errno| format!("{}: {e}", base.join(link).display());
    let last = link.file_name().ok_or_else(|| fail(Errno::INVAL))?;
    let above = link.parent().unwrap_or(Path::new(""));
    let up = above.components().map(|_| "..");
    let to = up.collect::<PathBuf>().join(name);
    let (dir, _) = make(base, above)?;
    match symlinkat(&to, &dir, last) {
        Err(Errno::EXIST)
            if readlinkat(&dir, last, Vec::new())
                .is_ok_and(|old| old.as_bytes() == to.as_os_str().as_bytes()) =>
        {
            Ok(())
        }
        done => done.map_err(fail),
    }
}

/// The directory `name` in `dir`; symlinks are followed as open_file() does.
fn enter(dir: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
    open_from(dir.try_clone()?, name.as_bytes().to_vec(), DIR)
}

/// The directory that `path` is in, and its name there, if someone other than
/// root and this process's user can lead `path` elsewhere; None if nobody can.
/// No component before the last may be a symlink.
pub fn others_parent(path: &Path) -> io::Result<Option<(OwnedFd, &OsStr)>> {
    let mut names = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(n) => names.push(n),
            Component::RootDir => {}
            _ => return Err(Errno::INVAL.into()),
        }
    }
    let Some(last) = names.pop() else {
        return Ok(None); // "/"
    };
    let mut dir = open("/", WALK, Mode::empty())?;
    let mut only = only_ours(&dir);
    for name in names {
        dir = openat(&dir, name, WALK | OFlags::DIRECTORY, Mode::empty())?;
        only &= only_ours(&dir);
    }
    Ok((!only).then_some((dir, last)))
}

/// Whether the absolute `path` leads to one place whoever looks it up, and
/// whenever: it has no symlink and no `..`, and only root and this process's
/// user can change what it goes through. Of a path that is missing, the part
/// that is there counts, with the directory that the rest would be made in.
pub fn is_fixed(path: &Path) -> bool {
    for p in path.ancestors() {
        let at = match open_file(p, libc::O_PATH) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return false,
            Ok(at) => at,
        };
        let real = std::fs::read_link(format!("/proc/self/fd/{}", at.as_raw_fd()));
        let inside = p.join("x");
        let last = if p == path { p } else { &inside };
        return real.is_ok_and(|r| r.components().eq(p.components()))
            && matches!(others_parent(last), Ok(None));
    }
    false
}

/// Remove `rel` below `base` with what is in it, on the way make() takes.
pub fn remove(base: &Path, rel: &Path) -> io::Result<()> {
    let mut dir = open(base, DIR, Mode::empty())?;
    let mut names = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => names.push(n),
            Component::CurDir | Component::RootDir => {}
            _ => return Err(Errno::INVAL.into()),
        }
    }
    let last = names.pop().ok_or(Errno::INVAL)?;
    for name in names {
        dir = enter(&dir, name)?;
    }
    // remove_dir_all() follows no symlink from here on.
    let parent = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    std::fs::remove_dir_all(parent.join(last))
}

/// Make the directory `path` with `mode`, whatever the umask, and what is
/// missing above it as mkdir -p does. What is there already stays as it is,
/// also behind a symlink, and nothing is made below a symlink that
/// open_file() doesn't follow. The result is the directory (O_PATH, for its
/// label) if it was made here.
pub fn make_new(path: &Path, mode: Mode) -> io::Result<Option<OwnedFd>> {
    let path = Path::new(".").join(path);
    // The path without each a/.. whose a is missing too (so not a symlink).
    let mut end = PathBuf::new();
    for c in path.components() {
        if c == Component::ParentDir && !end.exists() {
            end.pop();
        } else {
            end.push(c);
        }
    }
    let new = make_missing(&end, Some(mode))?;
    make_missing(&path, None)?;
    Ok(new)
}

/// make_new() of a path without such a `..`; without a mode, `path` is made
/// as what is above it.
fn make_missing(path: &Path, mode: Option<Mode>) -> io::Result<Option<OwnedFd>> {
    let (false, Some(parent)) = (path.exists(), path.parent()) else {
        return Ok(None);
    };
    make_missing(parent, None)?;
    let Some(name) = path.file_name() else {
        return Ok(None); // `..`, there by now
    };
    let dir = open_file(parent, libc::O_PATH | libc::O_DIRECTORY)?;
    match mkdirat(&dir, name, mode.map_or(Mode::from(0o777), |_| NEW)) {
        // Someone else has just made it.
        Err(Errno::EXIST) if path.exists() => return Ok(None),
        r => r?,
    }
    mode.map(|m| set_mode_of_new(&dir, name, m)).transpose()
}

/// Give `name` in `dir`, just made as NEW, its `mode`. The owner of `dir` may
/// have put something else there meanwhile: that stays as it is.
fn set_mode_of_new(dir: &OwnedFd, name: &OsStr, mode: Mode) -> io::Result<OwnedFd> {
    let new = openat(dir, name, WALK, Mode::empty())?;
    let is = fstat(&new)?.st_mode;
    // mkdir takes the setgid bit from `dir`.
    if FileType::from_raw_mode(is) != FileType::Directory || Mode::from(is) - Mode::SGID != NEW {
        return Err(io::Error::other(
            "not as mkdir was asked to make it, so its mode stays",
        ));
    }
    // An O_PATH descriptor takes no fchmod(); its /proc link does.
    chmod(format!("/proc/self/fd/{}", new.as_raw_fd()), mode)?;
    Ok(new)
}

/// Open `path` (O_PATH; it may be a file), of which no component may be a
/// symlink, root's own included. What is missing is made as mkdir -p does, and
/// if `path` itself is, it gets `mode` (whatever the umask), if there is one.
/// What is there already stays as it is.
pub fn make_canonical(path: &Path, mode: Option<Mode>) -> io::Result<OwnedFd> {
    let open = || {
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        match openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS) {
            Err(Errno::LOOP) => Err(io::Error::other("a symlink in the path")),
            r => Ok(r?),
        }
    };
    let (parent, name) = match (open(), path.parent(), path.file_name()) {
        (Err(e), Some(parent), Some(name)) if e.kind() == io::ErrorKind::NotFound => (parent, name),
        (r, ..) => return r,
    };
    let dir = make_canonical(parent, None)?;
    let made = mkdirat(&dir, name, mode.map_or(Mode::from(0o777), |_| NEW));
    match (made, mode) {
        // The directory can be used without its mode too (FAT has none).
        (Ok(()), Some(m)) => {
            if let Err(e) = set_mode_of_new(&dir, name, m) {
                eprintln!("uinitconverter: mode of {}: {e}", path.display());
            }
        }
        // EEXIST: someone else has just made it.
        (Ok(()) | Err(Errno::EXIST), _) => {}
        (Err(e), _) => return Err(e.into()),
    }
    open()
}

/// open(2) with `flags` (not O_NOFOLLOW; a new file is 0644), but a symlink
/// is followed only where only root or this process's user could have put it:
/// its directory is theirs, and so is the symlink. A directory that was a
/// user's can have become root's (LogsDirectory= of a unit with User=root)
/// with the user's symlinks still in it. The kernel opens the path, with
/// every symlink in it replaced by its target here and told to follow no
/// other, so all the rest (a "/" at the end, "..", the errors) is as open(2)
/// has it.
pub fn open_file(path: &Path, flags: i32) -> io::Result<OwnedFd> {
    let flags = OFlags::from_bits_retain(flags as u32) | OFlags::CLOEXEC;
    let rest = path.as_os_str().as_bytes().to_vec();
    let from = if rest.starts_with(b"/") { "/" } else { "." };
    open_from(open(from, WALK, Mode::empty())?, rest, flags)
}

/// open_file() of `rest`, what is left of a path, from `dir`.
fn open_from(mut dir: OwnedFd, mut rest: Vec<u8>, flags: OFlags) -> io::Result<OwnedFd> {
    let mode = Mode::from_raw_mode(if flags.contains(OFlags::CREATE) {
        0o644
    } else {
        0
    });
    let root = || open("/", WALK, Mode::empty());
    // At most 40 symlinks, as the kernel.
    for _ in 0..=40 {
        match openat2(&dir, &rest[..], flags, mode, ResolveFlags::NO_SYMLINKS) {
            Err(Errno::LOOP) => {}
            r => return Ok(r?),
        }
        // The first symlink: `name` in `dir`, with `after` behind it.
        let (name, link, owner, after) = loop {
            // None left: the path has changed since the open.
            let start = rest.iter().position(|&b| b != b'/').ok_or(Errno::LOOP)?;
            let len = rest[start..].iter().position(|&b| b == b'/');
            let end = len.map_or(rest.len(), |n| start + n);
            let (name, after) = (rest[start..end].to_vec(), rest[end..].to_vec());
            let next = openat(&dir, &name[..], WALK, Mode::empty())?;
            let st = fstat(&next)?;
            if FileType::from_raw_mode(st.st_mode) == FileType::Symlink {
                break (name, next, st.st_uid, after);
            }
            (dir, rest) = (next, after);
        };
        if !only_ours(&dir) || !our_uid(owner) {
            return Err(io::Error::other(format!(
                "{} is a symlink that isn't root's, or in a directory that isn't",
                String::from_utf8_lossy(&name)
            )));
        }
        // An error is a FUSE daemon's (root's) without statfs.
        let fs = fstatfs(&dir);
        if fs.is_ok_and(|fs| fs.f_type == libc::PROC_SUPER_MAGIC) {
            // /dev/stdout ends at /proc/self/fd/1, whose target (a pipe) has
            // no path: the kernel has to follow it.
            if after.is_empty() {
                return Ok(openat(&dir, &name[..], flags, mode)?);
            }
            let to = OFlags::PATH | OFlags::CLOEXEC;
            dir = openat(&dir, &name[..], to, Mode::empty())?;
            rest = b".".to_vec();
        } else if fs.is_ok_and(|fs| fs.f_flags as u64 & ST_NOSYMFOLLOW != 0) {
            return Err(Errno::LOOP.into());
        } else {
            rest = readlinkat(&link, c"", Vec::new())?.into_bytes();
            if rest.starts_with(b"/") {
                dir = root()?;
            }
        }
        rest.extend(after);
    }
    Err(Errno::LOOP.into())
}

/// Open the regular file `path` for reading if only root and this process's
/// user can change it or lead the path elsewhere: every directory on the way,
/// every symlink and the file are theirs, each checked on the descriptor the
/// walk goes on from. (An ACL that lets others write shows in the mode's group
/// bits.) A FIFO or a device isn't opened: that may block.
pub fn open_own(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(Errno::INVAL.into());
    }
    open_own_from(open("/", WALK, Mode::empty())?, path)
}

/// open_own(), a relative path from `dir`.
fn open_own_from(mut dir: OwnedFd, path: &Path) -> io::Result<File> {
    // What is left of the path, the next name last. A leading "/" is one.
    let names = |p: &Path| p.iter().rev().map(OsStr::to_owned).collect::<Vec<_>>();
    let mut rest = names(path);
    let mut links = 0;
    while let Some(name) = rest.pop() {
        let next = openat(&dir, &name, WALK, Mode::empty())?;
        let st = fstat(&next)?;
        let kind = FileType::from_raw_mode(st.st_mode);
        let link = kind == FileType::Symlink;
        if !our_uid(st.st_uid) || !link && !only_ours(&next) {
            let name = name.display();
            return Err(io::Error::other(format!("{name} isn't only root's")));
        }
        match kind {
            FileType::Directory => dir = next,
            FileType::Symlink if links < 40 => {
                links += 1;
                let to = readlinkat(&next, c"", Vec::new())?;
                rest.extend(names(Path::new(OsStr::from_bytes(to.as_bytes()))));
            }
            FileType::RegularFile if rest.is_empty() => {
                return File::open(format!("/proc/self/fd/{}", next.as_raw_fd()));
            }
            _ => break,
        }
    }
    Err(io::Error::other("not a regular file"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{lchown, symlink, MetadataExt, PermissionsExt};

    #[test]
    fn makes_a_link_only_where_nothing_else_is() {
        let base =
            std::env::temp_dir().join(format!("uinitconverter-dirlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("others")).unwrap();
        let link = |l: &str| make_link(&base, Path::new("a/b"), Path::new(l));
        let to = |l: &str| fs::read_link(base.join(l)).unwrap();
        make(&base, Path::new("a/b")).unwrap();
        for _ in 0..2 {
            link("l").unwrap();
            link("x/y/l").unwrap();
        }
        assert_eq!((to("l"), to("x/y/l")), ("a/b".into(), "../../a/b".into()));
        assert!(fs::metadata(base.join("x/y/l")).unwrap().is_dir());
        // What is there stays: a directory, a file, a link elsewhere or to
        // the same place by another path.
        fs::create_dir(base.join("dir")).unwrap();
        fs::write(base.join("file"), "f").unwrap();
        symlink("others", base.join("else")).unwrap();
        symlink(base.join("a/b"), base.join("abs")).unwrap();
        for l in ["dir", "file", "else", "abs"] {
            let e = link(l).unwrap_err();
            assert!(e.contains("File exists"), "{e}");
        }
        assert_eq!(to("else"), Path::new("others"));
        assert_eq!(fs::read(base.join("file")).unwrap(), b"f");
        assert!(link("../l").is_err() && link("..").is_err());
        // Not through what a user could have put in a directory of theirs.
        fs::set_permissions(base.join("others"), fs::Permissions::from_mode(0o777)).unwrap();
        symlink("../dir", base.join("others/way")).unwrap();
        assert!(link("others/way/l").is_err());
        assert!(!base.join("dir/l").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn follows_only_symlinks_in_our_own_directories() {
        let d = std::env::temp_dir().join(format!("uinitconverter-owndir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("target")).unwrap();
        fs::create_dir_all(d.join("base/svc")).unwrap();
        fs::set_permissions(d.join("base"), fs::Permissions::from_mode(0o755)).unwrap();
        let ino = |fd: &OwnedFd| fstat(fd).unwrap().st_ino;
        let base = d.join("base");

        let (fd, made) = make(&base, Path::new("a/b")).unwrap();
        assert!(made && !make(&base, Path::new("a/b")).unwrap().1);
        assert_eq!(ino(&fd), fs::metadata(base.join("a/b")).unwrap().ino());

        // The admin's symlink, in a directory only we can write.
        let target = fs::metadata(d.join("target")).unwrap().ino();
        symlink(d.join("target"), base.join("moved")).unwrap();
        assert_eq!(ino(&make(&base, Path::new("moved")).unwrap().0), target);

        // In a directory others can write (as one of another user's).
        symlink(d.join("target"), base.join("svc/data")).unwrap();
        fs::set_permissions(base.join("svc"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(make(&base, Path::new("svc/data")).is_err());
        assert!(make(&base, Path::new("svc/data/x")).is_err());
        // Nor does our own symlink lead through theirs.
        symlink("svc/data", base.join("chain")).unwrap();
        symlink("moved", base.join("again")).unwrap();
        assert!(make(&base, Path::new("chain/x")).is_err());
        assert!(!d.join("target/x").exists());
        assert_eq!(ino(&make(&base, Path::new("again")).unwrap().0), target);

        assert!(make(&base, Path::new("../target")).is_err());

        // Who can lead a path elsewhere: nobody (as far as the directories
        // above the test's allow it), whoever can write in base/svc.
        assert!(others_parent(Path::new("/")).unwrap().is_none());
        // (In a user namespace "/" can be nobody's.)
        if our_uid(fs::metadata("/").unwrap().uid()) {
            assert!(others_parent(Path::new("/usr/bin")).unwrap().is_none());
        }
        let real = fs::canonicalize(base.join("svc")).unwrap();
        fs::create_dir_all(real.join("in/deep")).unwrap();
        for (p, at, name) in [("x", ".", "x"), ("in/deep", "in", "deep")] {
            let path = real.join(p);
            let (dir, n) = others_parent(&path).unwrap().unwrap();
            assert_eq!(ino(&dir), fs::metadata(real.join(at)).unwrap().ino());
            assert_eq!(n, name);
        }
        assert!(others_parent(&real.join("data/x")).is_err()); // a symlink
        assert!(others_parent(Path::new("/usr/../etc")).is_err());

        // Where a path leads can't change: also of one that is missing.
        if our_uid(fs::metadata("/").unwrap().uid()) {
            for p in ["/", "/usr/bin", "/usr/bin/", "/usr/no/such"] {
                assert!(is_fixed(Path::new(p)), "{p}");
            }
        }
        assert!(!is_fixed(Path::new("/usr/../etc")));
        for p in ["in/deep", "no/such", "data", "data/x"] {
            assert!(!is_fixed(&real.join(p)), "{p}");
        }

        // remove() takes the same way, and only what it was asked to.
        fs::create_dir_all(d.join("target/in/deep")).unwrap();
        assert!(remove(&base, Path::new("svc/data/in")).is_err());
        assert!(remove(&base, Path::new("chain/in")).is_err());
        assert!(remove(&base, Path::new("../target/in")).is_err());
        assert!(remove(&base, Path::new("")).is_err());
        assert!(d.join("target/in/deep").exists());
        remove(&base, Path::new("moved/in")).unwrap();
        assert!(!d.join("target/in").exists() && d.join("target").exists());
        remove(&base, Path::new("a")).unwrap();
        assert!(!base.join("a").exists() && base.join("svc").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    const FLAGS: [i32; 4] = [
        libc::O_RDONLY,
        libc::O_WRONLY | libc::O_CREAT,
        libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
    ];

    /// `NAME`/{file, dir/inner}, all of them only ours to change.
    fn tree(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("uinitconverter-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("dir")).unwrap();
        for p in [&d, &d.join("dir")] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(d.join("file"), "file\n").unwrap();
        fs::write(d.join("dir/inner"), "inner\n").unwrap();
        d
    }

    #[test]
    fn opens_as_open2_in_our_own_directories() {
        let d = tree("open-file");
        for (link, target) in [
            ("lfile", "file"),
            ("labs", d.join("file").to_str().unwrap()),
            ("lslash", "file/"),
            ("ldir", "dir"),
            ("lup", "dir/../file"),
            ("ltwo", "ldir/../lfile"),
            ("lmissing", "missing"),
            ("loop", "loop"),
            ("dir/up", "../file"),
        ] {
            symlink(target, d.join(link)).unwrap();
        }
        // Chains of 40 and of 41 symlinks.
        symlink("file", d.join("n1")).unwrap();
        for i in 2..=41 {
            symlink(format!("n{}", i - 1), d.join(format!("n{i}"))).unwrap();
        }
        let mut paths: Vec<String> = [
            "file file/ file/. file/x missing missing/ missing/x dir dir/ dir//inner",
            "dir/../file dir/new lfile lfile/ lfile/. labs labs/ lslash lup ltwo",
            "ldir ldir/ ldir/. ldir/inner ldir/inner/ ldir/up ldir/up/ ldir/../lfile",
            "ldir/new ldir/new/ lmissing lmissing/ loop loop/x n40 n41",
        ]
        .iter()
        .flat_map(|line| line.split(' '))
        .map(|p| format!("{}/{p}", d.display()))
        .collect();
        // As /dev/stdout: a pipe, and a directory, by their descriptors.
        let (r, w) = io::pipe().unwrap();
        let dir = fs::File::open(d.join("dir")).unwrap();
        for (fd, ends) in [
            (r.as_raw_fd(), &["", "/", "/x"][..]),
            (w.as_raw_fd(), &["", "/", "/x"]),
            (dir.as_raw_fd(), &["", "/", "/.", "/inner", "/up", "/new"]),
        ] {
            paths.extend(ends.iter().map(|end| format!("/dev/fd/{fd}{end}")));
        }
        paths.push("/dev/null".into());
        paths.push(String::new());

        // What was opened or the error, and what that did to the files.
        let outcome = |fd: io::Result<OwnedFd>| {
            let opened = fd
                .map(|fd| {
                    let fl = |cmd| unsafe { libc::fcntl(fd.as_raw_fd(), cmd) };
                    let to = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()));
                    let mode = fstat(&fd).unwrap().st_mode;
                    (to.unwrap(), mode, fl(libc::F_GETFL), fl(libc::F_GETFD))
                })
                .map_err(|e| e.raw_os_error());
            let files = ["file", "dir/inner", "missing", "dir/new"]
                .map(|p| fs::read_to_string(d.join(p)).ok());
            for new in ["missing", "dir/new"] {
                let _ = fs::remove_file(d.join(new));
            }
            fs::write(d.join("file"), "file\n").unwrap();
            fs::write(d.join("dir/inner"), "inner\n").unwrap();
            (opened, files)
        };
        let mut opened = 0;
        for path in &paths {
            for flags in FLAGS {
                let c = CString::new(path.as_str()).unwrap();
                let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC, 0o644) };
                let expected = outcome(if fd < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
                });
                opened += usize::from(expected.0.is_ok());
                let got = outcome(open_file(Path::new(path), flags));
                assert_eq!(got, expected, "{path} {flags:#o}");
            }
        }
        assert!(opened > 50, "{opened}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn opens_no_file_through_a_symlink_of_someone_elses() {
        let d = tree("open-file-planted");
        // Others can write it (as one of another user's).
        fs::create_dir(d.join("svc")).unwrap();
        fs::set_permissions(d.join("svc"), fs::Permissions::from_mode(0o777)).unwrap();
        for (link, target) in [
            ("svc/log", "../file"),
            ("svc/abs", d.join("file").to_str().unwrap()),
            ("svc/new", "../new"),
            ("svc/dir", "../dir"),
            ("svc/self", "real"),
            ("ours", "svc/log"),
            ("moved", "svc"),
        ] {
            symlink(target, d.join(link)).unwrap();
        }
        for flags in FLAGS {
            for p in "svc/log svc/log/ svc/abs svc/new svc/dir svc/dir/ svc/dir/inner svc/dir/new \
                      svc/dir/../file svc/self ours moved/log dir/../svc/log"
                .split(' ')
            {
                assert!(open_file(&d.join(p), flags).is_err(), "{p} {flags:#o}");
            }
        }
        let read = |p: &str| fs::read_to_string(d.join(p)).ok();
        assert_eq!(read("file").unwrap(), "file\n");
        assert_eq!(read("dir/inner").unwrap(), "inner\n");
        for new in ["new", "dir/new", "svc/real"] {
            assert_eq!(read(new), None);
        }

        // The service's log file itself, also by our own symlink to its
        // directory.
        for p in ["svc/real", "moved/real"] {
            let fd = open_file(&d.join(p), FLAGS[2]).unwrap();
            io::Write::write_all(&mut fs::File::from(fd), b"x").unwrap();
        }
        assert_eq!(read("svc/real").unwrap(), "xx");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn opens_own_files_only() {
        // Root's; /etc/os-release is a symlink. In a user namespace they are
        // nobody's.
        let paths = ["/etc/passwd", "/etc/os-release", "/usr/../etc/passwd"];
        let roots = fs::metadata("/").unwrap().uid() == 0;
        for p in paths.into_iter().filter(|_| roots) {
            let own = open_own(Path::new(p)).and_then(io::read_to_string);
            assert_eq!(own.unwrap(), fs::read_to_string(p).unwrap(), "{p}");
        }
        let d = tree("open-own");
        // The way there leads through /tmp.
        assert!(open_own(&d.join("file")).is_err());
        for p in ["/dev/null", "/etc", "/", "etc/passwd", ""] {
            assert!(open_own(Path::new(p)).is_err(), "{p}");
        }

        for (link, target) in [
            ("up", "dir/../file"),
            ("dir/back", "../ldir/inner"),
            ("ldir", "dir"),
            ("loop", "loop"),
            ("lfifo", "fifo"),
            ("lmissing", "missing"),
        ] {
            symlink(target, d.join(link)).unwrap();
        }
        let fifo = CString::new(d.join("fifo").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let read = |p: &str| {
            let start = open(&d, WALK, Mode::empty()).unwrap();
            open_own_from(start, Path::new(p)).and_then(io::read_to_string)
        };
        let all = "file up dir/inner dir/back ldir/inner ldir/../file".split(' ');
        for p in all.clone() {
            assert!(read(p).is_ok(), "{p}: {:?}", read(p));
        }
        assert_eq!(read("up").unwrap(), "file\n");
        // These don't block either.
        for p in ["fifo", "lfifo", "dir", "loop", "file/x"] {
            assert!(read(p).is_err(), "{p}");
        }
        for p in ["missing", "lmissing", "dir/missing"] {
            assert_eq!(read(p).unwrap_err().kind(), io::ErrorKind::NotFound, "{p}");
        }
        // Others can write the file, then the directory (the mode's group bits
        // are an ACL's mask, too).
        for m in [0o620, 0o602] {
            set_mode(&d.join("file"), m);
            assert!(read("file").is_err() && read("up").is_err(), "{m:o}");
        }
        set_mode(&d.join("file"), 0o600);
        for m in [0o775, 0o757, 0o1777] {
            set_mode(&d.join("dir"), m);
            for p in all.clone().filter(|p| *p != "file") {
                assert!(read(p).is_err(), "{p} {m:o}");
            }
            assert!(read("file").is_ok());
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// Needs root: unshare --map-root-user --map-auto cargo test own_nothing
    #[test]
    fn opens_as_own_nothing_of_another_user() {
        let d = tree("open-own-left");
        symlink("file", d.join("link")).unwrap();
        let read = |p: &str| open_own_from(open(&d, WALK, Mode::empty()).unwrap(), Path::new(p));
        for p in ["link", "dir/inner", "file"] {
            assert!(read(p).is_ok(), "{p}");
        }
        if lchown(d.join("link"), Some(1), Some(1)).is_ok() {
            lchown(d.join("dir"), Some(1), Some(1)).unwrap();
            assert!(read("link").is_err() && read("dir/inner").is_err());
            assert!(read("file").is_ok());
            lchown(d.join("file"), Some(1), Some(1)).unwrap();
            assert!(read("file").is_err());
        } else {
            eprintln!("not root, skipping");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().mode() & 0o7777
    }

    fn set_mode(p: &Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_new_directory_gets_its_mode() {
        let d = tree("make-new");
        // What mkdir -p gives the directories above.
        fs::create_dir(d.join("above")).unwrap();
        let above = mode(&d.join("above"));
        for parent in [0o755, 0o777, 0o2777] {
            set_mode(&d.join("dir"), parent);
            for m in [0o700, 0o755, 0o777, 0o1777, 0o2770] {
                // The path, the directory it is in the end, another new one.
                for (path, end, other) in [
                    ("a", "a", None),
                    ("a/b/c/", "a/b/c", Some("a/b")),
                    ("a/b/../c", "a/c", Some("a/b")),
                    ("a/b/..", "a", Some("a/b")),
                    ("a/b/c/../..", "a", Some("a/b/c")),
                    ("a/../a", "a", None),
                    ("a/b/../../../dir/a/./c", "a/c", Some("a/b")),
                ] {
                    let p = d.join("dir").join(path);
                    let new = make_new(&p, Mode::from(m)).unwrap().unwrap();
                    assert_eq!(fstat(&new).unwrap().st_ino, fs::metadata(&p).unwrap().ino());
                    assert_eq!(mode(&d.join("dir").join(end)), m, "{path} in {parent:o}");
                    if let Some(o) = other {
                        assert_eq!(mode(&d.join("dir").join(o)) & 0o777, above, "{path}: {o}");
                    }
                    fs::remove_dir_all(d.join("dir/a")).unwrap();
                }
            }
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// What is there already doesn't change, nor what others' symlinks lead to.
    #[test]
    fn make_new_changes_only_what_it_makes() {
        let d = tree("make-new-planted");
        let svc = d.join("svc");
        fs::create_dir_all(svc.join("old")).unwrap();
        for (p, m) in [("dir", 0o700), ("svc/old", 0o2700), ("file", 0o600)] {
            set_mode(&d.join(p), m);
        }
        for (link, target) in [
            ("queue", "../dir"),
            ("shadow", "../file"),
            ("new", "../dir/new"),
        ] {
            symlink(target, svc.join(link)).unwrap();
        }
        let make = |p: &str| make_new(&d.join(p), Mode::from(0o2777));
        // As the admin's directory, then as the service's user's.
        for parent in [0o755, 0o777] {
            set_mode(&svc, parent);
            for p in ["svc/old", "svc/queue", "svc/shadow", "file", "svc/old/.."] {
                assert!(make(p).unwrap().is_none(), "{p}");
            }
            for p in ["svc/new", "svc/new/x", "file/x"] {
                assert!(make(p).is_err(), "{p}");
            }
            // Only the last of these isn't there, and it isn't the path's end.
            assert!(make("svc/old/x/..").unwrap().is_none());
            fs::remove_dir(svc.join("old/x")).unwrap();
            assert_eq!(mode(&svc), parent);
        }
        for p in ["svc/queue/x", "svc/queue/x/y", "svc/queue/../x"] {
            assert!(make(p).is_err(), "{p}");
        }

        // Not what was put in the new one's place either.
        let dir = open(&svc, WALK, Mode::empty()).unwrap();
        for name in ["old", "queue", "shadow"] {
            assert!(set_mode_of_new(&dir, OsStr::new(name), Mode::from(0o777)).is_err());
        }
        assert_eq!(mode(&svc.join("old")), 0o2700);
        assert_eq!(mode(&d.join("dir")), 0o700);
        assert_eq!(mode(&d.join("file")), 0o600);
        assert_eq!(fs::read_dir(d.join("dir")).unwrap().count(), 1);
        assert!(!d.join("x").exists());

        // The admin's symlink is followed.
        set_mode(&svc, 0o755);
        make_new(&svc.join("queue/x"), Mode::from(0o750)).unwrap();
        assert_eq!(mode(&d.join("dir/x")), 0o750);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn make_canonical_follows_no_symlink() {
        let d = fs::canonicalize(tree("make-canonical")).unwrap();
        set_mode(&d.join("dir"), 0o2700);
        symlink("dir", d.join("last")).unwrap();
        symlink("missing", d.join("dangling")).unwrap();
        let make = |p: &str, m: u32| make_canonical(&d.join(p), Some(Mode::from(m)));

        // Our own symlinks, in a directory only we can write.
        for p in ["last", "last/", "last/inner", "last/new", "last/new/x"] {
            let e = make(p, 0o777).unwrap_err().to_string();
            assert_eq!(e, "a symlink in the path", "{p}");
        }
        for p in ["dangling", "dangling/x"] {
            assert!(make(p, 0o777).is_err(), "{p}");
        }
        assert!(!d.join("missing").exists());

        // What is there: a directory, a file.
        for (p, m) in [("dir", 0o2700), ("dir/inner", mode(&d.join("dir/inner")))] {
            let ino = fstat(make(p, 0o777).unwrap()).unwrap().st_ino;
            assert_eq!(ino, fs::metadata(d.join(p)).unwrap().ino());
            assert_eq!(mode(&d.join(p)), m, "{p}");
        }
        assert!(make("file/x", 0o777).is_err());
        assert_eq!(fs::read_dir(d.join("dir")).unwrap().count(), 1);

        // Only the last one gets the mode; without one it is as those above.
        fs::create_dir(d.join("plain")).unwrap();
        let plain = mode(&d.join("plain"));
        for m in [0o700, 0o777, 0o1777] {
            let new = make("a/b/c/", m).unwrap();
            assert_eq!(fstat(&new).unwrap().st_mode & 0o7777, m);
            assert_eq!(mode(&d.join("a/b/c")), m);
            assert_eq!([mode(&d.join("a")), mode(&d.join("a/b"))], [plain; 2]);
            fs::remove_dir_all(d.join("a")).unwrap();
        }
        make_canonical(&d.join("a/b"), None).unwrap();
        assert_eq!(mode(&d.join("a/b")), plain);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Needs root, as the next one: a directory that was a user's is root's now.
    #[test]
    fn makes_nothing_through_what_a_user_left_in_a_directory() {
        let d = tree("make-left");
        symlink("dir", d.join("planted")).unwrap();
        symlink("dir", d.join("ours")).unwrap();
        if lchown(d.join("planted"), Some(1), Some(1)).is_ok() {
            assert!(make(&d, Path::new("planted")).is_err());
            assert!(make(&d, Path::new("planted/new")).is_err());
            assert!(!d.join("dir/new").exists());
            assert!(make(&d, Path::new("ours/new")).is_ok());
        } else {
            eprintln!("not root, skipping");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// Needs root: unshare --map-root-user --map-auto cargo test what_a_user_left
    #[test]
    fn opens_no_file_through_what_a_user_left_in_a_directory() {
        let d = tree("open-file-left");
        fs::create_dir(d.join("sub")).unwrap();
        symlink("../file", d.join("sub/ours")).unwrap();
        symlink("file", d.join("planted")).unwrap();
        symlink("file", d.join("ours")).unwrap();
        if lchown(d.join("planted"), Some(1), Some(1)).is_ok() {
            lchown(d.join("sub"), Some(1), Some(1)).unwrap();
            for flags in FLAGS {
                assert!(open_file(&d.join("planted"), flags).is_err());
                assert!(open_file(&d.join("sub/ours"), flags).is_err());
            }
            assert_eq!(fs::read_to_string(d.join("file")).unwrap(), "file\n");
            assert!(open_file(&d.join("ours"), FLAGS[2]).is_ok());
        } else {
            eprintln!("not root, skipping");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn knows_who_mounted_a_fuse_filesystem() {
        let info = "\
            30 1 0:26 / / rw,relatime shared:1 - virtiofs root rw\n\
            31 30 0:27 / /srv rw shared:2 master:3 - fuse.mergerfs a:b rw,user_id=0,group_id=0,allow_other\n\
            310 30 0:28 / /var/log/foo rw - fuse.x user_id=0\\040- rw,user_id=981,group_id=981,allow_other\n";
        assert!(mounted_by_root(info, 30));
        assert!(mounted_by_root(info, 31));
        assert!(!mounted_by_root(info, 310));
        // Not there: unknown.
        assert!(!mounted_by_root(info, 3));
        assert!(!mounted_by_root("", 30));
    }
}
