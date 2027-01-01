#!/bin/bash
# The s6 boot in the GNOME VM of tests/gnome-vm.sh: the RPMs installed as
# the README installs them, `initconvert init --yes --default-s6`, a reboot
# into "Fedora (s6 + uinitconverter)", and checks of that boot: s6-svscan as
# PID 1, initconvertd, GDM's autologin of tester, and what the s6 boot's own
# system manager (the runner) starts for user@1000.service.
#
#   tests/vm-s6-boot.sh DIR [default]   # every package: user@ runs systemd --user; then
#                                       # a reboot from the s6 boot, that shutdown's logs,
#                                       # the same checks and a suspend
#   tests/vm-s6-boot.sh DIR old-config  # USER_MANAGER=s6 left in uinitconverter.conf (as
#                                       # 0.3.0's s6 user manager wrote it): ignored,
#                                       # user@ runs systemd --user
#   tests/vm-s6-boot.sh DIR upgrade     # the previous release (OLD_RPMS), booted with s6;
#                                       # `dnf upgrade` to these RPMs and
#                                       # `initconvert init --yes` there, as the README
#                                       # updates; checks, then a reboot and the same checks
#   tests/vm-s6-boot.sh DIR rollback    # a new unit enabled and daemon-reload (a second
#                                       # database); a boot with uinitconverter.db=previous
#                                       # runs the first one, a boot without it the second
#   tests/vm-s6-boot.sh DIR update      # Fedora's own updates on the s6 boot: tuned, tuned-ppd
#                                       # and cups upgraded, then reinstalled (their marked
#                                       # restarts), then a newer kernel (SKIP if the base
#                                       # image has the newest), a reboot into it, that
#                                       # shutdown's logs and the checks
#   tests/vm-s6-boot.sh DIR stuck       # reboots while a start never ends (a Type=notify
#                                       # service, the boot's own change, a oneshot): each
#                                       # shutdown quick, every other service stopped
#
# CORE_RPMS and STANDALONE_RPMS: the core RPMs (packages/build-rpms.sh's OUTDIR/rpms) and the
# standalone ones, default DIR/rpmbuild/core/rpms and
# DIR/rpmbuild/standalone/rpms (the newest build of each package);
# SKARNET_RPMS: default ~/rpmbuild-skarnet/rpms (devel packages left out).
# OLD_RPMS (upgrade): the previous release's core RPMs, and its standalone
# ones if they are to be updated with them, default
# DIR/rpmbuild/core-0.5.1; DIR/rpmbuild/core-0.4.0, the oldest release that can
# be updated directly, has no uinitconverter-devices yet.
# UPGRADE_HOOK=FILE (upgrade): a script run as root in the VM between the
# `dnf upgrade` and `initconvert init --yes`, to look at that mixed state.
# SELINUX=permissive|enforcing (default enforcing) is init's --selinux=.
# BUS=daemon|broker (default daemon) is init's --bus=, SYSLOG=rsyslog|syslog-ng
# (default rsyslog) its --syslog= (syslog-ng is installed for it); the checks
# add which bus and syslog daemon run.
# BOOT_ONLY_S6=yes|no|auto (default auto, init's default): init's
# --boot-only-s6= (uinitconverter's own initramfs, with mdevd; no systemd at
# all). When init chose it, the checks add that the entry boots it.
# The overlay is fresh; dnf fetches the dependencies (network). DIR keeps
# s6boot-MODE.png and s6boot-MODE-serial.log. VM_KEEP=yes keeps the VM up.
set -euo pipefail

TOP=$(cd "$(dirname "$0")/.." && pwd)
VM=$TOP/tests/gnome-vm.sh
D=${1:?usage: tests/vm-s6-boot.sh DIR [default|old-config|upgrade|rollback|update|stuck]}
D=$(cd "$D" && pwd)
MODE=${2:-default}
case $MODE in default | old-config | upgrade | rollback | update | stuck) ;; *) echo "unknown mode $MODE" >&2; exit 2 ;; esac
CORE=${CORE_RPMS:-$D/rpmbuild/core/rpms}
OLD=${OLD_RPMS:-$D/rpmbuild/core-0.5.1}
STANDALONE=${STANDALONE_RPMS:-$D/rpmbuild/standalone/rpms}
SKARNET=${SKARNET_RPMS:-$HOME/rpmbuild-skarnet/rpms}
SELINUX=${SELINUX:-enforcing}
BOOT_ONLY_S6=${BOOT_ONLY_S6:-auto}
BUS=${BUS:-daemon}
SYSLOG=${SYSLOG:-rsyslog}
case $BUS in daemon | broker) ;; *) echo "BUS=$BUS: daemon or broker" >&2; exit 2 ;; esac
case $SYSLOG in rsyslog | syslog-ng) ;; *) echo "SYSLOG=$SYSLOG: rsyslog or syslog-ng" >&2; exit 2 ;; esac
S=$(mktemp -d)
if [ "${VM_KEEP:-no}" = yes ]; then
    trap 'cp "$D/serial.log" "$D/s6boot-$MODE-serial.log" 2>/dev/null; rm -rf "$S"' EXIT
else
    trap 'cp "$D/serial.log" "$D/s6boot-$MODE-serial.log" 2>/dev/null; "$VM" stop "$D" >/dev/null 2>&1; rm -rf "$S"' EXIT
fi

# The newest RPM of each package NAME in DIR.
newest() {
    find "$1" -maxdepth 1 -name "$2-[0-9]*.rpm" | sort | tail -1
}
mkdir "$S/rpms" "$S/new"
core=(uinitconverter uinitconverterd uinitconverter-gen uinitconverter-runner uinitconverter-timers uinitconverter-devices)
for p in "${core[@]}"; do
    f=$(newest "$CORE" $p)
    [ -n "$f" ] || { echo "no $p RPM in $CORE (packages/build-rpms.sh)" >&2; exit 1; }
    if [ "$MODE" = upgrade ]; then cp "$f" "$S/new/"; else cp "$f" "$S/rpms/"; fi
done
if [ "$MODE" = upgrade ]; then
    # The old release's packages: before 0.5.0 no uinitconverter-devices (the
    # daemon watched udev itself); up to 0.5.3 uinitconverter-notify and up to
    # 0.6.1 uinitconverter-linkwatch, if they were put beside them.
    old=(uinitconverter uinitconverterd uinitconverter-gen uinitconverter-runner uinitconverter-timers)
    for p in uinitconverter-devices uinitconverter-notify uinitconverter-linkwatch; do
        [ -z "$(newest "$OLD" $p)" ] || old+=("$p")
    done
    for p in "${old[@]}"; do
        f=$(newest "$OLD" $p)
        [ -n "$f" ] || { echo "no $p RPM in $OLD (the old release's)" >&2; exit 1; }
        cp "$f" "$S/rpms/"
    done
fi
for p in uinitconverter-fdstore uinitconverter-journal-relay; do
    f=$(newest "$STANDALONE" $p)
    [ -n "$f" ] || { echo "no $p RPM in $STANDALONE (standalone/*/build-rpm.sh)" >&2; exit 1; }
    # The old release's tool, if it was put beside its core RPMs, is updated
    # with them.
    o=
    if [ "$MODE" = upgrade ]; then o=$(newest "$OLD" $p); fi
    if [ -n "$o" ]; then cp "$o" "$S/rpms/"; cp "$f" "$S/new/"; else cp "$f" "$S/rpms/"; fi
done
for p in skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd s6-dns s6-networking; do
    f=$(newest "$SKARNET" $p)
    [ -n "$f" ] || { echo "no $p RPM in $SKARNET (dist/rpm/build-skarnet-rpms.sh)" >&2; exit 1; }
    cp "$f" "$S/rpms/"
done

