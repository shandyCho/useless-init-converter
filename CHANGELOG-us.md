# Changelog

[한국어](CHANGELOG.md)

Versions apply to the core packages. The standalone tools have their own
versions. Release notes: [packages/release-notes](packages/release-notes).

## 0.7.0 (2027-01-01)

Changes since 0.6.3: a security update, limits of slices, the journal relay's sockets, fewer
rights for root's processes, and fixes for the bugs that a review of all the code found.
Details in `work_history.md`, parts 346-357.

### Security
- **zbus 5.19.2** (RUSTSEC-2026-0724, RUSTSEC-2026-0740, RUSTSEC-2026-0741). With the version
  before, any local user could end initconvertd, on either system bus. s6 starts it again,
  but jobs in progress are lost, and it could be repeated.
- **An ordinary user's calls that wait for polkit** could take hundreds of MB of initconvertd's
  memory. Property values are read only after the authorization now, and one user's calls in
  progress may have 16 MiB together (besides the limit of 256 calls).
- **A socket's directory that another user can change** (the `sssd-*.socket` units, off in
  Fedora): root's removal of the old socket, the bind and the label could be led elsewhere
  with a symlink. The runner holds the directory open now, for sockets, FIFOs, special files
  and `Symlinks=`; the same for state directories, and the sandbox looks each path up once.
- Timers, path units and `initconvert-devices` drop their capabilities once started (a path
  unit keeps CAP_DAC_READ_SEARCH), and the helper of a `Type=notify` service keeps CAP_KILL only.
- The journal relay limits the sender's name, and uses the process's name for a blank one.

### Added
- **The limits of slices are applied**: `MemoryMax=`, `MemoryHigh=`, `CPUQuota=`, `CPUWeight=`,
  `IOWeight=` and `TasksMax=` from a slice's unit file and drop-ins. Fedora's own: every
  `user-UID.slice` has `TasksMax=33%`, cockpit's and xfs_healer's slices have theirs.
- `StateDirectory=NAME:LINK`, also for `CacheDirectory=` and `LogsDirectory=`:
  `malcontent-webd.service` starts.

### Fixed
- **With `JOURNAL=no` and dbus-broker, after a restart of `journal-relay`, starts of services
  through D-Bus that fail were not answered until a reboot.** The relay's sockets are kept in
  the fd store while it restarts.
- With SELinux enforcing, a timer made by `systemd-run` never started its service.
- A timer whose start was refused counted as run: `systemctl list-timers` showed it, and a
  missed run of a `Persistent=` timer wasn't caught up.
- The drop-ins and `.wants/`, `.requires/`, `.upholds/` directories of a unit's aliases were
  ignored (`default.target.wants/`, `display-manager.service.d/`), and drop-in directories
  weren't always in systemd's order.
- `ReadWritePaths=` naming `/`, or a path that `ProtectSystem=` or `ProtectHome=` protects, made
  it writable. It stays read-only, as with systemd.
- `TasksMax=N%` counts from the smallest of the kernel's limits, as with systemd, and the
  property `TasksMax` shows what holds.
- The FIFOs of socket units get the SELinux policy's label (`dm-event.socket`).
- initconvertd says so when its connection to the bus ends.

From the review of all the code:
- **With `JOURNAL=no`, rsyslog (syslog-ng) went on writing to the old log file after logrotate,
  until the next boot.** `systemctl reload rsyslog.service` reaches s6's syslog daemon now, and
  an update of its package restarts it.
- **An `ExecStopPost=` that took more than 5 s was cut off, and the service was started again
  whatever `Restart=` said.** It has `TimeoutStopSec=` now.
- A service that SIGTERM doesn't end stayed up for s6-rc after it was killed.
- `TimeoutStopSec=` didn't hold for a oneshot's `ExecStop=`, nor for any service's
  `ExecStopPost=`: a command that hangs could block the stop for good. After a command with `-`
  that ran out of time, the next one was still run.
- **`RemainAfterExit=yes`** works for other types than oneshot: services such as
  libvirt-guests and rpc-statd-notify stay `active (exited)`, and their `ExecStop=` runs at the stop.
- At a shutdown, on-demand instances without an `ExecStop=` were killed at the end without a
  stop signal. They are stopped first now.
- The stop of an instance that didn't end was reported as done, and the running service was no
  longer managed. Its result is `timeout` now.
- A start right after a stop could get the canceled result of the start before it, and a start
  while the service was being cleaned up could be lost.
- `systemctl reload-or-restart` of a service that had ended or crashed failed instead of
  starting it.
- `systemctl disable` left the links of a unit's other names and of its `Also=` units.
- A `Persistent=` timer that had never run didn't know of a missed run. It counts from its
  first start now. `OnBootSec=0` works.
- Building the initramfs could succeed without a driver or file that it needs. It fails now,
  and the boot entry keeps Fedora's initramfs.
- A `TasksMax=`, `MemoryMax=`, `MemoryHigh=` or `CPUQuota=` taken out of a unit still held on a
  cgroup that was left.
- `systemctl kill --kill-whom=` answers as systemd does: an unknown value is refused, and
  without a main process it is an error.
- The start of a `.mount` unit that was mounted already could answer with an earlier failure.
- Network file systems in fstab aren't mounted, and nothing said so. `initconvert init` and the
  boot's log do now; `docs/etc-us.md` has an example of a `.mount` unit.

### Changed
- **`TimeoutStartSec=` and `TimeoutStopSec=` default to 45 s instead of 90 s**, as in Fedora's
  systemd. Give a service that needs longer a drop-in. `.mount` and `.swap` keep 90 s.
- The conversion report names `TimeoutSec=` of `.mount` and `.swap` units as not supported.
- The sandbox needs Linux 5.12.
- A start fails if a symlink in a directory of another user's leads to a unit's socket or its
  state directory. Such a symlink is followed only where it and its directory are root's.
- The skarnet packages in `dist/rpm`: `s6-supervise` and `s6-log` have skalibs inside, which
  saves about 9 MiB of memory with the services of a desktop.
- Standalone tools: `uinitconverter-journal-relay` 0.4.0. The core needs it with
  `JOURNAL=no`; an older one is refused by the package manager.

## 0.6.3 (2026-12-30)

Changes since 0.6.2: bug fixes, and fixes for low-severity security findings of an attack
surface analysis. Details in `work_history.md`, parts 340-344.

### Fixed
- **A service started again at the very moment another s6-rc stopped it** (`s6 set apply`
  stops bluetoothd, D-Bus wants it back at once) ran, but `systemctl` and s6-rc had it as
  inactive, and with `JOURNAL=no` its logger was off. A start that came while the old
  process was still ending was reported as done and started nothing.
