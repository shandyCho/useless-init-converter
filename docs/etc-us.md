# uinitconverter: technical reference

**English** | [한국어](etc.md)

Everything that isn't needed for a first install: how it works, what is and isn't implemented, what `initconvert init` does, configuration and the source layout. To install, start with the [README](../README-us.md).

## Architecture

```
 systemctl / dnf scriptlets / libsystemd clients / dbus-daemon activation
              │ org.freedesktop.systemd1 (system bus + /run/systemd/private)
              ▼
   initconvertd ── jobs, unit state, enable/disable/preset, scopes
              │ s6-rc -u/-d, s6-svc, supervise/status
              ▼
   s6-rc database  ◄── initconvert-gen reload: unit files → s6-rc store →
              │          repository set "current" (s6 set ...) → commit, install
              │
   s6-supervise ── run/finish scripts call `initconvert-runner run|finish|up|down`
                   (User=, Environment=, sockets, NOTIFY_SOCKET, Restart=, ...)
                   and `initconvert-timers timer-run|path-run`
```

It works at the protocol level, not by replacing libraries: the real `systemctl`
and `libsystemd` talk to it exactly as they would talk to systemd.

## Scope

The project's rules, in this order:

1. Use s6 and its ecosystem's features first.
2. A systemd feature another package can replace is replaced by it (earlyoom
   for systemd-oomd, rsyslog and s6-log for logging without journald,
   util-linux `rfkill` for systemd-rfkill).
3. Only what nothing but systemd can do is done by systemd itself (logind,
   `systemd --user`, journald, udevd, run as s6 services).