cat >"$S/setup.sh" <<'EOS'
#!/bin/bash
# As root in the VM, on the systemd boot: install, configure, init.
# $1: the mode, $2: --selinux=, $3: --boot-only-s6=, $4: --bus=, $5: --syslog=.
set -euo pipefail
cd ~tester/in
# Built locally, so unsigned. The base image's metadata cache can be stale
# or damaged ("Unable to validate zchunk checksums"): refreshed and once more.
dnf -y -q install --nogpgcheck ./*.rpm || { dnf clean metadata && dnf -y -q install --refresh --nogpgcheck ./*.rpm; }
rpm -qa 'uinitconverter*' | sort
mkdir -p /etc/uinitconverter
# GNOME Software downloads updates in the background: dnf5daemon-server then
# finishes its transaction check before it stops (a 29 s shutdown once).
printf '[org/gnome/software]\ndownload-updates=false\n' >/etc/dconf/db/local.d/01-no-background-updates
dconf update
if [ "$1" = old-config ]; then
    printf 'USER_MANAGER=s6\nUSER_FALLBACK_ON=gnome-session-shutdown.target\n' >>/etc/uinitconverter/uinitconverter.conf
fi
if [ "${5:-rsyslog}" = syslog-ng ]; then
    dnf -y -q install syslog-ng || { dnf clean metadata && dnf -y -q install --refresh syslog-ng; }
fi
# A unit that a device asks for (udev's SYSTEMD_WANTS): initconvert-devices.
printf '[Service]\nType=oneshot\nExecStart=/bin/sh -c "echo wanted >>/run/vmtest-dev"\n' >/etc/systemd/system/vmtest-dev.service
echo 'ACTION=="add", SUBSYSTEM=="net", KERNEL=="vmtest0", TAG+="systemd", ENV{SYSTEMD_WANTS}+="vmtest-dev.service"' >/etc/udev/rules.d/99-vmtest.rules
# A path unit that watches a user's closed directory. Not in the home, where
# the policy denies init_t the watch on the file itself. (systemd-run can't
# make one here: the Paths property isn't supported.)
printf '[Path]\nPathExists=/var/lib/vmtest-private/go\n' >/etc/systemd/system/vmtest-path.path
printf '[Service]\nType=oneshot\nExecStart=/bin/sh -c "rm -f /var/lib/vmtest-private/go; echo fired >/run/vmtest-path"\n' >/etc/systemd/system/vmtest-path.service
# Its socket's directory and the one above it are its user's, as sssd's. In
# /run: the policy lets init_t make no socket in a var_lib_t directory.
d=/run/vmtest-nest
printf 'd %s 0755 tester tester\nd %s 0755 tester tester\n' "$d" "$d/pipes" >/etc/tmpfiles.d/vmtest-nest.conf
printf '[Socket]\nListenStream=%s\nSocketMode=0600\nSocketUser=tester\nRemoveOnStop=yes\n[Install]\nWantedBy=sockets.target\n' "$d/pipes/s" >/etc/systemd/system/vmtest-nest.socket
printf '[Service]\nUser=tester\nExecStart=/bin/sleep infinity\n' >/etc/systemd/system/vmtest-nest.service
systemctl enable --no-reload vmtest-nest.socket
# A mount point that its user could change: mounted where it was checked.
runuser -u tester -- mkdir -p ~tester/vm-mnt
echo "none $(echo ~tester)/vm-mnt tmpfs size=1m,mode=0755 0 0" >>/etc/fstab
printf '[Mount]\nWhat=none\nType=tmpfs\nWhere=%s\n' ~tester/vm-unit >"/etc/systemd/system/$(systemd-escape -p --suffix=mount ~tester/vm-unit)"
# Options only when they aren't the default.
opts=()
[ "${3:-auto}" = auto ] || opts+=("--boot-only-s6=$3")
[ "${4:-daemon}" = daemon ] || opts+=("--bus=$4")
[ "${5:-rsyslog}" = rsyslog ] || opts+=("--syslog=$5")
initconvert init --yes --default-s6 --selinux="$2" "${opts[@]}"
grubby --default-title
EOS

cat >"$S/check.sh" <<'EOS'
#!/bin/bash
# As root in the VM, on the s6 boot. $1: the mode (unused), $2: a label, $3:
# init's --boot-only-s6= (the initramfs checks run when init chose it), $4:
# --bus=, $5: --syslog=.
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
# This boot's log, nothing older: the journal with JOURNAL=yes, and s6's
# catch-all logger (initconvertd, the early steps; in /run).
logs() { journalctl -b --no-pager -o cat 2>/dev/null; cat /run/uncaught-logs/current 2>/dev/null; }
until_ok() { local t=0; until eval "$1"; do t=$((t + 1)); [ $t -ge "$2" ] && return 1; sleep 1; done; }
u=$(id -u tester)
cg=/sys/fs/cgroup/user.slice/user-$u.slice/user@$u.service
as() { runuser -u tester -- env XDG_RUNTIME_DIR="/run/user/$u" DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$u/bus" "$@"; }
echo "== $2"
c=$(cat /proc/1/comm)
[ "$c" = s6-svscan ] && ok "PID 1 is s6-svscan" || bad "PID 1 is $c"
echo "   kernel: $(uname -r); cmdline: $(cat /proc/cmdline)"
if [ -e /etc/uinitconverter/boot-only-s6 ]; then
    ok "init chose the s6 initramfs (--boot-only-s6=${3:-auto})"
    i=$(grubby --info=DEFAULT 2>/dev/null | sed -n 's/^initrd="\(.*\)"/\1/p')
    # tuned's kernel hook adds its variable to a new kernel's line (kinstall
    # keeps it): the first image counts.
    case ${i%% *} in *-s6.img) ok "the entry boots uinitconverter's initramfs ($i)" ;; *) bad "the entry's initrd: ${i:-none}" ;; esac
    [ -s "/boot/initramfs-$(uname -r)-s6.img" ] && ok "the image for this kernel exists" || bad "no /boot/initramfs-$(uname -r)-s6.img"
    # dracut's initramfs runs systemd as PID 1, which logs "(initrd)".
    n=$(dmesg 2>/dev/null | grep -c "Running in initrd" || true)
    [ "$n" = 0 ] && ok "no systemd ran in the initramfs" || bad "systemd ran in the initramfs ($n lines)"
    findmnt -no FSTYPE / | grep -q . && ok "root is $(findmnt -no SOURCE,FSTYPE,OPTIONS / | cut -c1-120)" || bad "no root mount"
    findmnt -no SOURCE /var >/dev/null 2>&1 && ok "/var is mounted: $(findmnt -no SOURCE,FSTYPE /var)" || echo "   /var is on the root file system"
fi
pgrep -x initconvertd >/dev/null && ok "initconvertd runs" || bad "no initconvertd"
s=$(getenforce)
want=Enforcing
grep -qw enforcing=0 /proc/cmdline && want=Permissive
[ "$s" = "$want" ] && ok "SELinux is $s" || bad "SELinux is $s, the entry asked for $want"
until_ok '[ "$(systemctl is-active user@'"$u"'.service)" = active ]' 60 && ok "user@$u.service is active" || bad "user@$u.service: $(systemctl is-active "user@$u.service")"
main=$(systemctl show -p MainPID --value "user@$u.service")
exe=$(basename "$(readlink "/proc/$main/exe" 2>/dev/null)" 2>/dev/null)
echo "   user@$u.service's main process: PID $main, $exe ($(cat "/proc/$main/comm" 2>/dev/null)), $(tr '\0' ' ' <"/proc/$main/cmdline" 2>/dev/null)"
grep -qx "$main" "$cg/init.scope/cgroup.procs" 2>/dev/null && ok "it is in user@$u.service/init.scope" || bad "init.scope: $(cat "$cg/init.scope/cgroup.procs" 2>&1 | tr '\n' ' ')"
[ "$exe" = systemd ] && ok "user@$u.service runs systemd --user" || bad "user@$u.service runs $exe"
own=$(as busctl --user status org.freedesktop.systemd1 2>&1 | sed -n 's/^PID=//p')
[ "$own" = "$main" ] && ok "org.freedesktop.systemd1 on tester's bus is systemd --user" || bad "the bus name's owner: ${own:-none}"
# The session: on the screen, not only running.
until_ok 'pgrep -u tester -x gnome-shell >/dev/null' 120 && ok "tester's gnome-shell runs" || bad "no gnome-shell for tester after 120 s"
until_ok 's=$(loginctl show-user tester -p Display --value) && [ -n "$s" ] && [ "$(loginctl show-session "$s" -p Active --value)" = yes ]' 60 \
    && ok "tester's session is active (logind)" || bad "session: $(loginctl list-sessions --no-legend 2>&1 | tr '\n' ' ')"
sleep 15
x=$(cut -d: -f3 "/proc/$(pgrep -n -u tester -x gnome-shell)/cgroup" 2>/dev/null)
case $x in */user@$u.service/session.slice/org.gnome.Shell@user.service) ok "gnome-shell in its unit" ;; *) bad "gnome-shell's cgroup: $x" ;; esac
for x in gnome-session@gnome.target graphical-session.target org.gnome.Shell@user.service pipewire.service; do
    s=$(as systemctl --user is-active "$x" 2>&1)
    [ "$s" = active ] && ok "$x is active" || bad "$x: $s"