- **uresourced had no effect:** the CPU and I/O weights and the memory protection it asks for
  (for the active user's session) were accepted and dropped. They are applied now, and
  `systemctl set-property` refuses what it doesn't apply instead of reporting success. The
  cgroup tree is mounted with `memory_recursiveprot`, as with systemd.
- **An `EnvironmentFile=` with a byte that isn't UTF-8 in a comment** was refused as a whole.
  As with systemd, only names and values have to be UTF-8.
- A service that started at the moment a reload switched databases could miss its sockets.
- **With `JOURNAL=no`, after a service was stopped and its unit file removed (a package
  removal), every reload was held back until the next boot:** the logger left behind counted
  as a running service.
- An `EXCLUDE=` line after `EXCLUDE_ADD=` dropped the added units. The order of the lines no
  longer matters.
- syslog-ng (`SYSLOG=syslog-ng`) runs with its unit's sandbox, limits and cgroup, as rsyslog.
- `initconvertd --help` no longer lists `fdstore`, a command that is gone.

### Security
- **The system bus passes on ordinary users' calls by systemd's policy only.** The bus policy
  file that was installed beside it allowed more, uinitconverter's own interface included; it
  is gone.
- A mount point in a directory that another user can change (`/etc/fstab` and `.mount` units)
  is mounted on the very directory that was checked. Before, the path could be swapped after
  the check.
- A user who knew the notify socket's path of a starting `Type=notify` service could keep its
  start timeout from firing.
- Each refused D-Bus activation made a new conversion plan as root. The last reload's report
  is read instead.
- A misspelt `DevicePolicy=` also switched off the device limits of `DeviceAllow=` and
  `PrivateDevices=`.
- An excluded template still ran for each connection to its `Accept=yes` socket. Such a socket
  isn't opened now.
- The journal relay asks for the senders' credentials before it opens its socket, and
  `/run/systemd/private` keeps the order of the authentication's messages.

### Changed
- `initconvert init` doesn't take `--selinux=` together with `--grub=no`: the SELinux mode is
  in the boot entry, which `--grub=no` leaves as it is. Before, it said that the entry boots
  enforcing when it hadn't changed.
- The conversion report warns that limits in a service's `Slice=` aren't applied.
- Standalone tools: `uinitconverter-journal-relay` 0.3.2.

## 0.6.2 (2026-12-30)

Changes since 0.6.1: starts and reloads that hung no longer do, one tool less, and security
fixes for setups that Fedora doesn't have by default. Details in `work_history.md`, parts
324-337.

### Fixed
- **A SELinux denial at every boot:** `/run/systemd/inaccessible/blk`, which systemd falls
  back to when it hides a block device from a user service, couldn't be made.
- **`systemctl start` of a service that failed at its first try waited until the start
  timeout when `RestartSec=` was long,** and a `systemctl stop` behind it waited too. As with
  systemd, the first try's result now ends the start (`Type=simple` and `exec`: done, the
  others: failed) while the service is tried again. A stop cancels a running start, and a
  stop or start of a service that waits for its next try takes effect at once.
- **A `systemctl daemon-reload` could hang,** and every start after it: when an instance
  (`foo@bar.service`) started or stopped at the same moment, which could also end running
  services, or when an `s6-rc change` ran that didn't come from initconvertd.
- **A `.path` unit stopped working** once it had started a service that ends at once
  some 64 times in a row.

### Removed
- **`uinitconverter-linkwatch`.** The hangs it ended are prevented now, and in the tests it
  had nothing to do. `dnf upgrade` removes the package. Its service is in the running
  system until the reboot that ends the update; until then new units can't be started.

