//! Unit lookup: search path, aliases, templates, masking, drop-ins, specifiers.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::unit::UnitFile;
use crate::util;

pub const UNIT_SUFFIXES: &[&str] = &[
    "service",
    "socket",
    "target",
    "timer",
    "path",
    "mount",
    "automount",
    "swap",
    "slice",
    "scope",
    "device",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    Loaded,
    NotFound,
    Masked,
    BadSetting,
}

impl LoadState {
    pub fn as_str(&self) -> &'static str {
        match self {
            LoadState::Loaded => "loaded",
            LoadState::NotFound => "not-found",
            LoadState::Masked => "masked",
            LoadState::BadSetting => "bad-setting",
        }
    }

    pub fn parse(s: &str) -> Option<LoadState> {
        [
            LoadState::Loaded,
            LoadState::NotFound,
            LoadState::Masked,
            LoadState::BadSetting,
        ]
        .into_iter()
        .find(|l| l.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    /// Canonical name (alias symlinks resolved, instance applied).
    pub id: String,
    /// All names this unit is known by (id first).
    pub names: Vec<String>,
    pub fragment: Option<PathBuf>,
    pub dropins: Vec<PathBuf>,
    pub load_state: LoadState,
    pub load_error: Option<String>,
    pub file: UnitFile,
}

/// Parsed pieces of a unit name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitName<'a> {
    pub prefix: &'a str,
    pub instance: Option<&'a str>,
    pub suffix: &'a str,
    pub is_template: bool,
}

/// The longest unit name (systemd's UNIT_NAME_MAX, without its NUL).
pub const NAME_MAX: usize = 255;

/// None for what systemd's unit_name_is_valid() refuses: longer than
/// NAME_MAX, or with anything but ASCII letters, digits and `:-_.\@`.
pub fn parse_name(name: &str) -> Option<UnitName<'_>> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b":-_.\\@".contains(&b);
    if name.len() > NAME_MAX || !name.bytes().all(valid) {
        return None;
    }
    let (stem, suffix) = name.rsplit_once('.')?;
    if !UNIT_SUFFIXES.contains(&suffix) || stem.is_empty() {
        return None;
    }
    match stem.split_once('@') {
        Some((prefix, inst)) if !prefix.is_empty() => Some(UnitName {
            prefix,
            instance: (!inst.is_empty()).then_some(inst),
            suffix,
            is_template: inst.is_empty(),
        }),
        Some(_) => None,
        None => Some(UnitName {
            prefix: stem,
            instance: None,
            suffix,
            is_template: false,
        }),
    }
}

pub fn unit_type(name: &str) -> &str {
    name.rsplit_once('.').map(|(_, s)| s).unwrap_or("")
}

/// "foo@bar.service" -> "foo@.service"
pub fn template_of(name: &str) -> Option<String> {
    let n = parse_name(name)?;
    n.instance.map(|_| format!("{}@.{}", n.prefix, n.suffix))
}

/// A dependency that names a template without an instance
/// (`Requires=gnome-session-manager@.service` in gnome-session@.target)
/// gets the referencing unit's instance, or its name when it has none, as
/// systemd's resolve_template() does.
pub fn resolve_template(dep: &str, of: &str) -> String {
    let Some(d) = parse_name(dep).filter(|d| d.is_template) else {
        return dep.to_string();
    };
    let inst = match parse_name(of) {
        Some(UnitName {
            instance: Some(i), ..
        }) => i.to_string(),
        Some(o) => o.prefix.to_string(),
        None => return dep.to_string(),
    };
    format!("{}@{inst}.{}", d.prefix, d.suffix)
}

/// DefaultTimeoutStartSec=, DefaultTimeoutStopSec= and DefaultDeviceTimeoutSec=
/// as Fedora builds systemd. The ones in system.conf aren't read.
pub const DEFAULT_TIMEOUT_USEC: u64 = 45_000_000;

/// For mounts and swaps: s6-rc ends these itself at its limit, and the boot
/// goes on without them, so a slow disk gets longer.
pub const MOUNT_TIMEOUT_USEC: u64 = 90_000_000;

impl Unit {
    /// Dependency names under `key` in [Unit], templates resolved
    /// (resolve_template).
    pub fn deps(&self, key: &str) -> Vec<String> {
        self.get_words("Unit", key)
            .into_iter()
            .map(|d| resolve_template(&d, &self.id))
            .collect()
    }
}