done
s=$(as systemctl --user is-system-running 2>&1)
[ "$s" = running ] && ok "user is-system-running: running" || bad "user is-system-running: $s"
f=$(as systemctl --user list-units --failed --no-legend 2>&1)
[ -z "$f" ] && ok "no failed user units" || bad "failed user units: $f"
echo "-- failed system units:"
systemctl --failed --no-legend --no-pager 2>&1 | sed 's/^/   /'
# What replaces systemd-user-sessions (the tmpfiles step), -vconsole-setup and
# -backlight (rule 2): logins open, and the early steps said nothing.
[ ! -e /run/nologin ] && ok "no /run/nologin (logins open)" || bad "/run/nologin is there"
# DNS, with systemd-resolved or NetworkManager alone (RESOLVED=).
r=$(grep -E '^[[:space:]]*RESOLVED=' /etc/uinitconverter/uinitconverter.conf | tail -1)
until_ok 'getent ahosts fedoraproject.org >/dev/null' 60 && ok "DNS resolves (${r:-RESOLVED default})" || bad "no DNS (${r:-RESOLVED default}): $(cat /etc/resolv.conf 2>&1 | head -3 | tr '\n' ' ')"
l=$(stat -c %a /run/s6-rc/lock /var/lib/s6-rc/repository/lock 2>&1 | tr '\n' ' ')
[ "$l" = "600 600 " ] && ok "s6-rc's locks are root's only" || bad "s6-rc's locks: $l"
s6-rc -a list | grep -qx backlight && ok "backlight is up" || bad "backlight isn't up"
# Core dumps: systemd-coredump's listener, the coredump s6 service (rule 3:
# abrt 2.17 reads systemd-coredump's journal entries, it doesn't replace it).
[ "$(cat /proc/sys/kernel/core_pattern)" = "@@/run/systemd/coredumpd/kernel" ] && ok "core_pattern is systemd-coredump's socket" || bad "core_pattern: $(cat /proc/sys/kernel/core_pattern)"
# What systemd's PID 1 makes (dist/tmpfiles/api.conf).
x=$(cd /run/systemd && stat -c '%A %n' userdb mount-rootfs inaccessible inaccessible/* 2>&1 | tr '\n' ' '; readlink /dev/fd /dev/stdin /dev/stdout /dev/stderr /dev/core | tr '\n' ' ')
[ "$x" = "drwxr-xr-x userdb dr-xr-xr-x mount-rootfs drwxr-xr-x inaccessible b--------- inaccessible/blk c--------- inaccessible/chr d--------- inaccessible/dir p--------- inaccessible/fifo ---------- inaccessible/reg /proc/self/fd /proc/self/fd/0 /proc/self/fd/1 /proc/self/fd/2 /proc/kcore " ] \
    && ok "systemd's fixed files in /run and /dev" || bad "systemd's fixed files: $x"
# Units wanted by devices: initconvert-devices (its own s6 service) asks the
# daemon to start them.
s6-rc -a list | grep -qx uinitconverter-devices && ok "uinitconverter-devices is up" || bad "uinitconverter-devices isn't up"
# (grep without -q: with pipefail, -q ends `logs` with SIGPIPE on a long journal.)
until_ok 'logs | grep "wanted by device" >/dev/null' 20 && ok "units wanted by devices were started ($(logs | grep "initconvertd: .* wanted by device" | sort -u | wc -l))" || bad "no unit wanted by a device was started: $(head -3 /run/uinitconverter/devices 2>&1 | tr '\n' ' ')"
x=$(findmnt -no FSTYPE ~tester/vm-mnt; ls -d /run/uinitconverter-fstab* 2>/dev/null)
[ "$x" = tmpfs ] && ok "fstab's mount point in a user's home is mounted once" || bad "fstab's mount point in a user's home: $x"
unit=$(systemd-escape -p --suffix=mount ~tester/vm-unit)
x="$(systemctl start "$unit" 2>&1; findmnt -no FSTYPE ~tester/vm-unit; ls -d /run/uinitconverter/mount.* 2>/dev/null; systemctl stop "$unit" 2>&1; findmnt -no TARGET ~tester/vm-unit)"
[ "$x" = tmpfs ] && ok "a .mount unit in a user's home is mounted once, and unmounted" || bad "$unit: $x"
w=$(logs | grep "uinitconverter early:" | sort -u)
[ -z "$w" ] && ok "no early-boot warnings" || bad "early-boot warnings: $(echo "$w" | head -5 | tr '\n' ' ')"
# The system bus (BUS=): its owner of org.freedesktop.DBus, and a service
# it activates through uinitconverter (hostnamed, D-Bus activated).
# The program the s6 service runs (dbus-broker-launch is the broker's
# launcher, its supervised process).
exe_of() { basename "$(readlink "/proc/$(s6-svstat -p "/run/service/$1")/exe" 2>/dev/null)"; }
b=$(exe_of dbus)
case ${4:-daemon} in
broker) [ "$b" = dbus-broker-launch ] && ok "the system bus is dbus-broker ($b)" || bad "the system bus runs ${b:-nothing}, not dbus-broker-launch" ;;
*) [ "$b" = dbus-daemon ] && ok "the system bus is dbus-daemon" || bad "the system bus runs ${b:-nothing}, not dbus-daemon" ;;
esac
# Whose calls to initconvertd the bus passes on is systemd's own policy: a
# user's to what that lists, and nothing else (nor uinitconverter's own
# interface, which is root's).
call() { runuser -u tester -- busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 "$@" 2>&1; }
[ ! -e /usr/share/dbus-1/system.d/uinitconverter.conf ] && ok "no bus policy of uinitconverter's" || bad "uinitconverter.conf is in the bus's policy"
x=$(call org.uinitconverter.Manager StartWanted ss cups.service x; call org.uinitconverter.Manager StopInstances; call org.freedesktop.systemd1.Manager NoSuchMethod)
[ "$(grep -ci 'access denied\|rejected send\|Sender is not authorized' <<<"$x")" = 3 ] && ok "the bus refuses a user's calls that systemd's policy doesn't list" || bad "a user's calls: $x"
x=$(call org.freedesktop.systemd1.Manager GetUnit s dbus.service; runuser -u tester -- systemctl is-active dbus.service; runuser -u tester -- systemctl show -p Id --value dbus.service; runuser -u tester -- systemctl --no-ask-password stop cups.service 2>&1)
case $x in 'o "'*active*dbus*.service*[Aa]uthentication*) ok "a user's systemctl works, and stop asks polkit" ;; *) bad "a user's systemctl: $x" ;; esac
h=$(timeout 30 busctl get-property org.freedesktop.hostname1 /org/freedesktop/hostname1 org.freedesktop.hostname1 Hostname 2>&1)
case $h in s\ *) ok "bus activation (hostnamed): $h" ;; *) bad "bus activation (hostnamed): $h" ;; esac
# The syslog daemon with JOURNAL=no (SYSLOG=): it runs, rsyslog's or
# syslog-ng's alone, and takes a message on /dev/log into /var/log/messages.
if ! grep -q '^[[:space:]]*JOURNAL=yes' /etc/uinitconverter/uinitconverter.conf; then
    case ${5:-rsyslog} in
    syslog-ng) d=syslog-ng other=rsyslogd ;;
    *) d=rsyslogd other=syslog-ng ;;
    esac
    x=$(exe_of syslog)
    unit=${d%d}.service
    grep -q "/system.slice/$unit" "/proc/$(s6-svstat -p /run/service/syslog)/cgroup" && ok "$d runs with $unit's settings" || bad "$d isn't in $unit's cgroup: $(cat "/proc/$(s6-svstat -p /run/service/syslog)/cgroup")"
    [ "$x" = "$d" ] && ok "$d runs (the s6 syslog service)" || bad "the s6 syslog service runs ${x:-nothing}, not $d"
    pgrep -f "^(/usr/s?bin/)?$other( |$)" >/dev/null && bad "$other runs too" || ok "no $other"
    tag="vmtest-$$-$RANDOM"
    logger -t "$tag" "through /dev/log"
    until_ok 'grep -q "$tag" /var/log/messages' 10 && ok "/dev/log reaches /var/log/messages ($d)" || bad "the message on /dev/log isn't in /var/log/messages"
    # Again after a restart: only then syslog-ng is passed the socket (at boot
    # it starts before /run/systemd/system exists).
    x=$(s6-svstat -p /run/service/syslog)
    s6-svc -r /run/service/syslog
    until_ok '[ "$(exe_of syslog)" = "$d" ] && [ "$(s6-svstat -p /run/service/syslog)" != "$x" ]' 10
    until_ok 'logger -t "$tag" again 2>/dev/null; grep -q "$tag.*again" /var/log/messages' 10 && ok "/dev/log works after a restart of $d" || bad "/dev/log after a restart of $d: $(ls -lZ /dev/log 2>&1) $(tail -1 /run/uncaught-logs/current)"
    # On the first boot only: logrotate has one name a day, and the reload makes
    # another database, which mode rollback doesn't expect.
    if [ ! -e /root/vmtest-rotated ]; then
        touch /root/vmtest-rotated
        # logrotate moves the files and reloads rsyslog.service, which s6's syslog
        # takes: the daemon has to go on in the new file. A package update asks for
        # a restart the same way.
        x=$(s6-svstat -p /run/service/syslog) i=$(stat -c %i /var/log/messages)
        logrotate -f /etc/logrotate.conf >/run/logrotate.out 2>&1
        until_ok 'logger -t "$tag" rotated 2>/dev/null; grep -q "$tag.*rotated" /var/log/messages' 10 && [ "$(stat -c %i /var/log/messages)" != "$i" ] \
            && ok "$d writes to the new file after logrotate" || bad "after logrotate: $(ls -li /var/log/messages* | xargs), $(tail -3 /run/logrotate.out | xargs)"
        [ "$(s6-svstat -p /run/service/syslog)" = "$x" ] && ok "without a restart" || bad "logrotate restarted $d"
        /usr/lib/systemd/systemd-update-helper mark-restart-system-units "$unit"
        /usr/lib/systemd/systemd-update-helper system-reload-restart
        until_ok '[ "$(exe_of syslog)" = "$d" ] && [ "$(s6-svstat -p /run/service/syslog)" != "$x" ]' 15
        until_ok 'logger -t "$tag" updated 2>/dev/null; grep -q "$tag.*updated" /var/log/messages' 10 && [ "$(s6-svstat -p /run/service/syslog)" != "$x" ] \
            && ok "a package update restarts $d" || bad "after an update of $unit: PID $x, now $(s6-svstat -p /run/service/syslog)"
    fi
    # From a confined domain (sshd_session_t): "Invalid user TAG".
    ssh -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "$tag@127.0.0.1" true >/dev/null 2>&1 </dev/null
    until_ok 'grep -q "sshd.*$tag" /var/log/secure' 10 && ok "sshd's messages reach $d after its restart" || bad "sshd's messages don't reach $d after its restart"
fi
# rc.init brings mount-api (API file systems, /run relabelled) up in a
# change of its own before the boot's change, so it is up before s6-rc
# starts any translated unit, DefaultDependencies=no ones too
# (rpc-statd-notify's sm-notify wrote into an unlabelled /run before it).
# s6-rc -v2 logs each start in the catch-all log.
order=$(awk '/s6-rc: info: service mount-api successfully started/ && !api { api = NR }
    /s6-rc: info: service [^ ]*\.(service|socket|timer|path|mount|swap): starting/ && !first { first = NR; name = $0 }
    END { if (!api) print "no mount-api start"; else if (!first) print "no translated unit start logged"; else if (first < api) print name }' /run/uncaught-logs/current 2>/dev/null)
[ -z "$order" ] && ok "mount-api was up before any translated unit started" || bad "boot order: $order"
# getty@'s console settings (the runner: UtmpIdentifier=, TTYReset=,
# TTYVTDisallocate=): the records of agetty's pid in utmp and wtmp, the
# logout record when it stops, and the VT's old screen gone after it.
systemctl start getty@tty3.service
until_ok '[ "$(systemctl is-active getty@tty3.service)" = active ]' 20 || true
gp=$(systemctl show -p MainPID --value getty@tty3.service)
until_ok 'utmpdump /run/utmp 2>/dev/null | grep -E "^\[[56]\] \[0*$gp\] \[tty3\]" >/dev/null' 10 \
    && ok "utmp has tty3's entry for agetty ($gp)" || bad "utmp for tty3 ($gp): $(utmpdump /run/utmp 2>/dev/null | grep tty3 | tr '\n' ' ')"
utmpdump /var/log/wtmp 2>/dev/null | grep -E "^\[5\] \[0*$gp\] \[tty3\]" >/dev/null \
    && ok "wtmp has the INIT_PROCESS record of getty@tty3" || bad "no INIT_PROCESS for tty3 ($gp) in wtmp: $(utmpdump /var/log/wtmp 2>/dev/null | grep tty3 | tail -3 | tr '\n' ' ')"
mark="vmtest-vt-$$-$RANDOM"
echo "$mark" >/dev/tty3
case $(tr -d '\0' </dev/vcs3 2>/dev/null) in *"$mark"*) ;; *) bad "the marker didn't reach tty3's screen" ;; esac
systemctl stop getty@tty3.service
utmpdump /var/log/wtmp 2>/dev/null | grep -E "^\[8\] \[0*$gp\] \[tty3\]" >/dev/null \
    && ok "wtmp has the DEAD_PROCESS record after the stop" || bad "no DEAD_PROCESS for tty3 ($gp) in wtmp: $(utmpdump /var/log/wtmp 2>/dev/null | grep tty3 | tail -3 | tr '\n' ' ')"
utmpdump /run/utmp 2>/dev/null | grep -E "^\[8\] \[0*$gp\] \[tty3\]" >/dev/null \
    && ok "utmp's tty3 entry is DEAD_PROCESS" || bad "utmp for tty3 after the stop: $(utmpdump /run/utmp 2>/dev/null | grep tty3 | tr '\n' ' ')"
# logind preallocates tty1-6 again at once (NAutoVTs=, as on the stock boot),
# so the VT is back: what TTYVTDisallocate= leaves is an empty screen.
case $(tr -d '\0' </dev/vcs3 2>/dev/null) in
*"$mark"*) bad "tty3's old screen is still there after the stop: $(logs | grep 'TTYVTDisallocate' | tail -2 | tr '\n' ' ')" ;;
*) ok "tty3's screen and scrollback were cleared (TTYVTDisallocate=)" ;;
esac
# What needs no root runs as a user of its own (dist/sysusers.conf and the
# standalone tools' sysusers.conf), without capabilities or other groups.
runs_as() { # NAME (15 bytes, as pgrep -x) USER
    local n=0 p x i g
    for p in $(pgrep -x "$1"); do
        n=$((n + 1))
        x=$(awk '/^Uid:/ { print $2, $3, $4, $5 } /^Groups:/ { $1 = ""; print $0 } /^CapEff:/ { print $2 }' "/proc/$p/status" 2>/dev/null | xargs)
        i=$(id -u "$2") g=$(id -g "$2")
        case $x in
        "$i $i $i $i 0000000000000000" | "$i $i $i $i $g 0000000000000000") ;;
        *) bad "$1 (PID $p) isn't $2 without rights: uids, groups, capabilities: $x"; return ;;
        esac
    done
    [ "$n" -gt 0 ] && ok "$1 runs as $2 ($n)" || bad "no $1 runs"
}
runs_as s6-log uinitconverter-log
# These stay root's, as they ask initconvertd for starts, but with nothing more:
# path-run reads directories closed to root's own rights (CAP_DAC_READ_SEARCH).
root_with() { # LABEL PATTERN (pgrep -f) CAPS
    local n=0 p x
    for p in $(pgrep -u root -f "$2"); do
        n=$((n + 1))
        # Of every thread, as each has its own.
        x=$(cat "/proc/$p"/task/*/status 2>/dev/null | awk '/^(CapPrm|CapEff|NoNewPrivs):/ { printf "%s%s", $2, /^NoNew/ ? "\n" : " " }' | sort -u)
        [ -n "$x" ] || continue # it has ended
        [ "$x" = "$3 $3 1" ] || { bad "$1 (PID $p): capabilities and no_new_privs: $x"; return; }
    done
    [ "$n" -gt 0 ] && ok "$1: capabilities $3 ($n)" || bad "no $1 runs"
}
root_with "a timer" '^/usr/libexec/uinitconverter/initconvert-timers timer-run' 0000000000000000
root_with "a path unit" '^/usr/libexec/uinitconverter/initconvert-timers path-run' 0000000000000004
root_with "initconvert-devices" '^/usr/libexec/uinitconverter/initconvert-devices' 0000000000000000
# None of these units has ExecStartPost=, whose commands need the rest.
root_with "a notify helper" '^initconvert-runner notify-helper' 0000000000000020
rm -f /run/vmtest-timer /run/vmtest-path /run/vmtest-dev /run/vmtest-post
# As root without capabilities it still writes its state and the stamp, which
# its first start makes and each run renews.
t0=$(date +%s%6N)
systemd-run -q --unit=vmtest-stamp --on-calendar='*:*:*' --timer-property=Persistent=yes true
until_ok '[ -n "$(systemctl show -P LastTriggerUSec vmtest-stamp.timer)" ]' 20 \
    && [ "$(cat /var/lib/uinitconverter/timers/vmtest-stamp.timer)" -gt "$t0" ] \
    && ok "a Persistent= timer keeps its last run" || bad "vmtest-stamp.timer: no stamp: $(logs | grep vmtest-stamp | tail -3 | tr '\n' ' ')"
systemctl stop vmtest-stamp.timer 2>/dev/null
rm -f /var/lib/uinitconverter/timers/vmtest-stamp.timer
# The helper ends another user's process with the one right that it keeps, and
# without any for ExecStartPost=, which runs as root with all of root's.
systemd-run -q --unit=vmtest-late -p Type=notify -p User=tester -p TimeoutStartSec=2 sleep 600 2>/dev/null
until_ok '! pgrep -u tester -x sleep >/dev/null' 10 && [ "$(systemctl show -P Result vmtest-late)" = timeout ] \
    && ok "a start that takes too long is ended" || bad "vmtest-late.service: $(systemctl show -P Result vmtest-late), $(pgrep -u tester -x sleep | xargs)"
systemctl reset-failed vmtest-late 2>/dev/null
systemd-run -q --unit=vmtest-post -p Type=notify -p NotifyAccess=all \
    -p ExecStartPost="/bin/sh -c 'grep CapEff /proc/self/status >/run/vmtest-post'" sh -c 'systemd-notify --ready; exec sleep 600'
