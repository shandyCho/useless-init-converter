# Testing uinitconverter on Fedora

**English** | [한국어](TESTING.md)

This manual takes you from a fresh clone of
`https://github.com/shandyCho/useless-init-converter` to a GNOME session on Fedora running
with s6 as PID 1. It is split into stages that go from harmless to invasive.
Stop at the first stage that fails and report it (see
[Reporting a problem](#reporting-a-problem)).

| Stage | Needs root | Changes the system | Time |
|---|---|---|---|
| 1. Get the code and tools | yes (dnf) | installs build tools | 10 min |
| 2. Build the s6 RPMs | yes (dnf) | installs 9 packages (and their -devel) | 10 min |
| 3. Sandbox tests | no | no | 5 min |
| 4. Translation preview | yes (read-only) | no | 2 min |
| 5. Install | yes | installs the uinitconverter RPMs, adds a boot entry, `/etc/uinitconverter` | 15 min |
| 6. Boot with s6 | yes | boots the new entry | 15 min |

## 0. Before you start

- Use a **virtual machine** with **Fedora 44 or 45 Workstation** (GNOME; the s6
  boot has been tested on Fedora 45), at least
  4 GB RAM and 30 GB disk, and **take a snapshot** before stage 5. That is the
  quickest way back if a boot goes wrong.
- Log in as a normal user that can use `sudo`.
- **Set a root password**, otherwise the rescue console in stage 6 cannot be
  used (Fedora Workstation locks root by default):
  ```sh
  sudo passwd root
  ```
- Make the GRUB menu always visible, so you can choose the boot entry:
  ```sh
  sudo grub2-editenv - unset menu_auto_hide
  ```

## 1. Get the code and the build tools

```sh
sudo dnf install -y git
git clone https://github.com/shandyCho/useless-init-converter.git
cd useless-init-converter
git log -1 --oneline               # note this commit hash for reports
```

Install everything needed to build and test:

```sh
sudo dnf install -y gcc make rpm-build cpio cargo rust dbus-daemon python3
```

The full list of dependencies is in
[docs/etc-us.md](docs/etc-us.md#dependencies). uinitconverter loads libpam, libselinux
and libseccomp at run time instead of linking them. Fedora Workstation already
has them, but check that all four are installed:

```sh
rpm -q pam libselinux libseccomp policycoreutils
```

## 2. Build and install the s6 packages

Fedora does not package skalibs, execline, s6, s6-rc, s6-linux-init, s6-frontend, mdevd,
s6-dns or s6-networking (the last two only for `Accept=yes` sockets on a TCP port).
First download the release tarballs of the versions in
`dist/skarnet.versions` from skarnet.org yourself, into `~/skarnet-sources`
(named `NAME-VERSION.tar.gz`; see "Installation" in README-us.md).
The build script downloads nothing: it checks the tarballs against the
pinned SHA-256 sums and builds RPMs in dependency order. When a tarball is
missing it stops and prints its file name.

```sh
dist/rpm/build-skarnet-rpms.sh            # tarballs elsewhere: --sources DIR
```

- Without mock, it uses `rpmbuild`. Each package is unpacked into
  `~/rpmbuild-skarnet/sysroot`, and the next one builds against that. Nothing
  is installed and no `sudo` is needed.
- With mock (`sudo dnf install mock && sudo usermod -aG mock $USER`, then log
  out and back in), everything is built in clean chroots instead.

The RPMs end up in `~/rpmbuild-skarnet/rpms`. Install all of them:

```sh
sudo dnf install -y ~/rpmbuild-skarnet/rpms/*.rpm
rpm -q skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd s6-dns s6-networking   # all nine must be listed
```

**If a package fails to build**, the log is in `~/rpmbuild-skarnet/<name>.build.log`.
Send the last 50 lines.

## 3. Sandbox tests (no root, nothing changes)

The sandbox runs its own s6-svscan, s6-rc and D-Bus bus as your user. It never
touches the running system, even though the machine is booted with systemd.

```sh
cargo build
tests/sandbox.sh ~/sdc
tests/check.sh ~/sdc 2>&1 | tee ~/sdc/check.out
```

Both scripts run programs from this directory, so nobody but you and root may be
able to change it or a directory above it. They refuse one below `/tmp`, for
example. Without an argument, `sandbox.sh` uses `~/.cache/uinitconverter-sandbox`.

**Expected:** the last line is `passed: N  failed: 0` (N is about 660, a few
more with `SANDBOX_JOURNAL=no`). These
lines are normal and not failures:
- `SKIP transient scope (needs a writable cgroup …)`. Creating cgroups needs root.
- `Call failed: Job type reload is not applicable …`. That one is a check that an error is returned.
- `uinitconverter[bad.service]: ExecStart=/bin/sh failed: exit status 1`, printed by `tests/sandbox.sh`.
  `bad.service` fails on purpose, to test how its dependents are handled.

**`Broken pipe` on a database reload:** on a loaded machine `daemon.log` may, rarely, show
`s6-rc-update: fatal: unable to manage new service directories in …: Broken pipe`
followed by `uinitconverter: relinked …` lines. It is an s6-ftrigrd bug in s6 2.15.1.1;
uinitconverter repairs what it leaves and retries, so the checks should still pass. If a
run of failures like `hello.service: expected active/running, got inactive/dead`
follows anyway, report it with `daemon.log`.

`check.sh` expects the state right after the sandbox starts, so it runs once per
sandbox. To run it again, recreate the sandbox:
`tests/sandbox.sh ~/sdc stop && tests/sandbox.sh ~/sdc`.

To test a `JOURNAL=no` install (per-service s6-log instead of journald), set up
the sandbox with `SANDBOX_JOURNAL=no tests/sandbox.sh ~/sdc`. `check.sh` then
looks for service output under `~/sdc/logs/` instead of the journal stream, and
sends native and stream messages through `initconvert-journal-relay` (sockets in
`$XDG_RUNTIME_DIR/sdc-test/jrelay`, forwarded to a stand-in `/dev/log` that
writes `devlog.out` next to them).

To run it with another fd store server ([the protocol](docs/fdstore-protocol-us.md))
than `initconvert-fdstore`, put `SANDBOX_FDSTORE_BIN=PROGRAM` in front of
`sandbox.sh`. `tests/sandbox.sh` builds the standalone tools from `standalone/`.

The `Accept=yes` TCP checks need `s6-tcpserverd`. Without it in `PATH`, `check.sh`
checks that the TCP socket is skipped and prints a SKIP line. To run them, put
`SANDBOX_S6NET_BIN=DIR` (a directory with `s6-tcpserverd`, e.g.
`~/rpmbuild-skarnet/sysroot/usr/bin` after `dist/rpm/build-skarnet-rpms.sh`)
in front of both scripts.

To test the system bus with dbus-broker instead of dbus-daemon, run
`sandbox.sh` and `check.sh` with `SANDBOX_BUS=broker` in front (needs
`dbus-broker` and `unshare`). `dbus-broker-launch` takes its socket the systemd
way (`LISTEN_FDS`) and always logs to `/run/systemd/journal/socket`, so it runs
in a user+mount namespace with the same uid, a tmpfs `/run` and a stand-in
journal (journal-relay's socket with `SANDBOX_JOURNAL=no`, else one that writes
`~/sdc/broker-journal.log`). In this mode `check.sh` also checks that a service
without `SystemdService=` starts as a transient unit from `StartTransientUnit`
(`dbus-:1.N-org.example.Trans@K.service`).

On a machine with uinitconverter's SELinux module installed, `/usr/bin/s6-rc-update`
runs as `init_t` when you start it (that is what lets `sudo s6 live install`
work), and `init_t` can't open the sandbox's files. So `sandbox.sh` copies
`s6-rc-update` and `s6-rc-format-upgrade` into `WORKDIR/bin`, where they keep
the directory's label, and both scripts put that directory first in `PATH`.

Then try Fedora's real `systemctl` against the sandbox:

```sh
tests/systemctl.sh status hello.service
tests/systemctl.sh list-units --all
tests/systemctl.sh list-timers
tests/sandbox.sh ~/sdc stop
```

**If a check fails**, collect the logs before stopping the sandbox:

```sh
tests/collect-diagnostics.sh ~/sdc
```

The cgroup BPF programs (`DevicePolicy=`, `IPAddressDeny=`) can only be checked
in the kernel as root. This one test asks for your sudo password, uses a
scratch cgroup `/sys/fs/cgroup/uinitconverter-bpf-test-PID` that it removes again,
and touches no unit:

```sh
tests/bpf-root.sh
```

**Expected:** `test result: ok. 1 passed`.

The services s6 starts with their unit's sandbox (rsyslog, earlyoom, udevd,
coredump) need real root to switch user, so this runs them in QEMU, unprivileged: the
running kernel, this host's programs and unit files, `dist/s6`'s run scripts
under `s6-supervise`. It also makes earlyoom kill a process under memory
pressure, tests udevd's fallback, crashes a process to see its core file kept,
and runs `init-selinux` with stand-ins for the policy load and s6-linux-init,
for the hard `RLIMIT_NOFILE` it sets (524288, as systemd gives services) and
the soft `RLIMIT_CORE` (unlimited). It also checks `PrivateUsers=` through both
`initconvert-runner run` and `confine`: the maps, groups, bounding set, and that
the namespace's capabilities don't reach the host's mounts. And it checks which `EnvironmentFile=`
the runner reads as root, and that its line about a skipped one stays out of the service's sockets.
No SELinux policy is loaded in there,
which takes a real boot. Needs `cargo build`, QEMU, `/dev/kvm`, and rsyslog,
earlyoom and s6 installed:

```sh
tests/confine-vm.sh /tmp/sdc-confine
```

**Expected:** `failed: 0` and exit status 0.

**All of the above at once:**

```sh
tests/container.sh build   # once; needs podman and the skarnet RPMs
tests/all.sh               # about 10 minutes
```

`tests/all.sh` runs `cargo test`, the standalone projects' tests, the fd store protocol check,
`hardencompare-check`, `memtest-check`, `bash -n` and `shellcheck` on every shell
script, and the sandbox suite with default settings, `SANDBOX_JOURNAL=no`
and `SANDBOX_BUS=broker`, in a clean rootless podman container
on a copy of this tree, uncommitted changes included. Then it runs
`tests/confine-vm.sh` on the host, since that uses the host's kernel and programs.

**Expected:** `Result: PASS` and exit status 0. Without podman, use
`tests/all.sh --host`; for a part, `--no-vm` or `--vm-only`. Logs are in the directory
it prints; those of the container's steps are in its volume (`tests/container.sh shell`,
then `/work/logs`). `tests/container.sh clean` removes the image and the volume.

This doesn't replace a real boot: SELinux enforcing, the real services and the
hardware are still checked by hand.

**A GNOME VM for real-boot tests** (no root; QEMU with `/dev/kvm`, genisoimage, gpgv
and fedora-gpg-keys; everything stays in the directory you give it):

```sh
tests/gnome-vm.sh fetch ~/uinitconverter-vm       # Fedora Cloud image, signed checksum checked
tests/gnome-vm.sh provision ~/uinitconverter-vm   # GNOME Workstation, GDM autologin as "tester"; long
tests/gnome-vm.sh start ~/uinitconverter-vm       # a fresh copy each time (--keep: the last one)
tests/gnome-vm.sh wait ~/uinitconverter-vm        # until tester's GNOME session is up
tests/gnome-vm.sh check ~/uinitconverter-vm       # logind, user manager and gnome-shell state
tests/gnome-vm.sh screenshot ~/uinitconverter-vm shot.png
tests/gnome-vm.sh stop ~/uinitconverter-vm
```

`ssh` and `copy` reach the VM as `tester` (passwordless sudo). The screen is also
on a VNC display (`vncviewer ~/uinitconverter-vm/vnc.sock`). SELinux is
enforcing in the VM. A broken boot there costs nothing: `start` begins from the
provisioned image again.

`tests/vm-user-manager.sh ~/uinitconverter-vm MODE` checks the user manager,
`systemd --user`, under GNOME in that VM. With `BOOT=systemd` (the default)
the VM runs the stock systemd boot with nothing installed, as the reference;
with `BOOT=s6` (modes `session`, `lifecycle` and `confined`) it installs
every RPM as `tests/vm-s6-boot.sh` does (`CORE_RPMS=`, `STANDALONE_RPMS=`,
`SKARNET_RPMS=`) and runs `initconvert init`, so the s6 boot's runner starts
every `user@`. Screenshots are saved as `~/uinitconverter-vm/MODE-BOOT.png`;
`VM_KEEP=yes` leaves the VM running afterwards, for `gnome-vm.sh ssh`.

- `session` (default) keeps GDM's autologin. It runs `gnome-vm.sh wait` and
  `check`, then checks gnome-shell's cgroup
  (`session.slice/org.gnome.Shell@user.service`) and ambient capabilities,
  the background (GNOME's bwrap-sandboxed image loader), failed units and
  jobs, the session targets and services, `is-system-running`, the leader's
  environment, the autostart app scopes, `systemd-run --user --scope` (as
  Ptyxis starts each shell) and `GetUnitByPID`, SELinux and AVC denials. It
  then opens Calculator from GNOME Shell with QMP keys and checks it runs in
  its `app-gnome-*.scope`.
- `greeter` turns autologin off, so GDM's greeter comes up. It checks the
  greeter's gnome-shell, its cgroup
  (`session.slice/org.gnome.Shell@gdm.service`), failed units and jobs, the
  session targets, pipewire, SELinux and AVC denials, and prints the
  greeter's warnings and memory.
- `apps` runs the session checks, then the user timers, every user socket
  (the `Accept=yes` varlink ones must answer `varlinkctl info`), systemd-oomd
  watching `app.slice`, `background.slice` and `session.slice` (again after
  `systemctl restart systemd-oomd`), a podman quadlet container (`Rootfs=` on
  a small copied root, so nothing is pulled) started, in
  `app.slice/qhello.service`, and stopped, and a flatpak app installed for
  tester from the fedora remote (about 3 GB in the overlay; needs the
  network) running in its `app-flatpak-*.scope`, with the flatpak exports in
  gnome-shell's `XDG_DATA_DIRS`.
- `lifecycle` gives tester and a new user alice passwords and adds bob.
  After the session checks it logs tester out (the session's units stop, the
  bus restarts, no jobs, no session unit failed), logs tester in again at the
  greeter with QMP keys, asks GDM for a second greeter
  (`CreateTransientDisplay`, as Switch User does) once tester's gnome-shell
  has registered its display with GDM (asked earlier, GDM can leave the seat
  on tester's session), checks that seat0 shows that greeter, and logs alice
  in there (both sessions run). It then runs the RPM update helper (pipewire
  restarted in both managers, the marker cleared, `user@` reloaded in
  place), lets bob linger (his manager starts, `systemctl --user -M bob@`
  works, disable-linger stops it with nothing left), logs alice out, and
  reboots: every `user@` must have stopped within 5 s, none killed or
  failed. On the s6 boot each `user@` is measured from "shutdown starts" to
  the end of its runner's PAM session. `PRE_REBOOT_SCRIPT=FILE` runs a
  sampler before the reboot (see the script's header).
- `confined` adds two SELinux-confined users, carol (`user_u`) and dave
  (`staff_u`), lingering: each `user@` must become active, its manager must
  run in the user's domain (`user_t`, `staff_t`), and no denial may come
  from those domains.

`tests/vm-s6-boot.sh ~/uinitconverter-vm` boots the VM with s6, installed
as README steps 2-4 do it: the core RPMs (`packages/build-rpms.sh`; default
`~/uinitconverter-vm/rpmbuild/core/rpms`, or `CORE_RPMS=`), the standalone
ones (`STANDALONE_RPMS=`) and the skarnet ones (`SKARNET_RPMS=`, default
`~/rpmbuild-skarnet/rpms`) with `dnf`, which fetches the dependencies, then
`initconvert init --yes --default-s6 --selinux=enforcing` (`SELINUX=permissive`
to change it) and a reboot. On the s6 boot it checks PID 1, initconvertd,
the SELinux mode, what the runner started for tester's `user@`, tester's
autologin session (gnome-shell in its unit, the session targets, pipewire,
no failed user units) and AVC denials, and prints the failed system units.
`BUS=broker` and `SYSLOG=syslog-ng` pass `--bus=` and `--syslog=` to init (syslog-ng is installed for it); the checks add which program the s6 `dbus` and `syslog` services run, a D-Bus activation (hostnamed) and messages through `/dev/log`, also after a restart of the daemon (syslog-ng's `execmem` denial, which the stock boot has too, is listed and not counted). `BOOT_ONLY_S6=yes` adds `--boot-only-s6=yes` to init (uinitconverter's own
initramfs, with mdevd) and checks that the entry boots it, that no systemd
ran in the initramfs, and the root and `/var` mounts (the VM's are btrfs
subvolumes). `user@1000` must run `systemd --user`, owning
`org.freedesktop.systemd1` on tester's bus. The mode:

| Mode | Setup |
|---|---|
| `default` (default) | every package; then a reboot from the s6 boot, that shutdown's logs (the "Previous shutdown" row of stage 6), the same checks and a suspend |
| `old-config` | every package, with `USER_MANAGER=s6` and `USER_FALLBACK_ON=` left in `uinitconverter.conf` (as 0.3.0's s6 user manager wrote them): ignored |
| `upgrade` | the previous release's core RPMs (`OLD_RPMS=`, default `DIR/rpmbuild/core-0.5.1`), booted with s6; there `dnf upgrade` to the new RPMs and `initconvert init --yes`, as the README updates: `uinitconverter-devices` installed, `JOURNAL=`/`RESOLVED=` and the sysinit bundle kept, the daemon on the bus throughout, then a reboot and the checks. `OLD_RPMS=DIR/rpmbuild/core-0.4.0` upgrades from 0.4.0, the oldest release that can be updated directly (no `uinitconverter-devices` yet). The old release's standalone RPMs, if they are in `OLD_RPMS=` too, are updated with it |
| `rollback` | after the checks, `rbtest.service` enabled and one `daemon-reload` (a second database); a boot with `uinitconverter.db=previous` runs the first database (its index, no `rbtest`, the checks), a boot without it the second |
| `stuck` | after the checks, three reboots while a start never ends (a `Type=notify` service; the boot's own change, held by an enabled one; a oneshot): each shutdown under 25 s, `ExecStop=` of the service they need run after them, at least 100 services stopped by s6-rc, no denials; in the stuck boot also `systemctl stop` of a service and a oneshot that the boot is still starting (they end, the boot's change goes on); then the checks again |
| `update` | Fedora's own updates on the s6 boot: tuned, tuned-ppd and cups upgraded, then reinstalled, then sssd, which is off without a configuration, reinstalled (it must stay off). Each time every one of the three must be restarted and active again, with no `Job for ... failed`, no `cannot be managed`, no reload held back, no newly failed unit, no logger pipe missing from s6rc-fdholder and no AVC denial, and a service that is new in it must start and log. Then a newer kernel: before the reboot the default entry must be its s6 entry, with an s6 initramfs; after it that kernel must run, and that shutdown's logs and the checks must pass. If the base image has the newest kernel, the kernel part prints `SKIP`. Needs the network (Fedora's updates) |

For quick rebuilds of the RPMs, `packages/build-rpms.sh --test DIR` (see the
packages README) and `CORE_RPMS=DIR/rpms`. The console is kept in
`~/uinitconverter-vm/s6boot-MODE-serial.log`, the screen in `s6boot-MODE.png`.

## 4. Translation preview (read-only)

This shows how uinitconverter would translate this machine's own units, without
starting or writing anything:

```sh
cargo build --release
sudo ./target/release/initconvert plan > ~/uinitconverter-plan.txt
head -3 ~/uinitconverter-plan.txt
grep -A3 -E '^(gdm|NetworkManager|systemd-logind|chronyd|accounts-daemon)\.service ' ~/uinitconverter-plan.txt
```

Look for:
- the first lines: how many units were translated and skipped;
- `warning:` lines on the services above. Most are sandboxing directives that
  are not enforced, which is expected;
- the `skipped units:` list at the end. `systemd-*` units are skipped on purpose.

## 5. Install (take the VM snapshot first)

Build the uinitconverter RPMs from this checkout and install them (no root is
needed to build):

```sh
packages/build-rpms.sh
for b in standalone/*/build-rpm.sh; do "$b"; done
sudo dnf install ~/rpmbuild-uinitconverter/rpms/*.rpm ~/rpmbuild-uinitconverter-standalone/rpms/*.rpm
initconvert --version                    # every core tool from the same build
```

(With the packages from a GitHub release instead, download the release's
`.rpm` files and `SHA256SUMS` into an empty directory and run `sha256sum -c
SHA256SUMS && sudo dnf install ./*.rpm`; that replaces building the core
and standalone RPMs above. The releases don't include the skarnet packages,
so stage 2 stays.)

Installing the packages changes nothing about booting yet. Preview, then set
up the boot:

```sh
initconvert init --dry-run
sudo initconvert init
```

The preview prints every command it would run and ends with `Dry run:
nothing was changed. To apply this, run:` and the command to apply it
(`sudo initconvert init`, with the same options if you gave any). Nothing is
changed. If a package is missing it stops before that with a `sudo dnf
install ...` hint.

`initconvert init` prints a plan and asks before changing anything. It adds a boot
entry **"Fedora (s6 + uinitconverter)"** and keeps the normal systemd boot as the
default (once the s6 boot works for you, `--default-s6` makes it the default;
see the end of this file). The first run makes that entry boot with SELinux
in permissive mode; later runs keep the mode unless you pass `--selinux=`.

Check the result:

```sh
sudo ls /boot/loader/entries/ | grep uinitconverter         # the new boot entry
head -3 /var/lib/uinitconverter/current/report.txt       # translation summary
```

## 6. Boot with s6

```sh
sudo reboot
```

In the GRUB menu choose **Fedora (s6 + uinitconverter) …**. You will see text
boot messages instead of the splash screen, then the GDM login screen.

**With LUKS encryption**, the passphrase prompt is plain text
(`Please enter passphrase for disk …`) among the boot messages, because the s6
entry disables plymouth. Type the passphrase there as usual. The root disk is
unlocked by the initramfs exactly as on a normal boot. Additional encrypted
volumes that the initramfs does not unlock are not opened under s6;
`initconvert init` warns about them in stage 5.

**If it never reaches GDM,** see [If the s6 boot fails](#if-the-s6-boot-fails).

After logging in to GNOME, open a terminal and go through this list. The logs under
`/var/log/uinitconverter` keep the lines of earlier boots, so a check that counts
lines there looks only at this boot: `awk -v b="$(uptime -s)" '$0 >= b'` (the
timestamps are local time, as `uptime -s` prints it).

| Check | Command | Expected |
|---|---|---|
| s6 is PID 1 | `cat /proc/1/comm` | `s6-svscan` |
| SELinux domains | `ps -eZ \| grep -E ' (s6-svscan\|chronyd\|gdm\|systemd-logind)$'` | `init_t`, `chronyd_t`, `xdm_t`, `systemd_logind_t` (not `unconfined_service_t`) |
| SELinux denials | `sudo ausearch -m AVC -ts boot \| audit2allow` | ideally nothing; send the output otherwise |
| SELinux checks on D-Bus callers | `sudo runcon -r system_r -t insights_core_t -- env systemctl show -p Version`, then `sudo runcon -r system_r -t insights_core_t -- env systemctl daemon-reload`, then `sudo grep -E 'SELinux access check\|avc: +denied' /run/uncaught-logs/current` | neither prints anything: insights_core_t may not write to the terminal (no rule on `user_devpts_t`), so the grep is the result. It shows the AVC's `avc:  denied  { reload } … tclass=system permissive=0` and, on its own line, `initconvertd: SELinux access check … perm=reload state=enforcing function=Reload` (the second is refused although run as root, as under systemd); nothing for the first (`status` is granted to that domain) and, from normal use, nothing else (send any other line) |
| Dispatcher scripts' output (only with `--journal=no`) | after a reboot, `sudo ausearch -m AVC -ts boot \| grep NetworkManager_dispatcher` | nothing (their writes to the s6-log pipe were denied before) |
| fwupd | `fwupdmgr get-devices` | a device list (fwupd starts with its syscall filter) |
| No busy runner | `top -b -n1 -o %CPU \| head -15` | no `initconvert*` process near 100 % CPU |
| earlyoom | `sudo s6-svstat /run/service/earlyoom` (twice, a few seconds apart) | `up (pid …) N seconds`, with N growing (not restarting) |
| Shutdown order | after an s6 reboot from GNOME: `grep -E 'org.gnome.Shell@user.service: Consumed\|Activating special unit exit.target' /var/log/uinitconverter/user@1000.service/current \| tail -4` | the shell's `Consumed` line before `Activating special unit exit.target` |
| `/run/service` labels restored on a running s6 boot | `sudo restorecon -R /run/service` (the restore `fixfiles` does when `selinux-policy-targeted` is updated with a package that has its own SELinux module; `/var/run` is a symlink, so that path doesn't reproduce it); `sudo ls -lZ /run/service/.s6-svscan/control`; `sudo find /run/service/ /run/uinitconverter -type p -context '*:var_run_t:*' -printf '%p\n'`; `sudo systemctl daemon-reload; echo $?` | `control` is `init_var_run_t`; `find` prints nothing; `0`; `sudo ausearch -m AVC -ts recent` shows no `s6` denials |
| Display manager at shutdown | after s6 shutdowns from GNOME and from the login screen: `ls -lt /var/lib/systemd/coredump \| grep gnome-session-i \| head -3`; with `JOURNAL=no`, also `grep "Failed to start user service 'user@" /var/log/uinitconverter/systemd-logind.service/current \| tail -3` | no file or line timed at those shutdowns |
| `PrivateNetwork=` | `sudo nsenter -t "$(pgrep -x polkitd)" -m ls /sys/class/net` and `sudo nsenter -t "$(pgrep -x polkitd)" -m ls -d /sys/fs/cgroup/system.slice /sys/fs/selinux/enforce` | only `lo`; both paths still there |
| Core dumps | `cat /proc/sys/kernel/core_pattern; grep 'core file' /proc/1/limits; sh -c 'kill -SEGV $$'; sudo ls -l /var/lib/systemd/coredump` | `@@/run/systemd/coredumpd/kernel`; soft limit `unlimited`; a new `core.sh.*` file |
| Text-console logins (agetty) | `sudo systemctl start getty@tty8.service`, Ctrl+Alt+F8, log in, `exit`, back to the desktop; `last -n 3 tty8`; `sudo utmpdump /run/utmp \| grep tty8`; `sudo systemctl stop getty@tty8.service` | the login with a logout time (not "still logged in" or "gone - no logout"); tty8's entry is a new agetty's `[6]` (LOGIN_PROCESS); Ctrl+Alt+F8 again shows a fresh login prompt without the old screen. Not tty1-6: where kmscon is installed (Fedora) logind's autovt@ there is kmsconvt@, whose logins are on a pts and get no logout record (kmscon doesn't write one, the same on systemd), and it conflicts with getty@ |
| Log directory (`JOURNAL=no`) | `stat -c '%a %U:%G' /var/log/uinitconverter` | `750 root:wheel` |
| Users of the helpers | `ps -eo user:24,comm \| grep -E ' (s6-log\|initconvert-(jou\|fds))' \| sort \| uniq -c` | `uinitconverter-log` for every `s6-log`, `uinitconverter-relay` for `initconvert-jou…` (`JOURNAL=no`), `uinitconverter-fdstore` for `initconvert-fds…`; after an update, once `initconvert init` ran and the machine booted again |
| Greeter's loggers (`JOURNAL=no`) | after logging in at the login screen: `sudo awk -v b="$(uptime -s)" '$0 >= b && /cannot create/' /var/log/uinitconverter/user@6*.service/current` | nothing, or one `logger of …: cannot create …, logging to …` line per service; no `mkdir: cannot create directory` |
| On-demand services | `systemctl status virtlogd.service iscsid.service` and `ls -l /run/libvirt/virtlogd-sock`; then `sudo python3 -c 'import socket; socket.socket(socket.AF_UNIX).connect("/run/libvirt/virtlogd-sock")'` and the status again | `inactive (dead)` with the socket file there; after the connection, `virtlogd` is `active (running)` |
| Accept=yes sockets | `systemctl status polkit-agent-helper.socket`; then `pkexec true` in a terminal of the GNOME session, and the status again | `active (listening)` with `Listen: /run/polkit/agent-helper.socket (Stream)`; the password dialog works. `Accepted:` goes up only if polkit's agent uses the socket: the setuid helper is its fallback, so 0 is not an error |
| Accept=yes TCP (optional) | With s6-networking installed: `sudo systemctl stop sshd.service`, `sudo systemctl start sshd.socket`, `ssh localhost true`, then `systemctl status sshd.socket`, and with an `ssh localhost` session open in another terminal `systemctl list-units 'sshd@*'`; afterwards `sudo systemctl stop sshd.socket` and `sudo systemctl start sshd.service` | `active (listening)` with `Listen: [::]:22 (Stream)`, the login works, `Accepted: 1`; the open session is listed as `sshd@N-...service loaded active running` |
| Swap (zram) | `swapon --show` and `sudo s6-rc -a list \| grep -x zram` | `/dev/zram0` with priority `100` and the same size as on the systemd boot (`min(ram, 8 GiB)` by default); `zram` is listed |
| Radio state (rfkill) | Turn Bluetooth off in GNOME Settings, reboot into the s6 entry, then `rfkill` and `sudo s6-rc -a list \| grep -x rfkill` | Bluetooth still `blocked` after the reboot; `rfkill` is listed (the oneshot, not systemd-rfkill) |
| Reload watchdog | `sudo s6-svstat /run/service/uinitconverter-linkwatch` and `sudo grep -h initconvert-linkwatch /run/uncaught-logs/current` | `up (pid …)`; a log line only if a reload was stuck (`… sent its start event`) |
| Reload watchdog unblocks a wait | `sudo tests/linkwatch-check.sh` (about 30 s; a throwaway supervisor in /run/uinitconverter/lwtest, removed afterwards) | six `ok:` lines and exit 0: a waiter named s6-rc-update gets the missed start event after about 10 s, a plain s6-ftrig-wait times out, a start whose `s6-svc -u` found no supervisor comes up after about 10 s, linkwatch logs the send, no denials |
| Restart on package update | `systemctl show -p MainPID chronyd`, then `sudo dnf reinstall -y chrony`, then the first command again | a different MainPID (the update marked chronyd needs-restart and `systemctl enqueue-marked` restarted it) |
| User managers on package update | `sudo systemctl --user -M $USER@ is-system-running`, then `sudo /usr/lib/systemd/systemd-update-helper user-reload-restart; echo $?` | `running` or `degraded` (reached through `systemd-run --pipe`), then `0` |
| Shared mount propagation | `findmnt -no PROPAGATION /` | `shared` (as systemd sets it; `private` means mounts made later, e.g. a USB stick, don't reach units, flatpak apps or containers) |
| Runtime directory mounted once | `findmnt -n /run/user/$UID \| wc -l` | `1` (`2` means user-runtime-dir@UID ran twice) |
| Stopped users are dropped | `loginctl list-users` a minute after logging in (and after a `sudo`) | no `root` or `gdm-greeter` left in `closing` (`closing` that stays means logind still thinks the stop job runs) |
| /run mounted once | `findmnt -n /run \| wc -l` | `1` (the initramfs's /run, kept as systemd does; `2` means s6-linux-init stacked a second tmpfs on it) |
| cgroup BPF programs | `sudo dnf install -y bpftool`, then `sudo bpftool cgroup show /sys/fs/cgroup/system.slice/polkit.service; sudo bpftool cgroup show /sys/fs/cgroup/system.slice/systemd-logind.service` | polkit: one `cgroup_device` line `sd_devices`; logind: `sd_devices`, `sd_fw_ingress` and `sd_fw_egress`, one each |
| BPF programs refused | `journalctl -b -g 'not enforced'` (with `JOURNAL=no`: `sudo grep 'not enforced' /var/log/messages`) | nothing |
| polkit under `DevicePolicy=strict` | `pkaction \| head -3` | three action IDs (polkitd answers) |
| The `s6` command | `s6 live status \| head` | services with `up`, e.g. `NetworkManager.service/longrun//up/explicit` |
| s6 set | `s6 set status gdm.service sshd.service dbus` | `gdm.service/active`, `sshd.service/usable` (unless you enabled sshd), `dbus/always` |
| s6 set decides what boots | `sudo s6 set disable -p chronyd.service`, `sudo systemctl daemon-reload`, `s6 set status chronyd.service`, reboot into s6, `systemctl is-active chronyd.service`; then `sudo s6 set enable chronyd.service` and `sudo systemctl daemon-reload` | `chronyd.service/usable` and `chronyd.service.log/usable` after the reload (`s6 set status chronyd.service chronyd.service.log`), `systemctl is-enabled chronyd.service` says `disabled`; `inactive` after the reboot; after the enable and reload both `active` and `enabled` |
| `s6 live install` from a shell | `sudo s6 set commit --no-snapshot && sudo s6 live install --no-snapshot`, then `ls -Z /run/service \| awk '{print $1}' \| sort \| uniq -c` and `sudo ausearch -m AVC -ts recent` | it returns; the links are `tmpfs_t` or `init_var_run_t`, no `user_tmp_t`; no denials |
| Previous shutdown | after an s6 power-off and the next s6 boot: `sudo ls -l /var/log/uinitconverter/last-shutdown-*.log; sudo grep -ci denied /var/log/uinitconverter/last-shutdown-*.log` | both files from the power-off time, and `0` denials (send the files otherwise); the power-off took a few seconds, not 25 s or more; the console log is not empty and has no `unable to rename`, no `Failed to activate service ... timed out` and no `initconvertd: stopping ... took`; the kernel log has no `services still not down after 180 s` |
| ExecStop= of longruns | `printf '[Service]\nExecStart=/bin/sleep infinity\nExecStop=/bin/sh -c "echo stop $$MAINPID >> /var/tmp/sdc-stop.log"\n' \| sudo tee /etc/systemd/system/sdc-stoptest.service; sudo systemctl daemon-reload; sudo systemctl start sdc-stoptest; sleep 2; s6 live status sdc-stoptest.service.stop; sudo s6 live stop sdc-stoptest.service; cat /var/tmp/sdc-stop.log`; then `sudo systemctl start sdc-stoptest`, power off, boot s6 again, `cat /var/tmp/sdc-stop.log`; afterwards `sudo rm /etc/systemd/system/sdc-stoptest.service /var/tmp/sdc-stop.log; sudo systemctl daemon-reload` | `sdc-stoptest.service.stop` is up; one `stop PID` line after `s6 live stop` and a second one from the power-off; the Previous shutdown row still holds |
| Bus and userdb labels | `ls -dZ /run/dbus/system_bus_socket /run/systemd/userdb` | `system_dbusd_var_run_t` and `systemd_userdbd_runtime_t` |
| Catch-all fifo label | `ls -Z /run/service/s6-svscan-log/fifo` and `sudo ausearch -m AVC -ts boot \| grep s6-svscan-log/fifo` | `uinitconverter_log_fifo_t`, no denials on that fifo (as `initctl_t` the services' stderr became /dev/null) |
| Waiting from a shell | after a reboot, `ls -dZ /run/service/s6-svscan-log/event /run/service/uinitconverterd/event`; `sudo s6-svc -wR -T 30000 -r /run/service/uinitconverterd`; `sudo ausearch -m AVC -ts recent \| grep ftrig` | both `init_var_run_t`; s6-svc returns at once with 0; no denials (as `tmpfs_t` the waiter's fifo was `user_tmp_t`, s6-supervise could not write it, and the wait timed out) |
| Overall state | `systemctl is-system-running` | `running` (`degraded` is OK; see next line) |
| Failed units | `systemctl --failed` | ideally none; note any that are listed |
| Journal | `journalctl -b \| head` | log lines from this boot |
| Logs in status | `systemctl status NetworkManager` | the service's last log lines are shown |
| Login session | `loginctl` | a session for your user |
| User manager | `systemctl --user status` | a tree of your user services |
| Network | `ping -c 3 fedoraproject.org` | replies |
| DNS without resolved (only with `--resolved=no`) | `pgrep -x systemd-resolve; cat /etc/resolv.conf` | no PID; `# Generated by NetworkManager` and your network's name servers |
| System bus (only with `--bus=broker`) | `s6-svstat /run/service/dbus; ps -o args= -p "$(s6-svstat -p /run/service/dbus)"; ls -Z /run/dbus/system_bus_socket; grep 'dbus:' /run/uncaught-logs/current` | up; `dbus-broker-launch --scope system --audit`; `system_dbusd_var_run_t`; no "dbus-daemon instead of dbus-broker" line |
| Time sync | `chronyc tracking` | a reference time source |
| Timers | `systemctl list-timers` | timers with next run times |
| systemd-run | `sudo systemd-run --wait true` | `Finished with result: success` |
| Mounts | `systemctl status tmp.mount` | `active (mounted)` |
| GNOME | open Settings, Files, a terminal; lock and unlock the screen | all work |
| Power | log out and in again; then power off from the GNOME menu | both work |

Then collect the results (do this even if everything works):

```sh
sudo tests/collect-diagnostics.sh
```

**Optional: compare memory use with the systemd boot.** Run this once on the
s6 boot and once on the normal systemd boot, logged in to GNOME with the same
apps open each time:

```sh
sudo tests/memcompare.sh snap        # waits until 5 minutes after boot
```

Each run writes `~/uinitconverter-mem/mem-<s6|systemd>-<date>.tsv`. Root only
measures; the user who ran `sudo` writes the file, so a directory of your choice
(`snap DIR`, and `--dir` and `hardencompare.sh snap DIR` below) has to be one
that user can make or write to. If an earlier version left `~/uinitconverter-mem`
(or the directory in it that you use) owned by root, `.root` is added to its name
(`~/uinitconverter-mem.root`) and a copy of the user's own takes its place. You
are told so, and also when the user couldn't read all of it: the old results are
still in the renamed one then.

Where that user can't write, root does it for them, but only in a place that
nobody else controls, such as `/srv/mem`: every directory and link in the path
is root's, only root can write to the directories, and none is on a drive that
was mounted for a user (removable drives, FUSE, `user` in `/etc/fstab`) or on an
SMB share, where the owners shown mean nothing. The same goes for root without
`sudo` (`su -`): for a directory in a user's home or in `/tmp`, use `sudo` from
that user's account (or `memtest.sh --owner USER`). Then, on either boot:

```sh
tests/memcompare.sh compare ~/uinitconverter-mem/mem-systemd-*.tsv ~/uinitconverter-mem/mem-s6-*.tsv
```

It prints the system totals, memory per group (init and
supervision, logging, user manager, everything else) and the commands whose
memory differs most. With root it compares PSS (shared pages split between
the processes that use them); without root it falls back to private
anonymous memory.

**Or let every boot measure itself.** Install the snapshot service once (on
either boot):

```sh
sudo tests/memtest.sh install        # --wait SECS (600), --max-diff MIB (50)
```

Then just reboot into the systemd entry and the s6 entry as often as you
like. On each boot, type the LUKS passphrase but don't log in for ten
minutes: the service waits 600 s after it starts (the time at the passphrase
prompt doesn't count), takes the snapshot at the GDM greeter into
`~/uinitconverter-mem/memtest/` and rewrites `report.txt` there:

```sh
tests/memtest.sh report              # the same, on demand
```

The report has the median of each init's snapshots (a few boots of each
smooth out the noise), one line per snapshot, the latest pair in
`memcompare.sh compare` detail, and `Result: PASS` when the s6 boot's
"total - available" is at most 50 MiB above the systemd boot's (exit 0;
`FAIL` exits 1, `INCOMPLETE` 2 until both inits have a snapshot). Delete
the old `.tsv` files to start over. `sudo tests/memtest.sh run` takes a
snapshot by hand; `sudo tests/memtest.sh uninstall` removes the service
(the snapshots stay). The service's own processes are left out of the
snapshots; its log is `/var/lib/uinitconverter-memtest/log`. It runs copies of
the scripts: run `install` again after updating them.
`tests/memtest-check.sh` checks the script itself, unprivileged.

**Or run the benchmark in the VM.** It needs no reboot of your machine: the stock
systemd boot, the s6 boot, the s6 boot with Fedora's journal, resolver and
bus, and the s6 boot with Fedora's initramfs are booted in VMs, and their memory and
the time of a boot and a shutdown are measured:

```sh
tests/vm-bench.sh ~/uinitconverter-vm prepare    # the four disk images, ~8 min
tests/vm-bench.sh ~/uinitconverter-vm memory 6   # 6 boots of each, three VMs at a time (3 GiB each), ~60 min
tests/vm-bench.sh ~/uinitconverter-vm boot 10    # 10 boots and shutdowns of each, one VM, ~20 min
tests/vm-bench.sh ~/uinitconverter-vm report     # the results again
```

It uses the VM of `tests/gnome-vm.sh` and the same RPM directories as
`tests/vm-s6-boot.sh`. The images and results are in `DIR/bench`. Prepare all
the images you compare in one run, which gives them the same downloads, and measure
within 6 hours; `report` warns when GNOME Software's memory differs all the same. The last results are in ["Benchmark"](docs/etc-us.md#benchmark).

**Optional: compare service hardening.** Whether the sandboxing of the
systemd units (`NoNewPrivileges=`, `ProtectSystem=`,
`CapabilityBoundingSet=`, `SystemCallFilter=` and so on) applies the same
way on the s6 boot, read from `/proc` for the main process of every running
service. Run it once per boot, after the services are up.

```sh
sudo tests/hardencompare.sh snap     # ~/uinitconverter-mem/harden/harden-<init>-<date>.tsv
tests/hardencompare.sh report        # the latest snapshot of each init
```

It reads the services in `system.slice` and the programs in the root cgroup
(s6 services that aren't units, named by program). For each service running on
both boots it lists the settings that differ.
`WEAKER` means the s6 boot confines it less (no_new_privs off, less
seccomp, added capabilities, a host namespace instead of a private one, a
read-only mount now read-write, root instead of a user, an unconfined
SELinux domain, no cgroup BPF programs); anything else is `DIFF`. Exit 1
when anything is weaker, 0 when nothing is, 2 when one init has no
snapshot. `tests/hardencompare.sh compare SYSTEMD.tsv S6.tsv` compares two
files of your choice. `/proc` doesn't show which syscalls a seccomp filter
allows, so `SystemCallFilter=`, `RestrictAddressFamilies=`,
`MemoryDenyWriteExecute=` and the like are compared only by the number of
filters. Fewer on s6 is marked `CHECK` and doesn't change the exit status: the
count also differs by design (`SystemCallFilter=` without
`SystemCallArchitectures=` is one filter on s6, three on systemd). `tests/hardencompare-check.sh` checks the script itself,
unprivileged.

## If the s6 boot fails

1. Press **Ctrl+Alt+F9**. A rescue login prompt runs there even when the rest
   of the boot fails. Log in as root, then:
   ```sh
   tail -50 /run/uncaught-logs/current      # what s6 and the services printed
   s6-rc -a list                            # what is running
   ```
2. If the newest s6 database is the problem, reboot, press **e** on the s6
   entry in GRUB and add one of these to the `linux` line:
   - `uinitconverter.db=previous` boots the database installed before the last one.
3. To get out, reboot and choose the normal Fedora entry. Logs from the failed
   s6 boot are then visible with `journalctl -b -1`, if journald was running.
   uinitconverter's own messages (the daemon, and the runner's errors such as a
   failed PAM session or exec) are there too:
   `journalctl -b -1 -t initconvertd -t uinitconverter`.
4. Run `sudo tests/collect-diagnostics.sh` from whichever boot you can reach
   and send the archive. If you can only use the rescue console, send
   `/run/uncaught-logs/current`.

Reverting the VM snapshot undoes everything.

## Updating to a newer version

```sh
cd useless-init-converter
git pull
packages/build-rpms.sh
for b in standalone/*/build-rpm.sh; do "$b"; done
sudo dnf upgrade ~/rpmbuild-uinitconverter/rpms/*.rpm ~/rpmbuild-uinitconverter-standalone/rpms/*.rpm
sudo initconvert init --yes
```

(From a GitHub release: download the next release's files, `sudo dnf upgrade ./*.rpm`, then `sudo initconvert init --yes`.)

An install from before the project was renamed (sdcompat packages,
`/etc/sdcompat`) can't be upgraded this way: remove it and install
uinitconverter as new, as described in "Moving from sdcompat" in
[packages/README-us.md](packages/README-us.md#moving-from-sdcompat). An old
clone still works after `git pull` (GitHub redirects the old repository
name); its directory keeps the old name.

Running `initconvert init` again is safe. It keeps your `/etc/uinitconverter`
configuration and the choices of the last run, regenerates the database,
the s6-linux-init tree and the boot entry, and backs up what it replaces.
The s6 services in `/etc/uinitconverter/s6` belong to the package: dnf updates
the ones you did not edit and leaves an edited file alone, with the new
version beside it as `FILE.rpmnew` to merge yourself. Run on the s6 boot,
init restarts initconvertd so the new binary takes over without a reboot
(initconvert-fdstore and journal-relay keep the old one until the next boot).
It also reloads the SELinux policy module; check that it is loaded:

```sh
sudo semodule -l | grep -x uinitconverter
```

If `dist/skarnet.versions` or `dist/rpm/` changed in the update, rebuild and
reinstall the s6 packages first (stage 2). Do that from the **normal systemd
boot**: the new s6 and s6-rc programs then never act on a running s6 tree
started by the old ones, and the next s6 boot compiles its database with the
new s6-rc.

## Making s6 the default boot

Once the s6 boot works for you (the checks above pass, ideally enforcing),
make its entry the default (init keeps your other choices):

```sh
sudo initconvert init --selinux=enforcing --default-s6
```

Check:

| What | Command | Expected |
|---|---|---|
| The default | `sudo grubby --info=DEFAULT \| grep title` | `title="Fedora (s6 + uinitconverter) <kernel>"` |
| The choice is kept | `cat /etc/uinitconverter/boot-default` | `s6` |
| It boots | reboot without touching the menu; `cat /proc/1/comm` | `s6-svscan` |
| After a kernel update | `sudo dnf upgrade kernel*`, then the first row again | the s6 entry of the new kernel |

To reach the systemd entry once, hold Shift or press Esc while GRUB starts
and pick it. To make systemd the default again:
`sudo initconvert init --default-systemd`.

## Daily use

Once the s6 entry is the default, use it as your normal system for a week or
so. The rows above check one boot; this checks what only shows up over days:
package updates, suspend, logouts, long uptimes. Do the end-of-day check every
day, and each event row the first few times the event happens. Write down per
day: the date, `uptime -p`, the rows you did and anything unexpected.

**If something goes wrong, collect before you reboot:**
`sudo tests/collect-diagnostics.sh`. initconvertd's and the reloads' messages
are in `/run/uncaught-logs/current`, which a reboot erases.

End of each day:

```sh
systemctl is-system-running; systemctl --failed --no-legend; systemctl --user --failed --no-legend
sudo ausearch -m AVC -ts today | audit2allow
sudo grep -h -E 'fatal|failed|abnormally' /run/uncaught-logs/current | tail -20
ps -eo rss=,comm= | awk '/initconvert/ {n++; s+=$1} $2 == "initconvertd" {d=$1} END {print n " processes, " s " KiB in all, initconvertd " d " KiB"}'
```

Expected: `running` and no failed units; no denials; from the catch-all log
only the lines of the known issues below, and none that says `s6-supervise ...:
fatal: unable to chdir` after a reload; initconvertd's memory about the same from one day
to the next, and the total in step with the number of processes (one runner
per running service; write both down).

| Event | What to do | Expected |
|---|---|---|
| Package update | `sudo dnf upgrade`, then `sudo grep -h -E 'not applied to the running system\|stopped by the update\|installing the set failed' /run/uncaught-logs/current` | no `stopped by the update` line (logged from 0.5.1 on; a service the package update itself restarts, as chronyd in stage 6, is not one). `not applied to the running system`: known issue 1 (the update waits for the next boot; reboot soon). `installing the set failed`: known issue 2; count it. A `stopped by the update` line is a bug: send the archive |
| Suspend | `systemctl suspend` (or close the lid), wake it, unlock; then `systemctl is-system-running; nmcli -t -f STATE general; loginctl` | the screen unlocks; `running`; `connected` within a few seconds; your session still there. Up to 0.6.0 `degraded`, with `systemd-suspend.service` failed after every suspend: harmless, and `sudo systemctl reset-failed systemd-suspend.service` clears it |
| Log out and in | log out from GNOME, log in again; after a minute `loginctl list-sessions` and `findmnt -n /run/user/$UID \| wc -l` | the old session gone (none left `closing`); `1` |
| Another user | log in as a second user from GNOME's menu, log out, then back to yours | both sessions work; the second one's session ends at its logout |
| USB stick | plug one in; GNOME Files shows it; eject it there | mounted under `/run/media/$USER/`; ejects without errors |
| Network change | another Wi-Fi network, or Wi-Fi off and on; `ping -c 3 fedoraproject.org` | replies |
| Reboot and power off | from the GNOME menu | a few seconds each; afterwards the "Previous shutdown" row of stage 6 holds |
| A day of uptime | `systemctl list-timers` | `LAST` filled in for the timers due by now (`dnf-makecache`, `logrotate`) |
| Kernel update | as in [Making s6 the default boot](#making-s6-the-default-boot) | the new kernel boots into s6 |

Known issues: a reload that would restart running services is held back
until the next boot, and until then units that only the new database has
can't start. s6 2.15.1.1's `s6-ftrigrd` can crash during a reload when
s6-svscan starts a supervisor again meanwhile; up to 0.5.3 it sometimes did.
Usually gen relinks the services, makes the new services' logger pipes and
retries, and the crash costs a log line and a core file. If it comes with the
last service directory, s6-rc-update ends every service, the session included
(seen once, in the VM; work_history part 311). A reload now takes the
supervisors of the services that are down away first, so there is none to
start again. 0.5.0's release notes say a few running
services can be stopped or restarted by it; that was wrong (CHANGELOG:
0.5.1). On-demand D-Bus services such as hostnamed and localed exit
when idle, and that is what was seen. How often the crash happens on a real
machine is what this week should show.

## Booting with no systemd at all

`--boot-only-s6=yes` gives the s6 entry uinitconverter's own initramfs: s6-svscan is
its PID 1 and mdevd loads the drivers, so systemd never runs, not even in
the initramfs. The LUKS root must be unlocked by typing the passphrase.

First test it without touching the machine, in QEMU (needs mdevd installed,
or `MDEVD_BIN=DIR` holding `mdevd` and `mdevd-coldplug`; no root):

```sh
tests/initramfs.sh /tmp/sdc-initramfs
```

It makes a LUKS2 disk with a btrfs root in `subvol=root`, boots the running
kernel with the s6 initramfs and types the passphrase on the serial console.
Expected: `passed: 20  failed: 0` (the test disk; passphrase, a `root=/dev/disk/by-uuid/…`
without udev's links, an NVMe disk whose driver mdevd must load, three wrong
passphrases then the rescue shell and a retry, `rd.break`, no disk; then roots
with no encryption: ext4, xfs and btrfs on partitions, `root=/dev/...`, NVMe,
`dm_crypt` left unloaded; then an image built without cryptsetup, which boots
such a root and gives a rescue shell that says why for `rd.luks.uuid=`; and
building without cryptsetup refused when volumes are named as encrypted). These
boots end at a stand-in init: this doesn't test a full s6 boot on such a root.

Then on the machine:

```sh
sudo initconvert init --boot-only-s6=yes
```

| What | Command | Expected |
|---|---|---|
| The image | `ls -l /boot/initramfs-*-s6.img` | one per installed kernel, built just now |
| The entry uses it | `sudo sh -c 'grep ^initrd /boot/loader/entries/*~uinitconverter.conf'` | `initramfs-<kernel>-s6.img`; the systemd entries keep `initramfs-<kernel>.img` |
| The prompt | boot the s6 entry | a plain `Enter passphrase for /dev/nvme…:` prompt; the boot goes on after it |
| No systemd ran | `sudo dmesg \| grep -E 'Run /init\|systemd\[1\]\|running in initrd'` | only `Run /init as init process` |
| PID 1 | `cat /proc/1/comm` | `s6-svscan` |
| The LUKS mapping's links | `ls -l /dev/disk/by-uuid/ \| grep dm-` and `udevadm info /dev/dm-0 \| grep -E 'DM_NAME\|ID_FS_TYPE'` | the root filesystem's UUID points at `../../dm-0`; `DM_NAME=luks-…`, `ID_FS_TYPE=btrfs` |
| Mounts | `findmnt -n /; findmnt -n /home` | both from the LUKS mapping, as before |
| Rescue (optional) | type a wrong passphrase three times | `initramfs: rescue shell …`; `exit` asks again |
| A kernel update | `sudo dnf upgrade kernel*`, then the first two rows | the new kernel has its `-s6.img` and its s6 entry uses it |

If the prompt never comes or the disk is not found, the rescue shell is on
the console: `dmesg`, `ls /dev`, `cat /proc/cmdline` show what is missing
(send them). To boot once with Fedora's initramfs, press `e` on the s6 entry
and change `initramfs-<kernel>-s6.img` to `initramfs-<kernel>.img`. To go
back for good: `sudo initconvert init --boot-only-s6=no`.

## Removing it

Boot the normal Fedora entry, then:

```sh
sudo initconvert init --uninstall
sudo dnf remove uinitconverter uinitconverter-gen uinitconverter-runner uinitconverter-timers uinitconverter-devices uinitconverterd \
    uinitconverter-fdstore uinitconverter-journal-relay uinitconverter-linkwatch
sudo dnf remove skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd \
    s6-dns s6-networking skalibs-devel execline-devel s6-devel s6-rc-devel \
    s6-linux-init-devel s6-dns-devel s6-networking-devel
```

`/etc/uinitconverter`, `/var/lib/uinitconverter` and the enabled units stay. They do
nothing on a systemd boot.

## Reporting a problem

Please include:
1. the commit hash (`git log -1 --oneline`);
2. the stage and the exact command that failed;
3. what you expected and what happened;
4. the diagnostics archive from `tests/collect-diagnostics.sh` (stage 3:
   `tests/collect-diagnostics.sh ~/sdc`; stage 6: `sudo tests/collect-diagnostics.sh`).
   Check what it contains first (`tar -tzf FILE`): it has log lines, unit
   names and boot settings of the test machine.