4. s6 is PID 1.
5. Follow the Unix philosophy: small tools that each do one thing, composed.
6. Shell code that Rust can replace is replaced by Rust (what s6 itself
   expects as a script, such as a service's `run`, stays one).

uinitconverter is a bridge from systemd units to s6, not a second systemd.
It implements only:

1. what the real systemd programs that still run need from PID 1
   (systemd-logind, `systemd --user`, systemd-journald): the
   `org.freedesktop.systemd1` calls they make, transient slices and scopes,
   on-demand `user@UID.service`, cgroup delegation, the shutdown targets;
2. what it takes to run Fedora's unit files under s6-rc.

Anything else is out of scope, even when it would be easy to add: "systemd
does it too" is not a reason. A feature is added only for a real caller
(a program or a Fedora unit that needs it), and that caller is named in
`work_history.md`. This is why the s6 user manager was removed (see
[below](#the-s6-user-manager-removed)): it reimplemented `systemd --user`
itself, which no caller needs.

Both large systemd-shaped parts are frozen at what they do now (audit of
2026-11-11, `work_history.md` part 216):

- **The D-Bus surface** (`org.freedesktop.systemd1`): no method or property
  is added without a program that calls it. Seen calling in the VM (GNOME
  session, logout and login, user switch, lingering, RPM transactions):

  | Caller | Calls |
  |---|---|
  | systemd-logind | `StartTransientUnit`, `Scope.Abandon`, `StartUnit`, `StopUnit`, `Subscribe`; `ActiveState`, `LoadState`, `Job.State` |
  | polkitd | `GetUnitByPIDFD`; `Service.NoNewPrivileges` |
  | uresourced | `SetUnitProperties` |
  | gsd-power | `Manager.Virtualization` |
  | RPM scriptlets (`systemd-update-helper`, `%systemd_*` through systemctl) | `Reload`, `ReloadUnit`, `EnqueueMarkedJobs`, `SetUnitProperties`, `ListUnitsByPatterns`, `PresetUnitFiles`, `EnableUnitFiles`, `DisableUnitFilesWithFlagsAndInstallInfo`, `GetUnit`, `NeedDaemonReload` |
  | systemd-run (logind's and GNOME's scopes, `--pipe`) | `StartTransientUnit`, `GetAll`, `InvocationID` |
  | uinitconverter's runner and timers | `LoadUnit`, `StartUnit`, `ActiveState` |
  | `systemd --user` | `AttachProcessesToUnit` |
  | systemd-sleep | `FreezeUnit`, `ThawUnit` |

  The other methods are the systemctl verbs an admin uses. One method is
  called and not implemented, on purpose: `EnqueueUnitJobMany` (systemctl
  from systemd-update-helper), which carries on without it.
  `FreezeUnit` and `ThawUnit` answer `NotSupported`: systemd-sleep then suspends
  without freezing `user.slice`.
  Methods no file in Fedora's `/usr` names were removed (part 217:
  `Manager.AbandonScope`, `GetJob`, `UnrefUnit`, `Unit.TryRestart`,
  `ReloadOrRestart`, `ReloadOrTryRestart`). Properties only `systemctl
  show` prints stay: it is how an admin reads a unit's settings.
- **The sandbox** (`uinitconverter-exec`): Fedora's own services use it
  (of 248 non-systemd services, 47 set `ProtectSystem=`, 32
  `SystemCallFilter=`, 15 `IPAddressDeny=`, 13 `DeviceAllow=`), and no
  systemd program can apply it outside PID 1, so it stays. No directive is
  added without a Fedora unit that needs it; directives it doesn't know are
  ignored and listed in the report.

## Compared with booting systemd

**The main gain is control:** you get Fedora and GNOME with s6 as PID 1,
managed with s6's tools. The boot is a few seconds faster, the shutdown a few
seconds slower, and memory use is about the same. If you don't specifically want s6,
plain systemd is the better choice. The numbers below are release 0.6.0's, from
2026-12-29, and most are from a VM (see [Benchmark](#benchmark)).

**Real benefits**

- **s6 is the init and the admin interface.** PID 1 is
  s6-linux-init/s6-svscan, not systemd. You manage services with `s6 set`,
  `s6 live` and the s6-rc repository.
- **Predictable boot.** The boot runs a compiled s6-rc database, and nothing
  is regenerated at boot. If a change goes wrong, `uinitconverter.db=previous`
  boots the database from before the last install.
- **The boot is faster.** In the VM GNOME is ready 4.5 s after the kernel starts,
  against 8.6 s with systemd. About 3 of these 4 s are uinitconverter's own initramfs: with Fedora's it
  is 7.6 s. A real machine adds what neither init can change (firmware, a disk
  passphrase, slower devices).
- **More of systemd can be replaced.** uinitconverter's own initramfs removes
  systemd from the initramfs wherever it can boot the root (`--boot-only-s6=auto`,
  the default), journald is replaced by rsyslog and s6-log's
  plain-text logs (the default; `--journal=yes` runs journald), and NetworkManager handles DNS alone (the default;
  `--resolved=yes` runs systemd-resolved). The system bus is dbus-daemon with the default `--bus=daemon`.
- **Normal Fedora still works.** dnf, SELinux enforcing, GNOME and the real
  `systemctl` keep working. This is the advantage over a non-systemd distro
  like Artix, which isn't Fedora.

**Not real benefits**

| Area | Result on s6 compared with systemd |
|---|---|
| Memory | About the same: 1219 vs 1214 MiB in use at the idle GNOME desktop. The s6 boot's own processes need about 87 MiB more; the systemd boot keeps about 94 MiB of its initramfs. |
| Security | Not better overall. PID 1 is smaller, but `initconvertd` and its helper processes run as root, except the loggers, the journal relay and the fd store ([What runs as root](#what-runs-as-root)). In the comparison of the 27 services that run on both boots, one setting is weaker on s6: `/run` is writable for `uresourced` (read-only with systemd), which matters little, as it is root with every capability on both. 78 others differ without being weaker, 26 of them a process limit that depends on the memory left at boot. |
| Less systemd | Only partly. udevd, logind and `systemd --user` still run (GNOME needs logind and a user manager), and the `systemd` package stays installed. uinitconverter doesn't replace `systemd --user` (see [Scope](#scope)). |

**Costs compared with systemd**

- **Missing features:** generators, real autofs
  (automounts are mounted at boot instead), watchdog, credentials,
  and encrypted volumes in `/etc/crypttab` that the initramfs
  doesn't unlock. Details: [Not implemented (yet)](#not-implemented-yet).
- **A slower shutdown:** 5.1 s in the VM from `systemctl poweroff` to the end, against 2.4 s.
- **Limited testing:** each release is checked in a Fedora 45 VM, and real boots on
  one machine only.
- **Known problems:** until the shutdown order changed on 2026-10-31, gnome-shell
  crashed during 4 of 28 s6 shutdowns (with systemd, none of 34). No such crash has
  been seen since, but gnome-shell hung twice while its session ended and was aborted after
  5 s (2026-11-01 and 2026-11-20; with systemd, none of 61), cause unknown. The second is the
  only one of the 30 sessions that ended on the development machine from 2026-11-20 to
  2026-12-28. In the 99 s6 shutdowns of the benchmarks of 0.5.3 and 0.6.0 in the VM neither left a core dump. `s6-ftrigrd` can crash during a reload when s6-svscan
  starts a supervisor again meanwhile, which is upstream behaviour. A reload takes the
  supervisors of the services that are down away first, so that there is none to start again.
  If it crashes all the same, the reload retries and recovers in most cases (the new services'
  logger pipes included), and a core file is left; at worst every service stops. With `JOURNAL=no`, the service logs under `/var/log/uinitconverter`
  are readable by root and the `wheel` group.
- **More to maintain:** about 52,200 lines of Rust (tests included), much of it running as
  root, plus the skarnet packages you have to build yourself.

### Benchmark

Release 0.6.0 against the stock Fedora Workstation 45 (systemd 262, kernel
7.2.11) on 2026-12-29, in a VM with 3 GiB and 4 CPUs, all from the same base
image. Medians, with the lowest and highest in parentheses:

| | systemd | s6, the defaults | s6, Fedora's daemons | s6, Fedora's initramfs |
|---|---|---|---|---|
| **Boot:** kernel start to GNOME Shell ready, s | **8.6** (8.2-8.7) | **4.5** (4.4-4.6) | **4.2** (4.1-4.3) | **7.6** (7.5-7.7) |
| Kernel start to GDM's start, s | 7.4 (6.9-7.5) | 2.4 (2.3-2.5) | 2.2 (2.1-2.2) | 5.5 (5.5-5.6) |
| **Shutdown:** `systemctl poweroff` to the VM's exit, s | **2.4** (1.9-2.5) | **5.1** (4.6-5.4) | **4.8** (4.4-5.5) | **4.7** (4.6-5.2) |
| **Memory in use** (total - available), MiB | **1214** (1207-1234) | **1219** (1210-1227) | **1183** (1165-1198) | **1337** (1319-1359) |
| In use without any cache (total - free - cache), MiB | 952 (943-972) | 1038 (1029-1046) | 1005 (987-1020) | 1052 (1033-1074) |
| Left of the initramfs, never freed, MiB | 95 | 2 | 2 | 97 |
| Init and supervision (PSS), MiB | 12 | 69 | 55 | 69 |
| Logging (PSS), MiB | 14 | 10 | 16 | 11 |
| Kernel: unreclaimable slab, stacks, page tables, MiB | 119 | 163 | 143 | 163 |
| Processes | 114 | 483 | 314 | 483 |

"Fedora's daemons" is `--journal=yes --resolved=yes --bus=broker`, "Fedora's
initramfs" `--boot-only-s6=no`. Times: 10 boots and shutdowns of each, in
turn, one VM at a time, without the firmware and the boot loader, on a laptop on
mains power. Memory: the idle GNOME desktop 420 s after boot, 6 boots of each,
three VMs at a time. Every image has the same downloads (Fedora's update list, app
ratings): GNOME Software keeps them in memory, and a newer list alone made 90 MiB
of difference.

**Times**

- **Most of the faster boot is the initramfs.** With Fedora's, which runs systemd and
  udev first, the s6 boot is about 1 s faster than systemd's, not 4.
- The VM has no disk passphrase and little hardware. On the development machine
  the only figures are older logs of different days and builds (up to
  November 2026): about 19 s with s6 and 28 s with systemd until the login screen's session
  opened.
- On battery, on the same day, the two boots with Fedora's initramfs took 1.0 to 1.4 s longer
  (systemd 10.0 s, s6 8.6 s) and the other two about the same (4.5 and 4.3 s). The shutdowns took
  0.5 to 1.1 s longer (systemd 2.9 s, s6 5.7 to 5.8 s).
- **The shutdown takes about 3 s longer with s6.** Where the time goes wasn't
  looked into.

**Memory**

- **uinitconverter is not lighter than systemd.** One `s6-supervise` per service
  and per logger, a runner per service and `initconvertd` take 57 MiB more than
  PID 1 of systemd (the defaults), and that many more processes cost the kernel
  another 44 MiB. Without the cache, the s6 boot uses 87 MiB more.
- **The total is the same because of the initramfs.** Fedora's stays in memory where
  nothing can free it, as much as it takes unpacked (94.7 MiB), and dropping
  the caches doesn't help. Why it stays wasn't looked into. uinitconverter's own (38 MiB
  unpacked) is freed.
- **So an s6 boot with Fedora's initramfs uses more than systemd:** 1337 MiB,
  against 1219 with uinitconverter's initramfs and 1214 with systemd.
- **Fedora's daemons need less than the defaults** (36 MiB here): with journald there
  is no `s6-log` with its own `s6-supervise` for each service.
- **The s6 boot runs a little less:** no systemd-oomd, -homed, -machined and
  -userdbd, and no gssproxy here, about 9 MiB together.
- systemd and the s6 defaults differ by less than two boots of either do (up to
  28 MiB). The absolute numbers are this VM's: on real
  hardware, with your apps, they differ. An earlier measurement on the
  development machine (November 2026, older builds, at the login screen)
  gave 1154 for s6 and 1176 for systemd.

To run it again: `tests/vm-bench.sh`, see [TESTING-us.md](../TESTING-us.md).

## Components

uinitconverter is split by role. The **core** is one Cargo workspace (`crates/`):
its parts work together and may depend on each other. The **standalone
tools** (`standalone/`) are separate projects: each builds, installs and runs
on its own. `initconvert init` needs the fd store, and the journal relay with `JOURNAL=no`
(the default).

**Core tools** (installed in `/usr/libexec/uinitconverter`):

| Tool | Commands | Role |
|---|---|---|
| `initconvert-gen` | `reload`, `plan` | Translates every unit into an s6-rc store, syncs the s6-rc repository with it and the hand-written stores (`EXTRA_SOURCE`), then commits the set `current` and installs it as the boot and live database (`s6-rc-set-install`, `s6-rc-update`). Writes a coverage report. On a running s6 boot `reload` asks initconvertd, as `systemctl daemon-reload` does; initconvertd holds the locks and jobs back and runs `initconvert-gen reload --direct` as a program, reading what it prints (it doesn't contain the generator). See [The `s6` command](#the-s6-command-s6-frontend). |
| | `enable/disable/mask/unmask/preset/is-enabled` | Offline unit file management. |
| `initconvertd` | `daemon` | Serves `org.freedesktop.systemd1` on the system bus **and** on `/run/systemd/private` (systemd ≥ 259's `systemctl` uses only that socket when run as root). |
| `initconvert-runner` | `run/finish/up/down`, `stop-exec`, `reload-exec`, `stop-atom`, `confine`, `accept/accept-finish`, `connection` | Called by the generated s6 scripts and the daemon; does what systemd does between `fork()` and `exec()`. `stop-atom` is the `down` of a longrun's `UNIT.stop` oneshot (its `ExecStop=`). `confine UNIT -- COMMAND` gives a program s6 starts itself the unit's cgroup, limits and sandbox (the system bus with `--bus=broker`). `accept`/`accept-finish` are the `run`/`finish` of an `Accept=yes` socket (they exec s6-ipcserverd or s6-tcpserverd), which runs `connection` for each client. |
| `initconvert-timers` | `timer-run`, `path-run` | Runs one `.timer` (computes elapses) or `.path` unit (inotify) as an s6 longrun and asks the daemon to start the unit. |
| `initconvert-devices` | (none) | The s6 longrun `uinitconverter-devices`: reads udev's database and udevd's events and asks the daemon to start the units devices want (`SYSTEMD_WANTS`), with `StartWanted` on uinitconverter's own D-Bus interface (a start that never reloads). The daemon itself doesn't watch devices. |
| `initconvert` | any of the above (not `stop-atom`/`confine`/`accept`/`accept-finish`/`connection`) | The command users know (`/usr/bin/initconvert`): runs the tool that handles the command, so `initconvert reload` still works. `fdstore` and `journal-relay` run the standalone tools when they are installed. |
| | `log UNIT [-f]` | A service's log, wherever this install keeps it: `journalctl -u`, or `tail` on its s6-log directory with `JOURNAL=no`. To start or stop a unit use `systemctl` or `s6-rc`; `initconvertd` itself is only the daemon. |
| | `rc stop-starts` | What `rc.shutdown` does first: ends the `s6-rc` change that is starting services (the boot's, or one of the daemon's) and the oneshots it runs, then records in s6-rc what was started meanwhile (so it is stopped in order, with its `ExecStop=`) and stops what isn't ready. `--live DIR` for another live directory (tests). |
| | `rc start-before-network RUNLEVEL LIMIT_MS` | What `rc.init` does before the runlevel's change: brings up what RUNLEVEL has of the services to start before `network-pre.target` (see [What is implemented](#what-is-implemented)). `--live DIR` as above (tests). |
| | `rc stop-services` | The last step of `rc.shutdown`: stops every s6-rc service, initconvertd and what it needs (the bus among them) after all the others, within 3 minutes. `--live DIR` as above. |
| | `rc stop-instances` | What `rc.shutdown` does next (`initconvert rc shutdown`): one `dbus-send` call asking the daemon to stop the on-demand instances (`user@UID`, ...) before s6-rc stops the services they are ordered after. |
| | `init` | Sets up the s6 boot entry (see [What `initconvert init` does](#what-initconvert-init-does)). |
| | `--version` | This build and each installed tool's build. Says so and exits 1 when the core tools are from different builds. Each tool also has `--version`. |

Each core tool is its own RPM package, and the packages depend on each other
with `Requires`. The source stays in the one workspace; the library crates
(`uinitconverter-base`, `-install`, `-exec`, `-client`, `-version`) are used only to build
and are not packaged. The packages and how to build them:
[packages/README-us.md](../packages/README-us.md).

**Standalone tools** (each its own project and RPM):

| Project | Role | Without it |
|---|---|---|
| `initconvert-fdstore` | Holds `FDSTORE=` fds and listening sockets in a process of its own. Reads no configuration or unit files. | `initconvert init` doesn't go on. Another server can take its place: [the fd store protocol](fdstore-protocol-us.md). |
| `initconvert-journal-relay` | With `JOURNAL=no`: listens on journald's client sockets (`/run/systemd/journal/socket` and `stdout`) and forwards to rsyslog. dbus-broker, the session bus of `systemd --user`, refuses to start without them. The `journal-relay` service binds them and keeps a copy in the fd store, so programs stay connected to `socket` when the relay restarts; streams open on `stdout` still end then. While the relay can't run (it ended 3 times in 10 s, restarts on purpose included, or isn't installed), the service reads `socket` and discards, so that nobody who logs waits; a relay that kept ending is tried again after a minute. | `JOURNAL=no` (the default) needs it; with `JOURNAL=yes` nothing is missing. |

How each one is built, installed and run: [standalone/uinitconverter-fdstore](../standalone/uinitconverter-fdstore/README-us.md),
[standalone/uinitconverter-journal-relay](../standalone/uinitconverter-journal-relay/README-us.md).

### What runs as root

What needs no root runs as a user of its own, without capabilities. The packages
create the users (`/usr/lib/sysusers.d/uinitconverter*.conf`):

| Process | User | |
|---|---|---|
| `s6-log`: one per service, and s6's catch-all logger | `uinitconverter-log` (`LOG_USER`) | Reads whatever services print. It owns the directories below `LOG_DIR`, not `LOG_DIR` itself. |
| `initconvert-journal-relay` | `uinitconverter-relay` | Reads what any local user sends. Started as root, it changes its user once its sockets are set up. The reader that stands in for it runs as the same user. |
| `initconvert-fdstore` | `uinitconverter-fdstore` | The same. Only root may use its socket. |

If a user doesn't exist, its process runs as root and says so in the log: a missing
logger would hold up its service. An update changes the loggers at their next start,
and the catch-all logger with `initconvert init` and the next boot.

The rest runs as root:

| Process | Why |
|---|---|
| `s6-svscan`, `s6-supervise`, s6-rc's and s6-linux-init's own services | They start and signal processes of every user, and run the s6-rc changes. |
| `initconvertd` | Starts and stops services, makes cgroups. |
| `initconvert-runner run` | Becomes the service, or waits to: it sets up the cgroup and the sandbox and changes to `User=`. For `user@UID` it also closes the PAM session. |
| `initconvert-runner notify-helper` | Writes the unit's state, which initconvertd trusts (the main process it signals, for one), ends a start that takes too long, and runs `ExecStartPost=`. It reads what the service sends, so it keeps only `CAP_KILL`, for ending another user's process; with `ExecStartPost=` from when those commands are done. |
| `initconvert-timers`, `initconvert-devices` | They tell initconvertd to start units, which only root may. As other users they would need rights of their own in initconvertd, for programs that read nothing from users. Once started they give up every capability; `path-run` keeps `CAP_DAC_READ_SEARCH`, as it also watches closed directories. They are still root, so they can ask initconvertd for anything. |

udevd, rsyslog, earlyoom and the translated services run as the users that Fedora's
units give them.

## What is implemented

**Translation** (`.service` → longrun/oneshot, `.target` → bundle, `.timer`/`.path` → longrun, `.mount`/`.swap` → oneshot)
- `Requires=`, `Requisite=`, `BindsTo=`, and `Wants=` combined with `After=`/`Before=`, become s6-rc dependencies. Targets pull in all of their `Wants=`.
- `.wants/`, `.requires/` and `.upholds/` directories, aliases, templates/instances, masking, drop-ins, specifiers. Drop-ins and these directories count for every name of a unit, its aliases' too (`default.target.wants/` for `graphical.target`, `display-manager.service.d/` for `gdm.service`). If several have a file of the same name, the one that systemd takes counts: the unit's own name before an alias, then `/etc` before `/usr/lib`, then the full name before the template and `foo-.service.d/`.
- Implicit dependencies: `DefaultDependencies=` → `sysinit.target`; `Type=dbus` → `dbus.socket`. A unit with `DefaultDependencies=no` still starts after the `mount-api` early step at boot (the API file systems, `/run` relabelled) without a dependency on it: rc.init brings `mount-api` up in an s6-rc change of its own before the boot's change, as systemd's PID 1 sets these up before any unit. Services with `BusName=` (and another `Type=`) are also ordered after `dbus.socket`: systemd starts them by bus activation, but here a socket unit may start them at boot.
- `After=`/`Before=` without a requirement gives no s6-rc dependency: with one, stopping the first unit would stop the second. At boot one such order is kept, a firewall before the network. The generator writes the services ordered directly before `network-pre.target`, and the services those are ordered after (`ipset` before `iptables`), as numbered bundles (`uinitconverter-before-network-000`, ...). After `sysinit.target` and before the boot's change, rc.init brings up what the runlevel has of them, one bundle after the other; a disabled one stays down. The offline update leaves this out. Limits:
  - All of them together get 30 s, whatever they are (`cloud-init-local` too). Then rc.init logs it and the boot goes on without them: the network comes up unfiltered. Ending a hanging start can take 10 s more, and the boot's change starts it again.
  - A firewall counts as up when its unit does, also when its start failed. Fedora 45's `firewalld.service` has no `Type=`: it is up when its program was started, before its rules are loaded, as with systemd.
  - `sysinit.target` comes up without a time limit, so a unit below it that hangs now also holds back what doesn't depend on that unit (dbus, `sshd.socket`, `debug-shell`, ...). The login on tty9 stays.
  - What needs initconvertd is left to the boot's change (logged). Every `.path` and `.timer` needs it, so one below `sysinit.target` (clevis's `clevis-luks-askpass.path`) turns this off for all of them. `initconvert plan` warns about it.
  - After an `s6 set` change without a reload, a firewall enabled that way still starts first, but maybe before the services it is ordered after; those of one disabled that way still start early; masking one drops its whole bundle, so the others in it don't start first either; and an unmasked one doesn't start first.
  - Not covered: later starts, a firewall ordered only before the network manager itself (`Before=NetworkManager.service`) or through a target of its own, and one with `WantedBy=` or `RequiredBy=network-pre.target` but no `Before=` (systemd orders that before the target by itself). A service that itself needs the network or is ordered after it is left to the boot's change, and a firewall doesn't wait for it (`initconvert plan` warns). A firewall doesn't wait for a `.mount` unit or a service of your own in `/etc/s6/sources` either; a firewall from there isn't started first, and a network manager from there isn't recognised as one.
- Dependency cycles are broken (and reported) instead of failing the compile.
- `DEP_MAP` maps systemd units to hand-written s6 services. For example, `dbus.service` → `dbus`.
- An enabled `.socket` pulls in its service. The runner binds the sockets, matched by name or by `Service=`. A service the boot pulls in only through its sockets (sockets.target wants `virtlogd.socket`, nothing wants `virtlogd.service`) is on demand: its runner only binds the sockets and waits (`run --on-demand`, "on demand" in `initconvert plan`).
- `Conflicts=`: if both units would start at boot, the conflicted one is dropped from the targets (for example `gdm.service` over `getty@tty1.service`). At runtime, starting or restarting a unit stops the units it conflicts with, and those that list it in their own `Conflicts=`.
- Job side effects as with systemd: stopping a unit also stops the running units that have it in `PartOf=`, `BindsTo=` or `Requires=` (database units and on-demand instances alike), and restarting it restarts those with `PartOf=`. A running unit with `StopWhenUnneeded=yes` is stopped once no running unit needs it (`Requires=`, `Requisite=`, `Wants=`, `BindsTo=`), also right after a job started it directly. A target's state is its own: a stopped target is inactive even while units it pulled in still run, and starting it again starts its wanted units that are no longer active (a oneshot that already ran). A `Type=notify` service that sends `STOPPING=1` is stopped, with what is bound to it (gnome-session's monitor ends a session this way). A `Type=notify` service with `NotifyAccess=all` may hand its main process over with `MAINPID=`, as podman's quadlet units do (`podman run -d` exits once conmon runs the container): its runner then stays as s6's process, forwards signals to the current main process, and the service ends when that one does. A start of a unit while another start of it is pending merges into that one, as systemd merges jobs: it gets the same result without running again (the GNOME leader and two `gnome-session-ctl` start `gnome-session-shutdown.target` at once). Unlike systemd, a restart does not propagate along `Requires=` (restarting dbus would restart everything that needs it).
- Stopping a unit whose start an `s6-rc` change waits for (the boot's, or another unit's start): the start ends as under systemd, with `ExecStopPost=` but without `ExecStop=`. A long-running service is then `inactive`, a oneshot `failed` with result `signal`. The change goes on: units ordered after it start, units that require it don't. s6-rc keeps the stopped unit as up until the next stop or start, as for a unit whose condition failed. A unit that the change has not begun to start yet can't be stopped this way.

**Mounts, swap, path units**
- `.mount` and `.swap` units run `mount(8)`/`swapon(8)`. Their state comes from the kernel (`mountinfo`, `/proc/swaps`), so `systemctl status tmp.mount` is correct whoever mounted it. `RequiresMountsFor=` becomes a dependency on the covering mount units; if one of them failed and is still not mounted, the unit is not started (as with `Requires=`), and starting it tries the mount again.
- A `.mount` unit's `Where=` must be the real path: as in systemd, the start fails if any component of it is a symlink, root's own included (`/var/run/NAME`: write `/run/NAME`). Missing directories are made, the last one with `DirectoryMode=`. A `Where=` inside a directory that another user controls (a home directory, a service's state directory) is mounted on the very directory that was checked, so that user can't lead it elsewhere by changing the path meanwhile: `mount(8)` mounts at a temporary place of root's (`/run/uinitconverter/mount.NAME`), and from there it is bound on that directory. For unmounting there, the kernel is asked directly as well, by the directory that was checked, so no `umount.TYPE` program runs (`umount.nfs`, for example).
- `.automount` units are mounted eagerly at boot (there is no autofs support).
- `/etc/fstab` is still mounted by the early `mount-fs` service, which `local-fs.target` contains. Symlinks in a mount point are followed if they are root's, in a directory only root can change; a line whose mount point leads through any other symlink is not mounted, and the log says so. Where another user could change the path, as in a home directory, the filesystem is mounted on the very directory that was checked, so changing the path meanwhile leads it nowhere else; such a mount point must exist beforehand (`X-mount.mkdir` doesn't make it).
- Network file systems in fstab (NFS, CIFS, a line with `_netdev`) are not mounted: `mount-fs` runs before the network, and nothing reads fstab again later. `initconvert init` and the boot's log name such lines. Write a `.mount` unit instead and turn it on with `systemctl enable`.
  ```ini
  # /etc/systemd/system/srv-nas.mount
  [Unit]
  Wants=network-online.target
  After=network-online.target
  [Mount]
  What=nas.example:/export
  Where=/srv/nas
  Type=nfs
  [Install]
  WantedBy=multi-user.target
  ```
- `.path` units: `PathExists=`, `PathExistsGlob=`, `DirectoryNotEmpty=` (re-checked while the unit is inactive), `PathChanged=`, `PathModified=` (inotify), `MakeDirectory=`, `TriggerLimitBurst=`.

**Timers**
- `OnCalendar=` with the full `systemd.time(7)` syntax: weekdays, lists, ranges, `/step` repetitions, `~` (days from the end of the month), the shorthands, and `UTC` or IANA time zones. Around a DST change it elapses as systemd does (a skipped time never, a repeated time once).
- `OnBootSec=`, `OnStartupSec=`, `OnActiveSec=`, `OnUnitActiveSec=`, `OnUnitInactiveSec=`.
- `Persistent=` (catches up a missed run; counted from the first start, as systemd does. The missed run starts at once with the timer, `RandomizedDelaySec=` does not delay it), `RandomizedDelaySec=`, `FixedRandomDelay=`, `Unit=`.
- `systemctl list-timers` and `systemctl status x.timer` show next and last elapse. After a boot, `LAST` of a timer with `Persistent=yes` is its last run before it; that of any other is empty until it runs, as with systemd.

**Failure semantics.** s6-rc has no soft dependencies: depending on a bundle
means depending on every service in it, so one failing wanted unit would stop
everything ordered after it. uinitconverter therefore uses s6-rc only for ordering:
- every start is reported to s6-rc as successful, and the real result is
  recorded (`failed`, `timeout`, ...);
- a unit whose `Requires=`, `BindsTo=` or `Requisite=` failed is not started,
  and its job result is `dependency`, as with systemd;
- starting a unit retries its failed requirements, and re-checks conditions of
  a unit that was skipped earlier.

**Execution** (runner)
- `Type=simple|exec|notify|notify-reload|dbus|forking|oneshot|idle`. Readiness for each type is mapped onto s6's notification fd.
  As with systemd, every user may send to `$NOTIFY_SOCKET` (a daemon may switch to its own user before it sends `READY=1`), and the messages of other processes are refused only once received. So the socket's path has a random name, new for each start, that uinitconverter shows to no other user: it is in the service's environment and in a state file only root can read.
  Whoever knows the path can still hold up that one service's messages, though not the limit of its start: a process of the service's own user, or one that gets the service's environment. Some programs also show it to others: podman puts it on the command line of a container's `conmon`, which every user can read (a root container in a `Type=notify` unit), and with `JOURNAL=yes` a core dump's journal entry has the crashed process's environment, for those who may read the system journal. With a `RUN_DIR` so long that the path would have 100 bytes or more, the socket is an abstract one, whose name every user can read in `/proc/net/unix` (not with the default `/run/uinitconverter`).
- `ExecStartPre/Post`, `ExecCondition`, `ExecStop`, `ExecStopPost`, `ExecReload`, with the `-@+!:` prefixes and `$VAR`/`${VAR}` expansion (`$VAR` is split into words as systemd does, quotes and backslashes in its value respected).
- `User=`, `Group=`, `SupplementaryGroups=`. `DynamicUser=` is approximated by a persistent system user, with the protections that it implies under systemd (`NoNewPrivileges=`, `RestrictSUIDSGID=`, `ProtectSystem=strict`, `ProtectHome=read-only`, `PrivateTmp=`), and its state, cache and log directories are 0700.
  As in systemd, they are resolved for a start; a user that is gone by the stop (GDM's greeter user)
  only fails the ExecStop*= commands it would run (217/USER), not the stop.
- `PAMName=`: opens a PAM session, runs the service in a child process, and closes the session when it exits, like systemd. libpam is loaded at runtime. It has no effect with `Type=forking`, `Type=oneshot` and for `Accept=yes` connections; the report says so.
- The commands that run beside a service (`ExecReload=`, `ExecStop=`) run in its cgroup, in a `.control` below it as under systemd, and are ended with it. A service whose cgroup can't be made or entered doesn't start.
- `Delegate=` and `DelegateSubgroup=`: the unit's cgroup is handed to the service user (needed by `systemd --user`).
- `Environment=`, `EnvironmentFile=` (no wildcards), `PassEnvironment=`, `UnsetEnvironment=`, `WorkingDirectory=`, `RootDirectory=`, `UMask=`, `Nice=`, `OOMScoreAdjust=`, `Limit*=`.
  For each command, root reads an `EnvironmentFile=` that only root controls before the sandbox, `RootDirectory=` and the user switch, so the service's user need not be able to read it (`root:root` 0600).
  That is a regular file of root's which no one else can write (nor through an ACL), where the same holds for every directory on the way and every symlink is root's; with `RootDirectory=` the host's file is the one that counts.
  Unlike with systemd, any other file is read as the service's user, inside the sandbox and the `RootDirectory=`.
  An optional file (`-`) that exists but can't be read or parsed is skipped, and the runner logs a line for each command: `EnvironmentFile=-PATH skipped: ERROR`. A missing one is skipped without a line.
  So a service can still start without an optional file's options when the file, a directory on the way or a symlink isn't only root's (`/var/tmp`, the service's `StateDirectory=`) and the service's user can't read it. If `InaccessiblePaths=` covers such a file, a service that stays root reads it as empty, without a line.
- `Runtime/State/Cache/Logs/ConfigurationDirectory=`. A symlink on the way is followed only if it and its directory are root's and no one else can write the directory; that goes for each symlink such a link leads through, or the start fails. `ConfigurationDirectoryMode=` applies only to a directory that the start makes.
- `RootDirectory=`: `ProtectSystem=` and the like and `+` paths apply to the host's paths, not to those inside it; the report names them.
- `StandardInput/Output/Error=` (null, tty, file:, append:, truncate:; unlike systemd, a symlink in a file's path is followed only if it and its directory are root's and no one else can write the directory, or the start fails), `TTYPath=`, and the console settings of getty-style units (`getty@`, `serial-getty@`, `kmsconvt@`, `console-getty`, `container-getty@`), as systemd: `TTYVHangup=`; `TTYReset=` (sane line settings, no exclusive mode, a VT back in text mode, before the program starts and after it exits); `TTYVTDisallocate=` (the VT is freed with its scrollback after the program, or the screen and scrollback cleared when it is the visible one); `UtmpIdentifier=`/`UtmpMode=` (an `INIT_PROCESS` record in `/run/utmp` and `/var/log/wtmp` at the start and the `DEAD_PROCESS` logout record when the program exits, so `last` shows text-console logouts). Not done: giving the tty back to root:tty after the program (agetty does that when it starts again).
- Socket activation for `Accept=no`: `ListenStream/Datagram/SequentialPacket/FIFO/Special`, with `LISTEN_FDS`, `LISTEN_PID` and `LISTEN_FDNAMES` set. A service that exits cleanly while it has sockets is started again on the next activity on them, as with systemd (systemd-rfkill exits when idle). Starting a `.socket` (`systemctl start`, udev's `SYSTEMD_WANTS`) starts its service with the socket. `RemoveOnStop=` removes the socket files on a stop, not on a restart. Unlike with systemd, a symlink above the path of a unix socket, `ListenFIFO=` or `ListenSpecial=` is followed only if it and its directory are root's and no one else can write the directory, or the start fails. The same goes for `Symlinks=`, where the link is left out with a message in the log.
- `BindToDevice=` limits a socket unit's IP sockets to one interface, with `Accept=no` and `Accept=yes`. As systemd waits for the interface's device unit, the start waits for the interface (up to 45 s, and no longer than `TimeoutStartSec=`); if it isn't there by then, or the kernel refuses, the start fails and nothing listens. A name no interface can have also fails the start, where systemd ignores it and listens on every interface. When one of a service's socket units has the setting, the IP sockets kept across a restart must be the ones the units describe now (name, type, address and interface); if one isn't, because `BindToDevice=` was set or changed or a port moved to another unit, all the service's sockets are bound anew. Taking the setting out of the last such unit takes effect after a stop and a start. An interface that is removed and made anew (`wg-quick down` and `up`) needs a restart of the service (with `Accept=yes`, of the socket).
- `IPAddressDeny=`, `IPAddressAllow=`, `RestrictNetworkInterfaces=`, `IPIngressFilterPath=` and `IPEgressFilterPath=` in a `.socket` unit (drop-ins included; an empty assignment takes them back) are not enforced, so a unit that has one of them and listens on at least one IP address or port is not opened at all, its unix sockets included. `initconvert plan` lists it as skipped, with the setting; the other units are generated and started as usual. With `Accept=no`, a service that would get the socket (it requires the socket, or the socket is enabled or was started by hand) fails to start with that message instead of running without it, and `systemctl start` of the socket is an error. A socket that only a service's `Sockets=` names is not opened with or without the setting; that service starts without it. With `Accept=yes` there is no s6 service for the socket. Other units that require the socket start without it, as with every skipped socket. A socket that is already open when the setting is added stays open for now. With `Accept=no`, run `systemctl daemon-reload` and then restart the socket: its port is closed, and its service is `failed`. With `Accept=yes`, stop the socket and then run `systemctl daemon-reload`. A reload that would stop something that runs is not applied to the running system (see "A reload never restarts a running service" below): here a running `Accept=yes` socket with the setting, or an instance service (`NAME@x.service`) that only its socket brings in. Then every such socket stays open to every address until the next boot, restarted or not; so stop what the reload names in the log and run `systemctl daemon-reload` again. To limit who may connect, use the firewall, or the settings in the service when it opens the port itself. Units that listen only on unix sockets, FIFOs and the like are opened; the settings have no effect there, and `initconvert plan` says they are ignored.
- `Accept=yes` with one `ListenStream=`, a unix path (e.g. `polkit-agent-helper.socket`) or an IP port (e.g. `sshd.socket`): the socket is an s6 service of its own, where `s6-ipcserverd` (unix) or `s6-tcpserverd` (TCP, from the optional s6-networking package) accepts and starts one instance of the template per connection, named as systemd names it (`NAME@N-PID-UID.service`, or `NAME@N-LOCALIP:PORT-REMOTEIP:PORT.service`). TCP instances also get `REMOTE_ADDR` and `REMOTE_PORT`. The instance gets the connection on fd 3 (`LISTEN_FDS=1`, and `LISTEN_FDNAMES=` the socket's `FileDescriptorName=` or `connection`: systemd's varlink services such as `journalctl` serve only on an fd named `varlink`) and, with `StandardInput=`/`StandardOutput=socket`, on stdin/stdout. It runs `ExecStartPre=`, `ExecStart=`, `ExecStartPost=`, `ExecStop=` and `ExecStopPost=` with the template's user, sandbox and cgroup. Templates may be `Type=simple`, `exec` or `oneshot`. `MaxConnections=` (default 64) and `MaxConnectionsPerSource=` become the server's `-c`/`-C`, at most 1000 for unix sockets and 16384 for TCP. Without `s6-tcpserverd` a TCP socket is not generated, and `initconvert plan` says so. `systemctl status` shows `Accepted:` and `Connected:`. While a connection runs, its instance is a unit like any other: `systemctl list-units` lists it, `systemctl status` shows its main process, and `systemctl stop` sends it `KillSignal=` (SIGKILL after `TimeoutStopSec=`) and then runs `ExecStopPost=`. A main process ended by SIGTERM, SIGHUP, SIGINT or SIGPIPE counts as success, as with systemd. Stopping the socket leaves running connections alone, as with systemd. A socket that can't be bound (`sshd.socket` while `sshd.service` holds port 22: `Conflicts=` isn't enforced) is `failed` and isn't retried until it is started again.
- On-demand activation at boot: an on-demand service is `inactive` until the first activity on its sockets, as under systemd (iscsid, the libvirt daemons, cupsd, dmeventd, hostnamed). It then also starts the on-demand services it requires (`Requires=`/`BindsTo=`/`Wants=`) that are still waiting. A start by a job (`systemctl start`, a dependency, D-Bus activation, a `.path` unit) runs it at once; s6 restarting one that ran (`Restart=`, `systemctl restart`) doesn't wait either. After `systemctl stop` the sockets are closed, as before. The fd store holds the sockets.
- `Restart=` (all modes), `RestartSec=`, `SuccessExitStatus=`, `RestartPrevent/ForceExitStatus=`, `StartLimitBurst/IntervalSec=` (also by its old name `StartLimitInterval=` in `[Unit]`, as Fedora's intel_lpmd.service has it). The start limit counts s6-supervise's own record, the service's death tally (`s6-svdt` shows it, `systemctl reset-failed` clears it with `s6-svdt-clear`): more deaths than the burst within the interval, whatever their cause, and the service is given up, as systemd counts every start. `systemctl start` ends with the first try's result, as with systemd, and a stop or start of a service that waits for `RestartSec=` takes effect at once.
- The scripts gen writes for s6 (`run`, `finish`, the s6-log loggers) are execline, like the hand-written ones: no shell runs at a service's start.
- `OnFailure=`, `OnSuccess=`, `SuccessAction=`, `FailureAction=` (reboot/poweroff/halt).
- `FDSTORE=1` / `FileDescriptorStoreMax=`: stored fds are held and handed back
  after a restart (journald and logind use this). Listening sockets are held
  the same way, so they stay open across service restarts. The store is its
  own s6 service (`initconvert-fdstore`, or another server that keeps to
  [the protocol](fdstore-protocol-us.md)), so the fds also survive a restart of
  initconvertd.
  Services with `FileDescriptorStoreMax=` start after it. A stored fd can keep
  the store from answering (its `close()` may block); initconvertd goes on
  then: a stop waits at most 5 s for the unit's fds to be dropped (0.2 s once
  the store has left a request unanswered), and otherwise they are dropped when
  the store goes on, before the unit's next start gets any. A start that needs
  the store fails after `TimeoutStartSec=`.
- `TimeoutStartSec=` is enforced by the runner: on timeout the start fails and the service is terminated. A service that keeps extending it (`EXTEND_TIMEOUT_USEC=`) may go on, but s6-rc waits no more than 10 minutes beyond `TimeoutStartSec=`: then the change goes on beside the start.
- `TimeoutStartSec=` and `TimeoutStopSec=` default to 45 s, as in Fedora's systemd (`.mount` and `.swap`: 90 s). `DefaultTimeout*Sec=` of `system.conf` isn't read: give a unit that needs longer its own limit, in the unit or a drop-in. `TimeoutStopSec=` holds for all commands of `ExecStop=` together, for the end of the main process, and for all commands of `ExecStopPost=` together (systemd: for each command). When it is over, the rest of that list isn't run, also after a command with `-`. Processes left over get 2 s before and after `ExecStopPost=`, then SIGKILL. The stop of an instance that still doesn't end has the result `timeout`, and the instance stays as running.
- `RemainAfterExit=yes` works with `Type=simple`, `exec`, `idle` and `forking` too: after a clean end of the main process the service stays `active (exited)`, and `ExecStop=` runs at the stop, without `$MAINPID` (libvirt-guests, rpc-statd-notify). Not with `Type=notify` or `dbus`, nor with `PAMName=`.
- Output goes to an s6-log directory of the service's own (`JOURNAL=no`, the default; `initconvert log UNIT` shows it). With `JOURNAL=yes` it goes to **systemd-journald** through its stdout stream protocol (as PID 1 does): journald attributes it to the unit from the cgroup, so `journalctl -u UNIT` and the log lines in `systemctl status` work.
- Conditions and asserts: `Condition*=`/`Assert*=` for paths, the kernel command line, virtualization, security and more.
- `systemctl set-property` (`SetUnitProperties`): `CPUWeight=`, `IOWeight=`, `MemoryMin=` and `MemoryLow=` of a running unit go to its cgroup at once; uresourced gives the active user's session a higher CPU and I/O weight and keeps 250 MB of memory for it this way. They last until the unit stops, also without `--runtime`: nothing is written to `/etc/systemd/system.control`, and what is there isn't read (uresourced sets its values at each start). Any other setting but `Markers=` is refused; use a drop-in.
- cgroup v2 at systemd's paths (`system.slice/<unit>`), `KillMode=`, and `MemoryMax/High`, `CPUQuota/Weight`, `TasksMax`, `IOWeight`. Those of its `Slice=` apply too, from the slice's unit file and drop-ins (Fedora's `user-.slice.d` gives every user `TasksMax=33%`), and those of the slices above it. A slice gets them when its cgroup is made: a changed limit holds after the slice is gone and made again, for `system.slice` after a reboot. `DevicePolicy=`, `DeviceAllow=`, `IPAddressDeny=` and `MemorySwapMax=` of a slice are not applied, which the conversion report warns of (instances of templates aren't in the report). `MemoryPressureWatch=`/`MemoryPressureThresholdSec=` give the services `MEMORY_PRESSURE_WATCH`/`MEMORY_PRESSURE_WRITE` as systemd does (the cgroup's `memory.pressure`, `/dev/null` for `off`); without them sd-event daemons search /proc/pressure, which SELinux denies for some (systemd-hostnamed).
- Sandboxing: `PrivateTmp`, `ProtectSystem`, `ProtectHome`, `Read{Write,Only}Paths`, `InaccessiblePaths`, `NoNewPrivileges`, `CapabilityBoundingSet`, `AmbientCapabilities`, `PrivateDevices`, `PrivateNetwork`, `PrivateIPC`, `PrivateMounts`, `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname`, `ProtectProc`, `ProcSubset`, `PrivateUsers` (`self`, `identity`, `full`; `managed` needs systemd-nsresourced, so it gets the `self` mapping; if the namespace can't be set up the unit doesn't start, except on a kernel without user namespaces), with the same mounts (Linux 5.12 or later), capability drops, syscall filters and implied `NoNewPrivileges=` as systemd. `PrivateNetwork=` also implies `PrivateMounts=` unless that is turned off and remounts `/sys` for the new network namespace, keeping the mounts below it; if the remount fails, the service still starts and logs it. Differences: each process of a unit (`ExecStartPre=`, main, `ExecStop=`) gets its own network/IPC/UTS namespace, where systemd shares one per unit; `ProtectControlGroups=private|strict` only make the cgroup tree read-only (no cgroup namespace). Every other directive is listed as "ignored" in the report.
- seccomp: `SystemCallFilter=`, `SystemCallErrorNumber=` and `SystemCallArchitectures=`, with systemd's syscall groups (`@system-service`, ...; `crates/uinitconverter-exec/src/syscall-groups.txt`, from `systemd-analyze syscall-filter`), and `RestrictAddressFamilies=`, `RestrictNamespaces=`, `MemoryDenyWriteExecute=` (the kernel's `PR_SET_MDWE` when it has it, as systemd), `LockPersonality=`, `RestrictRealtime=`, `RestrictSUIDSGID=`, with systemd's rules and errnos. As in systemd, `RestrictAddressFamilies=` doesn't cover the i386 ABI (its `socket()` goes through `socketcall()`). libseccomp is loaded at run time.
- cgroup BPF: `DevicePolicy=`, `DeviceAllow=` (`/dev/` nodes and `char-`/`block-` classes from /proc/devices, globs included; `PrivateDevices=` implies `DevicePolicy=closed`), `IPAddressDeny=` and `IPAddressAllow=` (addresses, prefixes, `any`, `localhost`, `link-local`, `multicast`). Like systemd, the runner attaches hand-assembled eBPF programs (`sd_devices`, `sd_fw_ingress`, `sd_fw_egress`) to the unit's cgroup before anything runs there, and a program the kernel refuses is logged (`... not enforced: ...`) without failing the start. Differences: the address lists are compiled into the program instead of BPF maps, and lists set on slices are not applied. Those of `.socket` units: see `IPAddressDeny=` under socket activation above.
- SELinux as under systemd: the s6 tree runs in `init_t` (policy module `dist/selinux/uinitconverter.cil`), so services enter their own domains (`chronyd_t`, `xdm_t`, ...) and `user@.service` can start `systemd --user` in the user's domain. `RuntimeDirectory=` and the other directories, and socket files, get their file_contexts label; the sockets of socket units carry the label of the service that uses them.

**D-Bus API** (what `systemctl` and libraries call)
- Jobs: `Start/Stop/Restart/TryRestart/Reload/ReloadOrRestart…Unit`, with `JobNew`/`JobRemoved` signals and systemd's job results (`done`, `failed`, `dependency`, `timeout`). Isolate is supported: only a target with `AllowIsolate=yes` can be isolated (`NoIsolation` otherwise, as systemd), and units with `IgnoreOnIsolate=yes` that are up stay up (`rpc-statd.service`, for one). Isolate runs `s6-rc -p -u change` with those units in the selection.
- Queries: `GetUnit`, `LoadUnit`, `GetUnitByPID`, `GetUnitByPIDFD` (polkitd asks it for every caller), `ListUnits*`, `ListJobs`, `GetUnitProcesses`. Unit, Service, Target, Scope and Job properties are available, including `GetAll("")`, in systemd 262's order (the Unit interface first, then each interface's own; `systemctl show -p A,B` prints in that order). `PropertiesChanged` (`ActiveState`, `SubState`) is sent for every unit whose state changes, also without a job on it (a service that exits, a stop through `Conflicts=` or `PartOf=`), within about a second. The list methods refuse (`LimitsExceeded`) a list of more than 4096 names, patterns or states, a pattern or state of more than 255 bytes, and patterns with a `[` of more than 4096 bytes together (the slowest to match); `ListUnitsByNames` lists a name given twice once. Many calls at the same time can still slow the daemon, as with any method; a user other than root can have 256 in progress. `Conditions` and `Asserts` show what the last start found (0 before one): reading them checks nothing. `GetUnitProcesses` leaves out the command lines of other users' processes for a caller whose own `/proc` hides them (`hidepid=`, `ProtectProc=`).
- Unit files: `Enable/Disable/Reenable/Mask/Unmask/Preset*UnitFiles`, `GetUnitFileState`, `ListUnitFiles*`, `Get/SetDefaultTarget`.
- Manager: `Reload`/`Reexecute` (regenerate and update the s6 database), `KillUnit`, `ResetFailed*`, `Set/UnsetEnvironment`, `PowerOff/Reboot/Halt`.
- The units a service runs are those its s6-rc database was generated from, as systemd runs the units it loaded until `daemon-reload`: gen writes each unit into the database (a longrun's `data/unit`; every other unit and the index in the `data/` of the `uinitconverter-units` service, which is `usable` in the set and never runs), and the runner, the timers and initconvertd read them from the live database. A unit file edited without `systemctl daemon-reload` doesn't change what the next start runs, nor what `systemctl show` reports, and `systemctl status` warns that the unit file changed on disk (`NeedDaemonReload`, from the loaded files' paths and mtimes); units the database doesn't carry are loaded from disk on demand, as systemd loads any unit, and kept until the next reload. A rollback boot (`uinitconverter.db=previous`) runs the older database's units and reads its index. Units the daemon starts outside the database (template instances such as `user@UID.service`, `systemd-run` units, a socket started by hand) are written when it starts them, to `RUN_DIR/units/ID/snapshot`, and loaded again at each reload. The `confine` command of the hand-written s6 services (`dist/s6`) reads its unit file, which isn't in the database. Without a live database, or with one generated by an older version, the unit files are read as before.
- Package installs and updates: the systemd RPM's file triggers run `systemctl daemon-reload`, which regenerates the s6 database, so a newly installed unit gets its s6 service right away (with dnf, GNOME Software or PackageKit alike); the new service starts as enabled or disabled in the s6 set as systemd's preset made it. On an update, the package's scriptlets mark its units with `Markers=+needs-restart`/`+needs-reload` (`SetUnitProperties`), and `systemctl enqueue-marked` (`EnqueueMarkedJobs`) then restarts the running ones or reloads them, as with systemd, in their `After=`/`Before=` order among themselves (tuned-ppd after tuned). A marked socket that its service's runner binds (cups.socket, cockpit.socket) restarts that service, once even when the service is marked too. For user units, the file trigger reloads `user@*.service` (the user manager re-executes on `ReloadSignal=`; the reload waits for its `RELOADING=1`/`READY=1`, as with `Type=notify-reload` everywhere) and runs `systemctl --user -M UID@ enqueue-marked` in each user manager, which goes through `systemd-run --pipe` (stdio passed as file descriptors) and `systemd-stdio-bridge`.
- Transient units: `StartTransientUnit` for `.scope` and `.slice` units, with `PIDs` or `PIDFDs` (used by logind, podman and flatpak). Also `AttachProcessesToUnit`, `Scope.Abandon`, and the reference-counting calls (accepted). Scopes and slices are recorded in `/run/uinitconverter/units`, so a restarted daemon takes them over (session scopes keep working). The settings that confine or limit a scope or slice (`DevicePolicy=`, `DeviceAllow=`, `IPAddressDeny=`, `MemoryMax=`, `TasksMax=`, ...) are not applied: it starts without them, because machined, libvirt and the container tools send them and expect success, and initconvertd logs which ones (`... not applied to a scope: ...`).
- **`systemd-run`**: transient `.service`, `.timer` and `.path` units, including auxiliary units (`--on-calendar`/`--on-active` send a timer and its service). Properties become a unit file in `/run/systemd/transient/`. A setting that confines the service and that it wouldn't get fails the call, and nothing is started: `SystemCallFilter=`, `RestrictAddressFamilies=`, `RestrictNamespaces=`, `IPAddressDeny=`, `DeviceAllow=`, `PrivateTmp=disconnected` and `PrivateUsers=self` and the like (use a unit file, where they are applied), `--root-directory=` and `--same-root-dir` (use `-p RootDirectory=`), a `+` path together with `RootDirectory=`, the old `InaccessibleDirectories=`, `ReadOnlyDirectories=` and `ReadWriteDirectories=`, and what the runner doesn't apply at all (`PrivatePIDs=`, `KeyringMode=private`, `TemporaryFileSystem=`, `BindReadOnlyPaths=`, `RootImage=`, `SELinuxContext=`, ...). Other settings that are not supported are left out: resource limits other than `MemoryMax=`, `MemoryHigh=`, `TasksMax=` and `CPUQuota=` (a percentage of memory or tasks too), `MountFlags=`, `BindPaths=`, `MountImages=`, a read-only (`:ro`) `StateDirectory=` or the like, and one with a link (`NAME:LINK`), whose directory isn't made either. `CapabilityBoundingSet=` and `AmbientCapabilities=` leave the service none of these capabilities, whichever they list. `InaccessiblePaths=`, `ReadOnlyPaths=` and `ReadWritePaths=` take absolute paths, literally (no specifiers). `DynamicUser=yes` brings `NoNewPrivileges=yes`, `RestrictSUIDSGID=yes`, `ProtectSystem=strict`, `ProtectHome=read-only` and `PrivateTmp=yes`, as in a unit file. With `RootDirectory=`, the `Protect*=` settings and `PrivateTmp=` cover the host's directories, not those in the new root. `systemd-run --wait` gets `PropertiesChanged` and the exit status. Finished transient units are unloaded.
- Template instances are created on demand without recompiling the database, for example `user@1000.service` and `user-runtime-dir@1000.service`. Their dependencies start first, and units that require a stopped unit are stopped with it. At shutdown, the active instances are stopped before s6-rc's services, so their `ExecStop=` runs (systemd-backlight@ saves the brightness). They get 110 s in all; what is left then is killed at the end. An instance without an `ExecStop=` that has `DefaultDependencies=no` and no `Conflicts=shutdown.target` is left alone until then, as under systemd (mdmon@ has to outlive the services that write to its RAID). Oneshot instances are recorded in `/run/uinitconverter/dyn-oneshot`, so this also holds after the daemon was restarted. A restarted daemon also takes over the running instances (their service directories in `/run/uinitconverter/dyn`), so it reports and stops them as before. An instance whose service ended on its own (`Restart=` done with it) loses its `s6-supervise` and logger after 10 s: its result (`inactive`/`failed`) still shows, units that require it keep running, as under systemd, and the next start creates it again.
- `ExecStop=` of a long-running service also runs when s6-rc stops it directly: at shutdown, `s6 live stop`, `s6 live reset`, a package update removing it. Each such service gets an s6-rc oneshot `UNIT.stop` that depends on it (so s6-rc takes it down first) and runs the `ExecStop=` with `$MAINPID` in its `down`, within `TimeoutStopSec=`. The daemon brings `UNIT.stop` up whenever s6-rc has the service up, and `systemctl stop` lets it run the `ExecStop=` (once). Oneshots with `RemainAfterExit=yes` always ran theirs from their own `down`. Differences: units that depend on the service are stopped beside its `ExecStop=`, not before it (nothing depends on `UNIT.stop`: on an upgrade s6-rc-update would restart every unit that gained a dependency on a new service); and `s6 process restart`/`s6-svc` act on the process alone, so no `ExecStop=` runs then. On-demand instances are stopped by the daemon at shutdown.
- Starting `poweroff.target`, `reboot.target` or `halt.target` (which is how logind powers off) runs the configured shutdown command.
- D-Bus activation: answers dbus-daemon's `ActivationRequest` and replies with `ActivationFailure` when a start fails. With `--bus=broker`, dbus-broker-launch starts services through `StartUnit` (with `SystemdService=`) or `StartTransientUnit` (a transient `dbus-:1.N-NAME@K.service` for the others) and watches `JobRemoved` and the unit's `ActiveState`, as with systemd.
- Authorization: mutating calls need root, a uid in `ALLOW_UIDS`, or a polkit
  grant for systemd's action IDs (`manage-units`, `manage-unit-files`,
  `reload-daemon`, `set-environment`; the policy ships with systemd). Without
  polkit, non-root callers are denied. `ALLOW_UIDS` is root-equivalent.
  Which calls of other users than root the system bus passes on is decided by
  systemd's bus policy file, as on the systemd boot; uinitconverter has none of
  its own. What it doesn't list (`systemctl reload-or-restart --marked`,
  uinitconverter's own interface) the bus refuses, to a user in `ALLOW_UIDS` too.
  Calls on one unit pass polkit the `unit` and `verb` details as systemd does,
  so rules that match on them work. As in systemd, `AttachProcessesToUnit`
  with an empty unit name means the caller's own unit, and an unprivileged
  caller in a delegated unit (`Delegate=yes` or a controller list) that runs
  as the caller may move its own processes into it, also from outside it
  (a user manager moving an app started from an ssh login into its app
  scope).
- SELinux access checks as systemd 262 makes them, before polkit and for
  root too: the caller's label (from the bus, or `SO_PEERSEC` on the private
  socket) needs the method's permission in class `service` on the unit
  file's label (`start`, `stop`, `reload`, `status`), or in class `system` on
  initconvertd's own label (`reload`, `status`, `halt`, `reboot`, `enable`,
  `start`) for manager calls and units without a unit file. `ListUnits`
  leaves out the units the caller may not see. Permissive mode and
  permissive domains only log the denial (to initconvertd's stderr).
- D-Bus activation is accepted only from the bus daemon itself, and never makes
  the daemon regenerate its database.
- Jobs on the same unit run one after another. A queued job can be cancelled, and a stop ends a start that is running.
- Units wanted by devices (udev's `SYSTEMD_WANTS`, e.g. `bluetooth.target` for a
  Bluetooth adapter, `sound.target`, `bolt.service`) start when the device
  appears: `initconvert-devices` (its own s6 service) reads udevd's events and, when it starts, udev's database, and asks the daemon to start them. Excluded
  units among them (`systemd-backlight@`, `systemd-rfkill`,
  `systemd-vconsole-setup`) are skipped.

## Not implemented (yet)

- Encrypted volumes in `/etc/crypttab` that the initramfs does not unlock (systemd opens them with `systemd-cryptsetup@` units). The LUKS root disk is unlocked by the initramfs and works; `initconvert init` warns about the others.
- `Accept=yes` with more than one listener, anything but `ListenStream=` (or `vsock:`), and with a `Type=notify`, `forking` or `dbus` template: the socket is skipped, and `initconvert plan` gives the reason. An instance disappears when its connection ends, also when it failed: systemd keeps failed ones until `systemctl reset-failed`, so here they don't count in `systemctl --failed` (their result is in the socket's log and `ExecStopPost=`). Restarting or reloading a running connection fails. The template's `Wants=` and `Requires=` are started with the socket rather than per connection.
- `Accept=no`: starting a `.socket` at run time still starts its service at once, and an on-demand service's requirements that are not on demand themselves are started at boot (s6-rc dependencies).
- autofs: `.automount` units mount eagerly.
- systemd's own services that are not in `INCLUDE` don't run, and starting one fails with "excluded by uinitconverter configuration": systemd-homed (`homectl`), systemd-machined (`machinectl`), systemd-userdbd, systemd-networkd, systemd-timesyncd and systemd-oomd among them. NetworkManager, chrony and earlyoom take the place of the last three; `userdbctl` still answers for the users in `/etc/passwd`.
- systemd generators: none of the system's runs on the s6 boot (the user ones run in `systemd --user`). `/etc/fstab` is mounted by the `mount-fs` s6 service and the zram swap set up by the `zram` one; units that other generators would make (e.g. `systemd-gpt-auto-generator`'s, `rc-local`) don't exist there.
- `AccuracySec=` (timers fire on time instead of coalescing), `WakeSystem=`, `OnClockChange=`, `OnTimezoneChange=`. These timer keys are accepted without effect, so the report doesn't list them as ignored.
- `ReadWriteOnly=` in `.mount` units: accepted without effect, so the report doesn't list it as ignored. A mount that can't be read-write falls back to read-only, util-linux `mount`'s default (systemd's `ReadWriteOnly=no`). No Fedora unit sets it.
- `RestartMode=` (Fedora's malcontent services set `RestartMode=debug`), `SyslogFacility=` and `TimeoutAbortSec=`: accepted without effect.
- `TimeoutStopFailureMode=`: a service that doesn't stop in time is killed with SIGKILL, as with systemd's own default `terminate`. Fedora's `service.d/10-timeout-abort.conf` sets `abort` for every service, which ends it with SIGABRT and leaves a core dump. The report names this setting once at the top, with the number of units, and not under each unit; "services without warnings" doesn't count it as a warning.
- Freezing units (`systemctl freeze`): systemd-sleep suspends without freezing the user sessions.
- Watchdog, credentials (`LoadCredential=`, `ImportCredential=`), `PrivatePIDs=`, `RemoveIPC=`, `KeyringMode=`, `RestrictFileSystems=` (a BPF LSM program in systemd), and IP accounting (`IPAccounting=`).
- Cancelling a job that is already running (`systemctl cancel`). A stop does end a running start, see the next item.
- Job modes: jobs on a unit run one after another, so `replace` cancels a conflicting job that is still waiting, and a stop also a running start, as with systemd. Other running jobs are finished first. `ignore-dependencies` and `ignore-requirements` start a unit without its dependencies only when it runs outside s6-rc (instances, transient and user units); a unit in the s6-rc database still gets the dependencies s6-rc compiled in.
- `PrivateNetwork=` in `[Socket]`, `JoinsNamespaceOf=` and `NetworkNamespacePath=`.
- `TimeoutSec=` of `.mount` and `.swap` units: s6-rc's own limits hold whatever it says (start 105 s, stop 90 s).
- `PathChanged=` and `PathModified=` may also start the unit for something that happened to a directory above the path. No change is missed; there may be a start too many.
- `LISTEN_PID` is the runner's PID, not the service's, for a service with `Type=forking` or `PAMName=`: `sd_listen_fds()` finds no sockets there.
- A `CPUWeight=`, `IOWeight=`, `MemoryMin=` or `MemoryLow=` taken out of a unit stays on a cgroup that exists already until a reboot (it may be uresourced's, so it isn't removed). A `MemoryMax=`, `MemoryHigh=`, `CPUQuota=` or `TasksMax=` taken out is lifted at the next start.
- `Requires=`, `Requisite=` or `BindsTo=` a unit that is masked, missing or can't be loaded: the service starts without it; systemd refuses to start it. `initconvert plan` warns about each (a missing device, mount or swap isn't reported: it may exist without a unit file). To keep a service from starting, disable or mask the service itself. `RequiresMountsFor=` a masked mount starts it with both.
- When initconvertd restarts (`s6 process restart uinitconverterd`, or s6-supervise after it ended), the services, scopes and timers go on and it takes them over. It forgets the jobs in progress (`systemctl start` then fails, though the start itself goes on), the `Markers=` of an update not yet acted on, `systemctl set-environment`, and that a target was stopped: that one shows as active again if its units run.
- `RuntimeDirectory=NAME:LINK`: the directory is made and the log says that the link isn't (`StateDirectory=`, `CacheDirectory=` and `LogsDirectory=` get theirs). The third field (`:ro`) has no effect.
- `KillMode=control-group` at the s6 boot's shutdown: s6-rc stops the database's services itself there, so a service's other processes get the signal only after its main process has exited (stops through the daemon signal them together as systemd does).
- Unit settings of the services with their own s6 scripts in `dist/s6` (`dbus`, `udevd`, `earlyoom`, `syslog`, `coredump`): they take the cgroup, limits, sandbox and user from the unit, but the command line and the restart and stop behaviour are in the script. So drop-ins that change `ExecStart=`, `Restart=`, `KillMode=`, `TimeoutStopSec=` or `Type=` don't reach them.

## Offline updates and kernel updates

- **`dnf system-upgrade` / `dnf offline`:** they create `/system-update` and reboot. rc.init then
  boots the `system-update` bundle instead of `default`: early boot, D-Bus,
  uinitconverter, logind, and `system-update.target`, whose wanted units run the
  transaction. This is the same switch systemd's system-update generator makes.
  `OnFailure=`/`SuccessAction=` in those units are honored, and the
  reboot at the end goes through uinitconverter's `Reboot`.
- **New kernels:** the kernel-install plugin
  `/usr/lib/kernel/install.d/90-uinitconverter.install` copies the BLS
  entry that Fedora's grub plugin writes for each kernel and adds the s6
  options from `/etc/uinitconverter/boot-options`. The s6 entry follows kernel
  updates, and removed kernels lose theirs.

## Dependencies

**Required** (the `uinitconverter` packages require these, so dnf installs them):

| Package | Used for |
|---|---|
| skalibs, execline, s6, s6-rc, s6-linux-init | PID 1, supervision, the service database. Fedora doesn't package them, and uinitconverter's releases don't include them: build them with `dist/rpm/build-skarnet-rpms.sh` |
| s6-frontend (recommended) | The `s6` command (see [The `s6` command](#the-s6-command-s6-frontend)); built with the others |
| mdevd (recommended) | Loads the drivers in the s6 initramfs (`--boot-only-s6=yes`); built with the others |
| s6-networking, with s6-dns (recommended) | `s6-tcpserverd` for `Accept=yes` sockets on an IP port (`sshd.socket`); built with the others |
| systemd | Not a package dependency (Fedora's base system has it), but it must stay installed: systemctl, udevd, journald, logind, `systemd --user`, tmpfiles, sysusers, libsystemd |
| dbus-daemon | The system bus (`--systemd-activation`), or dbus-broker with `--bus=broker`; dbus-broker stays for the user bus |
| dbus-tools | `dbus-send` in the shutdown, `dbus-uuidgen` for a missing `/etc/machine-id` |
| util-linux | `mount`, `swapon`, `mountpoint` for mount units and early boot; `rfkill` for the radio state |
| shadow-utils | `useradd` for the system users that stand in for `DynamicUser=` |
| policycoreutils, policycoreutils-python-utils | `restorecon` and `semodule` for the SELinux module; `semanage` for `initconvert init` |
| grubby | The boot entry (`initconvert init`) |
| rsyslog or syslog-ng | The syslog daemon with `JOURNAL=no`, the default |

**Libraries loaded at run time (recommended).** uinitconverter `dlopen()`s them, so
none is needed to build. Without one, the matching feature is missing:

| Library (Fedora package) | Without it |
|---|---|
| `libpam.so.0` (pam) | Units with `PAMName=` fail (exit 224), so `user@.service` and GNOME do not start |
| `libselinux.so.1` (libselinux) | No labelling of `RuntimeDirectory=` & co., socket files and socket-unit sockets; services may get wrong labels. No SELinux access checks on D-Bus callers |
| `libseccomp.so.2` (libseccomp) | `SystemCallFilter=` is skipped with a message, as in systemd without seccomp. fwupd refuses to start |

**Recommended packages:** earlyoom (replaces systemd-oomd), kbd (the console's
keymap and font), chrony, NetworkManager.

**Build:** cargo and rust. The core uses zbus, tokio, futures-util, libc,
rustix, jiff and serde (`Cargo.toml`); the standalone tools libc and rustix.

## Testing on Fedora

Step-by-step instructions from a fresh clone to a GNOME session on s6, with
what to check and how to report problems: [TESTING-us.md](../TESTING-us.md).

## Try it without root

Needs s6, s6-rc, execline, dbus-daemon, busctl and python3 (on Fedora, build
the skarnet RPMs first; see the [README](../README-us.md#installation)). Nothing runs as root and the
host's init system is never touched.

```sh
cargo build                           # the core; sandbox.sh builds the standalone tools
tests/sandbox.sh ~/sdc-sandbox        # private s6-svscan, s6-rc and D-Bus bus
tests/check.sh ~/sdc-sandbox          # about 860 scenario checks, ending with an unprivileged-caller phase (once per sandbox)
tests/systemctl.sh status hello.service   # the real systemctl, in a namespace
tests/systemctl.sh list-units --all
tests/sandbox.sh ~/sdc-sandbox stop
```

`tests/systemctl.sh` uses the host's `systemctl`. On a distro without one, set
`SYSTEMD_ROOT=` to an extracted Fedora `systemd` + `systemd-shared` +
`systemd-libs` RPM. This setup was tested on Artix with Fedora 44's systemctl 259.5.

## What `initconvert init` does

The project was called **sdcompat** before. To move an sdcompat install to
uinitconverter (remove, then install as new), see "Moving from sdcompat" in
[packages/README-us.md](../packages/README-us.md#moving-from-sdcompat).

`initconvert init` **adds** a GRUB entry, "Fedora (s6 + uinitconverter)", and keeps the
normal systemd boot as the default unless you pass `--default-s6`. It installs
nothing: when a setting needs a package that is missing, it stops and prints
the `dnf install` command. It also tries the fd store server, and stops when none
works. Both come before it asks or changes anything. Backups of anything it overwrites go to
`/var/lib/uinitconverter/setup-backup/`. It shows its plan, asks, and then:

1. Shows the installed builds (`initconvert --version`): the core packages must
   come from one build.
2. Writes the settings in `/etc/uinitconverter/` (`JOURNAL=`, `RESOLVED=` in
   `uinitconverter.conf`, the s6 services in the `uinitconverter-sysinit` bundle) and
   `/etc/s6.conf` for the `s6` command. The package installs the s6 services
   (early boot, dbus-daemon, the daemon, earlyoom). By default (`JOURNAL=no`)
   an s6-only rsyslog config is used instead of systemd-journald, so the systemd boot, where journald owns `/dev/log`, is
   unaffected; the s6 service `journal-relay` then serves journald's client
   sockets and forwards to rsyslog (only MESSAGE, priority, facility,
   identifier and PID are kept).
3. Enables chronyd and NetworkManager when they are installed (a missing one
   is only a warning) and, when gdm is installed, enables gdm and sets
   `graphical.target` as the default.
4. Runs `initconvert reload --no-update`, which creates the s6-rc repository and its set `current` (from systemd's enable state) and installs the boot database, and prints the translation summary. It also creates `/etc/s6/sources` for your own s6-rc services.
5. Generates `/etc/s6-linux-init/current` with a rescue getty on tty9.
6. SELinux: labels `bin/init` as `init_exec_t` and loads the policy module
   (`/usr/share/uinitconverter/selinux/uinitconverter.cil`, from `dist/selinux/`), which labels the s6, s6-rc, s6-linux-init and
   execline programs and uinitconverter's binaries `init_exec_t`, so that the whole
   s6 tree stays in `init_t` as systemd does. It also allows the few things
   s6 does that systemd does not (the catch-all logger's fifo, links in
   `/run/service`, the run scripts of `user@UID.service` in /run/uinitconverter).
   The package loads the module when it is installed and removes it when it is removed.
7. On the s6 boot, restarts initconvertd so the installed build takes over.
8. Runs the package's kernel-install plugin for every installed kernel, which copies the boot entry with `init=/usr/sbin/init-selinux` added. It removes the
   splash (`rhgb quiet`, `plymouth.enable=0`), because plymouth's quit unit is
   systemd-only. On the first run it also adds `enforcing=0`; `--selinux=enforcing` leaves that out.

Options:

| Option | Effect |
|---|---|
| `--dry-run` | Print every command, change nothing (works without root). It ends with the command that applies it: `sudo initconvert init` with the same options minus `--dry-run` |
| `-y`, `--yes` | Don't ask before starting |
| `--journal=yes\|no` | `no`: no systemd-journald, a syslog daemon plus one s6-log directory per service (needs the `--syslog` package and `uinitconverter-journal-relay`) / `yes`: back to journald |
| `--syslog=rsyslog\|syslog-ng` | The syslog daemon with `--journal=no` (default rsyslog). Its configuration goes to `/etc/uinitconverter/rsyslog.conf` or `syslog-ng.conf`; the distribution's stays as it is. Both write the files of Fedora's rsyslog defaults (`/var/log/messages`, `secure`, `maillog`, `cron`, …) |
| `--resolved=yes\|no` | `no`: no systemd-resolved on the s6 boot, NetworkManager handles DNS itself / `yes`: back to resolved |
| `--bus=daemon\|broker` | The s6 boot's system bus: dbus-daemon (default) or dbus-broker as on the systemd boot. dbus-daemon stays installed: the broker falls back to it when dbus-broker isn't installed, journald's socket (journald, or journal-relay with `JOURNAL=no`) isn't there after 10 s, or `dbus-broker-launch` has exited three times in this boot |
| `--selinux=enforcing\|permissive` | SELinux mode of the s6 entry (`permissive` adds `enforcing=0`). The first run uses permissive. Not together with `--grub=no`, which leaves the entry as it is |
| `--boot-only-s6=yes\|no\|auto` | `yes`: boot the s6 entry with uinitconverter's own initramfs instead of Fedora's, so no systemd runs at all (see below; needs `mdevd`) / `no`: Fedora's / `auto` (the default, rules 2-4): `yes` unless the root needs what that initramfs can't do (LVM, MD, multipath, a network root, a separate `/usr`, `resume=`, a TPM2/FIDO2/PKCS#11 LUKS key, no `mdevd`); init says why when it keeps Fedora's |
| `--default-s6` / `--default-systemd` | Make the s6 entry the default boot entry, also for kernels installed later / make the systemd entry the default again. The systemd entry stays in the menu either way |
| `--grub=yes\|no` | `no`: don't add or update the boot entry (not kept for the next run) |
| `--uninstall` | Remove the boot entries, the s6 initramfs images, `/etc/s6-linux-init/current`, `/etc/s6.conf` (if init wrote it) and the boot settings; keeps `/etc/uinitconverter`. Then `dnf remove` the packages |

An option left out keeps what the last run set: `JOURNAL=`/`RESOLVED=` in
`/etc/uinitconverter/uinitconverter.conf`, the SELinux mode in
`/etc/uinitconverter/boot-options`, `/etc/uinitconverter/boot-only-s6` (or `boot-only-s6.off` for an explicit `no`; neither: `auto`) and
`/etc/uinitconverter/boot-default`. So a plain `sudo initconvert init` after a package
upgrade redoes the setup with the same choices. init writes `JOURNAL=` and `RESOLVED=` with either value, the default `no` too.

The journal and resolved options also switch an existing install. With `--resolved=no`, the s6 oneshot `resolv` writes `/run/NetworkManager/conf.d/99-uinitconverter-no-resolved.conf` (`dns=default`, `rc-manager=symlink`) at boot and points the resolved stub file that `/etc/resolv.conf` links to at `/run/NetworkManager/resolv.conf`. Everything is in `/run`, so the systemd boot keeps using resolved. A `dns=` setting in `/etc/NetworkManager` overrides it (NetworkManager reads `/run` first). nss-resolve in `/etc/nsswitch.conf` finds no resolved and falls through to `dns`.

The kernel-install plugin adds the s6 entry for every new kernel. With
`--default-s6` it also keeps the s6 entry the default: on a kernel update
Fedora's `20-grub.install` names the new systemd entry as the next default
(`tmp_saved_entry`) and `95-set-boot-entry.install` saves it; the plugin runs
between them and names the new s6 entry instead. When the default s6 entry's
kernel is removed, it picks the newest s6 entry left. `--uninstall` and
`--default-systemd` move a saved s6 default back to the same kernel's systemd
entry. To reach the systemd entry when the menu is hidden, hold Shift or
press Esc while GRUB starts.

**`--boot-only-s6=yes`: no systemd at all.** Fedora's initramfs is built by dracut
and runs systemd as its PID 1 until it switches to the root. With this
option the s6 entry boots with uinitconverter's own initramfs instead
(`/boot/initramfs-KVER-s6.img`, built by `/usr/libexec/uinitconverter/mkinitramfs`, a link to
`initconvert` (rule 6), for every kernel by the kernel-install plugin, and again for every kernel
that has one when the uinitconverter package is updated; the systemd entry keeps
Fedora's). Its `/init` (execline) execs **s6-svscan as PID 1**, which
supervises **mdevd** (skarnet's uevent daemon: `mdevd-coldplug` makes it load
the drivers for the hardware found, from each device's modalias) and a
`rootfs` service. That service reads `root=`, `rootflags=`, `rootfstype=`,
`ro`/`rw`, `init=`, `rd.luks.uuid=`, `rd.luks.name=` and `rd.luks=0` from the kernel
command line, asks for the passphrase of any LUKS volume named there on the console (3
tries; `discard` from `/etc/crypttab` is honoured), mounts the root on `/sysroot`
and stops s6-svscan, whose `.s6-svscan/finish` moves `/dev`, `/proc`, `/sys`
and `/run` and runs `switch_root` to `init=` (`/usr/sbin/init-selinux`). The `rootfs`
service and the finish are `initconvert initramfs root|switch`: the image
carries `initconvert`; bash is there only for the rescue shell.
On a failure it opens a rescue shell; exiting it tries again. Note that it is
a root shell that asks for no password. An encrypted root stays locked, but
whoever is at the console can read and write what isn't encrypted, such as
`/boot`, and the raw disks. Three wrong passphrases open it, so even where the
firmware and GRUB are locked with a password, anyone who can choose the s6
entry gets this shell. `rd.break`
gives a shell before the switch, `uinitconverter.initrd.timeout=SECONDS` sets how
long to wait for the disks (30). dracut is used only as a tool when the
image is built (`dracut-install` copies programs with their libraries and
modules with their dependencies); nothing of it runs at boot. A root with no
encryption just mounts (checked in QEMU with ext4, xfs and btrfs), and
`cryptsetup` is only needed for LUKS: without it the image is built with no
LUKS support, unless `/etc/crypttab` has an entry or the command line has
`rd.luks.uuid=` or `rd.luks.name=`, when the build fails. Limits: an encrypted
root must be opened by a typed passphrase (no TPM2/FIDO2/PKCS#11 unlock), a
root on LVM or MD can't be assembled (`initconvert init` warns; use
`--boot-only-s6=no`), no
plymouth (the s6 entry has none anyway), no hibernation resume, no
non-US keymap for the prompt. Extra modules go in
`/etc/uinitconverter/initramfs-modules` (one name or `=DIR` per line). Because
udev does not run in it, the initramfs leaves udev's activation record for
the LUKS mapping in `/run/udev/data`, as a systemd initramfs would, so the
real system's coldplug gives it its `/dev/disk/by-*` links.

What systemd components are replaced, and why logind and `systemd --user` stay
(GNOME needs them; see the next section):

| Role | Under s6 + uinitconverter |
|---|---|
| Initramfs | uinitconverter's where it can boot the root (`--boot-only-s6=auto`): s6-svscan, mdevd, and cryptsetup if installed; else Fedora's (dracut, systemd as its PID 1) |
| PID 1 / services | s6-linux-init, s6-rc, uinitconverter |
| System bus | dbus-daemon, or dbus-broker with `--bus=broker` (dbus-broker stays for the user bus) |
| Logging | rsyslog + s6-log (`--journal=yes`: systemd-journald as an s6 service) |
| Network / DNS / time | NetworkManager (DNS too; `--resolved=yes`: systemd-resolved), chrony |
| OOM handling | earlyoom instead of systemd-oomd |
| Radio state (rfkill) | util-linux `rfkill` from an s6 oneshot instead of systemd-rfkill |
| Console keymap and font | kbd's `loadkeys`/`setfont` from the `vconsole` s6 oneshot instead of systemd-vconsole-setup |
| Brightness across boots | the `backlight` s6 oneshot instead of systemd-backlight@ |
| Login gate (`/run/nologin`) | the tmpfiles step and `rc.shutdown` instead of systemd-user-sessions |
| Machine ID | dbus's `dbus-uuidgen` instead of systemd-machine-id-setup |
| Compressed swap (zram) | Fedora's zram-generator, run by the s6 oneshot `zram` instead of as a systemd generator (same `zram-generator.conf`, size and priority) |
| Devices | systemd-udevd as a plain service |
| Login, user manager | systemd-logind and `systemd --user`, as supervised services |

If stage 2 fails, log in on tty9 (Ctrl+Alt+F9) and read
`/run/uncaught-logs/current`. To boot the s6 database from before the last
install, add `uinitconverter.db=previous` to the kernel command line. Nothing is
regenerated at boot. `uinitconverter.bus=daemon` (or `=broker`) picks the system
bus for one boot, over `BUS=`. udevd runs with the sandbox of
`systemd-udevd.service`; `uinitconverter.udev=plain` runs it without for one
boot, and it also falls back by itself when udevd has exited three times within
two minutes. rsyslog (or syslog-ng) and earlyoom run with their units' sandboxes too, with no
fallback: if one can't be applied, the service stays down and s6 keeps trying.

With `JOURNAL=no`, services' output is in `/var/log/uinitconverter`, readable by
root and the `wheel` group only (0750), like the journal.

Core dumps are kept as on systemd: the `coredump` s6 service runs
`systemd-coredump --manager` with its unit's sandbox and points
`kernel.core_pattern` at its socket, and services start with an unlimited soft
`RLIMIT_CORE`. The files are in `/var/lib/systemd/coredump`. With `JOURNAL=no`
`coredumpctl` lists nothing, as it reads the journal; the summary goes to syslog.

What an s6 shutdown printed on the console is kept for the next boot in
`/var/log/uinitconverter/last-shutdown-console.log` (s6's catch-all log) and
`last-shutdown-kernel.log` (the kernel log from the start of the shutdown,
including SELinux denials after auditd stops); both are root-only. Once shutdown begins, initconvertd refuses
new unit starts and D-Bus activations at once, as systemd does. Starts still in progress are ended (`rc
stop-starts`), as systemd cancels its start jobs: they hold s6-rc's lock, and the
stop of everything else would wait for them. Mounts in progress are left to finish. initconvertd first asks the
display manager (`display-manager.service`) to stop, so it doesn't try new
greeters when its session ends, then stops the scopes (logind's sessions) and
waits for them, up to 11 s, so a desktop session ends by itself before its user
manager is stopped, as on systemd. Then it
stops the on-demand instances (user@UID, user-runtime-dir@UID, systemd-backlight@, ...),
while logind and D-Bus still run, as their `After=` asks; only then does
s6-rc stop its services (this first step has its own limit of 2 minutes).
An instance that took 1 s or more to stop is named in the console log (`initconvertd: stopping user@1000.service took 2.1 s`).
A `user@UID` that takes a few seconds while the disk is busy is often waiting for GNOME's file indexer
(`localsearch-3`), which writes its database before it ends; it does so under systemd too.
s6-rc stops all that initconvertd doesn't need first (`rc stop-services`,
`s6-rc -u -p change uinitconverterd`), and initconvertd, the bus and the early
services after that: a service that calls another over D-Bus while it stops, as
NetworkManager does, gets its answer at once instead of after 25 s.
Services still not down 3 minutes after s6-rc began are killed, so a stop that
never finishes can't keep the machine up.

The skarnet versions and the SHA-256 sums of their tarballs (taken from the
releases when each was pinned; last changed on 2026-11-02, when s6-dns and s6-networking were added) are pinned in one file, `dist/skarnet.versions`,
which the RPM build script reads: to move to new releases, edit that file
only. execline is built as one multicall binary, `/usr/bin/execline`, so the
SELinux module does not list its commands. `s6-supervise` and `s6-log`, which run once per
service, are built with skalibs inside: about 20 kB less memory for each process. A new
skalibs alone leaves the old code in these two, so build and install s6 with it (the script
always builds them all). They share Fedora's glibc as before.

### Running the tests on Fedora

All tests work unchanged on Fedora with the host `systemctl` and `systemd-run`.
On a host booted with systemd, they run in a namespace and never touch the real
systemd:

```sh
dist/rpm/build-skarnet-rpms.sh && sudo dnf install ~/rpmbuild-skarnet/rpms/*.rpm   # tarballs: see README-us.md
sudo dnf install dbus-daemon python3 cargo
cargo build && tests/sandbox.sh ~/sdc && tests/check.sh ~/sdc
tests/systemctl.sh status notifier.service
```

To exercise what the unprivileged sandbox can't test (`User=`, cgroups,
sandboxing, transient scopes), run `initconvert reload` with a config file in a
root-owned VM. The report and `initconvert plan` show how Fedora's own units are
translated without starting anything:

```sh
sudo initconvert --config /etc/uinitconverter/uinitconverter.conf plan | less
```

## GNOME and the user manager

GNOME 51, which Fedora 45 has, starts the whole session through a user service
manager (as GNOME has since 49), and gnome-shell places applications in
transient scopes there. uinitconverter therefore doesn't
reimplement `systemd --user`: it runs the **real user manager as an ordinary
supervised service**, and provides the PID 1 API that logind and the user
manager use. systemd is still not PID 1. What happens at login:

1. GDM (or `login`) runs the PAM stack. `pam_systemd` asks **systemd-logind** (generated from Fedora's unit) to create a session.
2. logind asks PID 1, which is uinitconverter, to create `user-1000.slice` and `session-N.scope` (`StartTransientUnit` with `PIDFDs`), then to start `user@1000.service`.
3. uinitconverter creates `user@1000.service` on demand. Its `BindsTo=user-runtime-dir@1000.service` dependency runs first. The runner opens the `systemd-user` PAM session (`PAMName=`), delegates `user.slice/user-1000.slice/user@1000.service` to UID 1000 with the process in `init.scope` (`Delegate=`, `DelegateSubgroup=`), and execs `/usr/lib/systemd/systemd --user`. Readiness comes from `Type=notify-reload`.
4. The user manager starts the session bus (dbus-broker user units) and GNOME's user targets. `systemctl --user`, `systemd-run --user` and app scopes all work inside the session, because that part is real systemd.
5. On logout, logind stops the scope and later `user@1000.service`. Power off and reboot from the GNOME menu go through logind, which starts `poweroff.target` or `reboot.target`; uinitconverter runs the shutdown command for those.

Setup on top of the [installation steps](../README-us.md#installation):

```sh
dnf install gdm gnome-shell gnome-session   # Workstation already has these; keep dbus-broker installed for the user bus
systemctl enable gdm.service                 # display-manager.service alias
systemctl set-default graphical.target
```

**Status:** the D-Bus side of this flow (on-demand instances with `BindsTo=`,
conflicts, `Service=` sockets, shutdown targets) is covered by the sandbox
tests. The parts that need root (cgroup delegation, PAM sessions,
`StartTransientUnit` creating cgroups, the real logind and `systemd --user`)
are not in the sandbox tests. `tests/vm-s6-boot.sh` and
`tests/vm-user-manager.sh` check them for each release in a Fedora 45 Workstation VM with
SELinux enforcing: GDM's login, the GNOME session and its user manager,
logout and a new login, a user switch, lingering and SELinux-confined users,
and reboots. They also run on the real boots of one Fedora 45 Workstation machine,
power off from the GNOME menu included. Other
machines are untested, so try it in a VM first. If login fails, check
`initconvert log systemd-logind.service` and `initconvert log user@1000.service`
(with `JOURNAL=yes` they show what `journalctl -u` does).

### The s6 user manager (removed)

Up to 0.3.0 the `uinitconverter-user` package offered an s6 replacement for
`systemd --user` (opt-in since part 203 of `work_history.md`). It is removed:
it reimplemented `systemd --user` as GNOME uses it, which is outside the
[scope](#scope), and it couldn't be kept in step with systemd's and GNOME's
changes. `user@UID.service` runs `systemd --user` on both boots.

The update to 0.4.0 removes the package and the `user@` drop-in that
`initconvert-user-setup on` wrote on a systemd boot; later versions can only
be installed after it (see [Update](../README-us.md#update)). `USER_MANAGER=`, `USER_EXCLUDE=` and `USER_FALLBACK_ON=`
left in `uinitconverter.conf` are ignored, and so is
`uinitconverter.user_manager=` on the kernel command line.
`tests/vm-user-manager.sh` checks `systemd --user` under GNOME on both
boots (see the [TESTING](../TESTING-us.md) guide).

## The `s6` command (s6-frontend)

The system is managed with s6's own tools.
[s6-frontend](https://skarnet.org/software/s6-frontend/) (version in
`dist/skarnet.versions`, built with the other skarnet packages) provides the
`s6` command, and `initconvert init` writes `/etc/s6.conf` (from
`dist/s6.conf`) with uinitconverter's repository, stores and boot database. Service names are the s6-rc names: `sshd.service`, `gdm.service`,
… and uinitconverter's own s6 services (`dbus`, `uinitconverterd`, `earlyoom`, `udevd`, …).

How it fits together:

- initconvert-gen translates the unit files into an s6-rc **store**
  (`/var/lib/uinitconverter/store`). The s6-rc **repository**
  (`/var/lib/s6-rc/repository`) links three stores, in this order: the
  translated units, uinitconverter's early-boot services (`/etc/uinitconverter/s6`) and
  your own s6-rc services (`/etc/s6/sources`; a service there overrides one
  of the same name in the earlier stores).
- The repository's set **`current`** decides what boots: every service is
  `always` (early boot, can't be stopped by `s6 live stop`), `active`
  (enabled: in the `default` bundle the boot starts), `usable` (disabled) or
  `masked` (not in the database at all).
- A service seen for the first time starts from systemd's state: what
  `default.target` pulls in (the units systemd enables) becomes `active`, the
  rest `usable`. **From then on the set decides**: `systemctl
  enable/disable` still writes systemd's symlinks but no longer changes what
  boots. `systemctl is-enabled`, `systemctl status` and `list-unit-files`
  show the set: `enabled` for `always`/`active`, `disabled` for `usable`,
  `masked` for `masked` (`static`, `indirect` and `alias` stay as systemd
  has them).
- `AUTO_MASK=` (removed in 0.2.0) left in the configuration is ignored.
- `systemctl daemon-reload` and `initconvert reload` (also run by dnf's file
  triggers when packages change) regenerate the store, sync the repository,
  then commit `current` and install it as the boot and live database. Before
  committing they run `s6-rc-set-fix -u`, which enables what an `active`
  service depends on (the commit refuses an inconsistent set), and print
  what they moved. A service's logger whose service is no longer `active`
  (`s6 set disable -p` leaves it, being a dependency) becomes `usable`; it
  still starts with its service, and enabling the service makes it
  `active` again. A service's `UNIT.stop` oneshot takes its service's
  prescription (`active` for `always`), also when the service was moved
  without `-p`.
- The boot starts the installed database's `default` bundle as it is;
  nothing is regenerated at boot. Units changed from a systemd boot are
  picked up by the next reload.

| Command | What it does |
|---|---|
| `s6 set status [NAME...]` | each service's prescription in `current` (`always`, `active`, `usable`, `masked`) |
| `sudo s6 set enable\|disable -p NAME...` | change what boots; `-p` also moves what depends on it (without it the set stays inconsistent and the next reload's fix undoes a `disable`) |
| `sudo s6 set mask -p NAME...` | leave a service out of the database; a target (bundle) containing it disappears too, so prefer `disable` |
| `sudo s6 set commit --no-snapshot` then `sudo s6 live install --no-snapshot` | compile `current` and make it the boot and live database |
| `sudo s6 set apply --no-snapshot` | commit, install and bring the live state to the set at once |
| `s6 live status [NAME...]` | every (or the listed) service with its type and state (no root needed) |
| `sudo s6 live start\|stop NAME` | `s6-rc -u\|-d change NAME` |
| `sudo s6 process status\|restart NAME` | the supervised process (`s6-svstat`, `s6-svc -r`: the process only, not what depends on it) |
| `sudo s6 process kill -s HUP NAME` | send a signal to the process |
| `sudo s6 system reboot\|poweroff` | the same s6-linux-init shutdown as `systemctl reboot\|poweroff` |

No `apply` is needed after a package update: the reload has built and installed
the database already. `apply` also stops every running service that is only
`usable` in the set (those D-Bus or a device starts on demand, such as colord,
fwupd or bluetooth). Those D-Bus starts come back on demand, those only a device
starts (alsa-state) at the next boot or with `systemctl start`. Both `live install` and `apply`
leave `s6-supervise: fatal: unable to chdir to NAME` lines in
`/run/uncaught-logs`: s6-svscan starts supervisors of stopped services again a
moment before their new directories are there. They come up a second later, and
running services aren't touched. A reload prevents this; a set installed by hand
doesn't go through it.

Notes:

- **`--no-snapshot`**: s6-rc 0.8.0.2's `s6-rc-set-install` checks the
  set's snapshot through a path with one uninitialized byte at its end
  (`s6rc_repo_setuptodate()` terminates it one byte too late), so without
  the option it randomly refuses a just-committed set as "not up-to-date".
  uinitconverter always passes it. This is an upstream bug; uinitconverter doesn't patch
  skarnet's sources.
- **Early-boot services** are `always` exactly when their store says so
  (`flag-essential`, or membership in `uinitconverter-sysinit`, which
  `initconvert init` changes for syslog, journal-relay and resolv); a reload
  puts them back if a set moves them.
- **A reload never restarts a running service**, as systemd's daemon-reload
  restarts nothing. Before installing the new database live, gen asks
  `s6-rc-update -n` (its dry run) what the update would stop. If a service
  that is up is among it, the database is installed for the next boot only,
  and the reload says so ("not applied to the running system: the update
  would restart ..."). s6-rc-update restarts every service that gains a
  dependency on a new service: turning journald on would restart nearly
  every service, logind and gdm among them; and initconvertd runs the
  update, so stopping it or dbus would leave it waiting on its own stop.
  Most reloads restart nothing and apply live (a new unit, a changed
  command line: s6 uses a longrun's new `run` at its next start). Until the
  next boot, the running database stays the old one: a unit only the new
  one has can't be started (its start fails with "it is only in the s6
  database for the next boot"), and every later reload is held back the
  same way. The live state keeps the database it runs:
  rc.init gives `s6-rc-init` the database's directory, not the boot link.
  The package ships none of the bundle members
  `initconvert init` adds or removes, so an RPM update doesn't change the
  bundle behind its back.
- **Before a live update** gen takes the supervisors of the services that are down
  off s6-svscan, so that none starts again while s6-rc-update runs, which could
  crash `s6-ftrigrd` (see [Compared with booting systemd](#compared-with-booting-systemd)).
  s6-rc-update links them again. Both happen in one process that keeps s6-rc's
  lock, so no other `s6-rc change` finds a service without its supervisor. For the
  same reason initconvertd starts and removes no instance (`foo@bar`) during the update.
  The reload ends once every service directory has its supervisor.
- `s6 live start/stop` and `s6 process restart` act below uinitconverter: there is
  no systemd job, so units are better started and stopped with `systemctl`.
  `s6 live stop` runs `ExecStop=` (through `UNIT.stop`, see above);
  `s6 process restart` doesn't.
- Starting a target (a bundle) starts all of it, `usable` members included,
  as `s6-rc` does; udev's device targets (`bluetooth.target`, …) rely on it.
- SELinux: `s6-rc-update` and `s6-rc-format-upgrade` enter `init_t` when run
  from an admin's shell (`dist/selinux/uinitconverter.cil`), so `s6 live install`
  and `s6 set apply` work under enforcing. Without that, the scan directory
  got labels `init_t` can't read and the install hung.
- To roll back, boot with `uinitconverter.db=previous` (the database installed
  before the last one).

## Configuration

`/etc/uinitconverter/uinitconverter.conf` (`KEY=VALUE` as in os-release(5); see `dist/uinitconverter.conf` for all keys
and defaults). The most important keys:

- `EXCLUDE`, `EXCLUDE_ADD`, `INCLUDE`: which units are translated. The order of the lines doesn't matter. With a template (`NAME@.service`) excluded, an `Accept=yes` socket that runs it for each connection isn't opened either.
- `DEP_MAP`, `DEP_MAP_ADD`: systemd unit → s6 service from `EXTRA_SOURCE`.
- `EXTRA_SOURCE`: hand-written s6-rc stores linked into the repository after the generated one (default `/etc/uinitconverter/s6:/etc/s6/sources`).
- `REPO_DIR`, `STORE_DIR`, `SET`, `DEFAULT_BUNDLE`: the repository (s6.conf's `repodir`), the generated store, the set a reload commits and installs, and the bundle its commit makes for the boot (`default`).
- `JOURNAL`: `yes` runs systemd-journald and sends service output to it; `no` (the default since rule 2, part 220) uses per-service s6-log directories under `LOG_DIR` and excludes the distribution's `rsyslog.service` and `syslog-ng.service`, since the s6 `syslog` service is the syslog daemon (`SYSLOG`; `INCLUDE` brings them back).
- `LOG_DIR`: where those s6-log directories go when `JOURNAL=no`.
- `LOG_USER`: the user the s6-log processes run as (default `uinitconverter-log`; empty: root).
- `SYSLOG`: the daemon the s6 `syslog` service runs with `JOURNAL=no`: `rsyslog` (default) or `syslog-ng` (`initconvert init --syslog=`). Either way the distribution's `rsyslog.service` and `syslog-ng.service` are excluded. syslog-ng won't open `/dev/log` itself when `/run/systemd/system` exists (uinitconverter creates it for `sd_booted()`), so the run script binds it and passes it in `LISTEN_FDS`.
  The units are excluded, but two jobs for the one of the daemon that runs reach the s6 `syslog` service: logrotate's `systemctl reload rsyslog.service` has it open its files again (SIGHUP), and the try-restart that a package update asks for restarts it. For about 1 s, nobody then takes what is written to `/dev/log`. To restart it yourself: `s6-svc -r /run/service/syslog`.
- `BUS`: `daemon` (default) or `broker`, the system bus of the s6 boot (`initconvert init --bus=`); read by the `dbus` s6 service (`initconvert svc dbus`).
- `RESOLVED`: `yes` runs systemd-resolved; `no` (the default since rule 2, part 220) leaves its units out of `INCLUDE` (put the `resolv` s6 service into `uinitconverter-sysinit` too, as `initconvert init --resolved=no` does, or DNS breaks).
- `INIT`: the init system units are translated for. Only `s6` exists yet; any other value stops every tool with a configuration error.
- `TOOLS`: replaces, by name, the programs from other packages that uinitconverter's programs run (`TOOLS="s6-svc=/opt/s6/bin/s6-svc mount=/usr/local/bin/mount"`), so a package can be swapped or installed elsewhere without a rebuild. Names not listed are looked up in `PATH` as before. It covers the s6/s6-rc tools, `mount`/`umount`/`swapon`/`swapoff`, `useradd`, `journalctl`, the programs `initconvert init` runs (`restorecon`, `semanage`, `semodule`, `grub2-editenv`, `systemctl`, …) and `s6-log` in generated loggers. A service's state is read from its `supervise/status` (s6 2.15's format) without starting `s6-svstat`, so `s6-svstat=` only applies when that file has another format. The s6 service definitions in `dist/` still run them by name.
- `ALLOW_UIDS`: non-root users allowed to manage units.
- `USER_MANAGER`, `USER_EXCLUDE`, `USER_FALLBACK_ON`: removed with [the s6 user manager](#the-s6-user-manager-removed); still accepted and ignored.
- `UDEV_DIR`, `UDEV_MONITOR`: where udev's database is (`/run/udev`; empty turns device-wanted units off) and whether to follow udevd's events.
- `INCLUDE`: by default lets through the systemd services that work under uinitconverter: logind, hostnamed, localed, timedated, resolved (DNS) and the sleep services. Replaced by s6 oneshots (rule 2): the console keymap and font (`vconsole`: kbd's `loadkeys` and `setfont` with `/etc/vconsole.conf`, in place of systemd-vconsole-setup), the screen and keyboard brightness kept across boots (`backlight`, in systemd-backlight's own files `/var/lib/systemd/backlight`), and unprivileged logins allowed once tmpfiles has run (the tmpfiles step removes `/run/nologin`, `rc.shutdown` writes it again, in place of systemd-user-sessions); `/etc/machine-id` is created by dbus's `dbus-uuidgen` when it's missing. The early-boot steps are `initconvert`'s own (`/usr/libexec/uinitconverter/early STEP` links to it), and so is what the hand-written s6 services (dbus, syslog, udevd, coredump, earlyoom, journal-relay, the fd store) do before their program runs: each `run` is one line of execline, `initconvert svc NAME`, which ends in an exec of the program (rule 6). s6-linux-init's `rc.init`, `rc.shutdown` and `rc.shutdown.final` are one line of execline each too (`initconvert rc init|shutdown|shutdown-final`), and `/usr/sbin/init-selinux` and the kernel-install plugin (`/usr/lib/kernel/install.d/90-uinitconverter.install`) are links to `initconvert`. The radio state (rfkill) is kept by the `rfkill` s6 oneshot instead of systemd-rfkill: util-linux `rfkill` restores each device's soft block at boot and the state is saved at shutdown, in systemd-rfkill's own files (`/var/lib/systemd/rfkill/ID_PATH:TYPE`), so the systemd boot entry shares it. Unlike systemd-rfkill it saves only at a clean shutdown, and a device that appears after the boot's udev settle keeps its state.

## Source layout

```
crates/                    the core (one Cargo workspace)
  uinitconverter-base/           shared by all core crates
    unit.rs                unit file parser, word splitting, time spans
    loader.rs              search path, aliases, templates, drop-ins, specifiers
    config.rs, keyvalue.rs uinitconverter.conf, the format of it and of os-release
    util.rs                small helpers (glob matching, ...); util/: supervise.rs (s6-supervise's
                           files), users.rs, names.rs, quote.rs, process.rs, syslog.rs
    tools.rs               TOOLS=: the programs run from other packages
    state.rs               per-unit state files (RUN_DIR/units/<unit>/)
    index.rs               the generated database's index (unit → s6-rc service)
    fdstore.rs             fd store client
    calendar.rs            OnCalendar= parser and next-elapse search
    timerspec.rs, pathspec.rs, mountunit.rs   what .timer/.path/.mount units say
    acceptspec.rs          what an Accept=yes .socket says, and what of it is supported;
                           which sockets are not opened
    snapshot.rs            the units a database was generated from, carried in it
    servicedir.rs          the files of an s6 service directory that runs a unit (execline run/finish, timeouts)
    owndir.rs              directories and files below a path that a service's user may own
    inotify.rs             a small inotify wrapper
    genout.rs              the lines initconvert-gen prints and the daemon reads (reload's result, plan's report)
    fake_store.rs          a stand-in for the fd store, in the core's tests only
  uinitconverter-install/        enable/disable/mask/preset, unit file state
  uinitconverter-exec/           how a service process is set up:
    sandbox.rs             namespaces and mounts, in systemd's order; sandbox/: mounts.rs,
                           private.rs (/tmp, /dev, /sys, loopback), caps.rs, userns.rs
    seccomp.rs             SystemCallFilter=; seccomp/: restrictions.rs (the other
                           seccomp-based settings), libseccomp.rs
    bpf.rs                 DevicePolicy=/DeviceAllow= and IPAddressDeny=/IPAddressAllow= (cgroup eBPF);
                           bpf/: asm.rs, device.rs, firewall.rs, kernel.rs (bpf(2))
    cgroup.rs              systemd-compatible cgroup layout and resource control
    selinux.rs, pam.rs     labels and access checks (libselinux), PAMName= (libpam), both via dlopen
    socket.rs              socket units (sd_listen_fds)
    execcmd.rs, conditions.rs   Exec*= command lines, Condition*/Assert*
    envfile.rs             EnvironmentFile=, locale.conf
  uinitconverter-client/         small D-Bus client for the daemon
  uinitconverter-version/        the build's version for --version (RPM version-release or git commit)
  uinitconverter-gen/            plan → s6-rc source, compile, s6-rc-update, report (tool initconvert-gen):
                           plan.rs, keys.rs (the settings translated), report.rs;
                           s6.rs with s6/: source.rs (the store), set.rs (repository and
                           set), live.rs (the running system during a reload)
  uinitconverter-runner/         exec environment, readiness, restart policy (tool initconvert-runner)
    runner.rs              the Runner type and the run command
    runner/                finish.rs, oneshot.rs (up, down), control.rs (stop, reload), exec.rs,
                           environment.rs, stdio.rs, tty.rs (getty's console settings),
                           sockets.rs, forking.rs,
                           notify.rs (readiness helpers), status.rs (exit results),
                           connection.rs (Accept=yes: accept and connection)
    supervisor.rs          what the runner asks of s6-supervise
  uinitconverter-timers/         timer.rs, pathunit.rs: timer and path unit runners (tool initconvert-timers)
  uinitconverter-devices/        units wanted by devices, from udev (tool initconvert-devices)
  uinitconverterd/               D-Bus API: dispatch, properties, s6 backend, private socket,
                           on-demand instances (dynamic.rs), systemd-run (transient.rs),
                           SELinux access checks (access.rs) (tool initconvertd)
    daemon/mod.rs          the Daemon type, unit loading, the main loop
    daemon/                dispatch.rs, manager.rs (Manager methods), jobs.rs,
                           s6.rs (s6's tools), status.rs (unit states), startstop.rs,
                           beside.rs (starts beside a running s6-rc change),
                           relations.rs (Conflicts=, PartOf=, StopWhenUnneeded=),
                           held.rs (the units a job has taken on), changes.rs (what the
                           periodic tasks wait for),
                           stored.rs (requests to the fd store),
                           props.rs with props/: unit.rs, service.rs, types.rs;
                           prop_order.rs (systemd's order), introspect.rs,
                           private.rs (/run/systemd/private), received.rs
                           (descriptors sent with messages),
                           scopes.rs (StartTransientUnit), accept.rs (Accept=yes
                           connection instances), caller.rs, errors.rs
  uinitconverter/                the initconvert command, which runs the right tool, and `initconvert init`;
                                 the boot's own steps (rule 6): early.rs (early boot), svc.rs (the
                                 hand-written s6 services' start), rc.rs (stage 2, shutdown,
                                 init-selinux), kinstall.rs (the kernel-install plugin),
                                 initramfs.rs (the s6 initramfs); early/: mounts.rs, devices.rs,
                                 settings.rs, zram.rs; initramfs/: build.rs, image.rs (its steps);
                                 init.rs with init/: options.rs, checks.rs, boot.rs (the boot
                                 entry), s6.rs, report.rs; paths.rs
standalone/                separate projects, each with its own README and spec
  uinitconverter-fdstore/        file descriptor store server
  uinitconverter-journal-relay/  journald's client sockets to syslog (JOURNAL=no)
dist/                      config, s6 services (one-line execline runs),
                           s6-linux-init skeleton (one-line execline scripts),
                           SELinux module (selinux/), the s6 initramfs's tree (initramfs/),
                           what the boot steps give systemd-tmpfiles (tmpfiles/),
                           the loggers' user (sysusers.conf)
packages/                  RPM specs for the core tools (one per tool), their build script, github-release.sh
dist/rpm/                  specs and build script for the skarnet packages in dist/skarnet.versions
tests/                     unprivileged sandbox, scenario checks, systemctl wrapper,
                           root/QEMU checks (bpf-root, initramfs, confine-vm),
                           the GNOME VM (gnome-vm, vm-s6-boot, vm-user-manager; vm-bench: memory
                           and boot times), diagnostics, memory and hardening comparison,
                           update-syscall-groups
```

### Contracts between the tools

The tools run as separate programs and agree on these formats at run time. Each
has one definition and tests that fail when one side drifts from it, so a fix
in one tool can't silently break another. Change the definition and its tests
together.

| Contract | Defined in | Between | Tests |
|---|---|---|---|
| The `result` state values (`success`, `exit-code`, ... and our `running`, shown as `success`) | `base/state.rs`, `state::result` | the runner writes, the daemon reads and exports `Result` | `state::tests`: no literal value beside `keys::RESULT` in the runner, the daemon or the timers |
| The runner's and the timers' commands (`run`, `finish`, `up`, `down`, `stop-atom`, `accept`, ..., `timer-run`, `path-run`) | `base/config.rs`, `runner_cmd`, `timers_cmd` | gen's scripts, the daemon, `initconvert svc` (`confine`) and the runners | the runner's `Cmd` enum (an unhandled command doesn't build); `cmd_tests` (the list, `dist/s6`); `config::contract_tests` (no literal command in gen or the daemon) |
| The fd store protocol, and the removals the store had no room for (`RUN_DIR/fdstore-drop`: initconvertd or the runner leaves them there, and either sends them later) | [fdstore-protocol-us.md](fdstore-protocol-us.md) | the core's client (`base/fdstore.rs`), the standalone `initconvert-fdstore` (no shared code), and others' servers | `base/tests/fdstore_server.rs`: a server against the protocol, through the core's client (the standalone one or `UINITCONVERTER_FDSTORE_BIN=`; without either skipped with a note); `fdstore::tests::a_removal_without_room_is_owed` |
| The keys of `uinitconverter.conf` | `base/config.rs`, `KEYS`, `REMOVED_KEYS` | the parser, `dist/uinitconverter.conf`, `initconvert init` | `config::contract_tests` (the parser's keys, the dist file); `init::tests::init_writes_known_keys` |
| The unit snapshot: the units a database was generated from (a longrun's `data/unit`; the others and the index in the `uinitconverter-units` holder's `data/`) | `base/snapshot.rs` (format at the top) | gen writes it; the runner, the timers and the daemon read it | `snapshot::tests` (read back, it is the unit as loaded); gen's `database_carries_its_units`; `check.sh` (the holder in the live database, kept `usable`) |
| What `initconvert-gen reload` and `plan` print | `base/genout.rs` (format at the top), `Reloaded`, `plan_entry` | gen prints, the daemon reads (a reload's unit count, database and set changes; why a unit isn't managed) | `genout::tests` (render and parse round trip; gen prints only through these functions) |
| The index of a generated database | `base/index.rs`, `Index::render` and `Index::load` | gen writes, the runner and the daemon read | `index::tests::render_and_load_round_trip` |
| The process keys of a unit's state (`mainpid`, `runner`, `stop-runner`: a PID, with its start time in `KEY-start`) | `base/state.rs`, `UnitState::set_process` and `signal_process` | the runner writes them, the runner and the daemon signal through them | `state::tests::a_reused_pid_is_not_the_recorded_process` |
| The results of a unit's checks (`conditions`) | `exec/conditions.rs`, `Evaluation::record` and `recorded` | the runner writes, the daemon shows them | `conditions::tests::results_are_those_recorded`; `check.sh` ("a condition that was not checked") |
| The shutdown marker (`RUN_DIR/shutting-down`) | `base/config.rs`, `SHUTTING_DOWN`, `Config::shutting_down` | `initconvert rc shutdown` writes it; gen and the daemon then start nothing new | `config::tests::shutting_down_marker`; `config::contract_tests` (no literal name in the core); `check.sh` (the daemon's shutdown checks) |
| The bundles of the services to start before `network-pre.target` (`uinitconverter-before-network-NNN`, in the order of their numbers) | `base/config.rs`, `BEFORE_NETWORK` | gen writes them, `initconvert rc init` starts what the runlevel has of them | gen's `before_network_bundles`; `config::contract_tests` (no literal name in the core); `check.sh` ("a firewall starts before the network") |

The daemon's D-Bus methods that the tools call (`LoadUnit`, `StartUnit`,
`Reload`, `StopInstances`, ...) have no test of their own: the sandbox suite
runs the real daemon with the real clients.