fn is_dev_null(p: &Path) -> bool {
    fs::read_link(p)
        .map(|t| t == Path::new("/dev/null"))
        .unwrap_or(false)
}

/// Find the file for `name` in the search path; returns (path, masked).
fn find_fragment(cfg: &Config, name: &str) -> Option<(PathBuf, bool)> {
    for dir in &cfg.unit_path {
        let p = dir.join(name);
        if fs::symlink_metadata(&p).is_ok() {
            if is_dev_null(&p) {
                return Some((p, true));
            }
            if p.is_file() {
                return Some((p, false));
            }
        }
    }
    None
}

/// The name that the symlink `link` makes its own another name of, by
/// systemd's rules: a file of the search path (`dirs`) and of the same type,
/// a template's for a template or an instance.
fn alias_target(link: &Path, dirs: &[PathBuf]) -> Option<String> {
    let to = link.parent()?.join(fs::read_link(link).ok()?);
    let (name, target) = (link.file_name()?.to_str()?, to.file_name()?.to_str()?);
    let (n, t) = (parse_name(name)?, parse_name(target)?);
    let fits = if t.is_template {
        n.is_template || n.instance.is_some()
    } else {
        !n.is_template && n.instance == t.instance
    };
    (name != target
        && n.suffix == t.suffix
        && fits
        && (to.parent() == link.parent() || dirs.contains(&fs::canonicalize(to.parent()?).ok()?)))
    .then(|| target.to_string())
}

pub struct Loader<'a> {
    pub cfg: &'a Config,
    links: OnceCell<BTreeMap<String, Option<String>>>,
}

