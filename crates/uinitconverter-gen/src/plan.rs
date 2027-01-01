//! Units to a plan: which units go into the database, as what, and in which
//! order.

use super::*;

#[derive(Debug, Clone)]
pub struct Planned {
    pub id: String,
    pub kind: Kind,
    /// s6-rc dependencies (atoms) or contents (bundles).
    pub deps: BTreeSet<String>,
    /// Name of the s6-log consumer, when logging is enabled for this unit.
    pub log_atom: Option<String>,
    /// The oneshot that runs a longrun's ExecStop= when s6-rc stops it
    /// (see index::stop_atom).
    pub stop_atom: Option<String>,
    /// Dependencies reached only through a .socket name (Requires=X.socket,
    /// sockets.target's wants): systemd starts the socket, not the service.
    pub socket_deps: BTreeSet<String>,
    /// A service with sockets that the boot pulls in only through them: as
    /// under systemd it is started on the first activity, so its runner
    /// binds the sockets and waits (`run --on-demand`).
    pub on_demand: bool,
    pub warnings: Vec<String>,
    pub timings: Timings,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub units: BTreeMap<String, Planned>,
    /// alias name -> canonical id
    pub aliases: BTreeMap<String, String>,
    /// unit -> reason it was not translated
    pub skipped: BTreeMap<String, String>,
    pub default_target: Option<String>,
    /// Names provided by hand-written extra sources.
    pub extra_names: BTreeSet<String>,
    pub broken_cycles: Vec<String>,
    /// timer -> unit it triggers
    pub triggers: BTreeMap<String, String>,
    /// What systemd would start at boot: default.target and everything it
    /// pulls in. These get flag-recommended, so a repository set first
    /// sees them as active; after that the set decides.
    pub boot: BTreeSet<String>,
    /// The services to start before network-pre.target, in steps, whether
    /// the boot starts them or not (config::BEFORE_NETWORK).
    pub before_network: Vec<BTreeSet<String>>,
    /// Every unit loaded for the database, by id (the translated ones, the
    /// sockets a service's runner binds, `Accept=yes` templates): written
    /// into the database as snapshots (snapshot.rs), so the tools run what
    /// was loaded here.
    pub loaded: BTreeMap<String, Unit>,
}

fn longrun_type(unit: &Unit) -> bool {
    let ty = unit.get("Service", "Type").unwrap_or_else(|| {
        if unit.file.get("Service", "ExecStart").is_none() {
            "oneshot".into()
        } else if unit.file.get("Service", "BusName").is_some() {
            "dbus".into()
        } else {
            "simple".into()
        }
    });
    ty != "oneshot"
}