x=$(awk '/^CapEff:/ { print $2 }' /run/vmtest-post 2>/dev/null)
[ "$x" = "$(awk '/^CapEff:/ { print $2 }' /proc/1/status)" ] && ok "ExecStartPost= of a notify service has root's capabilities" || bad "ExecStartPost=: $x"
root_with "a notify helper, after ExecStartPost=" '^initconvert-runner notify-helper.* --unit vmtest-post' 0000000000000020
systemctl stop vmtest-post
systemd-run -q --unit=vmtest-timer --on-active=1 sh -c 'echo fired >/run/vmtest-timer'
until_ok '[ -s /run/vmtest-timer ]' 20 && ok "a timer starts its unit" || bad "vmtest-timer.timer didn't start its unit: $(logs | grep vmtest-timer | tail -3 | tr '\n' ' ')"
d=/var/lib/vmtest-private
install -d -m 0700 -o tester -g tester "$d"
systemctl start vmtest-path.path
sleep 1
as touch "$d/go"
# Sooner than path-run's own look (every 2 s and more seldom) isn't asked.
until_ok '[ -s /run/vmtest-path ]' 20 && ok "a path unit sees into a user's closed directory" || bad "vmtest-path.path didn't start its unit: $(logs | grep vmtest-path | tail -3 | tr '\n' ' ')"
systemctl stop vmtest-timer.timer vmtest-path.path 2>/dev/null
rm -rf "$d"
# The slices' limits: Fedora's user-.slice.d for every user's.
x=$(grep -h '^TasksMax=' /usr/lib/systemd/system/user-.slice.d/*.conf | tail -1)
n=$(($(cat /proc/sys/kernel/pid_max /proc/sys/kernel/threads-max | sort -n | head -1) * 33 / 100))
[ "$x $(cat /sys/fs/cgroup/user.slice/user-$u.slice/pids.max) $(systemctl show -P TasksMax "user-$u.slice")" = "TasksMax=33% $n $n" ] \
    && ok "user-$u.slice has its TasksMax= ($n)" || bad "user-$u.slice: $x: $(cat /sys/fs/cgroup/user.slice/user-$u.slice/pids.max), not $n; $(systemctl show -P TasksMax "user-$u.slice")"
# initconvertd ends, on purpose or not: s6-supervise starts it again, and what
# runs goes on under the new one.
restarted() { # LABEL s6-svc-OPTION
    local p0 x= s k=vmtest-$1
    rm -f /run/vmtest-kept
    systemd-run -q --unit=$k sleep 600
    systemd-run -q --scope --unit=$k sleep 600 &
    systemd-run -q --unit=$k-timer --on-active=12 sh -c 'echo fired >/run/vmtest-kept'
    until_ok '[ "$(systemctl is-active $k.scope)" = active ]' 5
    p0=$(pgrep -x initconvertd)
    s6-svc "$2" /run/service/uinitconverterd
    until_ok 'x=$(pgrep -x initconvertd) && [ "$x" != "$p0" ] && s6-svwait -U -t 1000 /run/service/uinitconverterd' 20 \
        && ok "initconvertd $1: a new one is ready" || { bad "initconvertd $1: PID $p0, then ${x:-none}"; return; }
    s=$(loginctl show-user tester -p Display --value)
    x=$(systemctl is-active "user@$u.service" "$(loginctl show-session "$s" -p Scope --value)" $k.service $k.scope $k-timer.timer 2>&1 | sort | uniq -c | xargs)
    [ "$x" = "5 active" ] && ok "initconvertd $1: the session, user@, a service, a scope and a timer are still active" || bad "initconvertd $1: $x"
    until_ok '[ -s /run/vmtest-kept ]' 25 && ok "initconvertd $1: the timer starts its unit" || bad "initconvertd $1: the timer didn't start its unit"
    systemctl stop $k.service $k.scope && ! pgrep -f '^/?[a-z/]*sleep 600$' >/dev/null \
        && ok "initconvertd $1: the service and the scope stop" || bad "initconvertd $1: $(pgrep -af 'sleep 600' | xargs)"
    systemctl stop $k-timer.timer 2>/dev/null
    timeout 20 loginctl list-sessions --no-legend | grep -q tester && ok "initconvertd $1: logind answers" || bad "initconvertd $1: loginctl"
}
restarted "restarted" -r
restarted "killed" -k
# The sockets and FIFOs of the socket units have the policy's label, not the directory's.
n=0 x= fifos=0
for p in $(sed -nE 's/^Listen(Stream|Datagram|SequentialPacket|FIFO)=(\/[^ %]*)$/\2/p' /usr/lib/systemd/system/*.socket | sort -u); do
    if [ -S "$p" ]; then k=socket; elif [ -p "$p" ]; then k=pipe fifos=$((fifos + 1)); else continue; fi
    l=$(stat -c %C "$p" | cut -d: -f3)
    [ "$l" = "$(stat -c %C "${p%/*}" | cut -d: -f3)" ] || n=$((n + 1))
    [ "$l" = "$(matchpathcon -n -m $k "$p" | cut -d: -f3)" ] || x="$x $p=$l"
done
systemctl -q is-active dm-event.socket && [ "$fifos" -lt 1 ] && x=" no FIFO of dm-event.socket"
[ -z "$x" ] && [ "$n" -ge 1 ] && ok "the sockets have their labels ($n not their directory's, $fifos FIFOs)" || bad "sockets' labels ($n not their directory's):$x"
# A socket in its user's directories; then the user swaps one for a symlink.
d=/run/vmtest-nest o=/run/vmtest-other
nest() { stat -c '%F %U %a' "$d/pipes/s" 2>&1; }
until_ok '[ -S "$d/pipes/s" ]' 10
[ "$(nest)" = "socket tester 600" ] && ok "a socket below its user's directories" || bad "$d/pipes/s: $(nest)"
install -d -m 0755 "$o"
python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$o/s"
i=$(stat -c '%i %U %a %C' "$o/s")
as sh -c "mv $d/pipes $d/kept && ln -s $o $d/pipes"
systemctl stop vmtest-nest.socket vmtest-nest.service
[ "$(stat -c '%i %U %a %C' "$o/s" 2>&1)" = "$i" ] && ok "a stop removes no socket behind a user's symlink" || bad "$o/s after the stop: $(stat -c '%i %U %a %C' "$o/s" 2>&1), was $i"
timeout 60 systemctl start vmtest-nest.socket vmtest-nest.service >/dev/null 2>&1
sleep 1
x=$(systemctl is-active vmtest-nest.service)
[ "$x" != active ] && [ "$(stat -c '%i %U %a %C' "$o/s" 2>&1)" = "$i" ] && logs | grep -q "vmtest-nest.*symlink" \
    && ok "nor does a start bind there" || bad "start behind a user's symlink: $x, $(stat -c '%i %U %a %C' "$o/s" 2>&1), was $i, $(logs | grep vmtest-nest | tail -3 | tr '\n' ' ')"
as sh -c "rm $d/pipes && mv $d/kept $d/pipes"
rm -r "$o"
systemctl reset-failed vmtest-nest.service 2>/dev/null
timeout 60 systemctl start vmtest-nest.service
[ "$(systemctl is-active vmtest-nest.service) $(nest)" = "active socket tester 600" ] && ok "with its directory back it starts" || bad "vmtest-nest.service: $(systemctl is-active vmtest-nest.service), $(nest)"
# StateDirectory=NAME:LINK of a Fedora unit, whose NSS module reads LINK.
if [ -e /usr/lib/systemd/system/malcontent-webd.service ]; then
    timeout 60 systemctl start malcontent-webd.service
    x="$(systemctl show -P ExecMainStartTimestampMonotonic malcontent-webd.service) $(stat -c '%N %U %C' /var/lib/malcontent-nss 2>&1)"
    echo "$x" | grep -q "^[1-9][0-9]* '/var/lib/malcontent-nss' -> 'malcontent-webd' root .*:var_lib_t:" \
        && ok "malcontent-webd.service starts with its StateDirectory= link" || bad "malcontent-webd.service: $x $(logs | grep malcontent-webd | tail -3 | tr '\n' ' ')"
    systemctl stop malcontent-webd.service
else
    bad "no malcontent-webd.service to check StateDirectory=NAME:LINK with"
fi
ip link add vmtest0 type dummy
until_ok '[ -s /run/vmtest-dev ]' 20 && ok "a new device starts the unit it wants" || bad "vmtest-dev.service didn't start: $(logs | grep -E 'vmtest|initconvert-devices' | tail -3 | tr '\n' ' ')"
ip link del vmtest0
runs_as initconvert-fds uinitconverter-fdstore
if ! grep -q '^[[:space:]]*JOURNAL=yes' /etc/uinitconverter/uinitconverter.conf; then
    runs_as initconvert-jou uinitconverter-relay
    relayed() { # LABEL: both of journald's sockets reach syslog
        local tag="vmrelay-$$-$RANDOM"
        printf 'SYSLOG_IDENTIFIER=%s\nMESSAGE=native\n' "$tag" | logger --journald
        echo stream | systemd-cat -t "$tag"
        until_ok '[ "$(grep -cE "$tag.*(native|stream)" /var/log/messages)" = 2 ]' 10 && ok "journald's sockets reach syslog ($1)" || bad "journald's sockets ($1): $(grep "$tag" /var/log/messages | tr '\n' ' ')"
    }
    relayed "as the boot started it"
    # The fd store keeps its sockets meanwhile.
    s6-svc -wR -T 10000 -r /run/service/journal-relay && ok "journal-relay restarts" || bad "journal-relay doesn't restart"
    relayed "after a restart"
    # The bus launcher logs a failed activation before it answers, on the
    # connection it made at boot: with a dead socket the answer never comes.
    homed() { # BUS-PIDS LABEL: 20 activations of a unit that can't start here
        local i x t0 bus
        bus=$(pgrep -u dbus -x 'dbus-broker|dbus-daemon' | xargs)
        t0=$(date +%s%N)
        for i in $(seq 20); do
            x=$(busctl --system --timeout=5 call org.freedesktop.home1 /org/freedesktop/home1 org.freedesktop.home1.Manager ListHomes 2>&1)
            case $x in *"timed out"* | *"imeout"*) break ;; esac
        done
        t0=$((($(date +%s%N) - t0) / 1000000))
        [ "$i" = 20 ] && [ $t0 -lt 2000 ] && [ "$bus" = "$1" ] && ok "failing activations are answered $2 (20 in $t0 ms)" || bad "failing activations $2: $i in $t0 ms, bus PID $1 then $bus: $x"
    }
    bus=$(pgrep -u dbus -x 'dbus-broker|dbus-daemon' | xargs)
    homed "$bus" "after the relay's restart"
    s6-svc -k /run/service/journal-relay
    sleep 1
    s6-svwait -U -t 5000 /run/service/journal-relay && ok "a killed relay comes back" || bad "the relay is not back"
    relayed "after it was killed"
    homed "$bus" "after the relay was killed"
    # The reader that discards, in its place.
    mv /usr/libexec/uinitconverter/initconvert-journal-relay /usr/libexec/uinitconverter/relay.vmtest
    s6-svc -k /run/service/journal-relay
    sleep 1
    s6-svwait -U -t 5000 /run/service/journal-relay && ok "without the relay a reader is ready" || bad "no reader without the relay"
    runs_as initconvert uinitconverter-relay
    homed "$bus" "without the relay"
    mv /usr/libexec/uinitconverter/relay.vmtest /usr/libexec/uinitconverter/initconvert-journal-relay
    sleep 10 # three ends within 10 s, these on purpose too, keep the reader for a minute
    s6-svc -wR -T 10000 -r /run/service/journal-relay
    relayed "with the relay back"
    x=$(find /var/log/uinitconverter -mindepth 1 -path '*/*.service*' ! -user uinitconverter-log | head -3 | xargs)
    # An older version's logger, of a unit that hasn't started since, leaves root's.
    [ -z "$x" ] && ok "the services' logs are the loggers' user's" || echo "   not the loggers' user's: $x"
    [ "$(stat -c '%U:%G %a' /var/log/uinitconverter)" = "root:wheel 750" ] && ok "LOG_DIR stays closed to others" || bad "LOG_DIR: $(stat -c '%U:%G %a' /var/log/uinitconverter)"
    # More than s6-log keeps in one file. The directory is one that a logger filled as root.
    d=/var/log/uinitconverter/vmtest-log.service
    mkdir -p "$d" && echo old >"$d/current" && touch "$d/lock" "$d/state"
    systemd-run -q --wait --unit=vmtest-log sh -c 'yes "a line of a service" | head -c 1500000; echo last; sleep 1'
    until_ok 'grep -q last "$d/current"' 10 && [ "$(find "$d" -name "@*" | wc -l)" -ge 2 ] && grep -qx old "$d"/@* \
        && ok "a service's output is logged and rotated, in a directory that was root's" || bad "$d: $(stat -c '%U %s %n' "$d"/* | xargs)"
    rm -r "$d"
fi
# A descriptor that the policy lets the bus pass on, but init_t not receive:
# initconvertd's process for them is in a domain that may (uinitconverter.cil).
# Refused, it would be "the descriptor is missing", and a denial below.
x=$(as busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 \
    org.freedesktop.systemd1.Manager GetUnitByPIDFD h 3 3<>/dev/ptmx 2>&1)
case $x in
*"Not a pidfd"*) ok "initconvertd gets a user's descriptor of /dev/ptmx" ;;
*) bad "a user's descriptor of /dev/ptmx: $x" ;;
esac
# It asks the bus for the SELinux label of a caller, and refuses one without.
x=$(as busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 \
    org.freedesktop.systemd1.Manager GetUnit s "user@$u.service" 2>&1)
