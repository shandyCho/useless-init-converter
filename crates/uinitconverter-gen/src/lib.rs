//! Translate systemd units into a dependency plan (plan(): init-agnostic),
//! then hand it to the INIT= backend (s6.rs: an s6-rc source tree, compiled
//! and installed as the boot and live database).
//!
//! Mapping:
//!   .service (long-running)  -> longrun  (run/finish call `initconvert-runner run|finish`)
//!   .service Type=oneshot    -> oneshot  (up/down call `initconvert-runner up|down`)
//!   .target                  -> bundle   (contents = Wants/Requires + .wants/.requires dirs)
//!   enabled .socket          -> its service is pulled in instead (sockets are bound by the runner);
//!                               pulled in only that way, it starts on the first activity (on-demand)
//!   dependencies             -> Requires/Requisite/BindsTo, plus Wants that are also ordered After
//!   long-running ExecStop=   -> also a oneshot UNIT.stop that depends on it; its `down` runs ExecStop=

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use uinitconverter_base::acceptspec;
use uinitconverter_base::config::Config;
use uinitconverter_base::genout;
pub use uinitconverter_base::index::{stop_atom, unit_arg, Index, Kind};
use uinitconverter_base::loader::{self, LoadState, Loader, Unit};
use uinitconverter_base::tools;
use uinitconverter_base::util;
use uinitconverter_install as install;

mod s6;
pub use s6::{stores, write_source};
pub use uinitconverter_base::servicedir::{logger_run, longrun_files, Timings};

mod keys;
mod plan;
mod report;

use keys::*;
pub use plan::*;
pub use report::*;

/// The s6 service (dist/s6) that serves the fd store.
const FDSTORE_SERVICE: &str = "uinitconverter-fdstore";

/// Plan the units and hand the plan to the INIT= backend, which writes
/// its service definitions and installs them as the boot database (and
/// the live one when `update_live`).
pub fn regenerate(cfg: &Config, update_live: bool) -> Result<GenResult, String> {
    // Config::load accepts only config::INITS, which is just "s6" so far;
    // another backend is chosen here by cfg.init.
    s6::regenerate(cfg, plan(cfg), update_live)
}

pub struct GenResult {
    pub db_dir: PathBuf,
    pub plan: Plan,
    pub updated_live: bool,
    /// What the repository commands changed in the set on their own
    /// (s6-rc-set-fix moving services, essentials following their flag).
    pub set_changes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use uinitconverter_base::config;

