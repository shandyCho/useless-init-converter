//! Paths of initconvert's own files that more than one of its commands use.
//! The tools' directory, the configuration and RUN_DIR/STATE_DIR's
//! defaults are in uinitconverter-base's config.

/// What the package installs for this command and the boot steps.
pub const SHARE: &str = "/usr/share/uinitconverter";

/// Extra kernel options for the s6 boot entry: `initconvert init` writes
/// it, the kernel-install plugin (kinstall) reads it.
pub const BOOT_OPTIONS: &str = "/etc/uinitconverter/boot-options";
/// "s6" keeps the s6 entry the default (`initconvert init --default-s6`);
/// written by init, read by kinstall.
pub const BOOT_DEFAULT_FILE: &str = "/etc/uinitconverter/boot-default";
/// The s6 entry boots with no systemd at all (`--boot-only-s6`); written
/// by init, read by kinstall.
pub const BOOT_ONLY_S6_FILE: &str = "/etc/uinitconverter/boot-only-s6";
/// An explicit --boot-only-s6=no (auto would otherwise decide again).
pub const BOOT_ONLY_S6_OFF_FILE: &str = "/etc/uinitconverter/boot-only-s6.off";