case $x in
'o "/org/freedesktop/systemd1/unit/'*) ok "initconvertd answers a user on the bus ($(getenforce))" ;;
*) bad "a user's call over the bus: $x" ;;
esac
# Known and not ours: syslog-ng's execmem, denied on the stock systemd boot
# as well (Fedora 45's policy and syslog-ng 4.12).
known='comm="syslog-ng-main".*execmem|execmem.*comm="syslog-ng-main"'
avc() { ausearch -m avc -ts boot --input-logs </dev/null 2>/dev/null | grep denied; }
k=$(avc | grep -cE "$known")
[ "$k" = 0 ] || echo "   ($k known denial(s) not counted: syslog-ng's execmem, as on the stock boot)"
n=$(avc | grep -vcE "$known")
[ "$n" = 0 ] && ok "no AVC denials" || bad "$n AVC denials"
avc | grep -vE "$known" | sed -E 's/.*avc: +//' | sort | uniq -c | sort -rn | head -15 | cut -c1-200 | sed 's/^/   /'
# A crash's core dump, by the coredump service. After the denials: over its
# socket systemd-coredump asks for the process's limits, which the policy denies
# for most domains (the stock boot uses a pipe).
(ulimit -c unlimited; sh -c 'kill -SEGV $$') 2>/dev/null || :
until_ok 'ls /var/lib/systemd/coredump/core.sh.* >/dev/null 2>&1' 15 && ok "a crash's core dump is stored" || bad "no core dump of a crash"
rm -f /var/lib/systemd/coredump/core.sh.*
echo "-- the runner's lines for user@:"
logs | grep -E "(^|uinitconverter\[|: )user@[0-9]+\.service[]:]" | cut -c1-160 | tail -10 | sed 's/^/   /'
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/upgrade.sh" <<'EOS'
#!/bin/bash
# As root in the VM, on the old release's s6 boot (mode upgrade). $1...: the
# new core RPMs' file names in ~tester/in. The README's update: dnf upgrade,
# init.
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
# This boot's log, nothing older: the journal with JOURNAL=yes, and s6's
# catch-all logger (initconvertd, the early steps; in /run).
logs() { journalctl -b --no-pager -o cat 2>/dev/null; cat /run/uncaught-logs/current 2>/dev/null; }
u=$(id -u tester)
cd ~tester/in
ov=$(rpm -q --qf '%{VERSION}' uinitconverter)
echo "== $ov's s6 boot"
c=$(cat /proc/1/comm)
[ "$c" = s6-svscan ] && ok "PID 1 is s6-svscan" || bad "PID 1 is $c"
main=$(systemctl show -p MainPID --value "user@$u.service")
echo "   user@$u.service: $(systemctl is-active "user@$u.service"), PID $main: $(tr '\0' ' ' <"/proc/$main/cmdline" 2>/dev/null)"
if [ "${ov%.*}" = 0.4 ]; then
    rpm -q uinitconverter-devices >/dev/null && bad "$ov has uinitconverter-devices" || ok "$ov has no uinitconverter-devices"
else
    rpm -q uinitconverter-devices >/dev/null && ok "$ov has uinitconverter-devices" || bad "$ov has no uinitconverter-devices"