    #[test]
    fn bus_name_orders_after_dbus() {
        let tmp = std::env::temp_dir().join(format!("uinitconverter-gen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (units, extra) = (tmp.join("units"), tmp.join("extra"));
        fs::create_dir_all(&units).unwrap();
        fs::create_dir_all(extra.join("dbus")).unwrap();
        fs::write(extra.join("dbus/type"), "longrun\n").unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        // hostnamed: Type=notify, BusName=, started by its socket at boot.
        write("named.service", "[Unit]\nDefaultDependencies=no\n[Service]\nType=notify\nBusName=org.example.N\nExecStart=/bin/true\n");
        write(
            "plain.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nType=notify\nExecStart=/bin/true\n",
        );
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![extra];

        let plan = plan(&cfg);
        assert!(plan.units["named.service"].deps.contains("dbus"));
        assert!(!plan.units["plain.service"].deps.contains("dbus"));
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A service with a .socket holds it in the fd store, so it starts
    /// after the store even with DefaultDependencies=no (dm-event).
    #[test]
    fn socket_service_orders_after_fdstore() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-sock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (units, extra) = (tmp.join("units"), tmp.join("extra"));
        fs::create_dir_all(&units).unwrap();
        fs::create_dir_all(extra.join(FDSTORE_SERVICE)).unwrap();
        fs::write(extra.join(FDSTORE_SERVICE).join("type"), "longrun\n").unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write(
            "ev.socket",
            "[Unit]\nDefaultDependencies=no\n[Socket]\nListenFIFO=/run/ev\n",
        );
        write(
            "ev.service",
            "[Unit]\nDefaultDependencies=no\nRequires=ev.socket\n[Service]\nExecStart=/bin/true\n",
        );
        write(
            "plain.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\n",
        );
        // Service= naming an alias of the service.
        write("al.socket", "[Unit]\nDefaultDependencies=no\n[Socket]\nListenFIFO=/run/al\nService=al-alias.service\n");
        write(
            "al.service",
            "[Unit]\nDefaultDependencies=no\nRequires=al.socket\n[Service]\nExecStart=/bin/true\n",
        );
        std::os::unix::fs::symlink("al.service", units.join("al-alias.service")).unwrap();
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![extra];

        let plan = plan(&cfg);
        assert!(plan.units["ev.service"].deps.contains(FDSTORE_SERVICE));
        assert!(plan.units["al.service"].deps.contains(FDSTORE_SERVICE));
        assert!(!plan.units["plain.service"].deps.contains(FDSTORE_SERVICE));
        let _ = fs::remove_dir_all(&tmp);
    }

    /// PrivateTmp= makes directories on /tmp and /var/tmp, so the service
    /// starts after their mounts and tmpfiles even with DefaultDependencies=no.
    #[test]
    fn private_tmp_orders_after_tmp() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-ptmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let (units, extra) = (tmp.join("units"), tmp.join("extra"));
        fs::create_dir_all(&units).unwrap();
        fs::create_dir_all(extra.join("tmpfiles-setup")).unwrap();
        fs::write(extra.join("tmpfiles-setup/type"), "oneshot\n").unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        for w in ["tmp", "srv"] {
            write(
                &format!("{w}.mount"),
                &format!(
                    "[Unit]\nDefaultDependencies=no\n[Mount]\nWhat=tmpfs\nWhere=/{w}\nType=tmpfs\n"
                ),
            );
        }
        write(
            "private.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\nPrivateTmp=yes\n",
        );
        write(
            "plain.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\n",
        );
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![extra];

        let plan = plan(&cfg);
        let deps: Vec<&str> = plan.units["private.service"]
            .deps
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(deps, ["tmp.mount", "tmpfiles-setup"]);
        assert!(plan.units["plain.service"].deps.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Accept=yes on a unix path: a longrun of its own running `accept`,
    /// with the template's Wants=; TCP, two listeners and a Type=notify
    /// template are skipped with the reason.
    #[test]
    fn accept_sockets() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-accept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("sockets.target.wants")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("multi-user.target", "[Unit]\nWants=sockets.target\n");
        write("sockets.target", "[Unit]\nDescription=s\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        let socks = [
            ("echo", "ListenStream=/run/echo.sock\nMaxConnections=5000"),
            ("tcp", "ListenStream=127.0.0.1:2222"),
            ("two", "ListenStream=/run/a\nListenStream=/run/b"),
            ("note", "ListenStream=/run/note"),
            ("vs", "ListenStream=vsock::22"),
        ];
        for (n, listen) in socks {
            write(
                &format!("{n}.socket"),
                &format!("[Socket]\nAccept=yes\n{listen}\n"),
            );
            std::os::unix::fs::symlink(
                format!("../{n}.socket"),
                units.join(format!("sockets.target.wants/{n}.socket")),
            )
            .unwrap();
            write(
                &format!("{n}@.service"),
                "[Unit]\nWants=helper.service\nAfter=helper.service\n[Service]\nExecStart=/bin/cat\nExecStartPost=/bin/true\n",
            );
        }
        write(
            "note@.service",
            "[Service]\nType=notify\nExecStart=/bin/cat\n",
        );
        write(
            "helper.service",
            "[Service]\nType=oneshot\nExecStart=/bin/true\n",
        );
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];

        let p = plan(&cfg);
        let echo = &p.units["echo.socket"];
        assert_eq!(echo.kind, Kind::Longrun);
        assert!(echo.deps.contains("helper.service"), "{:?}", echo.deps);
        assert!(p.units["sockets.target"].deps.contains("echo.socket"));
        assert!(!p.units.contains_key("echo@.service"));
        let w = echo.warnings.join("; ");
        assert!(w.contains("limited to 1000/1000"), "{w}");
        assert!(
            w.contains("ExecStartPost= runs after ExecStart= exits"),
            "{w}"
        );
        if tools::available("s6-tcpserverd") {
            assert_eq!(p.units["tcp.socket"].kind, Kind::Longrun);
        } else {
            assert!(
                p.skipped["tcp.socket"].contains("s6-tcpserverd is not installed"),
                "{}",
                p.skipped["tcp.socket"]
            );
        }
        assert!(p.skipped["two.socket"].contains("only one ListenStream="));
        assert!(p.skipped["vs.socket"].contains("only one ListenStream="));
        assert!(p.skipped["note.socket"].contains("Type=notify"));
        // The template excluded: no instance may run, so the socket stays shut.
        for glob in ["echo@.service", "echo@*.service"] {
            let mut cfg = cfg.clone();
            cfg.exclude.push(glob.into());
            let p = plan(&cfg);
            assert!(!p.units.contains_key("echo.socket"), "{glob}");
            assert!(
                p.skipped["echo.socket"].contains("echo@.service is excluded"),
                "{glob}"
            );
        }
        // With the program there (TOOLS= here), the TCP socket is planned.
        tools::configure("s6-tcpserverd=/bin/true").unwrap();
        let p2 = plan(&cfg);
        tools::configure("").unwrap();
        assert_eq!(p2.units["tcp.socket"].kind, Kind::Longrun);
        let files = longrun_files(&cfg, "echo.socket", &echo.timings, false);
        assert!(files[0].1.contains(" accept "), "{}", files[0].1);
        assert!(files[1].1.contains(" accept-finish "), "{}", files[1].1);
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Confinement that doesn't reach the service is in the report: an account
    /// check that isn't made, paths protected on the host only.
    #[test]
    fn confinement_not_applied_is_reported() {
        let warnings = |text: &str| {
            let mut file = uinitconverter_base::unit::UnitFile::default();
            file.parse_str(text);
            keys::ignored_settings(&Unit {
                id: "t.service".into(),
                names: vec!["t.service".into()],
                fragment: None,
                dropins: Vec::new(),
                load_state: LoadState::Loaded,
                load_error: None,
                file,
            })
            .join("\n")
        };
        let pam = "[Service]\nExecStart=/bin/true\nPAMName=login\n";
        assert!(!warnings(pam).contains("PAMName"));
        assert!(warnings(&format!("{pam}Type=forking\n")).contains("PAMName= has no effect"));
        assert!(warnings(&format!("{pam}Type=oneshot\n")).contains("PAMName= has no effect"));

        // Ignored since ever, and no s6-rc limit can stand in for it.
        for s in ["Mount", "Swap"] {
            let w = warnings(&format!("[{s}]\nWhat=/dev/x\nTimeoutSec=20\n"));
            assert_eq!(w, format!("[{s}] TimeoutSec= is ignored"));
        }

        let root = "[Service]\nExecStart=/bin/true\nRootDirectory=/srv/t\n";
        assert!(!warnings(&format!("{root}ProtectHome=no\n")).contains("RootDirectory"));
        let w = warnings(&format!(
            "{root}ProtectSystem=strict\nReadWritePaths=-+/data\nReadOnlyPaths=/x\n"
        ));
        assert!(
            w.contains("ProtectSystem=, ReadWritePaths= not applied inside it"),
            "{w}"
        );
    }

    /// The report lists what the runner ignores of an Accept=no socket with
    /// the service that gets it. Address lists on a port aren't ignored: that
    /// socket is skipped, and with it only what is started for the socket.
    #[test]
    fn ignored_settings_of_sockets_are_reported() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-sockets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(&units).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("sysinit.target", "");
        write(
            "web.socket",
            "[Socket]\nListenStream=80\nListenDatagram=80\nBindToDevice=wg0\nFileDescriptorName=w\nIPAddressDeny=any\n",
        );
        write(
            "local.socket",
            "[Socket]\nListenStream=/run/l\nIPAddressDeny=any\n",
        );
        // The setting only in a drop-in; and one that takes it back.
        write("drop.socket", "[Socket]\nListenStream=[::1]:80\n");
        write(
            "back.socket",
            "[Socket]\nListenStream=80\nIPAddressDeny=any\n",
        );
        write(
            "acc.socket",
            "[Socket]\nAccept=yes\nListenStream=80\nIPAddressAllow=::1\n",
        );
        write("acc@.service", "[Service]\nExecStart=/bin/cat\n");
        for (n, conf) in [("drop", "IPAddressDeny=any"), ("back", "IPAddressDeny=")] {
            let d = format!("{n}.socket.d");
            fs::create_dir(units.join(&d)).unwrap();
            write(&format!("{d}/x.conf"), &format!("[Socket]\n{conf}\n"));
        }
        for n in ["web", "local", "drop", "back"] {
            write(
                &format!("{n}.service"),
                &format!("[Unit]\nRequires={n}.socket\n[Service]\nExecStart=/bin/true\n"),
            );
        }
        write(
            "sockets.target",
            "[Unit]\nWants=web.socket local.socket drop.socket back.socket acc.socket\n",
        );
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        let p = plan(&cfg);
        for (n, key) in [("web", "Deny"), ("drop", "Deny"), ("acc", "Allow")] {
            assert_eq!(
                p.skipped[&format!("{n}.socket")],
                format!("[Socket] IPAddress{key}= can't be enforced on IP sockets: not opened")
            );
        }
        let ignored = |n: &str| p.units[&format!("{n}.service")].warnings.clone();
        assert_eq!(ignored("web"), [""; 0]);
        let w = "local.socket: [Socket] IPAddressDeny= is ignored";
        assert_eq!(ignored("local"), [w]);
        let started = &p.units["sockets.target"].deps;
        assert!(
            started.iter().eq(["back.service", "local.service"]),
            "{started:?}"
        );
        // The runner refuses it too, from the database's copy.
        assert!(p.loaded.contains_key("web.socket"));
        let _ = fs::remove_dir_all(&tmp);
    }

    /// The limits of slices are in the database, for the runner; the report
    /// names those that it doesn't apply.
    #[test]
    fn limits_of_a_slice_are_reported() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-slice-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let write = |n: &str, s: &str| fs::write(tmp.join(n), s).unwrap();
        write("sysinit.target", "");
        write(
            "lim.slice",
            "[Slice]\nMemoryMax=1G\nIPAddressDeny=any\nCPUAccounting=yes\nMemorySwapMax=0\n",
        );
        write("free.slice", "[Unit]\nDescription=x\n");
        fs::create_dir(tmp.join("user-.slice.d")).unwrap();
        write("user-.slice.d/10.conf", "[Slice]\nTasksMax=33%\n");
        write(
            "multi-user.target",
            "[Unit]\nWants=a.service b.service c.service\n",
        );
        std::os::unix::fs::symlink("multi-user.target", tmp.join("default.target")).unwrap();
        for (n, slice) in [("a", "lim"), ("b", "free"), ("c", "none")] {
            write(
                &format!("{n}.service"),
                &format!("[Service]\nExecStart=/bin/true\nSlice={slice}.slice\n"),
            );
        }
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![tmp.clone()];
        let p = plan(&cfg);
        let warnings = |n: &str| p.units[n].warnings.join("; ");
        let w = "Slice=lim.slice: its IPAddressDeny=, MemorySwapMax= not applied";
        assert_eq!(warnings("a.service"), w);
        assert_eq!(warnings("b.service") + &warnings("c.service"), "");
        let slices = p.loaded.keys().filter(|n| n.ends_with(".slice"));
        assert_eq!(
            slices.collect::<Vec<_>>(),
            ["free.slice", "lim.slice", "user-.slice"]
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    /// What systemd would refuse to start for, and only that.
    #[test]
    fn requirements_that_cannot_be_met_are_reported() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-unmet-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("dir.service.requires")).unwrap();
        let link = |to: &str, n: &str| std::os::unix::fs::symlink(to, tmp.join(n)).unwrap();
        link("/dev/null", "masked.service");
        link("/dev/null", "masked.mount");
        link("multi-user.target", "default.target");
        link("../gone.service", "dir.service.requires/gone.service");
        let unit = |n: &str, unit: &str| {
            let text = format!("[Unit]\n{unit}\n[Service]\nExecStart=/bin/true\n");
            fs::write(tmp.join(n), text).unwrap();
        };
        unit("sysinit.target", "");
        unit("multi-user.target", "Requires=masked.service");
        unit("a\\x2db.service", "");
        unit("excluded.service", "");
        unit("dir.service", "");
        unit(
            "bad.service",
            "Requires=masked.service gone.service\nBindsTo=gone.service masked.mount\nRequisite=gone.socket",
        );
        unit(
            "fine.service",
            "Requires=a\\x2db.service excluded.service \"quoted.service\"\n\
             BindsTo=dev-x\\x2dy.device srv.mount\nWants=gone.service\nAfter=masked.service",
        );
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![tmp.clone()];
        cfg.exclude.push("excluded.service".into());
        let p = plan(&cfg);
        let _ = fs::remove_dir_all(&tmp);
        let all = |n: &str| {
            let named = |w: &String| {
                let w = w.strip_prefix("requires ")?;
                Some(w.split(':').next()?.to_string())
            };
            let w = p.units[n].warnings.iter().filter_map(named);
            w.collect::<Vec<_>>()
        };
        assert_eq!(
            all("bad.service"),
            [
                "gone.service, which is missing",
                "gone.socket, which is missing",
                "masked.mount, which is masked",
                "masked.service, which is masked",
            ]
        );
        assert_eq!(all("dir.service"), ["gone.service, which is missing"]);
        assert_eq!(
            all("multi-user.target"),
            ["masked.service, which is masked"]
        );
        assert!(
            p.units["fine.service"].warnings.is_empty(),
            "{:?}",
            p.units["fine.service"].warnings
        );
        assert!(p.units["fine.service"].deps.contains("a\\x2db.service"));
    }