/// Names of s6-rc services defined in the extra source directories.
fn extra_names(cfg: &Config) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for dir in &cfg.extra_source {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.path().join("type").is_file() {
                    out.insert(e.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    out
}

/// Raw dependency names before filtering: (requires, wants, after, before).
type Raw = (Vec<String>, Vec<String>, Vec<String>, Vec<String>);

/// Where the walk over the units starts: every concrete unit of a translated type.
fn seed_names(ld: &Loader) -> Vec<String> {
    ld.list_names()
        .into_iter()
        .filter(|n| {
            let ty = loader::unit_type(n);
            matches!(
                ty,
                "service" | "target" | "timer" | "path" | "mount" | "swap" | "automount"
            ) && !n.contains("@.")
        })
        .collect()
}

/// The unit's dependencies as its files state them, plus the implicit ones.
fn raw_dependencies(ld: &Loader, unit: &Unit) -> Raw {
    let mut requires = unit.get_words("Unit", "Requires");
    requires.extend(unit.get_words("Unit", "Requisite"));
    requires.extend(unit.get_words("Unit", "BindsTo"));
    requires.extend(ld.dir_deps(&unit, "requires"));
    let mut wants = unit.get_words("Unit", "Wants");
    wants.extend(unit.get_words("Unit", "Upholds"));
    wants.extend(ld.dir_deps(&unit, "wants"));
    wants.extend(ld.dir_deps(&unit, "upholds"));
    let mut after = unit.get_words("Unit", "After");
    let before = unit.get_words("Unit", "Before");
    if matches!(unit.utype(), "service" | "timer" | "path")
        && unit.get_bool("Unit", "DefaultDependencies", true)
    {
        requires.push("sysinit.target".into());
        after.push("basic.target".into());
    }
    // Type=dbus implies Requires=/After=dbus.socket.
    if unit.utype() == "service"
        && (unit.get("Service", "Type").as_deref() == Some("dbus")
            || (unit.get("Service", "Type").is_none() && unit.get("Service", "BusName").is_some()))
    {
        requires.push("dbus.socket".into());
    } else if unit.utype() == "service" && unit.get("Service", "BusName").is_some() {
        // systemd starts BusName= services (hostnamed, logind, polkit) by
        // bus activation, so the bus is up first. Here a socket unit or
        // WantedBy= may start them at boot before dbus-daemon has made
        // its socket; sd-bus then waits with an inotify watch on
        // /run/dbus, which their SELinux domains may not have, and the
        // daemon runs without a bus. Wants= + After= dbus.socket.
        wants.push("dbus.socket".into());
        after.push("dbus.socket".into());
    }
    // As systemd: its directories are on /tmp and /var/tmp (their mounts:
    // plan()), where tmpfiles removes those it finds at boot.
    if private_tmp(unit) {
        wants.push("systemd-tmpfiles-setup.service".into());
        after.push("systemd-tmpfiles-setup.service".into());
    }
    (requires, wants, after, before)
}

/// PrivateTmp=yes: the runner makes directories on /tmp and /var/tmp.
fn private_tmp(unit: &Unit) -> bool {
    unit.utype() == "service" && unit.private_tmp()
}

/// What the service's slice limits and cgroup::make_slice() doesn't apply.
fn slice_warning(ld: &Loader, unit: &Unit) -> Option<String> {
    const LIMITS: [&str; 4] = [
        "DeviceAllow",
        "DevicePolicy",
        "IPAddressDeny",
        "MemorySwapMax",
    ];
    let id = unit.get("Service", "Slice")?;
    let slice = ld.load(&id);
    let mut keys = slice.file.keys_in("Slice");
    keys.retain(|k| LIMITS.contains(k));
    (!keys.is_empty()).then(|| format!("Slice={id}: its {}= not applied", keys.join("=, ")))
}

/// A unit that `name` names in Requires= and the like, but that can't be
/// started: systemd then refuses to start the unit that requires it; here it
/// starts. Missing ones only of the types that need a unit file: a mount or a
/// device may exist without one. An invalid name is ignored by systemd too.
fn unmet(ld: &Loader, name: &str) -> Option<String> {
    loader::parse_name(name)?;
    let needs_file = matches!(
        loader::unit_type(name),
        "service" | "socket" | "target" | "timer" | "path"
    );
    let why = match ld.load(name).load_state {
        LoadState::Masked => "is masked",
        LoadState::BadSetting => "can't be loaded",
        LoadState::NotFound if needs_file => "is missing",
        _ => return None,
    };
    Some(format!(
        "requires {name}, which {why}: it starts without it, systemd would refuse"
    ))
}

/// Ordering: After= plus reversed Before= of other units.
fn ordering_sets(
    raw: &BTreeMap<String, Raw>,
    resolve: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut after_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, (_, _, after, before)) in raw {
        for a in after {
            if let Some(a) = resolve(a) {
                after_sets.entry(id.clone()).or_default().insert(a);
            }
        }
        for b in before {
            if let Some(b) = resolve(b) {
                after_sets.entry(b).or_default().insert(id.clone());
            }
        }
    }
    after_sets
}

/// An Accept=yes socket: its template is never planned on its own, so its
/// warnings go here, with what `connection` does differently.
fn accept_warnings(ld: &Loader, sock: &Unit) -> Vec<String> {
    let tmpl = ld.load(&acceptspec::template(sock));
    let mut w: Vec<String> = ignored_settings(&tmpl)
        .into_iter()
        .map(|m| format!("{}: {m}", tmpl.id))
        .collect();
    let ((c, lc), clamped) = acceptspec::limits(sock);
    if clamped {
        w.push(format!(
            "MaxConnections=/MaxConnectionsPerSource= limited to {c}/{lc} (s6-ipcserverd)"
        ));
    }
    if tmpl.get("Service", "PAMName").is_some() {
        w.push(format!(
            "{}: PAMName= has no effect for connections: no account check, no session",
            tmpl.id
        ));
    }
    let ty = tmpl.get("Service", "Type").unwrap_or_default();
    if ty != "oneshot" && !tmpl.get_all("Service", "ExecStartPost").is_empty() {
        w.push(format!(
            "{}: ExecStartPost= runs after ExecStart= exits",
            tmpl.id
        ));
    }
    w
}

pub fn plan(cfg: &Config) -> Plan {
    let ld = Loader::new(cfg);
    let mut plan = Plan {
        extra_names: extra_names(cfg),
        ..Default::default()
    };

    let mut queue = seed_names(&ld);
    let def = ld.load("default.target");
    if def.is_loaded() {
        plan.default_target = Some(def.id.clone());
        queue.push(def.id.clone());
    }

    let mut loaded: BTreeMap<String, Unit> = BTreeMap::new();
    let mut raw: BTreeMap<String, Raw> = BTreeMap::new();
    // socket name -> service it activates
    let mut socket_service: BTreeMap<String, String> = BTreeMap::new();

    while let Some(name) = queue.pop() {
        if loaded.contains_key(&name)
            || plan.skipped.contains_key(&name)
            || plan.aliases.contains_key(&name)
        {
            continue;
        }
        if plan.extra_names.contains(&name) {
            plan.skipped
                .insert(name, "provided by extra s6-rc source".into());
            continue;
        }
        let unit = ld.load(&name);
        match unit.load_state {
            LoadState::Loaded => {}
            LoadState::Masked => {
                plan.skipped.insert(name, "masked".into());
                continue;
            }
            LoadState::NotFound => {
                plan.skipped.insert(name, "not found".into());
                continue;
            }
            LoadState::BadSetting => {
                plan.skipped
                    .insert(name, unit.load_error.clone().unwrap_or_default());
                continue;
            }
        }
        if unit.id != name {
            plan.aliases.insert(name, unit.id.clone());
            queue.push(unit.id.clone());
            continue;
        }
        if cfg.is_excluded(&unit.id) {
            plan.skipped
                .insert(name, "excluded by configuration".into());
            continue;
        }
        // Transient units (systemd-run) are supervised by the daemon from
        // RUN_DIR/dyn; in the database they would collide with that service
        // directory and make s6-rc-update fail.
        if unit
            .fragment
            .as_ref()
            .map(|f| f.starts_with(&cfg.transient_dir))
            .unwrap_or(false)
        {
            plan.skipped.insert(
                name,
                "transient (supervised on demand by the daemon)".into(),
            );
            continue;
        }
        if plan.extra_names.contains(&unit.id) {
            plan.skipped
                .insert(name, "provided by extra s6-rc source".into());
            continue;
        }
        plan.loaded.insert(unit.id.clone(), unit.clone());

        match unit.utype() {
            "service" | "target" | "mount" | "swap" => {}
            "path" => {
                let t = uinitconverter_base::pathspec::trigger_unit(&unit);
                plan.triggers.insert(unit.id.clone(), t.clone());
                queue.push(t);
            }
            "automount" => {
                // No autofs: the matching .mount is mounted eagerly instead.
                let m = format!("{}.mount", unit.id.trim_end_matches(".automount"));
                socket_service.insert(unit.id.clone(), m.clone());
                queue.push(m);
                plan.skipped.insert(
                    name,
                    "automount: the .mount is mounted at boot instead".into(),
                );
                continue;
            }
            "timer" => {
                let t = uinitconverter_base::timerspec::trigger_unit(&unit);
                plan.triggers.insert(unit.id.clone(), t.clone());
                queue.push(t);
            }
            "socket" => {
                let svc = unit.get("Socket", "Service").unwrap_or_else(|| {
                    let stem = unit.id.trim_end_matches(".socket");
                    if unit.get_bool("Socket", "Accept", false) {
                        format!("{stem}@.service")
                    } else {
                        format!("{stem}.service")
                    }
                });
                if acceptspec::is_accept(&unit) {
                    // A longrun of its own: s6-ipcserverd starts an instance
                    // of the template per connection (runner `accept`).
                    let tmpl = ld.load(&acceptspec::template(&unit));
                    // The connections' instances would run it all the same.
                    if cfg.is_excluded(&tmpl.id) {
                        plan.skipped.insert(
                            name,
                            format!(
                                "Accept=yes: template {} is excluded by configuration",
                                tmpl.id
                            ),
                        );
                        continue;
                    }
                    if tmpl.is_loaded() {
                        plan.loaded.insert(tmpl.id.clone(), tmpl.clone());
                    }
                    if let Some(why) = acceptspec::unsupported(&unit, &tmpl) {
                        plan.skipped.insert(name, why);
                        continue;
                    }
                    // s6-networking is optional: without it, TCP sockets wait.
                    let server = acceptspec::listener(&unit).map(|l| l.server());
                    if let Some(server) = server.filter(|s| !tools::available(s)) {
                        plan.skipped.insert(
                            name,
                            format!("Accept=yes: {server} is not installed (s6-networking)"),
                        );
                        continue;
                    }
                    let (mut requires, mut wants, mut after, before) = raw_dependencies(&ld, &unit);
                    // What the template itself names (not its implicit
                    // basic.target, which sockets.target is ordered before):
                    // systemd pulls these in per connection, here once.
                    requires.extend(tmpl.get_words("Unit", "Requires"));
                    wants.extend(tmpl.get_words("Unit", "Wants"));
                    after.extend(tmpl.get_words("Unit", "After"));
                    for n in requires.iter().chain(wants.iter()) {
                        queue.push(n.clone());
                    }
                    raw.insert(unit.id.clone(), (requires, wants, after, before));
                    loaded.insert(unit.id.clone(), unit);
                    continue;
                }
                if let Some(why) = acceptspec::refused(&unit) {
                    plan.skipped.insert(name, why);
                } else if svc.contains("@.") {
                    plan.skipped
                        .insert(name, "socket's service is a template (Accept=no)".into());
                } else {
                    socket_service.insert(unit.id.clone(), svc.clone());
                    queue.push(svc);
                    plan.skipped
                        .insert(name, "socket is bound by its service's runner".into());
                }
                continue;
            }
            other => {
                plan.skipped
                    .insert(name, format!("unit type .{other} is not translated"));
                continue;
            }
        }

        let (requires, wants, after, before) = raw_dependencies(&ld, &unit);
        for n in requires.iter().chain(wants.iter()) {
            queue.push(n.clone());
        }
        raw.insert(unit.id.clone(), (requires, wants, after, before));
        loaded.insert(unit.id.clone(), unit);
    }

    // For cgroup::make_slice().
    let slices = ld.slices().into_iter().map(|n| ld.load(&n));
    let slices = slices.filter(Unit::is_loaded);
    plan.loaded.extend(slices.map(|u| (u.id.clone(), u)));

    let resolve = |n: &str, plan: &Plan| -> Option<String> {
        if let Some(m) = cfg.mapped_dep(n) {
            if plan.extra_names.contains(m) {
                return Some(m.to_string());
            }
        }
        let n = plan.aliases.get(n).map(String::as_str).unwrap_or(n);
        let n = socket_service.get(n).map(String::as_str).unwrap_or(n);
        let n = plan.aliases.get(n).map(String::as_str).unwrap_or(n);
        (loaded.contains_key(n) || plan.extra_names.contains(n)).then(|| n.to_string())
    };
    // A dependency on a socket, which resolve() turns into its service.
    let via_socket = |n: &str, plan: &Plan| -> bool {
        let n = plan.aliases.get(n).map(String::as_str).unwrap_or(n);
        n.ends_with(".socket") && socket_service.contains_key(n)
    };
    // Services whose runner can hold sockets: on_demand candidates.
    let mut socket_activated: BTreeSet<String> = BTreeSet::new();

    let after_sets = ordering_sets(&raw, |n| resolve(n, &plan));

    let mount_points: Vec<(String, String)> = loaded
        .iter()
        .filter(|(_, u)| u.utype() == "mount")
        .map(|(id, u)| (id.clone(), uinitconverter_base::mountunit::where_of(u)))
        .collect();

    for (id, unit) in &loaded {
        let (requires, wants, _, _) = &raw[id];
        let after = after_sets.get(id).cloned().unwrap_or_default();
        let mut deps = BTreeSet::new();
        let (mut by_socket, mut by_name) = (BTreeSet::new(), BTreeSet::new());
        let mut unmets = BTreeSet::new();
        let is_target = unit.utype() == "target";

        for r in requires {
            if let Some(d) = resolve(r, &plan) {
                if via_socket(r, &plan) {
                    &mut by_socket
                } else {
                    &mut by_name
                }
                .insert(d.clone());
                deps.insert(d);
            } else {
                unmets.extend(unmet(&ld, r));
            }
        }
        for w in wants {
            if let Some(d) = resolve(w, &plan) {
                // Targets pull in everything they want; services only wait for
                // wanted units they are also ordered after.
                if is_target || after.contains(&d) {
                    if via_socket(w, &plan) {
                        &mut by_socket
                    } else {
                        &mut by_name
                    }
                    .insert(d.clone());
                    deps.insert(d);
                }
            }
        }
        let socket_deps: BTreeSet<String> = by_socket.difference(&by_name).cloned().collect();
        // RequiresMountsFor=: depend on the mount units covering those paths.
        let mut paths = unit.get_words("Unit", "RequiresMountsFor");
        if private_tmp(unit) {
            paths.extend(["/tmp".to_string(), "/var/tmp".to_string()]);
        }
        for path in paths {
            for (m, w) in &mount_points {
                if w != "/" && (path == *w || path.starts_with(&format!("{w}/"))) {
                    deps.insert(m.clone());
                }
            }
        }
        deps.remove(id);
        // Timers and path units start their unit through the daemon.
        if matches!(unit.utype(), "timer" | "path")
            && plan.extra_names.contains(&cfg.daemon_service)
        {
            deps.insert(cfg.daemon_service.clone());
        }
        // FDSTORE=1 goes to the uinitconverter-fdstore service. journald starts
        // before it otherwise (DefaultDependencies=no): "fd store not reachable".
        // So do the sockets the runner binds: unheld, a service that exits
        // (dmeventd -R) is not started again on activity.
        let fdstore_max: usize = unit
            .get("Service", "FileDescriptorStoreMax")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        // Service= may name an alias of the service.
        let sockets: Vec<&Unit> = socket_service
            .iter()
            .filter(|(s, svc)| {
                s.ends_with(".socket") && plan.aliases.get(*svc).unwrap_or(svc) == id
            })
            .filter_map(|(s, _)| plan.loaded.get(s))
            .collect();
        let has_sockets = !sockets.is_empty();
        if unit.utype() == "service"
            && (fdstore_max > 0 || has_sockets)
            && plan.extra_names.contains(FDSTORE_SERVICE)
        {
            deps.insert(FDSTORE_SERVICE.into());
        }

        let kind = if is_target {
            if *id == "sysinit.target" && plan.extra_names.contains(&cfg.sysinit_bundle) {
                deps.insert(cfg.sysinit_bundle.clone());
            }
            // fstab is mounted by the early mount-fs service.
            if *id == "local-fs.target" && plan.extra_names.contains("mount-fs") {
                deps.insert("mount-fs".into());
            }
            if *id == "sysinit.target"
                && cfg.journal
                && loaded.contains_key("systemd-journald.service")
            {
                deps.insert("systemd-journald.service".into());
            }
            Kind::Bundle
        } else if matches!(unit.utype(), "mount" | "swap") {
            Kind::Oneshot
        } else if matches!(unit.utype(), "timer" | "path" | "socket") || longrun_type(unit) {
            Kind::Longrun
        } else {
            Kind::Oneshot
        };

        let mut warnings = if is_target {
            Vec::new()
        } else {
            ignored_settings(unit)
        };
        if unit.utype() == "socket" {
            warnings.extend(accept_warnings(&ld, unit));
        }
        warnings.extend(slice_warning(&ld, unit));
        warnings.extend(unmets);
        // Accept=no sockets aren't planned on their own either.
        for sock in &sockets {
            let ignored = ignored_settings(sock).into_iter();
            warnings.extend(ignored.map(|m| format!("{}: {m}", sock.id)));
        }

        let log_atom = (kind == Kind::Longrun
            && unit.utype() == "service"
            && !cfg.journal
            && cfg.log_dir.is_some()
            && !uses_tty_or_file(unit))
        .then(|| format!("{id}.log"));
        let stop_atom = (kind == Kind::Longrun
            && unit.utype() == "service"
            && !unit.get_all("Service", "ExecStop").is_empty())
        .then(|| stop_atom(id))
        .filter(|n| !plan.extra_names.contains(n));
        // Without an fd store to hold the sockets, the runner just starts it.
        if kind == Kind::Longrun && unit.utype() == "service" && has_sockets {
            socket_activated.insert(id.clone());
        }

        plan.units.insert(
            id.clone(),
            Planned {
                id: id.clone(),
                kind,
                deps,
                log_atom,
                stop_atom,
                socket_deps,
                on_demand: false,
                warnings,
                timings: Timings::of(unit),
            },
        );
    }

    break_cycles(&mut plan);
    let aliases = plan.aliases.clone();
    resolve_conflicts(&mut plan, &loaded, &aliases);
    plan.boot = closure(&plan, plan.default_target.iter().cloned().collect());
    mark_on_demand(&mut plan, &socket_activated);
    if let Some(pre) = resolve("network-pre.target", &plan) {
        order_before_network(cfg, &mut plan, &after_sets, &pre);
    }
    plan
}

/// Plan::before_network. After=/Before= alone give no s6-rc dependency, so
/// the boot starts these first: the services ordered directly before the
/// target, enabled or not (rc.init looks), and the services those are ordered
/// after (ipset before iptables), each a step after them. Only the order of
/// what the boot starts counts: a disabled one's would bring others forward.
/// One that is ordered after the target itself, or needs such a service
/// (network-online.target's), would bring the network up: it is left to the
/// boot's change, and what it is ordered after still comes first.
/// Not followed through targets: every service is after basic.target.
/// rc.init leaves out one that needs initconvertd, all of them when
/// sysinit.target does.
fn order_before_network(
    cfg: &Config,
    plan: &mut Plan,
    after: &BTreeMap<String, BTreeSet<String>>,
    pre: &str,
) {
    let daemon = &cfg.daemon_service;
    let of = |id: &str| after.get(id).into_iter().flatten();
    // After the target, also through others (network-online.target).
    let late = |id: &str| {
        let (mut seen, mut stack) = (BTreeSet::new(), vec![id.to_string()]);
        while let Some(id) = stack.pop() {
            let new = of(&id).filter(|n| n.ends_with(".target") && seen.insert((*n).clone()));
            stack.extend(new.cloned());
        }
        seen.contains(pre)
    };
    let service = |id: &&String| id.ends_with(".service") && plan.units.contains_key(*id);
    // The set's active services (plan.boot for one it doesn't know yet), and
    // what they need: s6-rc-set-fix -u makes that active too.
    let active = |p: &&Planned| match install::set_rx(cfg, &p.id) {
        Some(rx) => rx == "always" || rx == "active",
        None => plan.boot.contains(&p.id),
    };
    let atoms = plan.units.values().filter(|p| p.kind != Kind::Bundle);
    let started = closure(plan, atoms.filter(active).map(|p| p.id.clone()).collect());
    // The one after the target that `id` would bring up, or is. What
    // sysinit.target needs is up before all of these.
    let sysinit = closure(plan, vec!["sysinit.target".into()]);
    let brings_late = |id: &String| {
        let needs = closure(plan, vec![id.clone()]);
        let mut needs = needs.difference(&sysinit);
        needs.find(|n| !n.ends_with(".target") && late(n)).cloned()
    };
    // All that is to start before `id`; in a circle, `id` too.
    let ahead = |id: &String| {
        let (mut seen, mut stack) = (BTreeSet::new(), vec![id]);
        while let Some(id) = stack.pop() {
            for n in of(id).filter(|n| started.contains(id) && service(n)) {
                if seen.insert(n.clone()) {
                    stack.push(n);
                }
            }
        }
        seen.into_iter().partition(|n| brings_late(n).is_none())
    };
    let mut rest: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut all = Vec::new();
    for id in of(pre).filter(service) {
        if let Some(n) = brings_late(id) {
            let w = format!("not started before {pre}: it is or needs {n}, ordered after it");
            all.push((id.clone(), vec![w]));
            continue;
        }
        let (first, left): (_, BTreeSet<_>) = ahead(id);
        let w = left.iter().filter(|n| started.contains(*n)).map(|n| {
            format!("doesn't wait for {n} at boot, which is or needs a service after {pre}")
        });
        all.push((id.clone(), w.collect()));
        rest.extend(first.iter().map(|n| (n.clone(), ahead(n).0)));
        rest.insert(id.clone(), first);
    }
    for id in rest.keys() {
        let mut warnings = Vec::new();
        for n in closure(plan, vec![id.clone(), "sysinit.target".into()]) {
            if n != *id && !n.ends_with(".target") && late(&n) {
                warnings.push(format!(
                    "to start before {pre}, but needs {n}, ordered after it, which starts first"
                ));
            }
            if plan.units.get(&n).is_some_and(|p| p.deps.contains(daemon)) {
                warnings.push(format!(
                    "not started before {pre}: it or sysinit.target needs {n}, which needs {daemon}"
                ));
            }
        }
        all.push((id.clone(), warnings));
    }
    for (id, warnings) in all {
        if let Some(p) = plan.units.get_mut(&id) {
            p.warnings.extend(warnings);
        }
    }
    while !rest.is_empty() {
        // Of those ahead, only a circle's members don't have to be up.
        let waits = |id, n| rest.get(n).is_some_and(|a: &BTreeSet<_>| !a.contains(id));
        let step = rest
            .iter()
            .filter(|(id, a)| !a.iter().any(|n| waits(*id, n)));
        let step: BTreeSet<String> = step.map(|(id, _)| id.clone()).collect();
        rest.retain(|id, _| !step.contains(id));
        plan.before_network.push(step);
    }
}

/// Planned::on_demand: of the services that hold sockets, those the boot
/// reaches only through socket dependencies (sockets.target wants
/// virtlogd.socket; nothing wants virtlogd.service itself). What such a
/// service requires does not count, as systemd does not start it at boot
/// either (iscsiuio Requires=iscsid); the runner starts it on activation.
fn mark_on_demand(plan: &mut Plan, socket_activated: &BTreeSet<String>) {
    let mut started = BTreeSet::new();
    let mut listening = BTreeSet::new();
    let mut stack: Vec<String> = plan.default_target.iter().cloned().collect();
    while let Some(n) = stack.pop() {
        let Some(p) = plan.units.get(&n) else {
            continue;
        };
        if !started.insert(n) {
            continue;
        }
        for d in &p.deps {
            if p.socket_deps.contains(d) && socket_activated.contains(d) {
                listening.insert(d.clone());
            } else {
                stack.push(d.clone());
            }
        }
    }
    for id in listening.difference(&started) {
        if let Some(p) = plan.units.get_mut(id) {
            p.on_demand = true;
        }
    }
}

/// The units in `stack` (default.target for the boot) and everything they
/// reach through bundle contents and dependencies, with their loggers and
/// `.stop` oneshots.
fn closure(plan: &Plan, mut stack: Vec<String>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    while let Some(n) = stack.pop() {
        let Some(p) = plan.units.get(&n) else {
            continue;
        };
        if !seen.insert(n) {
            continue;
        }
        stack.extend(p.deps.iter().cloned());
        if let Some(log) = &p.log_atom {
            seen.insert(log.clone());
        }
        if let Some(stop) = &p.stop_atom {
            seen.insert(stop.clone());
        }
    }
    seen
}

/// Conflicts=: if both units would start at boot, keep the one declaring the
/// conflict (e.g. gdm.service over getty@tty1.service) and drop the other
/// from every target, like systemd's transaction would.
fn resolve_conflicts(
    plan: &mut Plan,
    loaded: &BTreeMap<String, Unit>,
    aliases: &BTreeMap<String, String>,
) {
    let Some(def) = plan.default_target.clone() else {
        return;
    };
    let mut boot: BTreeSet<String> = BTreeSet::new();
    let mut stack = vec![def];
    while let Some(n) = stack.pop() {
        if !boot.insert(n.clone()) {
            continue;
        }
        if let Some(p) = plan.units.get(&n) {
            stack.extend(p.deps.iter().cloned());
        }
    }
    // A unit already dropped neither keeps nor drops: of a mutual
    // Conflicts= pair one stays (the first by name), not neither.
    let mut drops: Vec<(String, String)> = Vec::new();
    let mut dropped: BTreeSet<String> = BTreeSet::new();
    for (id, unit) in loaded {
        if !boot.contains(id) || dropped.contains(id) {
            continue;
        }
        for c in unit.get_words("Unit", "Conflicts") {
            let c = aliases.get(&c).cloned().unwrap_or(c);
            if c != *id
                && boot.contains(&c)
                && plan.units.contains_key(&c)
                && dropped.insert(c.clone())
            {
                drops.push((id.clone(), c));
            }
        }
    }
    for (keeper, dropped) in drops {
        for p in plan.units.values_mut() {
            if p.kind == Kind::Bundle {
                p.deps.remove(&dropped);
            }
        }
        if let Some(p) = plan.units.get_mut(&dropped) {
            p.warnings
                .push(format!("not started at boot: conflicts with {keeper}"));
        }
    }
}

fn uses_tty_or_file(unit: &Unit) -> bool {
    let out = unit.get("Service", "StandardOutput").unwrap_or_default();
    let input = unit.get("Service", "StandardInput").unwrap_or_default();
    input.starts_with("tty")
        || out.starts_with("tty")
        || out.starts_with("file:")
        || out.starts_with("append:")
        || out.starts_with("truncate:")
        || out == "null"
}

/// s6-rc refuses dependency cycles; systemd resolves them at runtime by
/// dropping jobs. Drop the edge that closes each cycle and report it.
fn break_cycles(plan: &mut Plan) {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Active,
        Done,
    }
    let names: Vec<String> = plan.units.keys().cloned().collect();
    let mut mark: BTreeMap<String, Mark> = names.iter().map(|n| (n.clone(), Mark::New)).collect();
    let mut removed: Vec<(String, String)> = Vec::new();

    fn visit(
        n: &str,
        plan: &Plan,
        mark: &mut BTreeMap<String, Mark>,
        removed: &mut Vec<(String, String)>,
        stack: &mut Vec<String>,
    ) {
        mark.insert(n.to_string(), Mark::Active);
        stack.push(n.to_string());
        if let Some(p) = plan.units.get(n) {
            for d in &p.deps {
                if removed.iter().any(|(a, b)| a == n && b == d) {
                    continue;
                }
                match mark.get(d).copied() {
                    Some(Mark::New) => visit(d, plan, mark, removed, stack),
                    Some(Mark::Active) => removed.push((n.to_string(), d.clone())),
                    _ => {}
                }
            }
        }
        stack.pop();
        mark.insert(n.to_string(), Mark::Done);
    }

    for n in &names {
        if mark[n] == Mark::New {
            visit(n, plan, &mut mark, &mut removed, &mut Vec::new());
        }
    }
    for (a, b) in removed {
        if let Some(p) = plan.units.get_mut(&a) {
            p.deps.remove(&b);
            p.warnings.push(format!(
                "dependency on {b} dropped to break an ordering cycle"
            ));
        }
        plan.broken_cycles.push(format!("{a} -> {b}"));
    }
}
