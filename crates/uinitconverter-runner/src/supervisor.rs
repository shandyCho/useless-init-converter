//! What the runner asks of its supervisor, s6-supervise: whether the service
//! is still wanted up, and the supervised process of a service. (Readiness
//! goes the other way, on the notification-fd pipe: Runner::signal_ready.)

use crate::config::Config;
use crate::tools;

pub use uinitconverter_base::util::wanted_up;

/// Whether service ID is up (None: down or unknown) and, if so, the PID
/// s6-supervise runs for it (None when it gives none).
pub fn up_pid(cfg: &Config, id: &str) -> Option<Option<u32>> {
    use uinitconverter_base::util::{svstatus, SvRead};
    match svstatus(&cfg.live_dir.join("scandir").join(id)) {
        SvRead::Status(s) if s.up => return Some((s.pid > 0).then_some(s.pid)),
        SvRead::Status(_) | SvRead::NotSupervised => return None,
        SvRead::Unknown => {}
    }
    let out = std::process::Command::new(tools::path("s6-svstat"))
        .args(["-o", "up,pid"])
        .arg(cfg.live_dir.join("scandir").join(id))
        .output();
    let text = out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    match text.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["true", pid] => Some(pid.parse::<u32>().ok().filter(|&p| p > 0)),
        _ => None,
    }
}
