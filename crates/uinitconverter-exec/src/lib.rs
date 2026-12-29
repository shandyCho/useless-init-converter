//! How uinitconverter sets up a service's process, as systemd's exec context does:
//! sandboxing and namespaces, seccomp, cgroup BPF, cgroups, SELinux labels,
//! PAM sessions, listening sockets, command lines and conditions.

pub use uinitconverter_base::{config, loader, mountunit, state, unit, util};

pub mod bpf;
pub mod cgroup;
pub mod conditions;
pub mod envfile;
pub mod execcmd;
pub mod pam;
pub mod sandbox;
pub mod seccomp;
pub mod selinux;
pub mod socket;

/// A service unit from its text, for the tests.
#[cfg(test)]
fn test_unit(text: &str) -> loader::Unit {
    let mut file = unit::UnitFile::default();
    file.parse_str(text);
    loader::Unit {
        id: "t.service".into(),
        names: vec!["t.service".into()],
        fragment: None,
        dropins: Vec::new(),
        load_state: loader::LoadState::Loaded,
        load_error: None,
        file,
    }
}