fi
# The config and the sysinit bundle before the update: it keeps both.
conf0=$(grep -E '^(JOURNAL|RESOLVED)=' /etc/uinitconverter/uinitconverter.conf | sort)
sysinit=/etc/uinitconverter/s6/uinitconverter-sysinit/contents.d
in0=" $(ls "$sysinit" 2>/dev/null | tr '\n' ' ')"
# The daemon's state: its process, s6's view, its bus name, the live
# database (all with time limits: a daemon off the bus hangs systemctl).
daemon() {
    echo "   initconvertd: $(pgrep -x initconvertd | tr '\n' ' ')/ $(s6-svstat /run/service/uinitconverterd 2>&1)"
    echo "   bus name: $(timeout 10 busctl status org.freedesktop.systemd1 2>&1 | sed -n 's/^PID=//p;s/^Failed.*/&/p' | head -1)"
    echo "   live database: $(readlink -f /run/s6-rc/compiled); holder: $([ -e /run/s6-rc/servicedirs/uinitconverter-units ] && echo yes || echo no)"
}
echo "-- before dnf:"
daemon
# A daemon off the bus takes SSH with it (logins wait on it): what runs then
# goes to the serial console (DIR/s6boot-upgrade-serial.log).
setsid sh -c 'for t in 20 60; do sleep 20; {
    echo "=== upgrade watch ${t}s"
    ps -eo pid,ppid,stat,etime,args | grep -E "initconvert|s6-rc|s6-svc|dnf|systemctl" | grep -v grep | cut -c1-240
    for d in /run/service/*/; do n=$(basename "$d"); s=$(s6-svstat "$d" 2>/dev/null); case $s in *"want down"*|down*) echo "$n: $s" ;; esac; done
    echo "=== end"; } >/dev/ttyS0 2>&1; done' </dev/null >/dev/null 2>&1 &
gone0=$(rpm -qa --qf '%{NAME}\n' uinitconverter-notify uinitconverter-linkwatch)
t0=$(date +%s)
echo "== dnf upgrade to the new RPMs"
timeout 900 dnf -y -q upgrade --nogpgcheck "$@" 2>&1 | tail -20 | sed 's/^/   /'
echo "   dnf took $(($(date +%s) - t0)) s"
rpm -qa 'uinitconverter*' | sort | sed 's/^/   /'
rpm -q uinitconverter-devices >/dev/null && ok "uinitconverter-devices is installed" || bad "no uinitconverter-devices"
for p in $gone0; do
    rpm -q "$p" >/dev/null && bad "$p is still installed" || ok "$p is gone (Obsoletes)"
done
c=$(grep -E '^(JOURNAL|RESOLVED)=' /etc/uinitconverter/uinitconverter.conf | sort)
[ "$c" = "$conf0" ] && ok "the update kept JOURNAL= and RESOLVED= ($(echo $c))" || bad "JOURNAL=/RESOLVED= were '$(echo $conf0)', now '$(echo $c)'"
echo "-- right after dnf, before init:"
daemon
# The daemon must have stayed up and on the bus through any reload.
o=$(timeout 10 busctl status org.freedesktop.systemd1 2>/dev/null | sed -n 's/^PID=//p')
[ -n "$o" ] && [ "$o" = "$(pgrep -x initconvertd)" ] && ok "initconvertd stayed on the bus" || bad "initconvertd off the bus: $(s6-svstat /run/service/uinitconverterd 2>&1)"
for m in syslog journal-relay; do
    case $in0 in *" $m "*) continue ;; esac
    [ -e "$sysinit/$m" ] && bad "the update put $m back into uinitconverter-sysinit" || ok "$m isn't back in uinitconverter-sysinit"
done
echo "   is-system-running: $(timeout 30 systemctl is-system-running 2>&1)"
echo "-- initconvertd's lines since dnf:"
timeout 30 journalctl -b --no-pager -o short-monotonic --since "@$t0" 2>/dev/null | grep -E "initconvert|s6-rc" | tail -40 | cut -c1-220 | sed 's/^/   /'
# UPGRADE_HOOK (a script copied in as in/upgrade-hook.sh): run here, in the
# state between the update and `initconvert init`: the old daemon and
# database still run, the new tools are on disk.
if [ -e /home/tester/in/upgrade-hook.sh ]; then
    echo "== upgrade hook"
    bash /home/tester/in/upgrade-hook.sh 2>&1 | sed 's/^/   /'
fi
echo "== initconvert init --yes"
p0=$(pgrep -x initconvertd)
timeout 600 initconvert init --yes 2>&1 | tail -15 | sed 's/^/   /'
echo "   init: exit ${PIPESTATUS[0]}"
daemon
# The old program doesn't run on, without its fixes, until the reboot.
x=$(pgrep -x initconvertd)
[ -n "$x" ] && [ "$x" != "$p0" ] && [ "$(readlink "/proc/$x/exe")" = /usr/libexec/uinitconverter/initconvertd ] \
    && ok "init has started the new initconvertd" || bad "initconvertd: PID $p0, then ${x:-none}, $(readlink "/proc/$x/exe")"
s=$(timeout 30 systemctl is-system-running 2>&1)
case $s in running | degraded) ok "is-system-running: $s" ;; *) bad "is-system-running: $s" ;; esac
echo "   holder in the live database: $([ -e /run/s6-rc/servicedirs/uinitconverter-units ] && echo yes || echo no)"
# Nothing in the update may close the logins.
[ ! -e /run/nologin ] && ok "logins stay open after the update" || bad "/run/nologin after the update: $(cat /run/nologin)"
s=$(systemctl is-active sshd.service)
[ "$s" = active ] && ok "sshd.service is active" || bad "sshd.service: $s"
s=$(systemctl show -p NeedDaemonReload --value sshd.service)
[ "$s" = no ] && ok "NeedDaemonReload=no" || bad "NeedDaemonReload=$s"
s=$(systemctl is-active "user@$u.service")
[ "$s" = active ] && ok "user@$u.service stays active until the reboot" || bad "user@$u.service: $s"
echo "-- failed system units:"
systemctl --failed --no-legend --no-pager 2>&1 | sed 's/^/   /'
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/rollback.sh" <<'EOS'
#!/bin/bash
# As root in the VM, on the s6 boot (mode rollback). $1: step.
#   new:      enable rbtest.service, daemon-reload (a second database), and
#             boot uinitconverter.db=previous next
#   previous: on that boot: the first database, its units and its index
#   current:  after a boot without it: the second database again
#   essential: a down service put into the bundle dbus depends on, then a
#             reload: installing it live would restart dbus and initconvertd,
#             so it is installed for the next boot only; both keep running.
#             The reload without it applies live again, unless the live
#             database was already older (an update without a reboot)
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
# This boot's log, nothing older: the journal with JOURNAL=yes, and s6's
# catch-all logger (initconvertd, the early steps; in /run).
logs() { journalctl -b --no-pager -o cat 2>/dev/null; cat /run/uncaught-logs/current 2>/dev/null; }
H=/run/s6-rc/servicedirs/uinitconverter-units/data
live() { readlink -f /run/s6-rc/compiled; }
in_index() { grep -q rbtest "$H/index" 2>/dev/null; }
case $1 in
new)
    echo "== a second database: rbtest.service enabled"
    l0=$(live)
    in_index && bad "rbtest is in the first database" || ok "rbtest isn't in the first database"
    printf '[Unit]\nDescription=rollback test\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n' >/etc/systemd/system/rbtest.service
    # One reload, one new database: `systemctl enable` reloads by itself.
    systemctl enable --no-reload rbtest.service 2>&1 | sed 's/^/   /'
    systemctl daemon-reload
    l1=$(live)
    [ "$l1" != "$l0" ] && ok "daemon-reload installed another database ($l0 -> $l1)" || bad "the live database is still $l0"
    in_index && ok "rbtest is in the new database's index" || bad "rbtest isn't in the new index"
    systemctl start rbtest.service
    s=$(systemctl is-active rbtest.service)
    [ "$s" = active ] && ok "rbtest.service is active" || bad "rbtest.service: $s"
    p=$(readlink -f /var/lib/uinitconverter/compiled.previous)
    [ "$p" = "$l0" ] && ok "compiled.previous is the first database" || bad "compiled.previous: $p, the first: $l0"
    echo "$l0" >/root/rb-first; echo "$l1" >/root/rb-second
    grubby --update-kernel=DEFAULT --args=uinitconverter.db=previous
    ;;
previous)
    echo "== the rollback boot"
    grep -qw uinitconverter.db=previous /proc/cmdline && ok "booted with uinitconverter.db=previous" || bad "cmdline: $(cat /proc/cmdline)"
    l=$(live)
    [ "$l" = "$(cat /root/rb-first)" ] && ok "the live database is the first one" || bad "the live database: $l, the first: $(cat /root/rb-first)"
    [ -e "$H/index" ] && ok "it has the holder" || bad "no holder"
    in_index && bad "rbtest is in the live index" || ok "rbtest isn't in the live index"
    s6-rc -a list | grep -q rbtest && bad "s6-rc has rbtest up" || ok "s6-rc has no rbtest"
    s=$(systemctl is-active rbtest.service)
    [ "$s" = inactive ] && ok "rbtest.service is inactive (not in this database)" || bad "rbtest.service: $s"
    s=$(systemctl show -p NeedDaemonReload --value sshd.service)
    [ "$s" = no ] && ok "sshd.service: NeedDaemonReload=no" || bad "sshd.service: NeedDaemonReload=$s"
    grubby --update-kernel=DEFAULT --remove-args=uinitconverter.db=previous
    ;;
current)
    echo "== a boot without uinitconverter.db=previous"
    grep -qw uinitconverter.db=previous /proc/cmdline && bad "still booted with uinitconverter.db=previous" || ok "booted without uinitconverter.db=previous"
    l=$(live)
    [ "$l" = "$(cat /root/rb-second)" ] && ok "the live database is the second one" || bad "the live database: $l, the second: $(cat /root/rb-second)"
    in_index && ok "rbtest is in the live index" || bad "rbtest isn't in the live index"
    s=$(systemctl is-active rbtest.service)
    [ "$s" = active ] && ok "rbtest.service is active (enabled in this database)" || bad "rbtest.service: $s"
    ;;
essential)
    echo "== a reload that would restart the essential services"
    # A new s6 service (beside the package's, always in EXTRA_SOURCE) put
    # into the bundle: dbus and initconvertd would gain a dependency on a
    # service that wasn't up.
    m=/etc/uinitconverter/s6/uinitconverter-sysinit/contents.d/vmtest-down
    v=/etc/uinitconverter/s6/vmtest-down
    mkdir -p "$v"
    echo oneshot >"$v/type"
    echo true >"$v/up"
    d0=$(pgrep -x initconvertd); b0=$(s6-svstat -p /run/service/dbus); l0=$(live)
    # After an update without a reboot (mode upgrade) the live database is
    # older than the boot one, and installing the new one live would restart
    # running services: every reload until the reboot is held back.
    current=no; [ "$l0" = "$(readlink -f /var/lib/uinitconverter/compiled)" ] && current=yes
    touch "$m"
    timeout 180 systemctl daemon-reload; r=$?
    rm -f "$m"; rm -rf "$v"
    [ "$r" = 0 ] && ok "daemon-reload returned" || {
        bad "daemon-reload: exit $r"
        # Who holds s6-rc's lock, if that was it.
        echo "   s6-rc and gen processes:"
        ps -eo pid,ppid,etimes,args | grep -E '[s]6-rc|[i]nitconvert-gen|[s]6-svlisten|[s]6-ftrig' | sed 's/^/     /' | cut -c1-200
    }
    [ "$(pgrep -x initconvertd)" = "$d0" ] && ok "initconvertd kept running (PID $d0)" || bad "initconvertd: $d0 -> $(pgrep -x initconvertd)"
    [ "$(s6-svstat -p /run/service/dbus)" = "$b0" ] && ok "dbus kept running" || bad "dbus: $b0 -> $(s6-svstat -p /run/service/dbus)"
    o=$(timeout 10 busctl status org.freedesktop.systemd1 2>/dev/null | sed -n 's/^PID=//p')
    [ "$o" = "$d0" ] && ok "initconvertd is on the bus" || bad "org.freedesktop.systemd1: ${o:-no owner}"
    [ "$(live)" = "$l0" ] && ok "the live database stayed" || bad "the live database changed: $(live)"
    b=$(readlink -f /var/lib/uinitconverter/compiled)
    [ "$b" != "$l0" ] && ok "the next boot's database is the new one" || bad "the boot database is still the live one"
    # The daemon's line reaches s6's catch-all logger a moment later.
    t=0
    until logs | grep "not applied to the running system" >/dev/null || [ $t -ge 10 ]; do sleep 1; t=$((t + 1)); done
    logs | grep "not applied to the running system" >/dev/null \
        && ok "the daemon says why" || {
        bad "no 'not applied to the running system' line"
        for f in /run/uncaught-logs/current /var/log/messages; do echo "   $f: $(grep -c "not applied" "$f" 2>&1)"; done
        echo "   journal: $(journalctl -b --no-pager -o cat 2>&1 | grep -c "not applied")"
    }
    # The supervised services that are up, with their PIDs, and each
    # service's supervisor (s6-supervise NAME): a reload that applies live
    # must not stop any of them. What the update stopped is s6-rc's own
    # record, which gen logs ("stopped by the update: ..."); a supervisor
    # with another PID afterwards was ended in the update. A service that
    # changed otherwise exited by itself: on-demand D-Bus services exit when
    # idle (localed, malcontent-timerd) and come back through the bus or
    # their supervisor with another PID (hostnamed), crash or no crash
    # (work_history part 265).
    ups() { for d in /run/service/*/; do p=$(s6-svstat -o up,pid "$d" 2>/dev/null) && case $p in true\ *) echo "$(basename "$d") ${p#true }" ;; esac; done | sort; }
    sups() { ps -C s6-supervise -o pid=,args= | awk '{print $3, $1}' | sort; }
    u0=$(ups); s0=$(sups)
    echo "   up before the reload: $(echo "$u0" | grep -E 'hostnamed|localed|timerd' | tr '\n' ' ')"
    n0=$(wc -l </run/uncaught-logs/current); t0=$(date +%s)
    timeout 180 systemctl daemon-reload && ok "a reload without it" || bad "the reload without it failed"
    u1=$(ups); s1=$(sups)
    changed=$(join <(echo "$u0") <(echo "$u1") | awk '$2 != $3 {printf "%s ", $1}')
    gone=$(join -v1 <(echo "$u0") <(echo "$u1") | cut -d' ' -f1 | tr '\n' ' ')
    since=$({ tail -n +"$((n0 + 1))" /run/uncaught-logs/current; journalctl --since "@$t0" --no-pager -o cat 2>/dev/null; })
    # Whether s6-rc-update's linking failed in this reload (known issue 2:
    # s6-ftrigrd's crash, upstream; gen relinks and retries).
    echo "   in this reload: linking failed $(grep -c 'manage new service directories' <<<"$since") times, s6-ftrigrd died $(grep -c 's6-ftrigrd.*abnormally' <<<"$since") times"
    stopped=$(sed -n 's/.*stopped by the update: //p' <<<"$since" | tr ' ' '\n' | grep . | sort -u)
    resup=$(join <(echo "$s0") <(echo "$s1") | awk '$2 != $3 {print $1}')
    hit=$(cut -d' ' -f1 <<<"$u0" | grep -Fxf <(printf '%s\n' $stopped $resup) | tr '\n' ' ')
    if [ "$current" = yes ]; then
        [ "$(live)" = "$(readlink -f /var/lib/uinitconverter/compiled)" ] && ok "applied live again" || bad "live $(live), boot $(readlink -f /var/lib/uinitconverter/compiled)"
        echo "   stopped by the update: ${hit:-none}; changed by themselves: ${changed:-none}; down since: ${gone:-none}"
    else
        # The live database was older (an update without a reboot): each
        # reload is held back if installing it live would restart a running
        # service, and applies live if it restarts none.
        echo "   the reloads' results on this boot:"
        logs | grep -E "not applied to the running system|stopped by the update" | cut -c1-240 | sed 's/^/     /'
        if [ "$(live)" = "$l0" ]; then
            ok "still held back until the reboot (the live database was older)"
        else
            for n in $gone $changed; do
                echo "   changed by the reload's time: $n ($(s6-svstat "/run/service/$n" 2>&1))"
            done
            if [ -n "$hit" ]; then
                echo "   the catch-all log since the reload, without s6-supervise's chdir lines:"
                tail -n +"$((n0 + 1))" /run/uncaught-logs/current | grep -v 'unable to chdir' | cut -c1-300 | sed 's/^/     /' | head -60
            fi
            [ -z "$hit" ] && ok "applied live, stopping no running service" || bad "applied live and stopped: $hit"
        fi
    fi
    s=$(timeout 30 systemctl is-system-running 2>&1)
    case $s in running | degraded) ok "is-system-running: $s" ;; *) bad "is-system-running: $s" ;; esac
    ;;
