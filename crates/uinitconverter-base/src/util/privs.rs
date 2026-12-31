//! Giving up what a root process doesn't need.

pub use rustix::thread::CapabilitySet;
use rustix::thread::{capabilities, set_capabilities, set_no_new_privs, CapabilitySets};

/// Keep only these capabilities (of those there are), for good: no exec
/// brings others back (no_new_privs). For the calling thread and those it
/// starts later, so before any other. The process stays root's: its files
/// are still open to it, and so is initconvertd. A failure is only said: a
/// timer that runs with too much is better than none.
pub fn keep_capabilities(keep: CapabilitySet) {
    let r = set_no_new_privs(true).and_then(|()| {
        let left = capabilities(None)?.permitted & keep;
        set_capabilities(
            None,
            CapabilitySets {
                effective: left,
                permitted: left,
                inheritable: CapabilitySet::empty(),
            },
        )
    });
    if let Err(e) = r {
        eprintln!("uinitconverter: cannot give up capabilities: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // An ordinary user has none to give up: then the test runs itself again
    // as root of a user namespace, where there may be one. In a thread, as
    // both are a thread's own.
    #[test]
    fn keeps_only_these() {
        let had = capabilities(None).unwrap().permitted;
        let root = |args: &[&str]| {
            let mut c = std::process::Command::new("unshare");
            c.arg("-r").args(args).stdout(std::process::Stdio::null());
            c.status().is_ok_and(|s| s.success())
        };
        if had.is_empty() && root(&["true"]) {
            let me = std::env::current_exe().unwrap();
            let name = "util::privs::tests::keeps_only_these";
            assert!(root(&[me.to_str().unwrap(), "--exact", name]));
            return;
        }
        std::thread::spawn(move || {
            keep_capabilities(CapabilitySet::DAC_READ_SEARCH);
            let now = capabilities(None).unwrap();
            assert_eq!(now.permitted, had & CapabilitySet::DAC_READ_SEARCH);
            assert_eq!(now.effective, now.permitted);
            assert!(now.inheritable.is_empty());
            assert!(rustix::thread::no_new_privs().unwrap());
            keep_capabilities(CapabilitySet::empty());
            assert!(capabilities(None).unwrap().permitted.is_empty());
        })
        .join()
        .unwrap();
    }
}
