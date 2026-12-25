//! A small inotify wrapper (path units, the daemon's state watch).

use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;

pub use rustix::fs::inotify::WatchFlags;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags};

pub struct Inotify {
    fd: OwnedFd,
}

/// What Inotify::drain() read: any event, a write-type one, a modify one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Events {
    pub any: bool,
    pub changed: bool,
    pub modified: bool,
}

impl AsRawFd for Inotify {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl Inotify {
    pub fn new() -> Option<Inotify> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).ok()?;
        Some(Inotify { fd })
    }

    /// Watching a path again returns the descriptor it has.
    pub fn watch(&self, p: &Path, mask: WatchFlags) -> Option<i32> {
        inotify::add_watch(&self.fd, p, mask).ok()
    }

    pub fn unwatch(&self, wd: i32) {
        let _ = inotify::remove_watch(&self.fd, wd);
    }

    /// Read every event there is; never blocks.
    pub fn drain(&self) -> Events {
        let write_type = ReadFlags::CLOSE_WRITE
            | ReadFlags::CREATE
            | ReadFlags::DELETE
            | ReadFlags::MOVED_TO
            | ReadFlags::MOVED_FROM
            | ReadFlags::ATTRIB
            | ReadFlags::DELETE_SELF
            | ReadFlags::MOVE_SELF;
        let mut buf = [MaybeUninit::uninit(); 8192];
        let mut events = inotify::Reader::new(&self.fd, &mut buf);
        let mut e = Events::default();
        while let Ok(ev) = events.next() {
            e.any = true;
            e.changed |= ev.events().intersects(write_type);
            e.modified |= ev.events().contains(ReadFlags::MODIFY);
        }
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn mask() -> WatchFlags {
        WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::CLOSE_WRITE | WatchFlags::MODIFY
    }

    fn drain(ino: &Inotify) -> (bool, bool, bool) {
        let e = ino.drain();
        (e.any, e.changed, e.modified)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "uinitconverter-inotify-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn inotify_sorts_the_events() {
        let d = temp_dir("sort");
        let ino = Inotify::new().unwrap();
        assert!(ino.watch(&d, mask()).is_some());
        // Nothing yet: returns at once.
        assert_eq!(drain(&ino), (false, false, false));

        let f = d.join("f");
        fs::write(&f, "1").unwrap();
        let (any, changed, _) = drain(&ino);
        assert!(any && changed, "a new file is a change");

        // Written and left open: IN_MODIFY without IN_CLOSE_WRITE.
        use std::io::Write;
        let mut open = fs::OpenOptions::new().append(true).open(&f).unwrap();
        drain(&ino);
        open.write_all(b"2").unwrap();
        assert_eq!(drain(&ino), (true, false, true));
        drop(open);
        assert_eq!(drain(&ino), (true, true, false), "closed after writing");

        fs::remove_file(&f).unwrap();
        let (any, changed, _) = drain(&ino);
        assert!(any && changed, "a removed file is a change");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn inotify_drains_more_than_one_buffer() {
        let d = temp_dir("drain");
        let ino = Inotify::new().unwrap();
        assert!(ino.watch(&d, mask()).is_some());
        // Long names, so the events take several reads of the 8 KiB buffer.
        for i in 0..200 {
            fs::write(d.join(format!("{i:0>200}")), "").unwrap();
        }
        assert!(ino.drain().any);
        assert_eq!(drain(&ino), (false, false, false), "all read at once");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn inotify_watches_can_go_and_be_refused() {
        let d = temp_dir("watch");
        let ino = Inotify::new().unwrap();
        let wd = ino.watch(&d, mask()).unwrap();
        assert_eq!(
            ino.watch(&d, mask()),
            Some(wd),
            "the same path keeps its descriptor"
        );
        assert!(ino.watch(&d.join("missing"), mask()).is_none());
        assert!(ino.watch(Path::new("bad\0path"), mask()).is_none());
        ino.unwatch(wd);
        // Removing a watch queues IN_IGNORED: not a change.
        assert_eq!(drain(&ino), (true, false, false));
        fs::write(d.join("f"), "").unwrap();
        assert_eq!(drain(&ino), (false, false, false));
        let _ = fs::remove_dir_all(&d);
    }
}