impl<'a> Loader<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Loader {
            cfg,
            links: OnceCell::new(),
        }
    }

    /// The names of the files that find_fragment() finds, each with the name
    /// it is an alias of, if it is one. Read once per Loader.
    fn links(&self) -> &BTreeMap<String, Option<String>> {
        self.links.get_or_init(|| {
            let path = &self.cfg.unit_path;
            let dirs: Vec<PathBuf> = path.iter().flat_map(fs::canonicalize).collect();
            let mut out = BTreeMap::new();
            for e in path.iter().flat_map(fs::read_dir).flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_dir() || parse_name(&name).is_none() || out.contains_key(&name) {
                    continue;
                }
                let mut target = None;
                if kind.is_symlink() {
                    let link = e.path();
                    if link.is_file() {
                        target = alias_target(&link, &dirs);
                    } else if !is_dev_null(&link) {
                        continue;
                    }
                }
                out.insert(name, target);
            }
            out
        })
    }

    /// The id of the unit that `name` is a name of: `name` itself, or what
    /// its symlink, or its template's, leads to.
    fn canonical(&self, name: &str) -> String {
        let links = self.links();
        let mut id = name.to_string();
        // Files of the same names in several directories can lead in a circle.
        for _ in 0..8 {
            let target = match links.get(&id) {
                Some(t) => t.as_ref(),
                None => template_of(&id).and_then(|t| links.get(&t)?.as_ref()),
            };
            let Some(target) = target else { break };
            id = match parse_name(&id) {
                Some(n) if n.instance.is_some() => resolve_template(target, &id),
                _ => target.clone(),
            };
        }
        id
    }

    /// The other names of the unit `id`.
    fn aliases(&self, id: &str) -> Vec<String> {
        let instance = parse_name(id).is_some_and(|n| n.instance.is_some());
        let links = self.links().iter().filter(|(_, target)| target.is_some());
        links
            .map(|(name, _)| match instance {
                true => resolve_template(name, id),
                false => name.clone(),
            })
            .filter(|name| name != id && self.canonical(name) == id)
            .collect()
    }

    pub fn load(&self, name: &str) -> Unit {
        let mut unit = Unit {
            id: name.to_string(),
            names: vec![name.to_string()],
            fragment: None,
            dropins: Vec::new(),
            load_state: LoadState::NotFound,
            load_error: None,
            file: UnitFile::default(),
        };
        if parse_name(name).is_none() {
            unit.load_state = LoadState::BadSetting;
            unit.load_error = Some(format!("Invalid unit name \"{name}\""));
            return unit;
        }

        unit.id = self.canonical(name);
        if unit.id != name {
            unit.names = vec![unit.id.clone(), name.to_string()];
        }
        let lookup = find_fragment(self.cfg, &unit.id)
            .or_else(|| find_fragment(self.cfg, &template_of(&unit.id)?));
        let Some((path, masked)) = lookup else {
            // A slice needs no file, as in systemd: user-1000.slice has only
            // the drop-ins of user-.slice.d.
            if unit.utype() == "slice" {
                self.add_dropins(&mut unit);
                unit.load_state = LoadState::Loaded;
            }
            return unit;
        };
        if masked {
            unit.load_state = LoadState::Masked;
            unit.fragment = Some(path);
            return unit;
        }
        let real = fs::canonicalize(&path).unwrap_or(path);
        unit.fragment = Some(real.clone());

        if let Err(e) = unit.file.parse_file(&real) {
            unit.load_state = LoadState::BadSetting;
            unit.load_error = Some(format!("{}: {e}", real.display()));
            return unit;
        }
        self.add_dropins(&mut unit);
        unit.file.imply_dynamic_user();
        unit.load_state = LoadState::Loaded;
        unit
    }

    fn add_dropins(&self, unit: &mut Unit) {
        unit.dropins = self
            .entries(&unit.id, "d", |n| n.ends_with(".conf"))
            .into_values()
            .collect();
        for d in unit.dropins.clone() {
            if let Err(e) = unit.file.parse_file(&d) {
                eprintln!("uinitconverter: {}: {e}", d.display());
            }
        }
    }

    /// The slices with a file or drop-ins of their own; `user-.slice` stands
    /// for every slice of that prefix.
    pub fn slices(&self) -> BTreeSet<String> {
        let entries = self.cfg.unit_path.iter().flat_map(fs::read_dir).flatten();
        entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .map(|n| n.strip_suffix(".d").unwrap_or(&n).to_string())
            .filter(|n| n.ends_with(".slice") && parse_name(n).is_some())
            .collect()
    }

    /// What the directories NAME.KIND/ of the unit `id` hold, by file name.
    /// As systemd orders them, the weakest first: the type's (service.d), each
    /// alias's, the id's. Of one name, a later directory of the search path is
    /// weaker, and in each the dash prefixes' (user-.slice.d for
    /// user-1000.slice, the shortest first) and the template's are weaker than
    /// the name's own. /dev/null hides the weaker files of its name.
    fn entries(&self, id: &str, kind: &str, keep: fn(&str) -> bool) -> BTreeMap<String, PathBuf> {
        let ty = unit_type(id);
        let mut dirs = vec![vec![format!("{ty}.{kind}")]];
        for name in self.aliases(id).iter().map(String::as_str).chain([id]) {
            let stem = name.split(['@', '.']).next().unwrap_or("");
            let mut of_name: Vec<String> = stem
                .match_indices('-')
                .map(|(i, _)| format!("{}-.{ty}.{kind}", &stem[..i]))
                .collect();
            of_name.extend(template_of(name).map(|t| format!("{t}.{kind}")));
            of_name.push(format!("{name}.{kind}"));
            dirs.push(of_name);
        }
        let mut out = BTreeMap::new();
        for of_name in &dirs {
            for base in self.cfg.unit_path.iter().rev() {
                for d in of_name {
                    let Ok(rd) = fs::read_dir(base.join(d)) else {
                        continue;
                    };
                    for e in rd.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if keep(&name) {
                            out.insert(name, e.path());
                        }
                    }
                }
            }
        }
        out.retain(|_, p| !is_dev_null(p));
        out
    }

    /// Every unit file name in the search path (templates included, aliases resolved later).
    pub fn list_names(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for dir in &self.cfg.unit_path {
            let Ok(rd) = fs::read_dir(dir) else { continue };
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if parse_name(&n).is_some() && !e.path().is_dir() {
                    out.insert(n);
                }
            }
        }
        out
    }

    /// Entries of `<unit>.wants/` (or `.requires/`, `.upholds/`) across the search path.
    pub fn dir_deps(&self, unit: &Unit, kind: &str) -> Vec<String> {
        let entries = self.entries(&unit.id, kind, |n| parse_name(n).is_some());
        // A template linked into a template's directory
        // (foo@.target.wants/bar@.service) is this instance's
        // (bar@x.service for foo@x.target).
        let instance = parse_name(&unit.id).is_some_and(|n| n.instance.is_some());
        let deps: BTreeSet<String> = entries
            .into_keys()
            .map(|dep| match instance {
                true => resolve_template(&dep, &unit.id),
                false => dep,
            })
            .collect();
        deps.into_iter().collect()
    }
}