    /// The setting Fedora's service.d drop-in gives every service is in the
    /// report once, and its services count as without warnings.
    #[test]
    fn report_has_the_common_warning_once() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-report-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("service.d")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("sysinit.target", "");
        write("a.service", "[Service]\nExecStart=/bin/true\n");
        write(
            "b.service",
            "[Service]\nExecStart=/bin/true\nKeyringMode=shared\n",
        );
        write("acc.socket", "[Socket]\nAccept=yes\nListenStream=/run/a\n");
        write("acc@.service", "[Service]\nExecStart=/bin/cat\n");
        write("sockets.target", "[Unit]\nWants=acc.socket\n");
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units.clone()];
        let common = "TimeoutStopFailureMode= is ignored";
        assert!(!report(&plan(&cfg)).contains(common));

        write(
            "service.d/10-timeout-abort.conf",
            "[Service]\nTimeoutStopFailureMode=abort\n",
        );
        let r = report(&plan(&cfg));
        assert_eq!(r.matches(common).count(), 1, "{r}");
        let line = format!("\nwarning on 3 units, not repeated below: [Service] {common}\n");
        assert!(r.contains(&line), "{r}");
        assert!(r.contains("(2 services without warnings)"), "{r}");
        assert!(
            r.contains("    warning: [Service] KeyringMode= is ignored\n"),
            "{r}"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A service the boot reaches only through its enabled socket waits
    /// for activity; one also wanted by name starts at boot. What an
    /// on-demand service requires does not count.
    #[test]
    fn socket_only_services_are_on_demand() {
        let tmp = std::env::temp_dir().join(format!(
            "uinitconverter-gen-ondemand-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let (units, extra) = (tmp.join("units"), tmp.join("extra"));
        fs::create_dir_all(units.join("sockets.target.wants")).unwrap();
        fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        fs::create_dir_all(extra.join(FDSTORE_SERVICE)).unwrap();
        fs::write(extra.join(FDSTORE_SERVICE).join("type"), "longrun\n").unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        let enable = |t: &str, n: &str| {
            std::os::unix::fs::symlink(format!("../{n}"), units.join(format!("{t}.wants/{n}")))
                .unwrap()
        };
        write("multi-user.target", "[Unit]\nWants=sockets.target\n");
        write("sockets.target", "[Unit]\nDescription=s\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        for n in ["lazy", "named", "req", "user"] {
            write(
                &format!("{n}.socket"),
                &format!("[Unit]\nDefaultDependencies=no\n[Socket]\nListenFIFO=/run/{n}\n"),
            );
            enable("sockets.target", &format!("{n}.socket"));
        }
        let svc = "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\n";
        write("lazy.service", svc);
        write("named.service", svc);
        enable("multi-user.target", "named.service");
        // Started by name (enabled), requires lazy.socket only: lazy stays on demand.
        write("starter.service", "[Unit]\nDefaultDependencies=no\nRequires=lazy.socket\n[Service]\nExecStart=/bin/true\n");
        enable("multi-user.target", "starter.service");
        // user is on demand and requires req.service by name: req stays on demand.
        write("user.service", "[Unit]\nDefaultDependencies=no\nRequires=req.service\n[Service]\nExecStart=/bin/true\n");
        write("req.service", svc);
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![extra];

        let p = plan(&cfg);
        for u in ["lazy.service", "user.service", "req.service"] {
            assert!(p.units[u].on_demand, "{u} should be on demand");
        }
        for u in ["named.service", "starter.service"] {
            assert!(!p.units[u].on_demand, "{u} should start at boot");
        }
        assert!(p.boot.contains("lazy.service"));
        let run = |id: &str| {
            let u = &p.units[id];
            longrun_files(&cfg, id, &u.timings, u.on_demand)[0]
                .1
                .clone()
        };
        assert!(
            run("lazy.service").contains(" run --on-demand "),
            "{}",
            run("lazy.service")
        );
        assert!(!run("named.service").contains("--on-demand"));
        let _ = fs::remove_dir_all(&tmp);
    }

    /// flag-recommended goes to what default.target reaches (enabled
    /// units and what they pull in), not to units nothing at boot wants.
    #[test]
    fn boot_closure_marks_recommended() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-boot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("multi-user.target", "[Unit]\nDescription=m\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        write("on.service", "[Unit]\nDefaultDependencies=no\nRequires=helper.service\nAfter=helper.service\n[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n");
        write(
            "helper.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\n",
        );
        write("off.service", "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n");
        std::os::unix::fs::symlink(
            "../on.service",
            units.join("multi-user.target.wants/on.service"),
        )
        .unwrap();
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![];

        let plan = plan(&cfg);
        for u in ["multi-user.target", "on.service", "helper.service"] {
            assert!(plan.boot.contains(u), "{u} not in the boot closure");
        }
        assert!(!plan.boot.contains("off.service"));
        let src = tmp.join("source");
        write_source(&cfg, &plan, &src).unwrap();
        assert!(src.join("on.service/flag-recommended").exists());
        assert!(src.join("helper.service/flag-recommended").exists());
        assert!(!src.join("off.service/flag-recommended").exists());
        assert!(!src.join("multi-user.target/flag-recommended").exists());
        assert!(!src.join(&cfg.default_bundle).exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// The database carries the units it was generated from (snapshot.rs):
    /// a longrun its own in data/unit, everything else (oneshots, targets,
    /// a socket its service's runner binds) and the index in the holder.
    /// Each is the unit as loaded, edits after the reload aside.
    #[test]
    fn database_carries_its_units() {
        use uinitconverter_base::snapshot::{self, Snapshot};
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-snap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        fs::create_dir_all(units.join("d.service.d")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("multi-user.target", "[Unit]\nDescription=m\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        write(
            "d.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/sleep 9\n",
        );
        write("d.service.d/x.conf", "[Service]\nEnvironment=A=1\n");
        write(
            "d.socket",
            "[Unit]\nDefaultDependencies=no\n[Socket]\nListenStream=/run/d.sock\n",
        );
        write(
            "o.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nType=oneshot\nExecStart=/bin/true\n",
        );
        for u in ["d.service", "d.socket", "o.service"] {
            std::os::unix::fs::symlink(
                format!("../{u}"),
                units.join("multi-user.target.wants").join(u),
            )
            .unwrap();
        }
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units.clone()];
        cfg.extra_source = vec![];
        let plan = plan(&cfg);
        let src = tmp.join("db").join("source");
        write_source(&cfg, &plan, &src).unwrap();
        let ld = Loader::new(&cfg);
        let read = |p: std::path::PathBuf| {
            Snapshot::parse(
                &fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
            )
            .unwrap()
        };

        let d = read(src.join("d.service").join(snapshot::SERVICE_FILE));
        assert_eq!(d.unit, ld.load("d.service"));
        assert_eq!(d.unit.dropins.len(), 1);
        let h = src.join(snapshot::HOLDER);
        assert_eq!(fs::read_to_string(h.join("type")).unwrap(), "longrun\n");
        assert!(h.join("run").exists());
        assert_eq!(
            fs::read_to_string(h.join(snapshot::HOLDER_INDEX)).unwrap(),
            fs::read_to_string(tmp.join("db/index")).unwrap()
        );
        for u in ["o.service", "multi-user.target", "d.socket"] {
            let s = read(h.join(snapshot::holder_file(u)));
            assert_eq!(s.unit, ld.load(u), "{u}");
        }
        let m = read(h.join(snapshot::holder_file("multi-user.target")));
        assert!(m.dir_deps("wants").contains(&"o.service".to_string()));
        // A longrun's unit is only in its own directory.
        assert!(!h.join(snapshot::holder_file("d.service")).exists());

        // Edited after the reload: the database keeps what was loaded.
        write(
            "d.service",
            "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/false\n",
        );
        let d2 = read(src.join("d.service").join(snapshot::SERVICE_FILE));
        assert_eq!(
            d2.unit.get("Service", "ExecStart").as_deref(),
            Some("/bin/sleep 9")
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    /// The services to start before network-pre.target are numbered bundles:
    /// those ordered before it, by either side, and the services those are
    /// ordered after, a step earlier each. Those before it enabled or not, but
    /// only the order of what the boot starts counts; nothing gets a dependency
    /// from that order. Not among them: a target, what is ordered after
    /// network-pre.target, what the set masks.
    #[test]
    fn before_network_bundles() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-net-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        let service = |n: &str, unit: &str| {
            write(
                n,
                &format!(
                    "[Unit]\nDefaultDependencies=no\n{unit}\n[Service]\nExecStart=/bin/true\n"
                ),
            )
        };
        write("multi-user.target", "[Unit]\nDescription=m\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        service("net.service", "After=network-pre.target");
        service("plain.service", "");
        let daemon = tmp.join("extra/uinitconverterd");
        fs::create_dir_all(&daemon).unwrap();
        fs::write(daemon.join("type"), "longrun\n").unwrap();
        fs::write(daemon.join("run"), "#!/bin/sh\n").unwrap();
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units.clone()];
        cfg.extra_source = vec![tmp.join("extra")];
        cfg.repo_dir = tmp.join("repo");

        write("network-pre.target", "[Unit]\nAfter=named.service\n");
        let steps = |dir: &str| -> Vec<String> {
            let p = plan(&cfg);
            let src = tmp.join(dir).join("source");
            write_source(&cfg, &p, &src).unwrap();
            let mut steps = Vec::new();
            for e in fs::read_dir(&src).unwrap().flatten() {
                let name = e.file_name().into_string().unwrap();
                let Some(n) = name.strip_prefix(config::BEFORE_NETWORK) else {
                    continue;
                };
                assert_eq!(
                    fs::read_to_string(e.path().join("type")).unwrap(),
                    "bundle\n"
                );
                let ids = fs::read_dir(e.path().join("contents.d")).unwrap();
                let mut ids: Vec<String> = ids
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect();
                ids.sort();
                steps.push(format!("{n}: {}", ids.join(" ")));
            }
            steps.sort();
            steps
        };
        // Nothing before the target.
        assert!(steps("none").is_empty());

        // As Fedora's: ipset is only before iptables, and WantedBy=basic.target.
        let before = "Before=network-pre.target\nWants=network-pre.target";
        service("iptables.service", &format!("{before}\nAfter=net.service"));
        service(
            "ipset.service",
            "Before=iptables.service ip6tables.service\nAfter=a.service",
        );
        // Each after the other: together, and ipset after both.
        service("a.service", "After=b.service");
        service("b.service", "After=a.service sets.service");
        service("sets.service", "");
        service("named.service", "");
        service("masked.service", before);
        service("late.service", &format!("{before}\nRequires=net.service"));
        // Disabled ones: neither what they are after nor what is before them
        // starts early.
        write("network-online.target", "[Unit]\nDescription=o\n");
        service("app.service", "After=network-online.target");
        service("job.service", "Before=off2.service");
        service("off.service", &format!("{before}\nAfter=app.service"));
        service("off2.service", "Before=iptables.service");
        // The set decides, not the links: `unset` is linked but not active,
        // `inset` the other way round, `need` becomes active with net.
        service("unset.service", &format!("{before}\nAfter=app.service"));
        service("inset.service", &format!("{before}\nAfter=first.service"));
        service("need.service", &format!("{before}\nAfter=second.service"));
        service(
            "net.service",
            "After=network-pre.target\nRequires=need.service",
        );
        // Before a firewall, but it needs the network, or is only ordered
        // after it: it stays behind, what is before it doesn't.
        write("network.target", "[Unit]\nAfter=network-pre.target\n");
        service("only.service", "Before=inset.service\nAfter=network.target");
        service("data.service", "Before=fetch.service");
        service(
            "fetch.service",
            "Before=inset.service\nRequires=net.service\nAfter=net.service",
        );
        service("first.service", "");
        service("second.service", "");
        write("early.target", "[Unit]\nBefore=network-pre.target\n");
        for u in [
            "iptables", "ipset", "a", "b", "net", "plain", "app", "job", "unset", "fetch", "only",
            "data",
        ] {
            let link = units.join(format!("multi-user.target.wants/{u}.service"));
            std::os::unix::fs::symlink(format!("../{u}.service"), link).unwrap();
        }
        let set = cfg.repo_dir.join("sources").join(&cfg.set_name);
        for (rx, u) in [
            ("masked", "masked"),
            ("usable", "unset"),
            ("active", "inset"),
            ("active", "net"),
            ("usable", "need"),
        ] {
            fs::create_dir_all(set.join(rx)).unwrap();
            fs::write(set.join(format!("{rx}/{u}.service")), "").unwrap();
        }
        let all = [
            "000: data.service first.service named.service off.service off2.service \
             second.service sets.service unset.service",
            "001: a.service b.service inset.service need.service",
            "002: ipset.service",
            "003: iptables.service",
        ];
        assert_eq!(steps("some"), all);

        let p = plan(&cfg);
        assert!(p.boot.contains("iptables.service") && !p.boot.contains("off.service"));
        for u in ["ipset", "a", "plain", "off", "app"] {
            let p = &p.units[&format!("{u}.service")];
            assert!(p.deps.is_empty(), "{u}: {:?}", p.deps);
            assert!(p.warnings.is_empty(), "{u}: {:?}", p.warnings);
        }
        let w = p.units["inset.service"].warnings.join("; ");
        for n in ["fetch", "only"] {
            assert!(w.contains(&format!("doesn't wait for {n}.service")), "{w}");
        }
        let w = p.units["late.service"].warnings.join("; ");
        assert!(
            w.contains("not started before network-pre.target: it is or needs net.service"),
            "{w}"
        );

        // A .path below sysinit.target (clevis-luks-askpass.path) needs
        // initconvertd, and all of them come after sysinit.target.
        write("sysinit.target", "[Unit]\nWants=ask.path\n");
        write(
            "ask.path",
            "[Unit]\nDefaultDependencies=no\n[Path]\nPathExists=/x\n",
        );
        service("ask.service", "");
        let p = plan(&cfg);
        for u in ["iptables.service", "ipset.service"] {
            let w = p.units[u].warnings.join("; ");
            assert!(
                w.contains("needs ask.path, which needs uinitconverterd"),
                "{w}"
            );
        }
        assert!(p.units["plain.service"].warnings.is_empty());

        // Without the target there is no order, as under systemd.
        fs::remove_file(units.join("network-pre.target")).unwrap();
        assert!(steps("no-target").is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A longrun with ExecStop= gets UNIT.stop: a oneshot that depends on
    /// it, runs `stop-atom` as its down, and is in the bundles beside it.
    /// Nothing depends on it, and oneshots and ExecStop=-less longruns get
    /// none.
    #[test]
    fn stop_atom_for_longrun_exec_stop() {
        let tmp =
            std::env::temp_dir().join(format!("uinitconverter-gen-stop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let units = tmp.join("units");
        fs::create_dir_all(units.join("multi-user.target.wants")).unwrap();
        let write = |n: &str, s: &str| fs::write(units.join(n), s).unwrap();
        write("multi-user.target", "[Unit]\nDescription=m\n");
        std::os::unix::fs::symlink("multi-user.target", units.join("default.target")).unwrap();
        write("db.service", "[Unit]\nDefaultDependencies=no\n[Service]\nExecStart=/bin/sleep 9\nExecStop=/bin/true\nTimeoutStopSec=7\n");
        write("app.service", "[Unit]\nDefaultDependencies=no\nRequires=db.service\nAfter=db.service\n[Service]\nExecStart=/bin/sleep 9\n");
        write("once.service", "[Unit]\nDefaultDependencies=no\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/true\nExecStop=/bin/true\n");
        for u in ["db.service", "app.service", "once.service"] {
            std::os::unix::fs::symlink(
                format!("../{u}"),
                units.join("multi-user.target.wants").join(u),
            )
            .unwrap();
        }
        let mut cfg = Config::defaults();
        cfg.unit_path = vec![units];
        cfg.extra_source = vec![];

        let plan = plan(&cfg);
        assert_eq!(
            plan.units["db.service"].stop_atom.as_deref(),
            Some("db.service.stop")
        );
        assert_eq!(plan.units["app.service"].stop_atom, None);
        assert_eq!(plan.units["once.service"].stop_atom, None);
        assert!(plan.boot.contains("db.service.stop"));
        let src = tmp.join("source");
        write_source(&cfg, &plan, &src).unwrap();
        let stop = src.join("db.service.stop");
        assert_eq!(fs::read_to_string(stop.join("type")).unwrap(), "oneshot\n");
        assert!(stop.join("dependencies.d/db.service").exists());
        assert_eq!(
            fs::read_dir(stop.join("dependencies.d")).unwrap().count(),
            1
        );
        assert_eq!(fs::read_to_string(stop.join("up")).unwrap(), "");
        assert!(fs::read_to_string(stop.join("down"))
            .unwrap()
            .contains(" stop-atom -- db.service\n"));
        assert_eq!(
            fs::read_to_string(stop.join("timeout-down")).unwrap(),
            "17000\n"
        );
        assert!(stop.join("flag-recommended").exists());
        assert!(src
            .join("multi-user.target/contents.d/db.service.stop")
            .exists());
        assert!(src.join("app.service/dependencies.d/db.service").exists());
        assert!(!src
            .join("app.service/dependencies.d/db.service.stop")
            .exists());
        assert!(!src.join("once.service.stop").exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