esac
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/update.sh" <<'EOS'
#!/bin/bash
# As root in the VM, on the s6 boot (mode update). $1: step.
#   packages: Fedora's tuned, tuned-ppd and cups upgraded to the newest
#             version, then reinstalled (a transaction even when they were the
#             newest). Their scriptlets mark the units, and at the end
#             systemd's file trigger runs `systemctl enqueue-marked`:
#             tuned-ppd must restart after tuned (work_history part 269), and
#             a marked cups.socket is its service's (part 270)
#   kernel:   a newer kernel, if there is one: the kernel-install plugin
#             (kinstall.rs) makes its s6 entry the default, with an s6
#             initramfs. /root/new-kernel names it for the next step
#   booted:   after the reboot: that kernel runs
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
until_ok() { local t=0; until eval "$1"; do t=$((t + 1)); [ $t -ge "$2" ] && return 1; sleep 1; done; }
# The whole boot's catch-all log, its rotated files first.
caught() { cat /run/uncaught-logs/@* /run/uncaught-logs/current 2>/dev/null; }
denials() { ausearch -m avc -ts boot --input-logs </dev/null 2>/dev/null | grep denied; }
# Logger pipes s6rc-fdholder should hold and doesn't: a service that needs
# one can't start. s6-rc-update makes a new service's pipes last, so a crash
# of s6-ftrigrd in it leaves them out, and gen makes them (repair_pipes).
# s6-fdholder-list doubles a backslash.
missing_pipes() {
    comm -23 <(sed 's/\\/\\\\/g; s/^/pipe:s6rc-r-/' /run/s6-rc/servicedirs/s6rc-fdholder/data/autofilled | sort) \
        <(s6-fdholder-list /run/service/s6rc-fdholder/s | sort)
}
failed_units() { systemctl --failed --no-legend --no-pager --plain 2>/dev/null | awk '{print $1}' | sort; }
pid_of() { systemctl show -p MainPID --value "$1"; }
# transaction LABEL DNF-ARGUMENTS...: its output in $out, and what must hold
# after any package transaction.
out=/root/vmtest-dnf.log
transaction() {
    local label=$1 n0 a0 f0 r t0 x since new=vmtest-new-$1.service
    shift
    # A service that is new in the transaction's first reload, as a newly
    # installed package's: its start hung when s6-ftrigrd had crashed in
    # that reload (work_history part 280).
    printf '[Service]\nExecStart=/bin/sh -c "echo new and running; exec sleep infinity"\n' >"/etc/systemd/system/$new"
    echo "== $label: dnf $*"
    n0=$(caught | wc -l) a0=$(denials | wc -l) f0=$(failed_units) t0=$(date +%s)
    # The base image's metadata cache can be stale: refreshed and once more.
    timeout 1500 dnf -y "$@" >"$out" 2>&1; r=$?
    [ $r = 0 ] || { dnf -q clean metadata; timeout 1500 dnf -y --refresh "$@" >"$out" 2>&1; r=$?; }
    echo "   dnf took $(($(date +%s) - t0)) s"
    [ $r = 0 ] && ok "$label: dnf succeeded" || { bad "$label: dnf exit $r"; tail -20 "$out" | sed 's/^/   /'; }
    x=$(grep -E 'Job for .* failed|[Ss]criptlet failed|Failed to (restart|start|reload|enqueue)' "$out" | sort -u)
    [ -z "$x" ] && ok "$label: no failed job or scriptlet" || bad "$label: $(echo "$x" | head -5 | tr '\n' ' ')"
    sleep 5
    since=$(caught | tail -n +"$((n0 + 1))")
    x=$(grep -E 'marked .* cannot be managed|not applied to the running system|initconvert-gen: |stopped by the update' <<<"$since" | sort -u)
    [ -z "$x" ] && ok "$label: the reloads applied live, every marked unit was managed" || bad "$label: $(echo "$x" | head -5 | cut -c1-300 | tr '\n' ' ')"
    x=$(missing_pipes | tr '\n' ' ')
    [ -z "$x" ] && ok "$label: every logger's pipe is there" || bad "$label: s6rc-fdholder lacks: $x"
    timeout 30 systemctl start "$new"; r=$?
    [ $r = 0 ] && until_ok 'grep -q "new and running" "/var/log/uinitconverter/'"$new"'/current"' 10 \
        && ok "$label: a service new in it starts and logs" || bad "$label: $new: start exit $r, $(systemctl is-active "$new")"
    # What makes s6-ftrigrd crash in a reload (work_history part 311).
    x=$(grep -c 'unable to chdir\|supervisors still run\|off s6-svscan' <<<"$since")
    [ "$x" = 0 ] && ok "$label: s6-svscan started no supervisor again in a reload" || { bad "$label: $x lines of supervisors started again"; grep 'unable to chdir\|supervisors still run\|off s6-svscan' <<<"$since" | head -5 | cut -c1-200 | sed 's/^/   /'; }
    # Known issue 2, upstream: gen retries. Shown, not counted.
    echo "   reloads: $(grep -c 'initconvertd: reloaded' <<<"$since"), s6-ftrigrd died $(grep -c 's6-ftrigrd.*abnormally' <<<"$since") times; gen made logger pipes $(grep -c 'made the logger pipes' <<<"$since") times"
    x=$(comm -13 <(echo "$f0") <(failed_units) | tr '\n' ' ')
    [ -z "$x" ] && ok "$label: no newly failed unit" || {
        bad "$label: failed now: $x"
        for u in $x; do
            systemctl show -p Id,ActiveState,SubState,Result,ExecMainCode,ExecMainStatus "$u" | paste -sd' ' | sed 's/^/   /'
            s6-svstat "/run/service/$u" 2>&1 | sed 's/^/   /'
            tail -n 5 "/var/log/uinitconverter/$u/current" 2>/dev/null | cut -c1-200 | sed 's/^/   /'
            grep -aF "$u" <<<"$since" | tail -n 8 | cut -c1-250 | sed 's/^/   caught: /'
        done
    }
    x=$(($(denials | wc -l) - a0))
    [ "$x" = 0 ] && ok "$label: no AVC denials" || { bad "$label: $x AVC denials"; denials | tail -n "$x" | sed -E 's/.*avc: +//' | sort | uniq -c | head -10 | cut -c1-220 | sed 's/^/   /'; }
}
pkgs=(tuned tuned-ppd cups)
# packages LABEL DNF-COMMAND: the transaction, and each service restarted by it.
packages() {
    local s p0=() i=0
    for s in "${pkgs[@]}"; do
        # Only a running service is restarted.
        systemctl start "$s.service"
        p0+=("$(pid_of "$s.service")")
    done
    transaction "$1" "$2" "${pkgs[@]}"
    rpm -q "${pkgs[@]}" | sed 's/^/   /'
    for s in "${pkgs[@]}"; do
        if until_ok '[ "$(systemctl is-active '"$s"'.service)" = active ]' 30 && [ "$(pid_of "$s.service")" != "${p0[i]}" ]; then
            ok "$1: $s.service was restarted and is active (PID ${p0[i]} -> $(pid_of "$s.service"))"
        else
            bad "$1: $s.service: $(systemctl is-active "$s.service"), PID ${p0[i]} -> $(pid_of "$s.service")"
        fi
        i=$((i + 1))
    done
}
newest_kernel() { rpm -q --qf '%{VERSION}-%{RELEASE}.%{ARCH}\n' kernel-core | sort -V | tail -1; }
case $1 in
packages)
    v0=$(rpm -q "${pkgs[@]}")
    packages upgrade upgrade
    [ "$v0" != "$(rpm -q "${pkgs[@]}")" ] || echo "   nothing newer: the reinstall below is the test"
    packages reinstall reinstall
    # sssd without a configuration: skipped, its responders off. All of them
    # are marked, and none may be started (work_history part 311).
    if [ -e /etc/sssd/sssd.conf ] || ! rpm -q --quiet sssd-common; then
        echo "SKIP sssd (configured or not installed)"
    else
        transaction sssd reinstall sssd-common
        x=$(systemctl is-active sssd.service sssd-{nss,pam,autofs}.service | sort -u | tr '\n' ' ')
        [ "$x" = "inactive " ] && ok "sssd: the services that were off stay off" || bad "sssd: started by the update: $x"
    fi
    ;;
kernel)
    rm -f /root/new-kernel
    k0=$(newest_kernel)
    transaction kernel upgrade 'kernel*'
    k=$(newest_kernel)
    if [ "$k" = "$k0" ]; then
        echo "SKIP kernel update (the base image has the newest, $k0)"
    else
        echo "$k" >/root/new-kernel
        echo "   $k0 -> $k"
        # Before the reboot: what GRUB will boot.
        t="Fedora (s6 + uinitconverter) $k"
        d=$(grubby --info=DEFAULT 2>/dev/null | sed -n 's/^title="\(.*\)"/\1/p')
        [ "$d" = "$t" ] && ok "the default entry is the new kernel's s6 entry ($d)" || bad "the default entry: ${d:-none}, not $t"
        all=$(grubby --info=ALL 2>/dev/null | sed -n 's/^title="\(.*\)"/\1/p')
        grep -F "$k" <<<"$all" | grep -qvF 's6 + uinitconverter' && ok "the new kernel has its systemd entry too" || bad "no systemd entry for $k: $(tr '\n' ';' <<<"$all")"
        grep -qxF "Fedora (s6 + uinitconverter) $k0" <<<"$all" && ok "the old kernel keeps its s6 entry" || bad "no s6 entry for $k0: $(tr '\n' ';' <<<"$all")"
        if [ -e /etc/uinitconverter/boot-only-s6 ]; then
            [ -s "/boot/initramfs-$k-s6.img" ] && ok "the new kernel has an s6 initramfs" || bad "no /boot/initramfs-$k-s6.img"
        fi
    fi
    ;;
booted)
    if [ -e /root/new-kernel ]; then
        k=$(cat /root/new-kernel)
        [ "$(uname -r)" = "$k" ] && ok "the new kernel booted ($k)" || bad "booted $(uname -r), not $k"
    fi
    ;;
esac
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/suspend.sh" <<'EOS'
#!/bin/bash
# As root in the VM: a suspend through logind and systemd-sleep. The kernel
# freezes the processes and resumes after 5 s by itself (pm_test).
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
u=systemd-suspend.service
echo "== a suspend (pm_test)"
if ! echo freezer >/sys/power/pm_test; then
    echo "SKIP no /sys/power/pm_test"
    exit 0
fi
timeout 30 systemctl suspend && ok "systemctl suspend" || bad "systemctl suspend: exit $?"
t=0 e=0
until e=$(systemctl show -P ExecMainExitTimestamp $u) && [ -n "$e" ]; do
    t=$((t + 1)); [ $t -lt 40 ] || break; sleep 1
done
echo none >/sys/power/pm_test
sleep 1
x=$(systemctl show -p ActiveState,Result,ExecMainStatus $u | paste -sd' ')
[ "$x" = "ActiveState=inactive Result=success ExecMainStatus=0" ] && [ -n "$e" ] \
    && ok "$u ended without an error" || { bad "$u: $x, ended: ${e:-no}"; grep -h systemd-sleep /run/uncaught-logs/current | tail -5; }
x=$(systemctl --failed --no-legend --plain | awk '{print $1}' | grep -v '^mcelog.service$' | tr '\n' ' ')
[ -z "$x" ] && ok "no failed unit after it" || bad "failed: $x"
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/shutdown.sh" <<'EOS'
#!/bin/bash
# As root in the VM, after a reboot from the s6 boot: TESTING.md's "Previous
# shutdown" row on the logs rc.shutdown.final kept. $1: when the reboot was
# asked for (the VM's clock, seconds).
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
echo "== the previous shutdown's logs"
con=/var/log/uinitconverter/last-shutdown-console.log
ker=/var/log/uinitconverter/last-shutdown-kernel.log
for f in "$con" "$ker"; do
    m=$(stat -c %Y "$f" 2>/dev/null || echo 0)
    if [ ! -s "$f" ]; then
        bad "$f is missing or empty"
    elif [ "$m" -lt "$1" ]; then
        bad "$f is from $(date -d "@$m"), before this reboot"
    else
        ok "$(basename "$f") is from this reboot ($(wc -l <"$f") lines)"
    fi
    x=$(grep -i denied "$f" 2>/dev/null)
    [ -z "$x" ] && ok "no denials in $(basename "$f")" || bad "denials in $(basename "$f"): $(echo "$x" | head -3 | cut -c1-240 | tr '\n' ' ')"
done
# The files are written last, once every process is gone.
s=$(($(stat -c %Y "$ker" 2>/dev/null || echo 0) - $1))
[ "$s" -ge 0 ] && [ "$s" -lt 25 ] && ok "the shutdown took $s s" || {
    bad "the shutdown took $s s (25 s or more is too long)"
    echo "   where the console log stood still:"
    awk '{ split($2, t, ":"); n = t[1] * 3600 + t[2] * 60 + t[3] }
        /^[0-9]+-/ { if (p && n - p >= 2) print "   " n - p " s:\n   " l "\n   " $0; p = n; l = $0 }' "$con" | cut -c1-260
}
grep -q 'uinitconverter: shutdown starts' "$ker" 2>/dev/null && ok "the kernel log begins at the shutdown" || bad "no 'shutdown starts' in $ker"
x=$(grep -hE 'unable to rename|Failed to activate service .* timed out|initconvertd: stopping .* took|still not down|instances failed|s6-rc change exited' "$con" "$ker" 2>/dev/null)
# A user manager may wait for the indexer (localsearch), which writes its
# database to a busy disk: under systemd too (work_history part 363).
y=$(grep -E 'stopping user@[0-9]+\.service took [1-4]\.' <<<"$x")
[ -z "$y" ] || { echo "   under 5 s, allowed: $y" | cut -c1-240; x=$(grep -vxF "$y" <<<"$x"); }
[ -z "$x" ] && ok "every service stopped in time" || bad "in the logs: $(echo "$x" | head -5 | cut -c1-240 | tr '\n' ' ')"
# Stopped beside the bus's users, the daemon left NetworkManager's last call
# to the bus's 25 s limit.
x=$(awk '/service uinitconverterd: stopping/ { d = 1 } /service NetworkManager.service successfully stopped/ { print d ? "after" : "before" }' "$con" 2>/dev/null)
[ "$x" = before ] && ok "NetworkManager was down before the daemon's stop" || bad "NetworkManager's stop ended '${x:-not at all}', want before the daemon's stop"
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