/// Context needed to expand specifiers like %n, %i, %t.
pub fn expand_specifiers(s: &str, unit: &Unit) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let name = &unit.id;
    let parsed = parse_name(name);
    let stem = name.rsplit_once('.').map(|(a, _)| a).unwrap_or(name);
    let prefix = parsed.as_ref().map(|p| p.prefix).unwrap_or(stem);
    let instance = parsed.as_ref().and_then(|p| p.instance).unwrap_or("");
    let fragment = unit
        .fragment
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        match spec {
            '%' => out.push('%'),
            'n' => out.push_str(name),
            'N' => out.push_str(stem),
            'p' => out.push_str(prefix),
            'P' => out.push_str(&util::unit_name_unescape(prefix)),
            'i' => out.push_str(instance),
            'I' => out.push_str(&util::unit_name_unescape(instance)),
            'j' => out.push_str(prefix.rsplit('-').next().unwrap_or(prefix)),
            'J' => out.push_str(&util::unit_name_unescape(
                prefix.rsplit('-').next().unwrap_or(prefix),
            )),
            'f' => {
                let src = if instance.is_empty() {
                    prefix
                } else {
                    instance
                };
                let un = util::unit_name_unescape(src);
                if !un.starts_with('/') {
                    out.push('/');
                }
                out.push_str(&un);
            }
            't' => out.push_str("/run"),
            'S' => out.push_str("/var/lib"),
            'C' => out.push_str("/var/cache"),
            'L' => out.push_str("/var/log"),
            'E' => out.push_str("/etc"),
            'T' => out.push_str("/tmp"),
            'V' => out.push_str("/var/tmp"),
            'h' => out.push_str("/root"),
            's' => out.push_str("/bin/sh"),
            'u' | 'g' => out.push_str("root"),
            'U' | 'G' => out.push('0'),
            'H' => out.push_str(&util::hostname()),
            'l' => out.push_str(util::hostname().split('.').next().unwrap_or("")),
            'm' => out.push_str(&util::machine_id()),
            'b' => out.push_str(&util::boot_id()),
            'v' => out.push_str(
                &util::read_trimmed(Path::new("/proc/sys/kernel/osrelease")).unwrap_or_default(),
            ),
            'a' => out.push_str(systemd_arch()),
            'd' => out.push_str(&format!("/run/credentials/{name}")),
            'y' => out.push_str(&fragment),
            'Y' => out.push_str(
                &Path::new(&fragment)
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            ),
            'o' | 'w' | 'B' | 'W' | 'A' | 'M' => {
                let key = match spec {
                    'o' => "ID",
                    'w' => "VERSION_ID",
                    'B' => "BUILD_ID",
                    'W' => "VARIANT_ID",
                    'A' => "IMAGE_VERSION",
                    _ => "IMAGE_ID",
                };
                let v = crate::keyvalue::load(Path::new("/etc/os-release"))
                    .ok()
                    .and_then(|vars| vars.into_iter().find(|(k, _)| k == key).map(|(_, v)| v))
                    .unwrap_or_default();
                out.push_str(&v);
            }
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

pub fn systemd_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86-64",
        "x86" => "x86",
        "aarch64" => "arm64",
        "arm" => "arm",
        "powerpc64" => "ppc64",
        "riscv64" => "riscv64",
        "s390x" => "s390x",
        other => other,
    }
}

