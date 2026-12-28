//! A plan written as s6-rc source definitions (the store).

use super::*;

fn write_file(path: &Path, content: &str, exec: bool) -> std::io::Result<()> {
    fs::write(path, content)?;
    if exec {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

pub fn write_source(cfg: &Config, plan: &Plan, dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let ld = Loader::new(cfg);
    let log_user = cfg.log_dir.as_ref().and_then(|_| cfg.logger_user());
    for p in plan.units.values() {
        let sdir = dir.join(&p.id);
        fs::create_dir_all(&sdir)?;
        write_file(&sdir.join("type"), &format!("{}\n", p.kind.as_str()), false)?;
        let list_dir = if p.kind == Kind::Bundle {
            "contents.d"
        } else {
            "dependencies.d"
        };
        fs::create_dir_all(sdir.join(list_dir))?;
        for d in &p.deps {
            fs::write(sdir.join(list_dir).join(d), "")?;
            // A bundle brings up the `.stop` oneshots of its longruns too:
            // `s6-rc -p change` would otherwise take one down alone and run
            // the ExecStop= of a service that stays up.
            if p.kind == Kind::Bundle {
                if let Some(stop) = plan.units.get(d).and_then(|u| u.stop_atom.as_ref()) {
                    fs::write(sdir.join(list_dir).join(stop), "")?;
                }
            }
        }

        if p.kind != Kind::Bundle && plan.boot.contains(&p.id) {
            fs::write(sdir.join("flag-recommended"), "")?;
        }

        match p.kind {
            Kind::Bundle => {}
            Kind::Oneshot => {
                for (file, cmd) in [("up", runner_cmd::UP), ("down", runner_cmd::DOWN)] {
                    let w = tool_words(cfg, &cfg.runner, cmd, &[], &p.id);
                    write_file(&sdir.join(file), &command_line(&refs(&w)), false)?;
                }
                write_file(
                    &sdir.join("timeout-up"),
                    &format!("{}\n", p.timings.up_ms),
                    false,
                )?;
                write_file(
                    &sdir.join("timeout-down"),
                    &format!("{}\n", p.timings.down_ms),
                    false,
                )?;
            }
            Kind::Longrun => {
                for (name, text, exec) in longrun_files(cfg, &p.id, &p.timings, p.on_demand) {
                    write_file(&sdir.join(name), &text, exec)?;
                }
                if let Some(u) = plan.loaded.get(&p.id) {
                    let snap = Snapshot::take(&ld, u.clone());
                    snap.write(&sdir.join(snapshot::SERVICE_FILE))?;
                }
                if let Some(stop) = &p.stop_atom {
                    write_stop_atom(cfg, plan, p, &dir.join(stop))?;
                }
                if let (Some(log), Some(log_dir)) = (&p.log_atom, &cfg.log_dir) {
                    write_file(&sdir.join("producer-for"), &format!("{log}\n"), false)?;
                    let ldir = dir.join(log);
                    fs::create_dir_all(&ldir)?;
                    write_file(&ldir.join("type"), "longrun\n", false)?;
                    write_file(&ldir.join("consumer-for"), &format!("{}\n", p.id), false)?;
                    write_file(&ldir.join("notification-fd"), "3\n", false)?;
                    if plan.boot.contains(log) {
                        fs::write(ldir.join("flag-recommended"), "")?;
                    }
                    write_file(
                        &ldir.join("run"),
                        &logger_run(log_dir, log_user, &p.id, true),
                        true,
                    )?;
                }
            }
        }
    }

    // Booted when /system-update exists (offline updates, dnf system-upgrade).
    let b = dir.join("uinitconverter-system-update");
    fs::create_dir_all(b.join("contents.d"))?;
    write_file(&b.join("type"), "bundle\n", false)?;
    // logind too: update tools may ask it to reboot when they are done.
    for u in ["system-update.target", "systemd-logind.service"] {
        if let Some(p) = plan.units.get(u) {
            fs::write(b.join("contents.d").join(u), "")?;
            if let Some(stop) = &p.stop_atom {
                fs::write(b.join("contents.d").join(stop), "")?;
            }
        }
    }

    // Without what the set masks: s6-rc leaves out a bundle that has a
    // masked service.
    for (n, step) in plan.before_network.iter().enumerate() {
        let b = dir.join(format!("{}{n:03}", config::BEFORE_NETWORK));
        for id in step {
            if install::set_rx(cfg, id) != Some("masked") {
                fs::create_dir_all(b.join("contents.d"))?;
                write_file(&b.join("type"), "bundle\n", false)?;
                fs::write(b.join("contents.d").join(id), "")?;
            }
        }
    }

    // Index read by the daemon and the runner.
    let idx = Index {
        units: plan
            .units
            .values()
            .map(|p| (p.id.clone(), (p.kind, p.log_atom.clone())))
            .collect(),
        aliases: plan.aliases.clone(),
        default_target: plan.default_target.clone(),
        triggers: plan.triggers.clone(),
    };
    fs::write(dir.join("..").join("index"), idx.render())?;
    write_holder(plan, &ld, &dir.join(snapshot::HOLDER), &idx)?;
    fs::write(dir.join("..").join("report.txt"), report(plan))?;
    Ok(())
}

/// The holder longrun (snapshot::HOLDER): the snapshots of the units that
/// have no service directory of their own, and the index, in its `data/`,
/// so they travel with the database. It never needs to run; started by
/// hand, it only waits.
fn write_holder(plan: &Plan, ld: &Loader, hdir: &Path, idx: &Index) -> std::io::Result<()> {
    let units = hdir.join(snapshot::HOLDER_UNITS);
    fs::create_dir_all(&units)?;
    write_file(&hdir.join("type"), "longrun\n", false)?;
    let pause = tools::path("s6-pause");
    write_file(&hdir.join("run"), &script(&[&pause]), true)?;
    write_file(&hdir.join(snapshot::HOLDER_INDEX), &idx.render(), false)?;
    for (id, u) in &plan.loaded {
        let own = plan.units.get(id).is_some_and(|p| p.kind == Kind::Longrun);
        if !own {
            let snap = Snapshot::take(ld, u.clone());
            snap.write(&hdir.join(snapshot::holder_file(id)))?;
        }
    }
    Ok(())
}

/// The `.stop` oneshot of a longrun (see index::stop_atom). Nothing depends
/// on it: s6-rc-update restarts a service that gains a dependency on a new
/// service, and an upgrade would have restarted every dependent of such a
/// longrun (gdm, with the session). So when s6-rc stops the longrun with
/// units that depend on it, its ExecStop= runs beside their stops rather
/// than after them; the longrun itself still goes down last.
pub(super) fn write_stop_atom(
    cfg: &Config,
    plan: &Plan,
    p: &Planned,
    sdir: &Path,
) -> std::io::Result<()> {
    fs::create_dir_all(sdir.join("dependencies.d"))?;
    write_file(&sdir.join("type"), "oneshot\n", false)?;
    fs::write(sdir.join("dependencies.d").join(&p.id), "")?;
    // Empty: nothing to do when it comes up.
    write_file(&sdir.join("up"), "", false)?;
    write_file(
        &sdir.join("down"),
        &command_line(&refs(&tool_words(
            cfg,
            &cfg.runner,
            runner_cmd::STOP_ATOM,
            &[],
            &p.id,
        ))),
        false,
    )?;
    // The runner ends ExecStop= at TimeoutStopSec= and always succeeds; a
    // failed down would keep s6-rc from stopping the service.
    let down = if p.timings.down_ms == 0 {
        0
    } else {
        p.timings
            .down_ms
            .saturating_add(10_000)
            .min(u32::MAX as u64)
    };
    write_file(&sdir.join("timeout-down"), &format!("{down}\n"), false)?;
    if plan.boot.contains(&p.id) {
        fs::write(sdir.join("flag-recommended"), "")?;
    }
    Ok(())
}
