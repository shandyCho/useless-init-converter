//! The s6 initramfs (initconvert init --boot-only-s6=yes), in Rust (rule 6):
//! the builder (`initconvert mkinitramfs`, also reached as
//! /usr/libexec/uinitconverter/mkinitramfs, a link here) and the two steps
//! inside the image (`initconvert initramfs root|switch`, the run of the
//! rootfs service and s6-svscan's finish). s6-svscan is the image's PID 1
//! (its /init is execline), mdevd loads the drivers; no systemd and no
//! dracut run at boot: dracut-install only copies binaries with their
//! libraries and kernel modules with their dependencies at build time.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{symlink, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{exit, Child, Command, Stdio};
use std::time::Duration;

mod build;
mod image;

pub use build::*;
use image::*;

pub fn main(args: &[String]) -> ! {
    match args.first().map(String::as_str).unwrap_or("") {
        "root" => root(),
        "switch" => switch(),
        _ => {
            eprintln!("usage: initconvert initramfs root|switch");
            exit(100)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_and_crypttab() {
        assert_eq!(blkid_spec("/dev/disk/by-uuid/x"), "UUID=x");
        assert_eq!(blkid_spec("/dev/disk/by-partlabel/root"), "PARTLABEL=root");
        assert_eq!(blkid_spec("/dev/vda2"), "/dev/vda2");
        let ct = "# c\nluks-aaa UUID=aaa none discard,tries=1\nother UUID=ccc none\n";
        assert_eq!(crypt_opts(ct, "aaa", "x"), ["--allow-discards"]);
        assert!(crypt_opts(ct, "ccc", "other").is_empty());
        assert!(wants_luks(ct, ""));
        assert!(wants_luks("", "ro rd.luks.uuid=x"));
        assert!(!wants_luks("# only\n\n", "ro"));
        assert_eq!(init_args("a\n\nb c\n"), ["a", "b c"]);
    }
}