### Security
All of these need a setup that Fedora doesn't have by default.
- **Directories of a service** (`StateDirectory=` and the like, a socket's directory): root
  could be led elsewhere by a symlink in a FUSE filesystem that the service's user mounted
  over a directory of theirs, or by one of theirs left in a directory that is root's now.
- **A service with `RequiresMountsFor=` started although the mount had failed,** and wrote
  into the directory below. It is not started now, as with `Requires=`; starting it tries
  the mount again.
- **`/etc/fstab` with a mount point in a user's directory:** the user could replace it with
  a symlink and have the filesystem mounted elsewhere at the next boot. Such a line is not
  mounted now; symlinks of root's work as before.
- **Stopping a `.mount` unit in a user's directory:** the user could have another
  filesystem unmounted instead.
- **`RestrictNetworkInterfaces=`, `IPIngressFilterPath=` and `IPEgressFilterPath=` in a
  `.socket` unit** were ignored. A unit that has one and listens on an IP address or port is
  not opened now, as with `IPAddressDeny=`.

## 0.6.1 (2026-12-29)

Changes since 0.6.0: no failed unit after a suspend, and a security fix. Details in
`work_history.md`, parts 314-321.

### Added
- **The RPMs have the licenses of the Rust crates in the programs**
  (`THIRD-PARTY-LICENSES`), which were missing.

### Changed
- **`uinitconverter.conf` is read as os-release(5) says.** `KEY=value` and `KEY="value"`
  stay the same. New: a comment after a quoted value is allowed, and a missing closing
  quote loses only its line. No longer read: `export KEY=value`, and a `\` that joins two
  lines (put the value in quotes instead).

### Fixed
- **`systemd-suspend.service` was shown as failed after every suspend,** though
  the suspend worked. `FreezeUnit` and `ThawUnit` now answer "not supported",
  for which systemd-sleep goes on without freezing the user sessions.

### Security
- **Any local user could hold up the start of a `Type=dbus` service,** past its
  `TimeoutStartSec=`, and with it the starts and stops of other services. The helper that
  waits for the service's name on the bus now takes no file descriptors from the bus, and
  its timeout holds even if the bus doesn't answer. The timers, path units and device
  helper take none either. Every older release is affected.
- **What the second security review found is now public,** in the Security section of
  0.5.3 below, which has the fixes.

## 0.6.0 (2026-12-29)

Changes since 0.5.3: less runs as root, one fd store with a protocol of its
own, two things removed, and safer reloads. Details in `work_history.md`, parts
305-311.

### Removed
- **Direct updates from 0.3.0 and older.** Update to 0.4.0 first, reboot, then
  to this version (README, "Update"). A direct update can lock users out until
  the next reboot.
- **`initconvert-notify`** (package `uinitconverter-notify`, and
  `initconvert notify`). `systemd-notify` does the same. The update removes the
  package.
- **`initconvertd`'s own fd store.** `initconvert-fdstore` is the only one now.

### Changed
- **`initconvert init` needs an fd store server.** Without one that works it
  says what to install and ends before it changes anything. Install
  `uinitconverter-fdstore`, or write a server of your own: the protocol is in
  `docs/fdstore-protocol-us.md`.
- **What needs no root runs as a user of its own,** without capabilities: the
  loggers (`uinitconverter-log`; the new key `LOG_USER=`), the journal relay
  (`uinitconverter-relay`) and the fd store (`uinitconverter-fdstore`). The
  packages create the users. The table of what still runs as root is in
  `docs/etc-us.md`.
- `initconvert init` warns when `uinitconverter-linkwatch` isn't installed.
- **Socket passing, death counts and the start of earlyoom** are left to
  execline, s6 and the runner. udevd falls back after three deaths within two
  minutes.
- `docs/etc-us.md` has a benchmark of memory, boot and shutdown against systemd.

### Fixed
- **A reload (`systemctl daemon-reload`, every package update) could, rarely,
  end every service, the session included.** s6 2.15.1.1's `s6-ftrigrd` can
  crash when a supervisor starts again during the update. A reload now takes the
  supervisors of the services that are down away first, so none does. Seen once,
  in a VM; the code in 0.5.3 and earlier has it too.
- **After an update of sssd, its units failed** on a machine that doesn't use
  it: the package's restart started what was off. A try-restart now leaves a
  unit alone that doesn't run, also when others wait for it.
- **A service or timer that started in the moment a reload switched databases
  failed** with "not in the live database".
- **`systemctl restart` removed the socket file of a `RemoveOnStop=` socket:**
  after `systemctl restart cups`, `/run/cups/cups.sock` was gone.
- **`$VAR` in `ExecStart=` respects quotes and backslashes in its value,** as
  with systemd. A quoted value with a blank became two arguments.
- **`SYSLOG=syslog-ng` with SELinux enforcing:** nothing was logged any more
  after a restart of the syslog service.
- **Without the journal relay, the fd store or linkwatch installed,** its s6
  service was started over and over.

## 0.5.3 (2026-12-28)

Changes since 0.5.2: the fixes of a second security review, and starts, stops
and restarts closer to systemd's. Details in `work_history.md`, parts 291-301.

### Fixed
- **A `RemainAfterExit=yes` oneshot skipped by its condition was `active`.** It
  is `inactive` now, as with systemd, and a later `systemctl start` checks the
  condition again; before, that start did nothing.
- **A unit that the boot was still starting was shown as `inactive`.** It is
  `activating` now, also when another unit's start or an `s6-rc change` by hand
  is starting it.
- **`systemctl stop` of such a unit did nothing.** It said it was done, and the
  unit came up all the same. The stop now ends the start, as with systemd; the
  rest of the boot goes on, without the units that require the stopped one.
- **`systemctl restart` could leave a service stopped.** chronyd, for example,
  tells the manager that it is stopping, and that message then stopped the
  chronyd that the restart had just started.
- **A quoted `;` in a command is an argument now**, as with systemd:
  `systemd-run find ... -exec ... ";"` lost the rest of the line.
- **`StartLimitInterval=` in `[Unit]` works**, the old name of
  `StartLimitIntervalSec=`, which systemd still accepts. Fedora's intel_lpmd
  sets it (200 s, with `RestartSec=30`); with the default 10 s used instead, the
  limit was never reached, and it would have been restarted for ever if it kept
  failing.
- **A restart could wait for itself**: of a unit that a template instance is
  bound to (`user-runtime-dir@UID` with `user@UID`), or of units that need each
  other. The job never ended, and neither did later ones for that unit.
- **The report names `TimeoutStopFailureMode=` once**, with the number of units.
  Fedora sets it for every service, and the other warnings were lost among these.

### Security
- **Fixes from a second security review** (the core, the standalone tools, the
  build and test scripts). Updating to 0.5.3 is recommended.
- What it found (published on 2026-12-29). The review listed 2 findings of high, 45
  of medium and 91 of low severity; some describe the same fault. It read the
  code and did not run it. Treat every release up to 0.5.2 as affected. In an
  installed system, all need a local account, a compromised service or a certain
  setting in a unit; only some of those under "Protections that were missing"
  concern access from the network.
  - **High: a local user could become root through the boot image** (0.4.0 to
    0.5.2). `mkinitramfs` built the s6 initramfs as root in a directory below
    `/tmp` whose name could be guessed. A user who owned that directory first
    could change what went into the image, which also asks for the LUKS
    passphrase. Only where the s6 initramfs is used. The update to 0.5.3 or
    newer builds the images again.
  - **Ways from a service or a limited account to root or its files:**
    - `StandardOutput=file:` and the like, a socket's directory and
      `MakeDirectory=` followed a symlink that the service's user had made.
    - `.mount` units mounted over the target of a symlink in `Where=`.
    - A user allowed to start the instances of one template could add arguments
      or commands through the instance's name.
    - `!!` in `Exec*=` ran the command as root instead of the unit's `User=`.
    - `ReadOnlyPaths=` together with `ProtectSystem=strict` left `/proc/sys`,
      `/sys` and the cgroups writable.
    - With `RootDirectory=` and a missing optional `WorkingDirectory=`, the
      service kept a directory outside its root.
    - `initconvert-linkwatch` could be made to start other services by a confined
      root process.
  - **Any local user could stop the system's service management.** Very long
    lists in D-Bus calls (`ListUnits*`, `AttachProcessesToUnit`) used up
    `initconvertd`'s memory or its two threads, and deeply nested cgroups its file
    descriptors. A file descriptor that blocks when it is closed held up
    `initconvertd`, the fd store, the journal relay or a service's start.
  - **One service could disturb others:** a worker process could stop its service
    or replace its main process (`NotifyAccess=` was not followed), and a service
    with `PrivateTmp=` could fill `/run`.
  - **Protections that were missing without a word:** `BindToDevice=`,
    `IPAddressDeny=` and `IPAddressAllow=` of a `.socket` unit; the system call,
    address and device limits of a transient unit; `UMask=` and directory modes
    of a transient unit (read as other numbers); the options in an
    `EnvironmentFile=` that the service's user couldn't read; and at boot, the
    network could be up before the firewall.
  - **Building and testing:** the build and test scripts used directories below
    `/tmp` that another user could prepare, and so run programs as the developer;
    the memtest scripts wrote as root in a user's directory (if you installed
    their boot service, run `sudo tests/memtest.sh install` again); the VM image's
    hash was also read from the unsigned part of its file.
  - **Low:** ways around single sandbox settings, signals to a process that had
    got a reused PID, D-Bus calls checked for an alias instead of the unit behind
    it, missing limits for each user, control characters in logs, and copies of
    root-only unit files that others could read.
  - **Left as they are,** on purpose: a few of the low findings, where the
    behaviour is systemd 262's (`work_history.md`, part 298).
  - Which commit fixed what is in `work_history.md`, part 320.
- What changes with them:
  - **At boot, a firewall starts before the network.** Until now firewalld and
    NetworkManager started side by side. The boot waits up to 30 s for it and
    then goes on without it; the limits are in `docs/etc-us.md`.
  - **`NotifyAccess=` is followed.** Only a service's main process may send its
    status messages, unless the unit sets `NotifyAccess=all`.
  - **`PrivateTmp=` directories are on the host's `/tmp` and `/var/tmp`**, as with
    systemd, and no longer on `/run`. Under SELinux some files stay there until
    the next boot, as on the systemd boot.
  - **`BindToDevice=` works.** It was ignored. The start waits for a missing
    interface (up to 90 s) and then fails; before, the socket listened on every
    interface. The report now lists the `[Socket]` settings that are not used.
  - **`!!` in `Exec*=`** runs the command as the unit's `User=`.
  - **`WorkingDirectory=`** is entered with the rights of the service's user.
  - **Specifiers** (`%i`, ...) are expanded after a line is split into words: one
    that expands to nothing gives an empty argument unless it is part of a word.
  - **A socket's directory** is not made through another user's symlink.
  - **`busctl`/D-Bus:** a very long list for `AttachProcessesToUnit`, and a
    `SetUnitProperties` or `SetProperties` call of more than 16 KiB, need admin
    rights. The `ListUnits*` calls take at most 4096 names or patterns.
  - **A transient unit (`systemd-run -p ...`) whose confinement can't be applied
    fails to start**, `SystemCallFilter=` for example; before, it started
    without it. `DynamicUser=yes` there now brings the protections it implies.
  - **`.socket` units with `IPAddressDeny=` or `IPAddressAllow=`** that listen on
    an IP address aren't opened: the lists aren't enforced for sockets.
  - **`.mount` units:** a symlink in `Where=` fails the start, `/var/run/...`
    included (write `/run/...`). Don't use them below a directory that a user
    controls.
  - **`EnvironmentFile=`:** a file that only root controls is read before the
    service's sandbox and user apply, so its options are no longer lost. An
    optional file that can't be read is logged.
  - **`StandardOutput=file:` and the like** don't follow another user's symlink,
    nor does `MakeDirectory=` in `.path` units.
  - **Log entries that are sent as a file descriptor** (too large for a
    datagram) are refused by the journal relay (`JOURNAL=no`, Linux 6.16 and
    newer). On older kernels it logs that a user can still block it.
  - **`DynamicUser=yes` in a unit file brings the protections it implies**
    (`ProtectSystem=strict`, `PrivateTmp=` and others), and its state, cache and
    log directories are 0700. `PrivateTmp=disconnected` works.
  - **A service whose cgroup can't be made or entered doesn't start**; before, it
    ran outside it. `ExecReload=` and `ExecStop=` run in the service's cgroup.
  - **`systemctl set-property` of a limit or a protection is an error**
    (`MemoryMax=`, `DevicePolicy=`); before, it reported success and did
    nothing. Use a drop-in.
  - **`systemctl start` by a user who isn't root**, of a unit file newer than the
    last `daemon-reload`, needs the right to reload too. A socket's job needs
    the right for its service.
  - **A user other than root** can have 256 D-Bus calls in progress. With
    `JOURNAL=no`, the journal relay takes 5000 messages in 30 s and 1024 streams
    of each such user, and says how many were left out or lost; rsyslog takes
    20,000 messages in 30 s of one process on `/dev/log`.
  - **`initconvert log`** shows control characters as `\x1b` on a terminal.
  - **The generated units are readable by root only** (`data/unit`, `snapshot`).
  - **The report** names `PAMName=` and `RootDirectory=` settings that don't reach
    the service.
  - **Running services keep their old notify socket** until they are restarted;
    after the update, a reboot is best.
  - **The fd store** answers each request by itself, and each wait for it ends
    after 5 s at most. The standalone one keeps running its old program until the
    next reboot.
  - **Package builds and the test sandbox** refuse directories that others can
    write, such as those below `/tmp`. `tests/all.sh` and `tests/memtest-check.sh` delete their
    directory at the end unless you name one.

## 0.5.2 (2026-12-26)

Changes since 0.5.1: security fixes, a shutdown that no longer waits, starts and
stops as with systemd, and less CPU at idle. Details in `work_history.md`, parts
280-288.

### Fixed
- **A newly installed service could hang at its start.** When s6 2.15.1.1's
  s6-ftrigrd crashes during a reload, s6-rc-update ends before it makes the
  new services' logger pipes in s6rc-fdholder, and gen's retry didn't make them
  either: with `JOURNAL=no`, `systemctl start` of a service that was new in
  that reload never returned. gen now makes the missing pipes with s6-rc's own
  s6-rc-fdholder-filler, and removes those of services that are gone. Running
  services were not affected.
- **A start in progress held up the shutdown.** It keeps s6-rc's lock until its
  service is ready, and the shutdown waited for that: with a start that never
  ends, for 3 minutes, after which every service was killed without its stop.
  The shutdown now ends starts in progress first (`initconvert rc
  stop-starts`), as systemd does.
- **A shutdown could take 25 seconds longer.** `initconvertd` stopped beside the
  services that use the bus. When NetworkManager, while stopping, called its
  dispatcher after that, the bus held the call for its 25 s limit. The daemon
  and the bus now stop after all the others (`initconvert rc stop-services`).
- **A oneshot's command ran on when its runner got SIGTERM.** The runner now
  passes the signal on, runs no further command and does its cleanup
  (`ExecStopPost=`).
- **Stop commands ran for services that never started.** For a service whose
  condition, assertion or required unit had failed, a stop still ran
  `ExecStopPost=`, and in some cases `ExecStop=`; `ExecStop=` also ran after a
  failed start. They now run as with systemd 262, and a service that
  `ExecCondition=` skips gets its `ExecStopPost=` then, not at the stop.
- **No SELinux denial when s6-ftrigrd crashes:** systemd-coredump asks for the
  crashed process's core limit (`getrlimit`), which the module now allows for
  `init_t`. The core was saved before, too.

### Changed
- **`initconvert-linkwatch` 0.3.1 uses less CPU at idle:** it reads each
  process's name twice instead of every process's every 2 seconds.
- **The runner of a `Type=forking` service no longer wakes every second:** the
  pidfd reports the end of the main process at once.
- **A path unit no longer asks for its target's state every 2 seconds:** it
  waits for the daemon's `PropertiesChanged` and for inotify, with a fallback
  look that backs off from 2 to 60 seconds.
- **`initconvertd` rests while nothing changes:** what it checked every second
  it now checks when a unit's state files or s6-rc's state change (inotify),
  while something is pending, and every 5 seconds at the latest.

### Security
- **A security review of all the code, with fixes for what it found** (the core
  and the standalone tools). Updating to 0.5.2 is recommended. All four need a
  local account or a service that is already compromised; none can be used over
  the network by itself. They were reproduced on 0.5.1, and the code concerned
  is in every release since 0.2.0:
  - **A compromised service could take over a directory of root's.** With a
    nested `StateDirectory=` (or another of its family, as in Fedora's
    `passim.service`: `passim passim/data`), the service's user could put a
    symlink in place of the inner directory, and the next start gave the
    symlink's target to that user. The runner now works on the opened directory
    and refuses such a symlink.
  - **Any local user could block every start, stop and reload.** s6-rc's lock
    files could be opened by everyone, and holding a lock on one was enough.
    The shutdown then took 3 minutes and killed the services without their stop.
    The files are now root's only.
  - **Any local user could make `initconvertd` use more and more memory**, by
    asking it over D-Bus for ever new unit names. Names are now checked first,
    and the caches have a limit.
  - **Any local user could keep one CPU core busy** (only with `JOURNAL=no`), by
    opening more than about 1,000 log connections to
    `uinitconverter-journal-relay`. Fixed in its 0.2.1.
- Libraries: rustix 1.1.7 (RUSTSEC-2026-0486; the affected functions aren't
  used).
- What changes: s6-rc's lock files are now readable by root only, so an
  ordinary user needs `sudo` for `s6-rc -a list` (`systemctl` is unchanged).
  Unit names follow systemd's rule (ASCII, at most 255 characters).

## 0.5.1 (2026-12-25)

Changes since 0.5.0: fixes for package updates on a running s6 boot, found in
three weeks of daily use, and less memory for the daemon. Details in
`work_history.md`, parts 265-278.

### Changed
- **A live reload logs what the update stopped:** gen runs s6-rc-set-install
  with `-v2` and passes s6-rc's own "stopping" lines on as one reload change
  (`initconvertd: set NAME: stopped by the update: ...`). A reload that
  applies live stops nothing, so the line shows only if that is broken.
- **`initconvertd` runs two worker threads**, not one per CPU. Each thread's
  malloc arena keeps what a burst of D-Bus calls left in it: on a 12-CPU
  machine, the same calls left 2.5 MB of private memory instead of 4.9 MB.
- **The source is split into smaller modules**, with one copy of each helper
  and path constant. No change in behaviour is intended.

### Fixed
- **0.5.0's second known issue was wrong about running services.** When
  s6 2.15.1.1's s6-ftrigrd crashes during a reload, gen relinks and retries;
  no running service is stopped or restarted by it. The changes seen in the
  test VM (hostnamed with a new PID, localed down) are those on-demand D-Bus
  services exiting when idle, which happened as often in reloads without a
  crash (16 runs). The crash costs a log line, a core file and the retry.
  `tests/vm-s6-boot.sh` no longer counts those idle exits as restarts.
- **A package update's restarts follow `After=`/`Before=`.** `systemctl
  enqueue-marked` (systemd-update-helper, at the end of a dnf transaction)
  restarted all marked units at once. At the tuned 2.29.0 update, tuned-ppd
  (`After=tuned.service`) started while tuned was off the bus, exited ("TuneD
  not found on the DBus") and the scriptlet printed "Job for
  tuned-ppd.service failed". The marked units now restart in their order, as
  in systemd's transaction, and unrelated ones still side by side.
- **A marked socket restarts its service.** cups and cockpit mark their
  `.socket` beside their `.service` at an update; since such a socket is
  bound by its service's runner, `enqueue-marked` logged "cups.socket cannot
  be managed: socket is bound by its service's runner". A try-restart of
  that socket is now a try-restart of its service, once even when both are
  marked (also `systemctl try-restart NAME.socket`).
- **No SELinux denial at every dnf run.** dnf, as root, looks at every
  process's open files, and was denied `getattr` on the runners' notify
  sockets (5 AVCs per run). The module allows that `getattr`, as
  `unconfined_t` has it on systemd's own sockets.

## 0.5.0 (2026-11-13)

Changes since 0.4.0: rule 5 (the Unix philosophy) inside the tools, isolate's
keys, the console gettys' settings. Details in `work_history.md`, parts
242-260.

### Removed
- **`initconvertd start|stop|restart UNIT`**: the daemon's binary is only
  the daemon now. Nothing in the product called them; use `systemctl` or
  `s6-rc`.

### Changed
- **`initconvert log UNIT`** is `initconvert`'s own command (it runs
  `journalctl -u` or `tail`), no longer `initconvertd log`.
- **Shutdown:** the on-demand instances are stopped by one `dbus-send`
  call (`initconvert rc stop-instances`), not by `initconvertd
  stop-instances`.
- **Generated s6 scripts are execline** (`run`, `finish`, the loggers), no
  longer `/bin/sh`; the `coredump` service's start moved from a shell script
  into `initconvert svc coredump`. No shell runs at a service's start.
- **The start limit** (`StartLimitBurst=`/`StartLimitIntervalSec=`) counts
  s6-supervise's death tally instead of a list of the runner's own. Every
  death in the interval counts, manual stops and clean exits too, as systemd
  counts every start. `systemctl reset-failed` clears the tally.
- **A reload runs `initconvert-gen` as a program.** `initconvertd` no
  longer contains the generator: for `daemon-reload` it holds its locks and
  runs `initconvert-gen reload --direct`, reading what it prints. The
  `uinitconverterd` package now requires `uinitconverter-gen`.
- **Units wanted by devices are started by a tool of their own**,
  `initconvert-devices` (package `uinitconverter-devices`, s6 service
  `uinitconverter-devices`), which reads udev and asks the daemon; the
  daemon no longer watches udev. A sixth core package: `dnf upgrade ./*.rpm`
  installs it with the others (`uinitconverter` requires it). After an
  update, the units of newly plugged devices start once the new service
  runs: at once if the reload applies live, else from the next boot.

- **`systemctl isolate`** follows `AllowIsolate=` and `IgnoreOnIsolate=`:
  a target without `AllowIsolate=yes` is refused ("unit may not be
  isolated"), and running units with `IgnoreOnIsolate=yes`
  (`rpc-statd.service`, ...) are kept. Before, any target could be
  isolated and every s6-rc service outside it was stopped.
- **getty@ and the other console gettys** get systemd's console settings
  from the runner: `TTYReset=`, `TTYVTDisallocate=` (the VT and its
  scrollback are freed after a logout) and `UtmpIdentifier=` (utmp/wtmp
  records at the start and a logout record at the exit, so `last` shows
  text-console logouts). Before, these were accepted without effect.

### Fixed
- **A unit with `DefaultDependencies=no` could start before `/run` was
  labelled** at boot: `rpc-statd-notify.service`'s sm-notify was denied
  creating its pid file (SELinux). rc.init now brings up the `mount-api`
  early step in a change of its own before the boot's change
  (`s6-rc -u change mount-api`), as systemd's PID 1 mounts and labels the
  API file systems before any unit. Applies from the next boot after the
  update.
- **A reload failed when s6-rc's lock was busy** ("unable to take lock on
  /run/s6-rc ... Device or resource busy": another s6-rc change or query at
  that moment). The reload's `s6-rc-update`, `s6-rc-set-install` and `s6-rc`
  calls now wait for the lock (`-b`), as the daemon's own calls did.
- **A start right after a reload could hang for the unit's start timeout**
  (90 s by default), holding s6-rc's lock: s6-rc-update returns while
  s6-svscan may still be replacing supervisors, and a start's `s6-svc -u`
  then reaches nobody. Seen as PackageKit's bus activation at the end of
  `dnf upgrade`, with the reload after it failing or waiting. A reload now
  waits until every live service directory has its supervisor, and
  `initconvert-linkwatch` 0.3.0 sends the lost `s6-svc -u` again for a
  start that is already stuck (also after an update from 0.3.0 or 0.4.0,
  whose running daemons don't have the first fix).

## 0.4.0 (2026-11-11)

Changes since 0.3.0. Details in `work_history.md`, parts 200-240.

### Removed
- **The s6 user manager** (`uinitconverter-user`, `initconvertd
  user-manager`, `initconvert-user-setup`): `user@UID.service` runs
  `systemd --user` on both boots. It reimplemented `systemd --user` and
  couldn't follow systemd's and GNOME's changes; see "Scope" in
  docs/etc-us.md. Updating removes the package (`uinitconverterd` Obsoletes
  it) together with the `user@` drop-in `initconvert-user-setup on` wrote.
  `USER_MANAGER=`, `USER_EXCLUDE=`, `USER_FALLBACK_ON=` and
  `uinitconverter.user_manager=` are ignored.
- **D-Bus methods no program calls:** `Manager.AbandonScope`, `GetJob`,
  `UnrefUnit`, and the `Unit` interface's `TryRestart`, `ReloadOrRestart`
  and `ReloadOrTryRestart` (no file in Fedora's `/usr` names them;
  `systemctl` uses the `Manager` methods `…Unit`, which stay).

### Changed
- **No systemd in the initramfs where possible (rules 2-4):**
  `--boot-only-s6=auto` is the default: the s6 entry boots uinitconverter's
  initramfs unless the root needs what it can't do (LVM, MD, multipath, a
  network root, a separate `/usr`, `resume=`, a TPM2/FIDO2/PKCS#11 LUKS key,
  no `mdevd`), and `initconvert init` says why when it keeps Fedora's. An
  explicit `--boot-only-s6=no` is kept (`/etc/uinitconverter/boot-only-s6.off`).
- **The s6 initramfs in Rust (rule 6):** `mkinitramfs` is a link to
  `initconvert`, and inside the image the `rootfs` service (LUKS, the root
  mount) and s6-svscan's finish (`switch_root`) are `initconvert initramfs
  root|switch`; the image carries `initconvert`, bash stays for the rescue
  shell. `UINITCONVERTER_INITRAMFS_SOURCE` moves the image's tree (tests).
- **The kernel-install plugin in Rust (rule 6):** `90-uinitconverter.install`
  is a link to `initconvert`, which keeps the s6 boot entries as the shell
  plugin did (and sorts them as `ls -v` did).
- **Stage 2, the shutdown and init-selinux in Rust (rule 6):** s6-linux-init's
  `rc.init`, `rc.shutdown`, `rc.shutdown.final` and `runlevel` are one line
  of execline; `initconvert rc init|shutdown|shutdown-final` does the work,
  and `/usr/sbin/init-selinux` is a link to `initconvert`. They take effect
  after `initconvert init` (it regenerates s6-linux-init).
- **The hand-written s6 services start through Rust (rule 6):** each `run`
  in `/etc/uinitconverter/s6` (dbus, syslog, udevd, earlyoom, journal-relay,
  the fd store, linkwatch, initconvertd) is one line of execline;
  `initconvert svc NAME` does what the shell did (the bus choice and the
  dbus-broker fallback, the syslog choice, udevd's sandbox fallback,
  earlyoom's arguments) and execs the program.
- **systemd-journald is off by default (rule 2; reverses key decision 5):**
  `JOURNAL=no` is the new default: rsyslog (or syslog-ng, now required) and
  one s6-log directory per service under `/var/log/uinitconverter`;
  `journalctl -u` and the log lines in `systemctl status` are empty then
  (`initconvert init --journal=yes` runs journald). An update keeps an
  existing install's journald (`JOURNAL=yes` written into a config that
  doesn't set it); `initconvert init` writes `JOURNAL=` with either value,
  so a later update never undoes `--journal=no`.
- **systemd-resolved is off by default (rule 2):** `RESOLVED=no` is the new
  default, so NetworkManager handles DNS on the s6 boot
  (`initconvert init --resolved=yes` runs resolved). An update keeps an
  existing install as it is: the package writes `RESOLVED=yes` into a
  `uinitconverter.conf` that doesn't set it; `initconvert init` writes
  `RESOLVED=` with either value, so a later update never undoes
  `--resolved=no`.
- **More systemd programs replaced (rule 2):** systemd-vconsole-setup by
  kbd's `loadkeys`/`setfont` (the `vconsole` s6 oneshot), systemd-backlight@
  by the `backlight` s6 oneshot (same files in `/var/lib/systemd/backlight`),
  systemd-user-sessions by the tmpfiles step and `rc.shutdown` (`/run/nologin`),
  systemd-machine-id-setup by dbus's `dbus-uuidgen`. The three units left
  the default `INCLUDE`; `systemd-user-sessions.service` maps to
  `tmpfiles-setup` and `systemd-vconsole-setup.service` to `vconsole`
  (`DEP_MAP`). No new service joins `uinitconverter-sysinit` or gains
  dependents: an update from a version without the reload's dry run would
  otherwise restart dbus or gdm.
- The early-boot steps (`/usr/libexec/uinitconverter/early`) are part of
  `initconvert` (a link to it) instead of a shell script (rule 6).
- **Services run the units of their database.** gen writes each unit into
  the s6-rc database it generates (a longrun's `data/unit`, the others and
  the index in the never-started `uinitconverter-units` service), and the
  runner and the timers read them there, as systemd runs its loaded units
  until `daemon-reload`: a unit file edited without `systemctl
  daemon-reload` no longer changes the next start. Package updates are not
  affected (Fedora's RPM triggers reload). A rollback boot now also reads
  the index of the database it booted, not the newer one's.
- `NeedDaemonReload` is computed (it was always false): `systemctl status`
  warns when a unit file changed on disk since the last reload.
- `tests/vm-user-manager.sh` checks `systemd --user` under GNOME (session,
  greeter, apps, lifecycle, confined users) on the systemd boot and, with
  `BOOT=s6`, on the s6 boot. `tests/vm-s6-boot.sh` has the modes `default`,
  `old-config`, `upgrade` (from 0.3.0 with its s6 user manager on, updated
  on the s6 boot as the README says) and `rollback`
  (`uinitconverter.db=previous`).
- A start of a unit that has a unit file but isn't in the running s6
  database says why: it is only in the database for the next boot (a
  held-back reload, see below), or it needs `systemctl daemon-reload` (a bus
  activation of a new unit file, which never reloads). It used to say "not
  translated to s6-rc".
- The early boot's rfkill restore logs each device (restored, saved, or
  skipped without `ID_PATH`).

### Fixed
- **Logins locked out after the update from 0.3.0.** 0.3.0's database ran
  `systemd-user-sessions.service`; the update takes it out (rule 2), so
  s6-rc-update stops it and its `ExecStop=` writes `/run/nologin`, which
  refused every non-root login (a logout, then a login at GDM; SSH) until
  the next boot. After such an update gen removes `/run/nologin` again,
  unless the system is going down.
- **An update on the s6 boot could hang the system manager.** The package
  shipped `syslog` and `journal-relay` as members of the
  `uinitconverter-sysinit` bundle, and `initconvert init` removed them
  (journald installs). The directory is `%config`, so each RPM update put
  them back, as down services in the bundle that dbus and initconvertd
  depend on. A reload before `initconvert init` (a package's
  `systemctl daemon-reload` in the same transaction) then had s6-rc-update
  restart dbus, everything using it and initconvertd itself, which waited
  on its own stop: no `systemctl`, no new SSH logins. The package now ships
  none of them; `initconvert init` adds them for `--journal=no`, as it
  already did `resolv`. The update from 0.3.0 is safe with this fix (the
  members aren't restored; on a `--journal=no` install RPM removes them and
  init adds them back).
- **A reload no longer restarts running services.** When installing the
  new database live would restart any service that is up (`s6-rc-update -n`
  tells), it is installed for the next boot only and the reload says so
  ("not applied to the running system: the update would restart ..."), as
  systemd's daemon-reload restarts nothing. s6-rc-update restarts every
  service that gains a dependency on a new one: turning journald on
  restarted nearly every service, logind and gdm among them, and a reload
  that restarted dbus stopped initconvertd, which was waiting on that same
  update, as above. Reloads that restart nothing (a new unit, a changed
  command line) still apply live.
- **A D-Bus activation during a reload no longer starts the service in the
  old database.** initconvertd started it beside the update (`s6-svc -u`),
  and s6-rc-update's switch then ended it again. Now it waits for the reload
  and starts from the new database.

## 0.3.0 (2026-11-09)

Changes since 0.2.2. Details per step in `work_history.md`, parts 130-199.

### Added
- Job modes `fail`, `replace-irreversibly`, `flush`, `ignore-dependencies`
  and `ignore-requirements` (they ran as `replace`), and `replace` itself now
  cancels a conflicting job still waiting on the unit; `OnFailureJobMode=` and
  `OnSuccessJobMode=` (GNOME starts its shutdown target
  `replace-irreversibly`). An unknown mode is refused. Limits in docs/etc.
- `Accept=yes` sockets: on unix paths through `s6-ipcserverd`, on TCP ports
  through `s6-tcpserverd` (optional s6-networking package, e.g. `sshd.socket`).
  Each connection runs a template instance named as systemd names it, and
  while it runs it is a unit: listed, shown and stoppable.
- `GetUnitByPIDFD` (polkitd asks it for every caller), and
  `PropertiesChanged` for every state change, not only a job's own unit.
- **The s6 user manager, opt-in.** `USER_MANAGER=s6` in
  `uinitconverter.conf`, or `uinitconverter.user_manager=s6` on the kernel
  command line, runs `initconvert-user-manager` (package
  `uinitconverter-user`) for `user@UID.service`
  instead of `systemd --user`; the default stays `systemd`. In the test VM it
  runs GDM's greeter and GNOME sessions unmodified: logout, a new login, a
  user switch, lingering users, the RPM update helper, a reboot, timers and
  paths, sockets (also `Accept=yes`), systemd-oomd reporting, podman quadlet
  units and flatpak apps. Its transactions start units in parallel. If it
  fails a user (GNOME's failure path, a crash), it hands over to
  `systemd --user` in place for the rest of the boot (`USER_FALLBACK_ON=`).
  See [the s6 user manager](docs/etc-us.md#the-s6-user-manager-removed).
- **The s6 user manager on a normal systemd boot**, opt-in:
  `sudo initconvert-user-setup on` (package `uinitconverter-user`, which no
  longer needs any s6 boot package) runs it for every `user@`; `off` goes
  back to `systemd --user`, `status` shows what each user runs. The kernel
  flag `uinitconverter.user_manager=s6` is no longer needed there;
  `uinitconverter.user_manager=systemd` still turns it off for one boot.
- `UINITCONVERTER_LOG_JOBS=1` in the daemon's environment logs every job
  request with the caller's process name.
- `packages/build-rpms.sh --test` (`--shared-target`, `--nocheck`): faster
  RPM builds for testing; see [Building](packages/README-us.md#building).
- `tests/vm-s6-boot.sh`: the RPMs, `initconvert init` and the s6 boot in
  the GNOME test VM. `BOOT=s6` runs `tests/vm-user-manager.sh`'s session
  and lifecycle checks on the s6 boot.
- Tests for the formats the tools share (the `result` values, the runner's
  commands, the fd store protocol against the standalone store, the config
  keys, the index); see
  [Contracts between the tools](docs/etc-us.md#contracts-between-the-tools).

### Changed
- On the s6 boot the s6 user manager is now the default: with `USER_MANAGER=`
  unset, `user@UID` runs `initconvert-user-manager` when `uinitconverter-user`
  is installed, which `uinitconverter` now Recommends (it was Suggested).
  `USER_MANAGER=systemd` keeps `systemd --user`; a systemd boot is unchanged
  (`initconvert-user-setup on` turns it on there).
- `uinitconverterd` no longer requires s6-rc and dbus-daemon; the
  `uinitconverter` package, which the s6 boot needs, still does.
- **The commands are named `initconvert*`**: `initconvert` (was
  `uinitconverter`), `initconvertd`, `initconvert-gen`, `initconvert-runner`,
  `initconvert-timers`, `initconvert-user-manager`, and the standalone
  `initconvert-fdstore`, `-notify`, `-journal-relay`, `-linkwatch`. Packages,
  paths, s6 services, the SELinux module, the D-Bus interface, kernel options
  and variables keep the `uinitconverter` names. Moving an installed system:
  [Moving to the initconvert commands](https://github.com/shandyCho/useless-init-converter/blob/v0.3.0/packages/README-us.md#moving-to-the-initconvert-commands).
- Job side effects as with systemd: units that list a starting unit in
  `Conflicts=` are stopped; stopping a unit stops the running units with
  `PartOf=`, `BindsTo=` or `Requires=` on it, restarting it restarts those with
  `PartOf=`; `StopWhenUnneeded=` is honoured; a target's state is its own; a
  `Type=notify` service that sends `STOPPING=1` is stopped.
- A start of a unit while another start of it is pending merges into that one,
  as systemd merges jobs.
- A `Type=notify` service with `NotifyAccess=all` may hand its main process
  over with `MAINPID=` (podman's quadlet units): the runner then follows the
  announced process.
- `AttachProcessesToUnit` follows systemd's rule for unprivileged callers, and
  `Delegate=` with a controller list counts as delegation.
- New package `uinitconverter-user` (noarch): the s6 user manager's entry point
  `initconvert-user-manager` (a link to `initconvertd`) and the
  tmpfiles.d entry for `/run/uinitconverter-user` (its fallback record).
  Without it, `user@` keeps `systemd --user` whatever `USER_MANAGER=` says.

### Fixed
- A dynamic unit's start (`user@UID` on the s6 boot, every unit of a user
  manager) no longer ends `failed` within milliseconds while the service goes
  on to start. After `s6-svc -u` the status was read before s6-supervise had
  taken the command in, and still said "down, not wanted up". At boot that
  ended logind's start job of `user@1000` early, so GDM started the GNOME
  session before the user manager and its bus were there, and the session
  failed (in the VM, some reboots had no session). `initconvertd`
  now waits until the status shows the command taken in.
- A service's `finish` no longer takes 0.1 s when its main process leaves
  helpers in its cgroup (ibus-daemon's, gvfsd's): after signalling them the
  runner looked again only after 100 ms; now after 5 ms, doubling up to
  100 ms, with the same 2 s limit. In the VM's reboot no `finish` of
  tester's units took over 50 ms (before: 1-2 per reboot at 0.10-0.12 s).
- Stopping a dynamic unit (every unit of a user manager) no longer starts
  `s6-svc -wD` and `s6-svunlink` (with their `s6-svlisten` and `s6-ftrigrd`,
  about five processes per stop): `initconvertd` writes to the control FIFOs
  of s6-supervise and s6-svscan and reads the status file and the
  supervisor's lock, falling back to the commands if those aren't there. In
  the VM a reboot stopped tester's user manager in 0.81-0.93 s against
  0.99-1.05 s, and the 5 s wait of `s6-svunlink` was not hit.
- `initconvertd` and the runner read a service's state from its
  `supervise/status` instead of starting `s6-svstat` (several per stop, about
  100 a second at a shutdown). With the CPU that freed, a GNOME reboot in the
  VM stops tester's user manager in 0.55-0.68 s in 10 of 10 runs (before: 6 of
  10 in 0.64-0.80 s, 4 stalled for 3-5.6 s while units the logout had stopped
  were D-Bus activated again).
- The s6 user manager no longer stops `graphical-session-pre.target` at a GNOME
  login as unneeded (`StopWhenUnneeded=` was checked between its start and
  that of `gnome-session-pre.target`, which requires it). GNOME's session
  leader waits for that target at a logout; with it already stopped it quit at
  once, the manager was told to exit before gnome-session ended, and
  gnome-session then waited 1-2 s for clients that were gone. The check now
  waits until no start job runs.
- An exiting user manager stops the scopes (autostarted and launched apps)
  together with the units, as systemd's exit transaction does; it stopped them
  last, and gnome-session waited for an autostart app in one.
- A user manager's stop at a logout or reboot sends the first signals about
  0.5 s sooner: the units that must stop with the unit are found from one
  read of the known units (it read every unit's `.requires` directories again
  per unit and dependency), and each unit stops as soon as the units ordered
  after it are down, not in whole waves held back by their slowest unit. In
  the VM a reboot stops tester's manager in about 0.7 s (`systemd --user`
  0.65 s).
- `GetAll` replies list the properties in systemd's order (they came in hash
  order), so `systemctl show -p A,B` prints them as on systemd and scripts that
  read several values with `--value` get the same order.
- The s6 user manager for SELinux-confined users (`user_u`, `staff_u`) on
  the s6 boot: its READY=1 to the runner was denied (confined domains may not
  send to `init_t`'s datagram sockets), so `user@` timed out after 90 s. The
  runner's notify sockets now have their own type, `uinitconverter_notify_t`,
  and `/run/uinitconverter-user` is labelled like `/run/user/UID`.
- A restart now also restarts the running units with `BindsTo=` on it, as
  systemd's restart job does. Restarting pipewire (the RPM update helper does)
  left wireplumber stopped, so sound stopped working until the next login.
- Socket activation now starts the service's `Requires=`, `BindsTo=` and
  `Wants=` (with `.wants/` and `.requires/`), as systemd's start job does. Under
  the s6 user manager wireplumber (`pipewire.service.wants/`) never started,
  so there was no sound, and gnome-shell waited for an unplayed sound at
  exit until its `TimeoutStopSec=` (5 s) at logout and reboot. The `Wants=`,
  `Requires=` and `Upholds=` properties list those directories' entries too.
- `KillMode=control-group` (the default): a stop now signals the unit's other
  processes together with its main process, as systemd does, instead of only
  after the main process exited (gnome-shell waits for its image loaders on
  SIGTERM).
- A `Type=dbus` service whose process exits 0 before taking its bus name
  (evolution-alarm-notify at login), and a `Type=simple`/`exec` one that exits
  0 before its start was seen, now end `inactive (dead)` with result
  `success` and a done start job, as in systemd. Before, the job failed and
  the `Type=dbus` unit was left `failed` (`exit-code`).
- With `JOURNAL=no`, a user manager's logger whose log directory can't be
  created any more logs under the manager's runtime directory instead, and
  says so once. GDM removes the greeter's home at login while its manager
  still runs for about 10 s; the restarted session bus's logger failed every
  second (`mkdir: cannot create directory '/run/gdm/home/gdm-greeter'`) and
  left the bus's output in the pipe. The boot's loggers still retry.
- The s6 user manager answers `/org/freedesktop/systemd1/unit/self` (the
  caller's own unit), and `GetUnitByPID` there names the user unit (it named
  `user@UID.service` for every process). `systemd-run --user --scope`
  failed with "Failed to request invocation ID for unit: Unknown object", so
  Ptyxis printed that line for each new terminal and started the shell
  without its scope.
- `initconvert-user-setup status` on the s6 boot names the s6 user manager;
  it printed `initconvert-runner`, user@'s first process there. Its
  "fell back" note now counts only the user's own record, as the manager
  does, also the one in their runtime directory.
- On the s6 boot, the s6 user manager no longer signals its own
  `initconvert-runner` (its parent, holding the PAM session) and the runner's
  notify helper when it exits. Root's `user@0` (from `sudo`) ended failed
  (`Result=signal`, SIGKILL) with its PAM session left unclosed, and every
  other user's stop waited a needless second.
- At shutdown the users' `user@` and `user-runtime-dir@` stop at the same
  time, as with systemd. They stopped one user after another, so with the s6
  user manager three users took 8-11 s.
- An `Accept=yes` instance gets `LISTEN_FDNAMES=` from the socket's
  `FileDescriptorName=` (it was always `connection`), so systemd's varlink
  services answer.
- `Symlinks=` of a socket creates the link's parent directories.
- The s6 boot works with `/var` (or `/var/lib`) on a filesystem of its own,
  such as Fedora Cloud's btrfs `var` subvolume: stage 2 mounts it from fstab
  before it reads the database. It stopped in stage 2 with
  `s6-rc-init: fatal: unable to open /var/lib/uinitconverter/compiled`.
- `initconvert init --default-s6` makes the s6 entry the default when
  `/boot` is a btrfs subvolume and not a partition (grubby then names the
  kernel `/boot/boot/vmlinuz-…`). It added the entry, but left the default
  unchanged with `no s6 entry for …`.

### Known issues
- Under the s6 boot's own system manager the s6 user manager has run in the
  test VM only (`tests/vm-s6-boot.sh`), not on real hardware.
- On a systemd boot with only `uinitconverter-user` (no SELinux module), a
  confined user's manager can't write its record in `/run/uinitconverter-user`
  (one denial per start); it uses its runtime directory instead, which
  `initconvert-user-setup status` reads too.

## 0.2.2 (2026-11-02)

### Fixed
- Updating `selinux-policy-targeted` with a package that has its own SELinux
  module (such as `passt-selinux`) on the s6 boot no longer breaks the running
  system. The update restores the labels under `/run/service`, which made
  s6-svscan's and the s6-linux-init services' fifos unwritable for `init_t`, so
  every reload then failed with
  `unable to manage new service directories ... Permission denied`. The SELinux
  module now gives them their own labels; updating the package and running
  `uinitconverter init` repair what an earlier update left.
- A reload's last failed attempt puts back the links of running services in the
  scan directory, as the earlier attempts did.
- A transient service whose start fails before it runs is unloaded, and its
  stored stdio released. It used to hold the caller's pipe, which left `dnf`
  waiting forever on a scriptlet that ran `systemctl --user -M`.

## 0.2.1 (2026-11-02)

### Fixed
- `PrivateNetwork=` now implies `PrivateMounts=` unless that is turned off, and
  remounts `/sys` for the new network namespace, as systemd does. Before, such a
  service stayed in the host's mount namespace and `/sys/class/net` listed the
  host's devices. If the remount fails, the service still starts and logs it.
- Shutdown asks the display manager (`display-manager.service`) to stop along
  with the session scopes, as systemd stops them together. Before, gdm saw the
  session end and tried to start a new greeter up to six times, each refused,
  leaving six `gnome-session-init-worker` core files per shutdown.

### Changed
- `.path` units' inotify and the fd store's socket handling use rustix instead
  of raw libc calls. No behaviour change intended. Received credentials
  (`SCM_CREDENTIALS`, `SO_PEERCRED`) stay on libc: the kernel can report pid 0,
  which rustix's `UCred` can't hold.
- The s6 initramfs no longer needs `cryptsetup` when nothing is encrypted, and
  loads `dm_crypt` only for LUKS. The build fails if cryptsetup is missing while
  `/etc/crypttab` or the command line names encrypted volumes.
- At shutdown, uinitconverterd logs how long it waited for the session scopes.
- The README covers first installs only; everything else moved to
  [docs/etc-us.md](docs/etc-us.md).
- `uinitconverter init --boot-only-s6=yes` warns about a root on LVM or MD, which
  that initramfs can't assemble.

## 0.2.0 (2026-11-01)

Changes since the first published release (tag `initial`, 2fac273).

### Added
- zram swap on the s6 boot, through a oneshot that runs zram-generator.
- On-demand socket activation at boot.
- `BUS=daemon|broker` picks the system bus: dbus-daemon or dbus-broker.
- `SYSLOG=rsyslog|syslog-ng` picks the s6 boot's syslog daemon.
- `INIT=` names the init backend and `TOOLS=` maps programs of other packages.
- s6 service `coredump`: systemd-coredump's listener, so core dumps are kept.
- `tests/hardencompare.sh` and `tests/memtest.sh`.

### Changed
- rsyslog, earlyoom, udevd and the system bus run under their units' sandbox.
- `PrivateUsers=` is implemented (colord, upower and others that set it get their own user namespace).
- Read-only mounts match systemd's.
- `/var/log/uinitconverter` is 0750 root:wheel.
- Hard `RLIMIT_NOFILE` is 524288 and soft `RLIMIT_CORE` is unlimited, as on systemd.
- The Type=notify helper re-executes instead of staying a fork.
- Time zones in `OnCalendar=` use jiff instead of `TZ` switching, so
  `uinitconverterd` computes the next elapse of named zones itself.
- Source: formatted with rustfmt; large files split by role. No logic change.

### Fixed
- Shutdown stops session scopes before `user@UID`, as systemd. Aimed at
  gnome-shell's crash at shutdown; see Known issues.
- `OnCalendar=` around DST changes now matches systemd: `minutely` no longer
  skips the second pass of a repeated hour, a repeated time no longer elapses
  twice, and a date a zone skipped no longer moves to another day.
- Soft `RLIMIT_CORE` survives the kernel_t to init_t transition.
- rsyslog's `/run/user` exists before it is confined.
- `selinux`: restorecon loads file_contexts per call and frees it.
- Input checks from a security review: transient units, fd stores, runner;
  linkwatch only acts for waiters of its own user.

### Removed
- `AUTO_MASK=`.

### Known issues
- Whether the shutdown order fixes gnome-shell's crash is not proven: 2 clean
  shutdowns so far, none from the login screen.
- `tests/hardencompare.sh` still reports rtkit as weaker on s6 (`ns_mnt`): its
  unit only sets `PrivateNetwork=`, so this isn't a file system restriction lost.