cat >"$S/stuck.sh" <<'EOS'
#!/bin/bash
# As root in the VM: starts that never end, and what a shutdown made of them.
# A start holds s6-rc's lock, so rc.shutdown's change waited 180 s for it and
# every service was then killed without a stop.
#   arm notify|boot|oneshot   get that start going (boot: the boot did)
#   check NAME ASKED          after the reboot asked for at ASKED
set -uo pipefail
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }
out=/var/lib/stuck.out
U=/etc/systemd/system
case $1 in
arm)
    echo "== a start that never ends: $2"
    if [ ! -e $U/stuck-victim.service ]; then
        # What the stuck ones need: stopped with its ExecStop=, after them.
        printf '[Service]\nExecStart=/bin/sleep infinity\nExecStop=/bin/sh -c "echo victim >>%s"\n' $out >$U/stuck-victim.service
        for k in notify boot oneshot; do
            t=notify; [ $k = oneshot ] && t=oneshot
            printf '[Unit]\nRequires=stuck-victim.service\nAfter=stuck-victim.service\n' >$U/stuck-$k.service
            # Off with the file: a reload would wait for the stuck boot.
            [ $k = boot ] && echo 'ConditionPathExists=/var/lib/stuck-boot' >>$U/stuck-$k.service
            printf '[Service]\nType=%s\nTimeoutStartSec=infinity\nExecStart=/bin/sleep infinity\nExecStopPost=/bin/sh -c "echo %s >>%s"\n[Install]\nWantedBy=multi-user.target\n' $t $k $out >>$U/stuck-$k.service
        done
        # Two more that the boot starts, for `systemctl stop` meanwhile.
        for t in notify oneshot; do
            printf '[Unit]\nConditionPathExists=/var/lib/stuck-boot\n[Service]\nType=%s\nTimeoutStartSec=infinity\nExecStart=/bin/sleep infinity\n[Install]\nWantedBy=multi-user.target\n' $t >$U/stuck-stop-$t.service
        done
        # Before the reload that first sees it: later the s6 set decides.
        systemctl enable --no-reload stuck-boot.service stuck-stop-notify.service stuck-stop-oneshot.service 2>&1 | sed 's/^/   /'
        systemctl daemon-reload
    fi
    rm -f $out
    if [ "$2" = boot ]; then
        rm -f /var/lib/stuck-boot
    else
        [ "$2" = notify ] && touch /var/lib/stuck-boot
        timeout 20 systemctl start --no-block "stuck-$2.service"
    fi
    # Also for the one that the boot's change is starting, without a job.
    starting() { [ "$(systemctl is-active "stuck-$1.service")" = activating ]; }
    t=0
    until starting "$2" && [ "$(systemctl is-active stuck-victim.service)" = active ] || [ $t -ge 30 ]; do t=$((t + 1)); sleep 1; done
    x=$(pgrep -a -x s6-rc)
    [ $t -lt 30 ] && [ -n "$x" ] && ok "stuck: $x" || bad "stuck-$2 is $(systemctl is-active "stuck-$2.service"), s6-rc: ${x:-none}"
    if [ "$2" = boot ]; then
        # Stopped while the boot's change waits for them: that start ends,
        # the change and its other starts go on.
        t0=$(date +%s)
        for k in notify:inactive oneshot:failed; do
            u=stuck-stop-${k%:*}.service
            a=$(systemctl is-active $u)
            timeout 30 systemctl stop $u
            r=$?
            x="$a $r $(systemctl is-active $u) $(systemctl show -p SubState --value $u)"
            [ "$x" = "activating 0 ${k#*:} $([ ${k#*:} = failed ] && echo failed || echo dead)" ] && ok "$u stopped during the boot's start: $x" || bad "$u stopped during the boot's start: $x"
        done
        [ $(($(date +%s) - t0)) -lt 15 ] && ok "both at once" || bad "the stops took $(($(date +%s) - t0)) s"
        sleep 2
        x="$(systemctl is-active stuck-stop-notify.service stuck-boot.service | tr '\n' ' ')"
        [ "$x" = "inactive activating " ] && [ -n "$(pgrep -x s6-rc)" ] && ok "it stays down, the boot's change goes on" || bad "after the stops: $x, s6-rc: $(pgrep -a -x s6-rc)"
        x=$(awk -v t="$t0" 'match($0, /audit\([0-9]+/) && /avc: +denied/ && substr($0, RSTART + 6, RLENGTH - 6) + 0 >= t' /var/log/audit/audit.log)
        [ -z "$x" ] && ok "no denials during the stops" || bad "denials: $(head -3 <<<"$x" | cut -c1-240 | tr '\n' ' ')"
    fi
    sync
    ;;
check)
    x=$(tr '\n' ' ' <$out 2>/dev/null)
    [ "$x" = "$2 victim " ] && ok "$2: ended, then what it needs was stopped" || bad "$2: stops ran: '$x', not '$2 victim '"
    n=$(grep -c 's6-rc: info: service .* successfully stopped' /var/log/uinitconverter/last-shutdown-console.log)
    [ "$n" -ge 100 ] && ok "$2: s6-rc stopped $n services" || bad "$2: s6-rc stopped only $n services"
    # shutdown.sh reads the logs from after auditd's stop; this is before it.
    x=$(awk -v t="$3" 'match($0, /audit\([0-9]+/) && /avc: +denied/ && substr($0, RSTART + 6, RLENGTH - 6) + 0 >= t && substr($0, RSTART + 6, RLENGTH - 6) + 0 < t + 30' /var/log/audit/audit.log)
    [ -z "$x" ] && ok "$2: no denials during the shutdown" || bad "$2: denials: $(head -3 <<<"$x" | cut -c1-240 | tr '\n' ' ')"
    ;;
esac
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
EOS

# ssh with a time limit: QEMU's port forward accepts the connection even
# when the guest's sshd isn't up (a boot stuck in stage 2), and ssh then
# waits for the greeting with no end (ConnectTimeout covers only the connect).
tssh() {
    local t=$1
    shift
    timeout "$t" "$VM" ssh "$D" "$@"
}
# Wait for SSH (not the session: the s6 boot's checks wait for that).
ssh_up() {
    local t=0
    until tssh 15 true 2>/dev/null; do
        t=$((t + 5)); [ $t -lt 300 ] || { echo "no SSH after 5 min (see $D/serial.log)" >&2; return 1; }; sleep 5
    done
}
# Sets ASKED, the VM's time just before it.
reboot_vm() {
    local b n t=0
    b=$(tssh 15 cat /proc/sys/kernel/random/boot_id)
    ASKED=$(tssh 15 date +%s)
    tssh 30 'sudo systemctl reboot' || true
    until n=$(tssh 15 cat /proc/sys/kernel/random/boot_id 2>/dev/null) && [ "$n" != "$b" ]; do
        t=$((t + 5)); [ $t -lt 300 ] || { echo "no new boot after 5 min (see $D/serial.log)" >&2; return 1; }; sleep 5
    done
}

"$VM" start "$D"
ssh_up
"$VM" copy "$D" "$S/setup.sh" "$S/check.sh" "$S/upgrade.sh" "$S/rollback.sh" "$S/update.sh" "$S/shutdown.sh" "$S/suspend.sh" "$S/stuck.sh"
if [ "$MODE" = upgrade ] && [ -n "${UPGRADE_HOOK:-}" ]; then
    cp "$UPGRADE_HOOK" "$S/upgrade-hook.sh"
    "$VM" copy "$D" "$S/upgrade-hook.sh"
fi
"$VM" copy "$D" "$S"/rpms/*
echo "== install and init (systemd boot)"
"$VM" ssh "$D" sudo bash in/setup.sh "$MODE" "$SELINUX" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG"
echo "== reboot into the s6 boot"
t0=$(date +%s)
reboot_vm
echo "   SSH up $(($(date +%s) - t0)) s after the reboot"
rc=0
if [ "$MODE" = upgrade ]; then
    "$VM" copy "$D" "$S"/new/*
    new=()
    for f in "$S"/new/*; do new+=("./$(basename "$f")"); done
    timeout 2400 "$VM" ssh "$D" sudo bash in/upgrade.sh "${new[@]}" || rc=$?
    # Still booted by the old release's rc.init.
    timeout 600 "$VM" ssh "$D" sudo bash in/rollback.sh essential || rc=$?
    echo "== reboot after the upgrade"
    reboot_vm || exit 1
fi
"$VM" ssh "$D" sudo bash in/check.sh "$MODE" "'first s6 boot'" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG" || rc=$?
"$VM" screenshot "$D" "$D/s6boot-$MODE.png" || true
if [ "$MODE" = upgrade ]; then
    "$VM" ssh "$D" "sudo test -e /run/s6-rc/servicedirs/uinitconverter-units" &&
        echo "PASS the live database has the holder" || { echo "FAIL no holder after the reboot"; rc=1; }
fi
if [ "$MODE" = rollback ]; then
    "$VM" ssh "$D" sudo bash in/rollback.sh new || rc=$?
    echo "== reboot with uinitconverter.db=previous"
    reboot_vm || exit 1
    "$VM" ssh "$D" sudo bash in/rollback.sh previous || rc=$?
    "$VM" ssh "$D" sudo bash in/check.sh "$MODE" "'rollback boot'" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG" || rc=$?
    echo "== reboot without it"
    reboot_vm || exit 1
    "$VM" ssh "$D" sudo bash in/rollback.sh current || rc=$?
    timeout 600 "$VM" ssh "$D" sudo bash in/rollback.sh essential || rc=$?
fi
if [ "$MODE" = default ]; then
    echo "== reboot from the s6 boot, tester's session open"
    t0=$(date +%s)
    reboot_vm || exit 1
    echo "   SSH up $(($(date +%s) - t0)) s after the reboot"
    echo "-- the last boot's shutdown (s6 boot):"
    "$VM" ssh "$D" "sudo journalctl -b -1 --no-pager -o short-monotonic 2>/dev/null | tail -15 | cut -c1-160" | sed 's/^/   /' || true
    "$VM" ssh "$D" sudo bash in/shutdown.sh "$ASKED" || rc=$?
    "$VM" ssh "$D" sudo bash in/check.sh "$MODE" "'second s6 boot'" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG" || rc=$?
    timeout 120 "$VM" ssh "$D" sudo bash in/suspend.sh || rc=$?
fi
if [ "$MODE" = stuck ]; then
    # notify's shutdown is followed by the stuck boot.
    for k in notify boot oneshot; do
        timeout 120 "$VM" ssh "$D" sudo bash in/stuck.sh arm $k || rc=$?
        echo "== reboot during it"
        reboot_vm || exit 1
        "$VM" ssh "$D" sudo bash in/stuck.sh check $k "$ASKED" || rc=$?
        "$VM" ssh "$D" sudo bash in/shutdown.sh "$ASKED" || rc=$?
    done
    "$VM" ssh "$D" sudo bash in/check.sh "$MODE" "'s6 boot after them'" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG" || rc=$?
fi
if [ "$MODE" = update ]; then
    timeout 3600 "$VM" ssh "$D" sudo bash in/update.sh packages || rc=$?
    timeout 3600 "$VM" ssh "$D" sudo bash in/update.sh kernel || rc=$?
    echo "== reboot after the updates"
    reboot_vm || exit 1
    "$VM" ssh "$D" sudo bash in/update.sh booted || rc=$?
    "$VM" ssh "$D" sudo bash in/shutdown.sh "$ASKED" || rc=$?
    "$VM" ssh "$D" sudo bash in/check.sh "$MODE" "'s6 boot after the updates'" "$BOOT_ONLY_S6" "$BUS" "$SYSLOG" || rc=$?
fi
exit $rc