impl Unit {
    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        self.file
            .get(section, key)
            .map(|v| expand_specifiers(v, self))
    }

    pub fn get_all(&self, section: &str, key: &str) -> Vec<String> {
        self.file
            .get_all(section, key)
            .into_iter()
            .map(|v| expand_specifiers(v, self))
            .collect()
    }

    /// Split first, then the specifiers expanded in each word, as systemd
    /// does: whatever an instance name decodes to (%I) stays within its word.
    /// A word that expands to nothing is left out.
    pub fn get_words(&self, section: &str, key: &str) -> Vec<String> {
        self.file
            .get_words(section, key)
            .into_iter()
            .filter_map(|w| {
                let e = expand_specifiers(&w, self);
                (w.is_empty() || !e.is_empty()).then_some(e)
            })
            .collect()
    }

    pub fn get_bool(&self, section: &str, key: &str, default: bool) -> bool {
        self.file.get_bool(section, key).unwrap_or(default)
    }

    /// PrivateTmp=: a boolean, or "disconnected", which systemd puts on a tmpfs
    /// of its own; here it gets the directories of "yes".
    pub fn private_tmp(&self) -> bool {
        self.get("Service", "PrivateTmp")
            .is_some_and(|v| v == "disconnected" || crate::unit::parse_bool(&v) == Some(true))
    }

    pub fn description(&self) -> String {
        self.get("Unit", "Description")
            .unwrap_or_else(|| self.id.clone())
    }

    pub fn utype(&self) -> &str {
        unit_type(&self.id)
    }

    /// A service's Type=, with systemd's default: oneshot without
    /// ExecStart=, dbus with BusName=, simple otherwise.
    pub fn service_type(&self) -> String {
        self.get("Service", "Type").unwrap_or_else(|| {
            if self.file.get("Service", "ExecStart").is_none() {
                "oneshot".into()
            } else if self.file.get("Service", "BusName").is_some() {
                "dbus".into()
            } else {
                "simple".into()
            }
        })
    }

    /// Section holding type-specific settings ("Service", "Socket", ...).
    pub fn type_section(&self) -> String {
        let t = self.utype();
        let mut s = t[..1].to_ascii_uppercase();
        s.push_str(&t[1..]);
        s
    }

    pub fn is_loaded(&self) -> bool {
        self.load_state == LoadState::Loaded
    }

    /// TimeoutStartSec= (or TimeoutSec=) in usec; u64::MAX means none. As
    /// systemd: 0 means none, and a Type=oneshot service has none unless it
    /// sets one; otherwise the default.
    pub fn start_timeout_usec(&self) -> u64 {
        let set = self
            .get("Service", "TimeoutStartSec")
            .or_else(|| self.get("Service", "TimeoutSec"));
        if let Some(u) = set.and_then(|v| crate::unit::parse_timeout_usec(&v)) {
            return u;
        }
        let oneshot = self.utype() == "service"
            && match self.get("Service", "Type") {
                Some(t) => t == "oneshot",
                None => self.file.get("Service", "ExecStart").is_none(),
            };
        if oneshot {
            u64::MAX
        } else {
            self.default_timeout_usec()
        }
    }

    fn default_timeout_usec(&self) -> u64 {
        match self.utype() {
            "mount" | "swap" => MOUNT_TIMEOUT_USEC,
            _ => DEFAULT_TIMEOUT_USEC,
        }
    }

    /// TimeoutStopSec= (or TimeoutSec=) in usec, the default if unset;
    /// u64::MAX means none.
    pub fn stop_timeout_usec(&self) -> u64 {
        self.get("Service", "TimeoutStopSec")
            .or_else(|| self.get("Service", "TimeoutSec"))
            .and_then(|v| crate::unit::parse_timeout_usec(&v))
            .unwrap_or_else(|| self.default_timeout_usec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_in_dependencies_take_the_instance() {
        assert_eq!(
            resolve_template(
                "gnome-session-manager@.service",
                "gnome-session@gnome-login.target"
            ),
            "gnome-session-manager@gnome-login.service"
        );
        assert_eq!(
            resolve_template("getty@.service", "foo.target"),
            "getty@foo.service"
        );
        assert_eq!(resolve_template("a@x.service", "b@y.target"), "a@x.service");
        assert_eq!(
            resolve_template("plain.service", "b@y.target"),
            "plain.service"
        );
    }

    #[test]
    fn an_instance_stays_within_its_word() {
        let mut file = crate::unit::UnitFile::default();
        file.parse_str(
            "[Unit]\nAfter=a@%i.service b.service\n\
             [Service]\nEnvironment=X=%I \"Y=%I z\" P=100%%\n",
        );
        let mut unit = Unit {
            // %I: `a B=1" c`
            id: r"t@a\x20B\x3d1\x22\x20c.service".into(),
            names: Vec::new(),
            fragment: None,
            dropins: Vec::new(),
            load_state: LoadState::Loaded,
            load_error: None,
            file,
        };
        assert_eq!(
            unit.get_words("Service", "Environment"),
            vec!["X=a B=1\" c", "Y=a B=1\" c z", "P=100%"]
        );
        // %i keeps its escapes: the name of the same instance.
        assert_eq!(
            unit.get_words("Unit", "After"),
            vec![r"a@a\x20B\x3d1\x22\x20c.service", "b.service"]
        );
        // Nothing left of a word: no word.
        unit.id = "t.service".into();
        unit.file = crate::unit::UnitFile::default();
        unit.file
            .parse_str("[Service]\nRuntimeDirectory=%i \"%I\" d\n");
        assert_eq!(unit.get_words("Service", "RuntimeDirectory"), vec!["d"]);
    }

    #[test]
    fn start_timeouts() {
        let unit = |text: &str| {
            let mut file = crate::unit::UnitFile::default();
            file.parse_str(text);
            Unit {
                id: "t.service".into(),
                names: vec!["t.service".into()],
                fragment: None,
                dropins: Vec::new(),
                load_state: LoadState::Loaded,
                load_error: None,
                file,
            }
        };
        assert_eq!(
            unit("[Service]\nExecStart=/bin/true\n").start_timeout_usec(),
            45_000_000
        );
        // Type=oneshot: no start timeout unless set (fstrim, man-db-cache-update).
        assert_eq!(
            unit("[Service]\nType=oneshot\nExecStart=/bin/true\n").start_timeout_usec(),
            u64::MAX
        );
        assert_eq!(
            unit("[Service]\nType=oneshot\nTimeoutSec=5\n").start_timeout_usec(),
            5_000_000
        );
        // 0 is "no timeout" (docker.service).
        assert_eq!(
            unit("[Service]\nType=notify\nTimeoutStartSec=0\n").start_timeout_usec(),
            u64::MAX
        );
        // Type='s default, as systemd's (the runner and the daemon share it).
        assert_eq!(
            unit("[Service]\nExecStart=/bin/true\n").service_type(),
            "simple"
        );
        assert_eq!(
            unit("[Service]\nExecStop=/bin/true\n").service_type(),
            "oneshot"
        );
        assert_eq!(
            unit("[Service]\nBusName=a.b\nExecStart=/bin/true\n").service_type(),
            "dbus"
        );
        assert_eq!(
            unit("[Service]\nType=exec\nBusName=a.b\nExecStart=/bin/true\n").service_type(),
            "exec"
        );
    }

    /// What systemd 262 does (tried): every name of a unit brings its
    /// directories, whichever one is asked for.
    #[test]
    fn aliases_bring_their_directories() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().join(format!("uinitconverter-aliases-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (etc, lib) = (d.join("etc"), d.join("lib"));
        let file = |p: PathBuf, text: &str| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        let link = |to: &str, p: PathBuf| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            symlink(to, p).unwrap();
        };
        fs::create_dir_all(&etc).unwrap();
        for u in ["real", "te@", "own", "foo-bar", "l1", "l2", "../opt/other"] {
            file(lib.join(format!("{u}.service")), "[Service]\n");
        }
        for (name, to) in [
            ("al.service", "real.service"),
            ("al2.service", "../lib/al.service"),
            ("qu-ux.service", "real.service"),
            ("ta@.service", "te@.service"),
            ("one@i.service", "te@.service"),
            // None of these is another name of its target.
            ("wrong.target", "real.service"),
            ("plain.service", "te@.service"),
            ("out.service", "../opt/other.service"),
            ("over.service", "real.service"),
            ("masked.service", "real.service"),
        ] {
            link(to, lib.join(name));
        }
        file(etc.join("over.service"), "[Service]\n");
        link("/dev/null", etc.join("masked.service"));
        link("../lib/l2.service", etc.join("l1.service"));
        link("../lib/l1.service", etc.join("l2.service"));
        // Each drop-in says where it is; same.conf is in several places.
        for dir in [
            "etc/al.service.d",
            "lib/al2.service.d",
            "lib/qu-.service.d",
            "lib/real.service.d",
            "etc/ta@.service.d",
            "etc/ta@i.service.d",
            "etc/one@i.service.d",
            "lib/service.d",
            "lib/foo-bar.service.d",
            "etc/foo-.service.d",
            "etc/wrong.target.d",
            "etc/plain.service.d",
            "etc/out.service.d",
            "etc/other.service.d",
            "etc/over.service.d",
            "etc/masked.service.d",
        ] {
            let text = format!("[Service]\nSyslogIdentifier={dir}\n");
            let own = dir.replace('/', "-");
            file(d.join(dir).join(format!("{own}.conf")), &text);
            file(d.join(dir).join("zz-same.conf"), &text);
        }
        link("../v.service", lib.join("real.service.wants/v.service"));
        link("/dev/null", etc.join("real.service.wants/v.service"));
        link("../w.service", etc.join("al.service.wants/w.service"));

        let mut cfg = Config::defaults();
        cfg.unit_path = vec![etc, lib];
        let ld = Loader::new(&cfg);
        let check = |name: &str, id: &str, own: &[&str], strongest: &str| {
            let u = ld.load(name);
            assert_eq!((u.id.as_str(), u.load_state), (id, LoadState::Loaded));
            let files = u.dropins.iter().filter_map(|p| p.file_stem()?.to_str());
            let mut want = own.to_vec();
            want.push("lib-service.d");
            want.sort();
            assert_eq!(files.filter(|f| *f != "zz-same").collect::<Vec<_>>(), want);
            let same = u.get("Service", "SyslogIdentifier");
            assert_eq!(same.as_deref(), Some(strongest), "{name}");
            u
        };
        let of_real = [
            "etc-al.service.d",
            "lib-al2.service.d",
            "lib-qu-.service.d",
            "lib-real.service.d",
        ];
        for name in ["real.service", "al.service", "al2.service"] {
            let u = check(name, "real.service", &of_real, "lib/real.service.d");
            assert_eq!(ld.dir_deps(&u, "wants"), ["w.service"]);
            assert!(u.names.iter().all(|n| n == "real.service" || n == name));
        }
        let of_i = [
            "etc-one@i.service.d",
            "etc-ta@.service.d",
            "etc-ta@i.service.d",
        ];
        for name in ["te@i.service", "ta@i.service", "one@i.service"] {
            let u = ld.load(name);
            assert_eq!((u.id.as_str(), u.dropins.len()), ("te@i.service", 5));
            for f in of_i {
                assert!(u.dropins.iter().any(|p| p.ends_with(format!("{f}.conf"))));
            }
        }
        check(
            "te@j.service",
            "te@j.service",
            &of_i[1..2],
            "etc/ta@.service.d",
        );
        // The directory of the search path counts before the kind of name.
        let of_foo = ["etc-foo-.service.d", "lib-foo-bar.service.d"];
        let foo = "foo-bar.service";
        check(foo, foo, &of_foo, "etc/foo-.service.d");
        for name in ["plain", "out", "over"] {
            let name = format!("{name}.service");
            let own = format!("etc-{name}.d");
            check(&name, &name, &[&own], &format!("etc/{name}.d"));
        }
        assert_eq!(ld.load("wrong.target").id, "wrong.target");
        assert_eq!(ld.load("masked.service").load_state, LoadState::Masked);
        assert!(ld.load("l1.service").is_loaded());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn names() {
        assert!(parse_name("dev-disk-by\\x2duuid-a:b_c.d.mount").is_some());
        assert!(parse_name("sshd@2-::1:22-::1:7000.service").is_some());
        for bad in [
            "a/b.service",
            "a b.service",
            "a\nb.service",
            "a@é.service",
            "@a.service",
        ] {
            assert!(parse_name(bad).is_none(), "{bad}");
        }
        assert!(parse_name(&format!("{}.service", "a".repeat(247))).is_some());
        assert!(parse_name(&format!("{}.service", "a".repeat(248))).is_none());
        let n = parse_name("getty@tty1.service").unwrap();
        assert_eq!(
            (n.prefix, n.instance, n.suffix),
            ("getty", Some("tty1"), "service")
        );
        assert!(parse_name("getty@.service").unwrap().is_template);
        assert!(parse_name("foo.bar").is_none());
        assert_eq!(template_of("a@b.service").as_deref(), Some("a@.service"));
    }
}
