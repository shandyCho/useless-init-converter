#!/bin/sh
# Unprivileged end-to-end test: private s6-svscan + s6-rc live state + private
# D-Bus bus. Does not touch the host's init system.
#
#   tests/sandbox.sh [WORKDIR]      set up and start everything
#   tests/sandbox.sh WORKDIR stop   tear it down
# Programs in WORKDIR are run, so nobody but you and root may be able to change
# it or a directory above it: not one below /tmp (tests/private-dir.sh).
# Default: ~/.cache/uinitconverter-sandbox.
# SANDBOX_JOURNAL=no sets it up as a JOURNAL=no install (per-service s6-log).
# SANDBOX_FDSTORE_BIN=PROGRAM is the fd store server instead of
# initconvert-fdstore (docs/fdstore-protocol.md).
# SANDBOX_BUS=broker runs the bus with dbus-broker-launch instead of
# dbus-daemon --systemd-activation (needs dbus-broker and unshare).
#
# Needs `cargo build` in this workspace; the standalone tools it uses
# (initconvert-fdstore, initconvert-journal-relay) are built here. Its services report with systemd-notify.
set -eu

TOP=$(cd "$(dirname "$0")/.." && pwd)
BIN=$TOP/target/debug
GEN=$BIN/initconvert-gen
DAEMON=$BIN/initconvertd
for p in uinitconverter-fdstore uinitconverter-journal-relay; do
    cargo build --quiet --manifest-path "$TOP/standalone/$p/Cargo.toml"
done
NOTIFY=/usr/bin/systemd-notify
FDSTORE=${SANDBOX_FDSTORE_BIN:-$TOP/standalone/uinitconverter-fdstore/target/debug/initconvert-fdstore}
RELAY=$TOP/standalone/uinitconverter-journal-relay/target/debug/initconvert-journal-relay
W=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/uinitconverter-sandbox}
# Sockets need short paths (sun_path is 108 bytes).
R=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/sdc-test

if [ "${2:-}" = stop ]; then
    # The daemon's PID is kept apart: tests/check.sh replaces the daemon.
    # Only processes of this sandbox (their command line names $W or $R):
    # a PID in an old file may belong to anything by now, the machine's own
    # s6 tree included.
    for pid in $(cat "$W/pids" "$W/daemon.pid" "$W/devices.pid" 2>/dev/null); do
        cmd=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || continue
        case $cmd in
        *"$W"* | *"$R"*) kill "$pid" 2>/dev/null ;;
        esac
    done
    sleep 0.5
    rm -rf "$W" "$R"
    exit 0
fi

# The stop above runs nothing from $W, so it needs no check: it still takes a
# sandbox that an older version of this script made in /tmp.
"$TOP/tests/private-dir.sh" "$(dirname -- "$W")"
rm -rf "$W" "$R"
(umask 077 && mkdir -p "$W")
mkdir -p "$W/units" "$W/presets" "$W/scan" "$W/bin" "$R"
U=$W/units
# With uinitconverter's SELinux module installed, /usr/bin/s6-rc-update (and
# s6-rc-format-upgrade) run as init_t when started from unconfined_t, and
# init_t can't open the sandbox's user_tmp_t files ("unable to take lock
# ... Permission denied"). Copies here have this directory's label and no
# transition; s6-rc-set-install and uinitconverter find s6-rc-update by PATH.
for p in s6-rc-update s6-rc-format-upgrade; do
    cp "$(command -v "$p")" "$W/bin/"
done
PATH=$W/bin:$PATH
export PATH
# TOOLS=: the daemon's and runners' s6-svc goes through this wrapper, which
# records the call (check.sh looks for it).
cat > "$W/bin/s6-svc-logged" <<EOF
#!/bin/sh
echo "\$*" >> "$W/tools-s6-svc.log"
exec s6-svc "\$@"
EOF
chmod +x "$W/bin/s6-svc-logged"

# The same for initconvert-gen's s6-rc-update: with $W/fail-linking (a logger's name in
# it) it leaves what s6-rc-update leaves when s6-ftrigrd dies while it links
# the service directories: the live state on the new database, no pipes for
# the new logger, those of a removed one still there (check.sh, "a failed
# linking").
cat > "$W/bin/s6-rc-update-fails" <<EOF
#!/bin/sh
case " \$* " in *" -n "*) exec s6-rc-update "\$@" ;; esac
# With $W/watch-install, the supervisors of services that are down go there
# (check.sh, "nothing to start again"); with $W/fail-install it fails.
if [ -e "$W/watch-install" ]; then
    for d in $R/live/servicedirs/*; do
        s6-svok "\$d" && [ "\$(s6-svstat -o up,wantedup "\$d")" = "false false" ] && echo "\${d##*/}"
    done > "$W/watch-install"
fi
if [ -e "$W/fail-install" ]; then
    echo "s6-rc-update: fatal: check.sh wants no update" >&2
    exit 111
fi
[ -e "$W/fail-linking" ] || exec s6-rc-update "\$@"
log=\$(cat "$W/fail-linking")
rm "$W/fail-linking"
# This shell has the lock that s6-rc-update, as its child, waits for:
# closing any descriptor of the file gives it up.
: < "$R/live/lock"
s6-rc-update "\$@" || exit
s=$R/live/servicedirs/s6rc-fdholder/s
for e in r w; do
    s6-fdholder-delete "\$s" "pipe:s6rc-\$e-\$log"
    s6-fdholder-store "\$s" "pipe:s6rc-\$e-gone.service.log" </dev/null
done
echo "s6-rc-update: fatal: unable to manage new service directories in $R/live: Broken pipe" >&2
exit 111
EOF
chmod +x "$W/bin/s6-rc-update-fails"

# mount(8) for .mount units, which can't mount anything here: fails until
# $R/mount-ok exists (check.sh, "a mount that failed"). umount(8) can't either.
cat > "$W/bin/mount-fails" <<EOF
#!/bin/sh
echo "\$*" >> "$R/mount.out"
[ -e "$R/mount-ok" ]
EOF
chmod +x "$W/bin/mount-fails"

cat > "$W/uinitconverter.conf" <<EOF
TOOLS="s6-svc=$W/bin/s6-svc-logged s6-rc-update=$W/bin/s6-rc-update-fails mount=$W/bin/mount-fails umount=true"
UNIT_PATH=$U
RUNTIME_UNIT_DIR=$R/units
PRESET_PATH=$W/presets
EXTRA_SOURCE=
STATE_DIR=$W/state
REPO_DIR=$W/repo
LIVE_DIR=$R/live
RUN_DIR=$R/run
LOG_DIR=$W/logs
LOG_USER=
BOOTED_FLAG=
PRIVATE_SOCKET=$R/private
BUS_ADDRESS=unix:path=$R/bus
ALLOW_UIDS=$(id -u)
RUNNER=$BIN/initconvert-runner
TIMER_RUNNER=$BIN/initconvert-timers
POWEROFF_CMD=touch $R/poweroff-requested
REBOOT_CMD=touch $R/reboot-requested
JOURNAL=${SANDBOX_JOURNAL:-yes}
JOURNAL_STDOUT=$R/jstdout
TRANSIENT_DIR=$R/transient
UDEV_DIR=$W/udev
UDEV_MONITOR=no
EOF

cat > "$U/multi-user.target" <<EOF
[Unit]
Description=Multi-User System
Wants=sockets.target
AllowIsolate=yes
EOF
ln -s multi-user.target "$U/default.target"
# Enabled sockets join the boot through it (their services are on demand).
cat > "$U/sockets.target" <<EOF
[Unit]
Description=Sockets
EOF

cat > "$U/hello.service" <<EOF
[Unit]
Description=Simple long-running service
[Service]
ExecStart=/bin/sh -c 'echo hello from \$\$; exec sleep 1000'
Environment="GREETING=hi there"
[Install]
WantedBy=multi-user.target
Alias=hello-alias.service
EOF

# The database's unit is what runs: check.sh edits it without a reload.
cat > "$U/snap.service" <<EOF
[Unit]
Description=Runs what its database says
[Service]
ExecStart=/bin/sh -c 'echo one >> $W/snap.out; exec sleep 1000'
[Install]
WantedBy=multi-user.target
EOF

# Wanted by the default target's other name (podman.service has
# WantedBy=default.target), with a drop-in for its own other name.
cat > "$U/by-alias.service" <<EOF
[Unit]
Description=Wanted and configured through aliases
[Service]
ExecStart=/bin/sleep 1000
EOF
ln -s by-alias.service "$U/by-alias-too.service"
mkdir -p "$U/default.target.wants" "$U/by-alias-too.service.d"
ln -s ../by-alias.service "$U/default.target.wants/by-alias.service"
printf '[Unit]\nDescription=From the alias\n' > "$U/by-alias-too.service.d/name.conf"

# Stands in for gdm: at shutdown it's asked down at once, and Restart=always
# must not bring it back.
cat > "$U/fake-dm.service" <<EOF
[Unit]
Description=Display manager stand-in
[Service]
ExecStart=/bin/sleep 1000
Restart=always
[Install]
WantedBy=multi-user.target
Alias=display-manager.service
EOF

cat > "$U/notifier.service" <<EOF
[Unit]
Description=Type=notify service
[Service]
Type=notify
ExecStart=/bin/sh -c 'sleep 0.3; exec $NOTIFY --ready --status="all good" --exec ";" sleep 1000'
ExecStartPost=/bin/sh -c 'echo "post \$MAINPID" > $R/notifier-post.out'
[Install]
WantedBy=multi-user.target
EOF

# Its notify socket goes with it, stopped or crashed (once nsock.crash exists).
cat > "$U/nsock.service" <<EOF
[Service]
Type=notify
NotifyAccess=all
ExecStart=/bin/sh -c '$NOTIFY --ready; while [ ! -e $R/nsock.crash ]; do sleep 0.1; done; exit 3'
EOF

# EXTEND_TIMEOUT_USEC= (MariaDB's crash recovery): ready after 3 s with a
# 2 s TimeoutStartSec= that the service pushed to 6 s; the same without it
# times out.
cat > "$U/extend.service" <<EOF
[Service]
Type=notify
NotifyAccess=all
TimeoutStartSec=2
ExecStart=/bin/sh -c '$NOTIFY EXTEND_TIMEOUT_USEC=6000000; sleep 3; $NOTIFY --ready; exec sleep 1000'
EOF
cat > "$U/noextend.service" <<EOF
[Service]
Type=notify
TimeoutStartSec=1
ExecStart=/bin/sh -c 'sleep 3; exec $NOTIFY --ready --exec ";" sleep 1000'
EOF

# Type=dbus: ready with its name on the bus, and one that never takes it.
cat > "$W/busname.py" <<'PYT'
import sys, time
from gi.repository import Gio, GLib
flags = Gio.DBusConnectionFlags
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], flags.AUTHENTICATION_CLIENT | flags.MESSAGE_BUS_CONNECTION, None, None)
time.sleep(1)
c.call_sync("org.freedesktop.DBus", "/", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", (sys.argv[2], 0)), None, 0, 10000, None)
time.sleep(1000)
PYT
cat > "$U/busready.service" <<EOF
[Service]
Type=dbus
BusName=org.example.Ready
ExecStart=/usr/bin/python3 $W/busname.py unix:path=$R/bus org.example.Ready
EOF
cat > "$U/busnever.service" <<EOF
[Service]
Type=dbus
BusName=org.example.Never
TimeoutStartSec=3
ExecStart=/bin/sleep 1000
EOF

cat > "$U/once.service" <<EOF
[Unit]
Description=Oneshot with RemainAfterExit
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo once > $R/once.out'
ExecStop=/bin/sh -c 'echo stopped >> $R/once.out'
EOF

# A User= that is gone when the unit stops (GDM's greeter user): the stop
# still records the exit. check.sh points User= elsewhere while it runs.
cat > "$U/userless.service" <<EOF
[Service]
User=$(id -un)
ExecStart=/bin/sleep 1000
EOF

# ExecStop= of a longrun when s6-rc stops it (its UNIT.stop oneshot), and
# not for one whose condition failed. prepl@ is stopped at shutdown.
cat > "$U/stopper.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
ExecStop=/bin/sh -c 'echo "stop \$MAINPID" >> $R/stopper.out'
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/stopcond.service" <<EOF
[Unit]
ConditionPathExists=$R/no-such-file
[Service]
ExecStart=/bin/sleep 1000
ExecStop=/bin/sh -c 'echo stop >> $R/stopcond.out'
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/prepl@.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
ExecStop=/bin/sh -c 'echo down %i >> $R/prepl.out'
EOF

# Stops that take their time: an ExecStopPost= beyond the 5 s that s6 gives
# \`finish\`, a service that SIGTERM doesn't end, and an ExecStop= that hangs.
cat > "$U/slowpost.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo run >> $R/slowpost.out'
ExecStopPost=/bin/sh -c 'sleep 7; echo post >> $R/slowpost.out'
EOF
cat > "$U/latestart.service" <<EOF
[Service]
ExecStart=/bin/sh -c '[ ! -e $R/latestart.go ] || exec sleep 1000'
ExecStopPost=/bin/sh -c ': > $R/latestart.go; sleep 2'
EOF
cat > "$U/deaf.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'trap "" TERM; while :; do sleep 0.2; done'
ExecStopPost=/bin/sh -c 'echo post > $R/deaf.out'
TimeoutStopSec=2
EOF
cat > "$U/hangstop.service" <<EOF
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/true
ExecStop=-/bin/sleep 1000
ExecStop=/bin/sh -c 'echo second >> $R/hangstop.out'
ExecStopPost=/bin/sh -c 'echo post >> $R/hangstop.out'
TimeoutStopSec=2
EOF

# RemainAfterExit= of a longrun: in the database and on demand, stopped by
# another signal, forking, and with a socket.
for u in remain remain@; do
cat > "$U/$u.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo run >> $R/$u.out'
ExecReload=/bin/sh -c 'echo "reload \$\${MAINPID-none}" >> $R/$u.out'
ExecStop=/bin/sh -c 'echo "stop \$\${MAINPID-none}" >> $R/$u.out'
ExecStopPost=/bin/sh -c 'echo "post \$SERVICE_RESULT" >> $R/$u.out'
RemainAfterExit=yes
Restart=on-failure
EOF
done
cat > "$U/remain-usr1.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'trap "echo usr1 >> $R/remain-usr1.out; exit 0" USR1; [ -e $R/remain-usr1.quick ] && exit 0; while :; do sleep 0.1; done'
KillSignal=SIGUSR1
TimeoutStopSec=20
RemainAfterExit=yes
EOF
cat > "$U/remain-fork.service" <<EOF
[Service]
Type=forking
ExecStart=/bin/sh -c '(sleep 1; echo end >> $R/remain-fork.out) & exit 0'
RemainAfterExit=yes
EOF
cat > "$U/remain-bad.service" <<EOF
[Service]
ExecStart=/bin/false
RemainAfterExit=yes
EOF
cat > "$U/remain-sock.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo "\$LISTEN_FDS \$\$((LISTEN_PID - \$\$\$\$))" > $R/remain-sock.out'
RemainAfterExit=yes
Sockets=remain-sock.socket
EOF
printf '[Socket]\nListenStream=%s\n' "$R/remain.sock" > "$U/remain-sock.socket"

# At a shutdown, without an ExecStop=: one that writes at its end, and one
# like mdmon@, which has to outlive the services.
cat > "$U/atend@.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'trap "sleep 0.3; echo end >> $R/atend.out; exit 0" TERM; while :; do sleep 0.1; done'
KillMode=mixed
EOF
cat > "$U/outlives@.service" <<EOF
[Unit]
DefaultDependencies=no
[Service]
ExecStart=/bin/sleep 1000
EOF

# MEMORY_PRESSURE_WATCH=: /dev/null with MemoryPressureWatch=off; unset
# by default here, as the unprivileged sandbox has no cgroup.
cat > "$U/psi-off.service" <<EOF
[Service]
Type=oneshot
MemoryPressureWatch=off
ExecStart=/bin/sh -c 'echo \$\${MEMORY_PRESSURE_WATCH-unset} > $R/psi-off.out'
EOF
cat > "$U/psi-auto.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo \$\${MEMORY_PRESSURE_WATCH-unset} > $R/psi-auto.out'
EOF

# StandardOutput= through a symlink: followed in a directory that only this
# user can write, not in one that others can (as a service's user in its own).
mkdir -m 755 "$W/stdio"
mkdir -m 777 "$W/stdio/svc"
ln -s svc/real "$W/stdio/link"
ln -s ../target "$W/stdio/svc/planted"
for f in link svc/planted; do
    cat > "$U/stdio-${f#*/}.service" <<EOF
[Service]
Type=oneshot
StandardOutput=append:$W/stdio/$f
ExecStart=/bin/echo written
EOF
done

# SystemCallFilter=: a deny list, fwupd's allow list (fwupd checks that
# mlock fails) and a '+' command, which is not filtered.
cat > "$U/scf-deny.service" <<EOF
[Service]
Type=oneshot
SystemCallFilter=~kill
SystemCallErrorNumber=EPERM
ExecStart=/bin/sh -c 'if kill -0 \$\$\$\$ 2>/dev/null; then echo allowed; else echo blocked; fi > $R/scf-deny.out'
ExecStartPost=+/bin/sh -c 'if kill -0 \$\$\$\$ 2>/dev/null; then echo allowed; else echo blocked; fi > $R/scf-plus.out'
EOF

cat > "$U/scf-allow.service" <<EOF
[Service]
Type=oneshot
SystemCallFilter=@basic-io @file-system @io-event @ipc @network-io @process @sync @signal @timer @chown ioctl uname fadvise64 sysinfo madvise mremap splice vmsplice copy_file_range
SystemCallErrorNumber=EPERM
SystemCallArchitectures=native
ExecStart=/usr/bin/python3 -c 'import ctypes; c = ctypes.CDLL(None, use_errno=True); b = ctypes.create_string_buffer(4096); r = c.mlock(b, 4096); open("$R/scf-allow.out", "w").write("ok" if r == 0 else "errno %%d" % ctypes.get_errno())'
EOF

# The other sandboxing settings. The seccomp-based ones work unprivileged;
# the namespaces and mounts only as root (check.sh skips those otherwise).
cat > "$W/harden.py" <<'PYT'
import ctypes, errno, os, socket, sys
out = []
def t(name, f):
    try:
        f()
        out.append(f"{name} allowed")
    except OSError as e:
        out.append(f"{name} {errno.errorcode.get(e.errno, e.errno)}")
t("inet", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
t("unix", lambda: socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM))
libc = ctypes.CDLL(None, use_errno=True)
libc.mmap.restype = ctypes.c_void_p
p = libc.mmap(None, 4096, 7, 0x22, -1, 0)
out.append("mmap-wx " + ("allowed" if p not in (None, 2**64 - 1) else errno.errorcode[ctypes.get_errno()]))
f = os.path.join(sys.argv[2], "harden-suid")
open(f, "w").close()
t("chmod-suid", lambda: os.chmod(f, 0o4755))
t("unshare-user", lambda: os.unshare(os.CLONE_NEWUSER))
t("procsys", lambda: open("/proc/sys/kernel/domainname", "w").write("x"))
out.append("dev " + " ".join(sorted(os.listdir("/dev"))))
out.append("netdevs " + " ".join(l.split(":")[0].strip() for l in open("/proc/net/dev").readlines()[2:]))
out.append("sysnet " + " ".join(sorted(os.listdir("/sys/class/net"))))
out.append("mntns " + os.readlink("/proc/self/ns/mnt"))
open(sys.argv[1], "w").write("\n".join(out) + "\n")
PYT
# Not started: for `initconvert-runner confine` (as the system bus's unit).
cat > "$U/confined.service" <<EOF
[Service]
Environment="WORDS=one '^(two words|x)\$' three"
ExecStart=/usr/bin/printf "[%%s]" \$WORDS
LimitNOFILE=512:512
RestrictRealtime=yes
ProtectSystem=full
PrivateTmp=yes
PrivateDevices=yes
EOF
cat > "$U/harden.service" <<EOF
[Service]
Type=oneshot
ExecStart=/usr/bin/python3 $W/harden.py $R/harden.out $R
RestrictAddressFamilies=AF_UNIX
MemoryDenyWriteExecute=yes
RestrictSUIDSGID=yes
RestrictNamespaces=yes
LockPersonality=yes
RestrictRealtime=yes
PrivateDevices=yes
PrivateNetwork=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectHostname=yes
ProtectClock=yes
EOF

cat > "$U/dep.service" <<EOF
[Unit]
Description=Depends on once.service
Requires=once.service
After=once.service
[Service]
ExecStart=/bin/sleep 1000
EOF

cat > "$U/failing.service" <<EOF
[Unit]
Description=Exits with status 3
[Service]
ExecStart=/bin/sh -c 'exit 3'
EOF

# Fails on its first run, exits 0 on the second (Result= must not stay
# exit-code from the first run).
cat > "$U/second.service" <<EOF
[Unit]
Description=Fails once, then exits 0
[Service]
ExecStart=/bin/sh -c '[ -e $R/second.ran ] && exit 0; touch $R/second.ran; exit 4'
EOF

cat > "$U/flappy.service" <<EOF
[Unit]
Description=Restart=on-failure with a start limit (the interval's old name)
StartLimitBurst=2
StartLimitInterval=60
[Service]
ExecStart=/bin/sh -c 'exit 4'
Restart=on-failure
RestartSec=0
EOF

cat > "$U/cond.service" <<EOF
[Unit]
Description=Condition fails
ConditionPathExists=/nonexistent/uinitconverter
[Service]
ExecStart=/bin/sleep 1000
EOF

cat > "$U/sock.service" <<EOF
[Unit]
Description=Socket-activated service
[Service]
ExecStart=/bin/sh -c 'echo "fds=\$LISTEN_FDS names=\$LISTEN_FDNAMES pid=\$LISTEN_PID self=\$\$" > $R/sock.out; exec sleep 1000'
EOF
cat > "$U/sock.socket" <<EOF
[Socket]
ListenStream=$R/test.sock
RemoveOnStop=yes
[Install]
WantedBy=sockets.target
EOF

cat > "$U/forking.service" <<EOF
[Unit]
Description=Type=forking with PIDFile
[Service]
Type=forking
PIDFile=$R/fork.pid
ExecStart=/bin/sh -c 'sleep 1000 & echo \$! > $R/fork.pid'
EOF

cat > "$U/reloadable.service" <<EOF
[Unit]
Description=Has ExecReload
[Service]
ExecStart=/bin/sh -c 'trap "echo reloaded >> $R/reload.out" HUP; while :; do sleep 1; done'
ExecReload=/bin/kill -HUP \$MAINPID
EOF

# A start behind a stop: ready after 1 s, and 1 s to stop. And one that
# counts its runs.
cat > "$U/requeue.service" <<EOF
[Service]
Type=notify
NotifyAccess=all
ExecStart=/bin/sh -c 'trap "sleep 1; exit 0" TERM; sleep 1; $NOTIFY --ready; while :; do sleep 0.1; done'
EOF
cat > "$U/counted.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo ran >> $R/counted.out; sleep 1'
EOF

# Crashes when told, and can reload.
for u in crashed crashed@; do
cat > "$U/$u.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
ExecReload=/bin/sh -c 'echo "$u \$MAINPID" >> $R/crashed.out'
EOF
done

# Mounted already (/dev/shm), whatever a start before that came to.
cat > "$U/dev-shm.mount" <<EOF
[Mount]
What=tmpfs
Where=/dev/shm
Type=tmpfs
EOF

# JOURNAL=no excludes it: the s6 service "syslog" is the daemon (check.sh
# puts a stand-in there).
if [ "${SANDBOX_JOURNAL:-yes}" = no ]; then
    cat > "$U/rsyslog.service" <<EOF
[Service]
Type=notify
ExecStart=/usr/sbin/rsyslogd -n
ExecReload=/bin/kill -HUP \$MAINPID
EOF
    cp "$U/rsyslog.service" "$U/syslog-ng.service"
fi

# Marked restarts follow After=, like tuned-ppd (needs TuneD on the bus)
# after tuned: mk-after exits unless mk-slow is ready, and it sorts first.
cat > "$U/mk-slow.service" <<EOF
[Unit]
Description=Marked, slow to be ready
[Service]
Type=notify
ExecStart=/bin/sh -c 'rm -f $R/mk-slow.ready; sleep 1; touch $R/mk-slow.ready; exec $NOTIFY --ready --exec ";" sleep 1000'
ExecStopPost=/bin/rm -f $R/mk-slow.ready
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/mk-after.service" <<EOF
[Unit]
Description=Marked, needs mk-slow ready
Requires=mk-slow.service
After=mk-slow.service
[Service]
Type=notify
ExecStart=/bin/sh -c 'sleep 0.3; [ -e $R/mk-slow.ready ] || { echo failed >> $R/mk-after.out; exit 1; }; exec $NOTIFY --ready --exec ";" sleep 1000'
[Install]
WantedBy=multi-user.target
EOF

# As sssd without a configuration: the main service is skipped, and its
# responders (off, bound to it) fail without it. An update marks them all.
cat > "$U/mk-main.service" <<EOF
[Unit]
ConditionPathExists=$R/mk-main.conf
[Service]
ExecStart=/bin/sh -c 'echo main >> $R/mk-bound.out; exec sleep 1000'
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/mk-bound.service" <<EOF
[Unit]
After=mk-main.service
BindsTo=mk-main.service
RefuseManualStart=true
[Service]
ExecStart=/bin/sh -c 'echo bound >> $R/mk-bound.out; exit 3'
Restart=on-failure
EOF
cat > "$U/mk-bound.socket" <<EOF
[Unit]
After=mk-main.service
BindsTo=mk-main.service
[Socket]
ListenStream=$R/mk-bound.sock
[Install]
WantedBy=mk-main.service
EOF

# Like user@.service: the reload is done when READY=1 follows RELOADING=1.
cat > "$U/notreload.service" <<EOF
[Unit]
Description=Type=notify-reload
[Service]
Type=notify-reload
NotifyAccess=all
ReloadSignal=USR1
ExecStart=/bin/sh -c 'trap "$NOTIFY --reloading; sleep 1; echo reloaded >> $R/notreload.out; $NOTIFY --ready" USR1; $NOTIFY --ready; while :; do sleep 0.1; done'
EOF

# --- timers ---
for n in tick cal persist later; do
cat > "$U/$n.service" <<EOF
[Unit]
Description=Work for $n.timer
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'date +%%s >> $R/$n.out'
EOF
done
cat > "$U/tick.timer" <<EOF
[Unit]
Description=Monotonic timer
[Timer]
OnBootSec=1
OnUnitActiveSec=2s
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/cal.timer" <<EOF
[Unit]
Description=Calendar timer
[Timer]
OnCalendar=*:*:0/3
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/persist.timer" <<EOF
[Unit]
Description=Persistent timer that missed a run
[Timer]
OnCalendar=yearly
Persistent=true
[Install]
WantedBy=multi-user.target
EOF
# Persistent= without a stamp: its first start makes one.
cat > "$U/fresh.timer" <<EOF
[Timer]
OnCalendar=yearly
Persistent=true
Unit=persist.service
EOF
cat > "$U/atboot.timer" <<EOF
[Timer]
OnBootSec=0
EOF
cat > "$U/atboot.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo ran >> $R/atboot.out'
EOF
# The daemon refuses their unit: there is none.
cat > "$U/refused.timer" <<EOF
[Timer]
OnCalendar=*:*:0/2
Persistent=true
Unit=no-such-unit.service
EOF
cat > "$U/refused.path" <<EOF
[Path]
PathExists=/
Unit=no-such-unit.service
EOF
cat > "$U/later.timer" <<EOF
[Unit]
Description=Far-future timer
[Timer]
OnCalendar=2099-01-01 00:00:00
EOF
# --- on-demand template instances (like user@UID.service) ---
cat > "$U/prep@.service" <<EOF
[Unit]
Description=Prepare %i (like user-runtime-dir@)
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo up %i >> $R/prep.out; [ %i != d ] || sleep 1'
# c is stopped at shutdown, where it asks the bus first (as a PAM close or
# NetworkManager did): the daemon must still answer then.
ExecStop=/bin/sh -c '[ %i != c ] || busctl --address=unix:path=$R/bus --timeout=10 call org.example.Late / org.example.Late Ping >/dev/null 2>&1; echo down %i >> $R/prep.out'
EOF
# Two that need each other, and one whose condition names a path of the
# caller's choice.
for p in "ma mb" "mb ma"; do
    cat > "$U/${p% *}@.service" <<EOF
[Unit]
Requires=${p#* }@%i.service
After=${p#* }@%i.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo ${p% *} %i >> $R/mutual.out; sleep 0.3'
EOF
done
cat > "$U/condpath@.service" <<EOF
[Unit]
ConditionPathExists=/%I
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/true
EOF
cat > "$U/inst@.service" <<EOF
[Unit]
Description=Instance %i (like user@)
BindsTo=prep@%i.service
After=prep@%i.service
[Service]
Type=notify
ExecStart=/bin/sh -c 'echo instance %i up; exec $NOTIFY --ready --exec ";" sleep 1000'
EOF

# Like user@ with a program that ends late: its own stop takes over a second.
cat > "$U/slowdep@.service" <<'EOF'
[Unit]
BindsTo=prep@%i.service
After=prep@%i.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/true
ExecStop=/bin/sleep 1.3
EOF

# quit@N exits with status N after a second (an idle-exit D-Bus service);
# its supervisor goes then, while quitter@N, which requires it, runs on.
cat > "$U/quit@.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'sleep 1; exit %i'
EOF
cat > "$U/quitter@.service" <<EOF
[Unit]
Requires=quit@%i.service
After=quit@%i.service
[Service]
ExecStart=/bin/sleep 1000
EOF

# KillMode=control-group: a main process that waits for its child on
# SIGTERM (gnome-shell for its glycin loaders). systemd signals the whole
# cgroup when the stop begins, so the stop takes no time; signalled alone,
# it waited for TimeoutStopSec=. waitkid in the database, waitkid@ dynamic.
for f in waitkid.service waitkid@.service; do
cat > "$U/$f" <<'EOF'
[Service]
ExecStart=/bin/sh -c 'trap "wait; exit 0" TERM; sleep 1000 & wait'
TimeoutStopSec=8
EOF
done

# A first try that fails, with a long RestartSec=: the start job ends with it
# (systemd 262: a Type=simple one is done, the others failed), and neither a
# stop nor another start waits for the next try. In the database and dynamic.
for i in "" @; do
cat > "$U/again-simple$i.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo run >> $R/again-simple$i.runs; exit 1'
Restart=on-failure
RestartSec=20
EOF
cat > "$U/again-notify$i.service" <<EOF
[Service]
Type=notify
ExecStart=/bin/sh -c 'echo run >> $R/again-notify$i.runs; exit 1'
Restart=on-failure
RestartSec=20
EOF
cat > "$U/again-pre$i.service" <<EOF
[Service]
ExecStartPre=/bin/false
ExecStart=/bin/sleep 1000
Restart=on-failure
RestartSec=20
EOF
# Never ready: a stop ends its start.
cat > "$U/again-slow$i.service" <<EOF
[Service]
Type=notify
ExecStart=/bin/sleep 1000
TimeoutStartSec=40
EOF
# Fails once, then runs: recorded in s6-rc once it is ready.
cat > "$U/again-once$i.service" <<EOF
[Service]
Type=forking
ExecStart=/bin/sh -c '[ -e $R/again-once$i.ran ] || { touch $R/again-once$i.ran; exit 1; }; sleep 1000 &'
Restart=on-failure
RestartSec=3
EOF
done

# --- Conflicts= (like gdm.service vs getty@tty1.service) ---
cat > "$U/winner.service" <<EOF
[Unit]
Description=Declares the conflict
Conflicts=loser.service
[Service]
ExecStart=/bin/sleep 1000
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/loser.service" <<EOF
[Unit]
Description=Conflicted unit
[Service]
ExecStart=/bin/sleep 1000
[Install]
WantedBy=multi-user.target
EOF

# --- socket matched by Service= (like systemd-logind-varlink.socket) ---
cat > "$U/vl.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo "fds=\$LISTEN_FDS names=\$LISTEN_FDNAMES" > $R/vl.out; exec sleep 1000'
EOF
cat > "$U/vl-varlink.socket" <<EOF
[Socket]
ListenStream=$R/vl.sock
FileDescriptorName=varlink
Service=vl.service
[Install]
WantedBy=sockets.target
EOF

# --- OnFailure= / FailureAction= (offline-update style) ---
cat > "$U/upd.service" <<EOF
[Unit]
Description=Fails, starts its cleanup and asks for a reboot
OnFailure=upd-cleanup.service
FailureAction=reboot
[Service]
Type=oneshot
ExecStart=/bin/false
EOF
cat > "$U/upd-cleanup.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo cleaned > $R/cleanup.out'
EOF

# --- failure propagation (s6-rc only orders; uinitconverter enforces Requires=) ---
cat > "$U/bad.service" <<EOF
[Unit]
Description=Fails unless \$R/bad-ok exists
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'test -e $R/bad-ok'
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/after-bad.service" <<EOF
[Unit]
Description=Ordered after a failing wanted unit
After=bad.service
Wants=bad.service
[Service]
ExecStart=/bin/sleep 1000
[Install]
WantedBy=multi-user.target
EOF
cat > "$U/needs-bad.service" <<EOF
[Unit]
Description=Requires the failing unit
Requires=bad.service
After=bad.service
[Service]
ExecStart=/bin/sleep 1000
EOF
# RequiresMountsFor= a path below a mount point: started at boot, and later.
mnt=$(printf '%s' "${R#/}/mnt.d" | sed 's/-/\\x2d/g; s,/,-,g').mount
printf '[Mount]\nWhat=none\nWhere=%s\nType=tmpfs\n[Install]\nWantedBy=multi-user.target\n' "$R/mnt.d" > "$U/$mnt"
for u in on-mount late-mount; do
    printf '[Unit]\nRequiresMountsFor=%s\n[Service]\nExecStart=/bin/sleep 1000\n' "$R/mnt.d/sub/dir" > "$U/$u.service"
done
printf '[Install]\nWantedBy=multi-user.target\n' >> "$U/on-mount.service"
cat > "$U/t.target" <<EOF
[Unit]
Wants=bad.service
EOF
cat > "$U/consumer.service" <<EOF
[Unit]
Requires=t.target
After=t.target
[Service]
ExecStart=/bin/sleep 1000
EOF
# isolate (check.sh): one kept by IgnoreOnIsolate=yes, one stopped.
cat > "$U/isokeep.service" <<EOF
[Unit]
IgnoreOnIsolate=yes
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/isodrop.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/cond2.service" <<EOF
[Unit]
ConditionPathExists=$R/cond-flag
[Service]
ExecStart=/bin/sleep 1000
EOF
# For "states as systemd shows them".
for u in shown-cond shown-cond@; do
cat > "$U/$u.service" <<EOF
[Unit]
ConditionPathExists=$R/shown-cond-flag
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo ran >> $R/$u.out'
EOF
done
cat > "$U/shown-long.service" <<EOF
[Service]
Type=notify
ExecStart=/usr/bin/python3 $W/wait-ready.py $R/shown-ready
EOF
cat > "$U/shown-skip.service" <<EOF
[Unit]
ConditionPathExists=$R/no-such-file
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/shown-one.service" <<EOF
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'while [ ! -e $R/shown-ready ]; do sleep 0.1; done'
EOF
cat > "$U/shown-after.service" <<EOF
[Unit]
Requires=shown-long.service
After=shown-long.service
[Service]
ExecStart=/bin/sleep 1000
EOF
# For "a stop ends a start of another change".
for t in notify oneshot; do
cat > "$U/endst-$t.service" <<EOF
[Service]
Type=$t
$([ $t = oneshot ] && echo RemainAfterExit=yes)
ExecStart=/usr/bin/python3 $W/wait-ready.py $R/endst-ready
ExecStop=/bin/sh -c 'echo stop >> $R/endst-$t.out'
ExecStopPost=/bin/sh -c 'echo "post \$SERVICE_RESULT" >> $R/endst-$t.out'
EOF
cat > "$U/endst-$t-req.service" <<EOF
[Unit]
Requires=endst-$t.service
After=endst-$t.service
[Service]
ExecStart=/bin/sleep 1000
EOF
done
cat > "$U/endst-after.service" <<EOF
[Unit]
Wants=endst-notify.service endst-oneshot.service
After=endst-notify.service endst-oneshot.service
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/slow.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sleep 3
EOF

# --- fd store: FDSTORE=1 descriptors survive a restart ---
cat > "$W/fdstore-test.py" <<'PYT'
import os, socket, sys
out = sys.argv[1]
names = os.environ.get("LISTEN_FDNAMES", "")
with open(out, "a") as f:
    f.write("start names=%s\n" % names)
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
addr = os.environ["NOTIFY_SOCKET"]
if addr.startswith("@"):
    addr = "\0" + addr[1:]
if not names:
    fd = os.open(out, os.O_RDONLY)
    s.sendmsg([b"FDSTORE=1\nFDNAME=kept"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, fd.to_bytes(4, sys.byteorder))], 0, addr)
s.sendto(b"READY=1", addr)
os.execv("/bin/sleep", ["sleep", "1000"])
PYT
cat > "$U/fdkeep.service" <<EOF
[Service]
Type=notify
FileDescriptorStoreMax=4
ExecStart=/usr/bin/python3 $W/fdstore-test.py $R/fdkeep.out
EOF

# --- D-Bus activation through dbus-daemon --systemd-activation ---
mkdir -p "$W/dbus-services"
cat > "$W/dbus-services/org.example.Act.service" <<EOF
[D-BUS Service]
Name=org.example.Act
Exec=/bin/false
SystemdService=act.service
EOF
cat > "$U/act.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo activated >> $R/act.out; exec sleep 1000'
EOF
# Activated only during check.sh's shutdown phase, where it must be refused.
cat > "$W/dbus-services/org.example.Late.service" <<EOF
[D-BUS Service]
Name=org.example.Late
Exec=/bin/false
SystemdService=late.service
EOF
cat > "$U/late.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo started >> $R/late.out; exec sleep 1000'
EOF

# Without SystemdService=: dbus-daemon runs Exec= itself, dbus-broker-launch
# asks for a transient unit dbus-:1.N-org.example.Trans@K.service.
cat > "$W/trans.sh" <<EOF
#!/bin/sh
echo transient >> $R/trans.out
exec sleep 1000
EOF
chmod +x "$W/trans.sh"
cat > "$W/dbus-services/org.example.Trans.service" <<EOF
[D-BUS Service]
Name=org.example.Trans
Exec=$W/trans.sh
EOF
# A unit that fails: the caller must get an error, not wait for its timeout.
cat > "$W/dbus-services/org.example.Fail.service" <<EOF
[D-BUS Service]
Name=org.example.Fail
Exec=/bin/false
SystemdService=failact.service
EOF
cat > "$U/failact.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/false
EOF

# Its unit file is made by check.sh, after the last reload.
cat > "$W/dbus-services/org.example.New.service" <<EOF
[D-BUS Service]
Name=org.example.New
Exec=/bin/false
SystemdService=newact.service
EOF

# --- units wanted by devices (udev SYSTEMD_WANTS), from a fake udev database ---
mkdir -p "$W/udev/tags/systemd" "$W/udev/data"
udev_dev() { # udev_dev ID DATA-LINES...
    id=$1
    shift
    touch "$W/udev/tags/systemd/$id"
    printf '%s\n' "$@" > "$W/udev/data/$id"
}
udev_dev +test:dev0 "E:SYSTEMD_WANTS=devwant" "G:systemd" "Q:systemd"
udev_dev +test:dev1 "E:SYSTEMD_WANTS=devnotready.service" "E:SYSTEMD_READY=0" "G:systemd"
udev_dev +test:dev2 "E:SYSTEMD_WANTS=devuntagged.service" "G:systemd" "Q:seat"
for n in devwant devnotready devuntagged devlater; do
cat > "$U/$n.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
done

# --- starting beside a busy s6-rc change ---
# hold.service is ready only once $R/hold-<name> exists, so an s6-rc change
# that starts it keeps the s6-rc lock until then.
cat > "$W/wait-ready.py" <<'PYT'
import os, socket, sys, time
while not os.path.exists(sys.argv[1]):
    time.sleep(0.1)
addr = os.environ["NOTIFY_SOCKET"]
if addr.startswith("@"):
    addr = "\0" + addr[1:]
socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM).sendto(b"READY=1", addr)
os.execv("/bin/sleep", ["sleep", "1000"])
PYT
for n in 1 2 3 4; do
cat > "$U/hold$n.service" <<EOF
[Service]
Type=notify
ExecStart=/usr/bin/python3 $W/wait-ready.py $R/hold$n-ready
EOF
done
# Which stop commands run for a service that did or didn't start: "stop
# commands of a service that never started".
printf '[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/bin/false\n' > "$U/sp-bad.service"
for t in long one; do
    for c in ok cond assert dep execcond pre fail; do
        u=sp-$t-$c
        {
            echo "[Unit]"
            case $c in
            cond) echo "ConditionPathExists=$R/no-such-file" ;;
            assert) echo "AssertPathExists=$R/no-such-file" ;;
            dep) printf 'Requires=sp-bad.service\nAfter=sp-bad.service\n' ;;
            esac
            echo "[Service]"
            [ $t = one ] && printf 'Type=oneshot\nRemainAfterExit=yes\n'
            case $c in
            execcond) echo "ExecCondition=/bin/false" ;;
            pre) echo "ExecStartPre=/bin/false" ;;
            esac
            case $t-$c in
            *-fail) echo "ExecStart=/bin/false" ;;
            one-*) echo "ExecStart=/bin/true" ;;
            *) echo "ExecStart=/bin/sleep 1000" ;;
            esac
            echo "ExecStop=/bin/sh -c 'echo stop >> $R/$u.out'"
            echo "ExecStopPost=/bin/sh -c 'echo post >> $R/$u.out'"
        } > "$U/$u.service"
    done
    # On demand, by the daemon.
    sed "s/$t-cond.out/$t-cond@.out/" "$U/sp-$t-cond.service" > "$U/sp-$t-cond@.service"
done
# Starts that never end, for "a shutdown ends running starts".
cat > "$U/stuck-dep.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
ExecStop=/bin/sh -c 'echo stop >> $R/stuck-dep.out'
EOF
cat > "$U/stuck.service" <<EOF
[Unit]
Requires=stuck-dep.service
After=stuck-dep.service
[Service]
Type=notify
TimeoutStartSec=infinity
ExecStart=/bin/sleep 1000
EOF
cat > "$U/stuck-after.service" <<EOF
[Unit]
Requires=stuck.service
After=stuck.service
[Service]
ExecStart=/bin/sh -c 'echo started > $R/stuck-after.out; exec sleep 1000'
EOF
for u in stuck-oneshot stuck-oneshot@; do
cat > "$U/$u.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo \$\$\$\$ > $R/$u.pid; exec sleep 1000'
ExecStart=/bin/sh -c 'echo second >> $R/$u.out'
ExecStopPost=/bin/sh -c 'echo post >> $R/$u.out'
EOF
done
cat > "$U/stuck@.service" <<EOF
[Service]
Type=notify
TimeoutStartSec=infinity
ExecStart=/bin/sleep 1000
ExecStop=/bin/true
EOF
cat > "$U/slow-stop.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'trap "sleep 2; echo stopped > $R/slow-stop.out; exit 0" TERM; while :; do sleep 0.1; done'
KillMode=process
EOF
# Makes hold1 ready, like polkit made upowerd ready at boot.
cat > "$U/beside1.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo beside1 up; touch $R/hold1-ready; exec sleep 1000'
EOF
cat > "$U/beside2.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
# Started again after another s6-rc took it down and before that one wrote
# it into its state. The stop takes long enough to pause that s6-rc.
cat > "$U/restop.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo restop up; trap "sleep 1; exit 0" TERM; while :; do sleep 0.1; done'
KillMode=process
EOF
# A target started while hold3's change keeps the lock (udev wanting
# bluetooth.target while the boot waits for the network).
cat > "$U/beside3.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/beside.target" <<EOF
[Unit]
Wants=beside3.service
EOF

# --- socket started on its own, re-activated after its service exits ---
# Like systemd-rfkill.socket: a static socket with ListenSpecial= (here a
# FIFO), whose service handles what is queued and exits when idle.
mkfifo "$R/react.fifo"
cat > "$W/react.py" <<'PYT'
import os, sys
assert os.environ.get("LISTEN_FDS") == "1", os.environ.get("LISTEN_FDS")
try:
    data = os.read(3, 100).decode().strip()
except BlockingIOError:
    data = "-"
with open(sys.argv[1], "a") as f:
    f.write(data + "\n")
PYT
cat > "$U/react.socket" <<EOF
[Socket]
ListenSpecial=$R/react.fifo
Writable=yes
EOF
cat > "$U/react.service" <<EOF
[Service]
ExecStart=/usr/bin/python3 $W/react.py $R/react.out
EOF
# The same, started beside hold4's change (systemd-rfkill at boot).
mkfifo "$R/react2.fifo"
cat > "$U/react2.socket" <<EOF
[Socket]
ListenSpecial=$R/react2.fifo
Writable=yes
EOF
cat > "$U/react2.service" <<EOF
[Service]
ExecStart=/usr/bin/python3 $W/react.py $R/react2.out
EOF

# --- on-demand: enabled sockets whose services nothing else wants ---
# Like virtlogd.socket: the service starts on the first connection, and
# then starts the on-demand service it requires (iscsiuio -> iscsid).
cat > "$U/lazy.socket" <<EOF
[Socket]
ListenStream=$R/lazy.sock
[Install]
WantedBy=sockets.target
EOF
cat > "$U/lazy.service" <<EOF
[Unit]
Requires=lazydep.service
[Service]
ExecStart=/bin/sh -c 'echo "fds=\$LISTEN_FDS" >> $R/lazy.out; exec sleep 1000'
EOF
cat > "$U/lazydep.socket" <<EOF
[Socket]
ListenStream=$R/lazydep.sock
[Install]
WantedBy=sockets.target
EOF
cat > "$U/lazydep.service" <<EOF
[Service]
ExecStart=/bin/sh -c 'echo started >> $R/lazydep.out; exec sleep 1000'
EOF

# --- job side effects (relations.rs): ConflictedBy, PartOf=, StopWhenUnneeded= ---
cat > "$U/cfa.service" <<EOF
[Unit]
Conflicts=cfb.service
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/cfb.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/pparent.service" <<EOF
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/pchild.service" <<EOF
[Unit]
PartOf=pparent.service
After=pparent.service
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/swu.service" <<EOF
[Unit]
StopWhenUnneeded=yes
[Service]
ExecStart=/bin/sleep 1000
EOF
cat > "$U/swuuser.service" <<EOF
[Unit]
Wants=swu.service
After=swu.service
[Service]
ExecStart=/bin/sleep 1000
EOF
# As gnome-session-shutdown.target: started directly, does its Wants=, then
# goes inactive again because nothing needs it.
cat > "$U/swt.target" <<EOF
[Unit]
StopWhenUnneeded=yes
Wants=swtw.service
EOF
cat > "$U/swtw.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo ran >> $R/swtw.out'
EOF

# As gnome-session-monitor.service: a Type=notify service that sends
# STOPPING=1, and a unit bound to it (gnome-session.target BindsTo= it).
cat > "$U/nstop.service" <<EOF
[Service]
Type=notify
NotifyAccess=all
ExecStart=/bin/sh -c 'systemd-notify --ready; while [ ! -e $R/nstop.go ]; do sleep 0.2; done; systemd-notify STOPPING=1; exec sleep 1000'
EOF
# As chronyd: it sends STOPPING=1 whenever it is stopped, and is gone at once.
cat > "$U/nrestart.service" <<EOF
[Service]
Type=notify
NotifyAccess=all
ExecStart=/bin/sh -c 'trap "systemd-notify STOPPING=1; exit 0" TERM; systemd-notify --ready; while :; do sleep 0.1; done'
EOF
# The default NotifyAccess=main: a worker's STOPPING=1 is refused.
cat > "$U/nworker.service" <<EOF
[Service]
Type=notify
ExecStart=/bin/sh -c '(while [ ! -e $R/nworker.go ]; do sleep 0.2; done; $NOTIFY STOPPING=1 STATUS=worker; touch $R/nworker.sent) & exec $NOTIFY --ready --status=main --exec ";" sleep 1000'
EOF
cat > "$U/nbound.service" <<EOF
[Unit]
BindsTo=nstop.service
After=nstop.service
[Service]
ExecStart=/bin/sleep 1000
EOF

# --- Accept=yes sockets: one template instance per connection ---
# Like polkit-agent-helper.socket (StandardInput/Output=socket, a unix
# ListenStream=). "hold" keeps the connection open until echo.release
# exists, "fail" exits 3.
cat > "$W/echo.py" <<'PYT'
import os, stat, sys, time
out, inst = sys.argv[1], sys.argv[2]
line = sys.stdin.readline().strip()
fd3 = stat.S_ISSOCK(os.fstat(3).st_mode)
if line == "hold":
    open(out + ".hold", "a").write(inst + "\n")
    while not os.path.exists(out + ".release"):
        time.sleep(0.1)
print("echo:%s fds=%s names=%s fd3=%s pidok=%s inst=%s" % (
    line, os.environ.get("LISTEN_FDS"), os.environ.get("LISTEN_FDNAMES"), fd3,
    os.environ.get("LISTEN_PID") == str(os.getpid()), inst), flush=True)
sys.exit(3 if line == "fail" else 0)
PYT
cat > "$U/echo.socket" <<EOF
[Socket]
Accept=yes
ListenStream=$R/echo.sock
RemoveOnStop=yes
MaxConnections=8
[Install]
WantedBy=sockets.target
EOF
cat > "$U/echo@.service" <<EOF
[Service]
ExecStartPre=/bin/sh -c 'echo "pre %i" >> $R/echo.pre'
ExecStart=/usr/bin/python3 $W/echo.py $R/echo %i
ExecStopPost=/bin/sh -c 'echo "%i \$SERVICE_RESULT" >> $R/echo.post'
StandardInput=socket
EOF
# The connection only on fd 3 (LISTEN_FDS), stdin /dev/null.
cat > "$W/rawfd.py" <<'PYT'
import os
d = os.read(3, 100).decode().strip()
os.write(3, ("raw:%s stdin=%s\n" % (d, os.path.realpath("/proc/self/fd/0"))).encode())
PYT
cat > "$U/rawfd.socket" <<EOF
[Socket]
Accept=yes
ListenStream=$R/rawfd.sock
[Install]
WantedBy=sockets.target
EOF
cat > "$U/rawfd@.service" <<EOF
[Service]
Type=oneshot
ExecStart=/usr/bin/python3 $W/rawfd.py
EOF
# A socket that can't be bound (as sshd.socket while sshd.service holds
# port 22): failed, and not restarted every second.
cat > "$U/badacc.socket" <<EOF
[Socket]
Accept=yes
ListenStream=/proc/uinitconverter-test/bad.sock
[Install]
WantedBy=sockets.target
EOF
cat > "$U/badacc@.service" <<EOF
[Service]
ExecStart=/bin/cat
EOF
# TCP (s6-tcpserverd, from s6-networking): on free loopback ports. Without
# s6-tcpserverd the generator skips them; SANDBOX_S6NET_BIN=DIR supplies
# one (e.g. a local build of s6-networking) through this sandbox's PATH.
if [ -n "${SANDBOX_S6NET_BIN:-}" ]; then
    ln -sf "$SANDBOX_S6NET_BIN/s6-tcpserverd" "$W/bin/s6-tcpserverd"
fi
freeport() { python3 -c 'import socket, sys; s = socket.socket(getattr(socket, sys.argv[1])); s.bind((sys.argv[2], 0)); print(s.getsockname()[1])' "$1" "$2"; }
freeport AF_INET 127.0.0.1 > "$W/tcp.port"
cat > "$W/tcp.py" <<'PYT'
import os, socket, stat, sys
line = sys.stdin.readline().strip()
sock = socket.socket(fileno=3)
dev = sock.getsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, 16)
print("tcp:%s addr=%s port=%s fds=%s fd3=%s dev=%s inst=%s" % (
    line, os.environ.get("REMOTE_ADDR"), os.environ.get("REMOTE_PORT"),
    os.environ.get("LISTEN_FDS"), stat.S_ISSOCK(os.fstat(3).st_mode),
    dev.rstrip(b"\0").decode(), sys.argv[1]), flush=True)
PYT
cat > "$U/tcpacc.socket" <<EOF
[Socket]
Accept=yes
ListenStream=127.0.0.1:$(cat "$W/tcp.port")
BindToDevice=lo
[Install]
WantedBy=sockets.target
EOF
cat > "$U/tcpacc@.service" <<EOF
[Service]
ExecStart=/usr/bin/python3 $W/tcp.py %i
StandardInput=socket
EOF
# IPv6 too, when the loopback has ::1.
TCP6=
if grep -q '^00000000000000000000000000000001 ' /proc/net/if_inet6 2>/dev/null; then
    TCP6=tcp6acc.socket
    freeport AF_INET6 ::1 > "$W/tcp6.port"
    cat > "$U/tcp6acc.socket" <<EOF
[Socket]
Accept=yes
ListenStream=[::1]:$(cat "$W/tcp6.port")
[Install]
WantedBy=sockets.target
EOF
    cat > "$U/tcp6acc@.service" <<EOF
[Service]
ExecStart=/usr/bin/python3 $W/tcp.py %i
StandardInput=socket
EOF
fi

# --- BindToDevice= in one of two Accept=no sockets with the same fd name ---
python3 -c 'import socket; s = [socket.create_server(("127.0.0.1", 0)) for _ in range(3)]; print(*[x.getsockname()[1] for x in s])' > "$W/dev.ports"
read -r dev_a dev_b dev_c < "$W/dev.ports"
cat > "$W/dev.py" <<'PYT'
import os, select, socket, sys
socks = [socket.socket(fileno=3 + i) for i in range(int(os.environ["LISTEN_FDS"]))]
open(sys.argv[1], "a").write("started\n")
while True:
    for s in select.select(socks, [], [])[0]:
        dev = s.getsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, 16)
        with s.accept()[0] as c:
            c.sendall(b"dev=" + dev.rstrip(b"\0"))
        # tests/check.sh has it end after a client, with this status.
        if os.path.exists(sys.argv[1] + ".exit"):
            sys.exit(int(open(sys.argv[1] + ".exit").read()))
PYT
cat > "$U/dev.socket" <<EOF
[Install]
WantedBy=sockets.target
[Socket]
FileDescriptorName=web
ListenStream=127.0.0.1:$dev_a
ListenStream=127.0.0.1:$dev_b
EOF
cat > "$U/dev-lo.socket" <<EOF
[Install]
WantedBy=sockets.target
[Socket]
FileDescriptorName=web
Service=dev.service
BindToDevice=lo
ListenStream=127.0.0.1:$dev_c
EOF
cat > "$U/dev.service" <<EOF
[Service]
ExecStart=/usr/bin/python3 $W/dev.py $R/dev.out
TimeoutStartSec=2
EOF

# --- path units ---
cat > "$U/watch.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo started >> $R/watch.out; rm -f $R/flag'
EOF
cat > "$U/watch.path" <<EOF
[Unit]
Description=Level-triggered path unit
[Path]
PathExists=$R/flag
[Install]
WantedBy=multi-user.target
EOF
# A level whose service ends after a long quiet time.
printf '[Service]\nExecStart=/bin/sleep 1000\n' > "$U/lvl.service"
printf '[Path]\nPathExists=%s\n[Install]\nWantedBy=multi-user.target\n' "$R/lvl-flag" > "$U/lvl.path"
cat > "$U/chg.service" <<EOF
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'echo changed >> $R/chg.out'
EOF
# MakeDirectory= in a directory that others can write (as a service's user in
# its own), also through a symlink there.
mkdir -m 777 "$R/mkdir"
mkdir -m 700 "$R/mkdir-target"
ln -s ../mkdir-target "$R/mkdir/planted"
cat > "$U/chg.path" <<EOF
[Unit]
Description=Edge-triggered path unit
[Path]
PathChanged=$R/chgdir
PathChanged=$R/mkdir/new/dir
PathChanged=$R/mkdir/planted
PathChanged=$R/mkdir/planted/sub
MakeDirectory=yes
DirectoryMode=0770
[Install]
WantedBy=multi-user.target
EOF

mkdir -p "$W/state/timers"
echo 1000000000000000 > "$W/state/timers/persist.timer"
echo 1000000000000000 > "$W/state/timers/refused.timer"

cat > "$W/presets/90-test.preset" <<EOF
enable notifier.service
disable *
EOF

# Firewalls, ordered before network-pre.target, and a network service after
# it. fw is slow, and fails while $R/fw-bad exists; fw-off isn't enabled;
# fw-gate and fw-note hang while $R/fw-hang exists. fw-set and fw-tab are
# ordered as Fedora's ipset and iptables: fw-set, slow, only before fw-tab,
# whose rules need the set.
printf '[Unit]\nDescription=Preparation for Network\n' > "$U/network-pre.target"
for u in fw fw-off fw-gate fw-note fw-tab; do
    printf '[Unit]\nBefore=network-pre.target\nWants=network-pre.target\n[Install]\nWantedBy=multi-user.target\n[Service]\n' > "$U/$u.service"
done
cat >> "$U/fw.service" <<EOF
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c '[ ! -e $R/fw-bad ] && sleep 1 && echo fw >> $R/net-order.out'
ExecStop=/bin/true
EOF
echo 'ExecStart=/bin/sleep 1000' >> "$U/fw-off.service"
cat >> "$U/fw-gate.service" <<EOF
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'echo \$\$\$\$ >> $R/fw-gate.pids; [ ! -e $R/fw-hang ] || exec sleep 1000'
EOF
cat >> "$U/fw-note.service" <<EOF
Type=notify
ExecStart=/bin/sh -c 'while [ -e $R/fw-hang ]; do sleep 0.1; done; exec $NOTIFY --ready --exec ";" sleep 1000'
EOF
cat >> "$U/fw-tab.service" <<EOF
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c '[ -e $R/fw-set ] && echo tab-with-set >> $R/net-order.out || echo tab-without-set >> $R/net-order.out'
EOF
for u in fw-set fw-set-off; do
    cat > "$U/$u.service" <<EOF
[Unit]
Before=fw-tab.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'sleep 2; : > $R/$u'
[Install]
WantedBy=multi-user.target
EOF
done
cat > "$U/net.service" <<EOF
[Unit]
After=network-pre.target
[Service]
ExecStart=/bin/sh -c 'echo net >> $R/net-order.out; exec sleep 1000'
[Install]
WantedBy=multi-user.target
EOF

C="--config $W/uinitconverter.conf"
"$GEN" $C enable hello.service sock.socket tick.timer cal.timer persist.timer winner.service loser.service vl-varlink.socket lazy.socket lazydep.socket dev.socket dev-lo.socket echo.socket rawfd.socket badacc.socket tcpacc.socket ${TCP6:+"$TCP6"} watch.path chg.path lvl.path bad.service after-bad.service stopper.service stopcond.service snap.service mk-slow.service mk-after.service mk-main.service fw.service fw-gate.service fw-note.service fw-set.service fw-tab.service net.service on-mount.service "$mnt" >/dev/null

# Stand-in for journald's stdout stream socket: records each connection.
mkdir -p "$R/journal"
python3 -c '
import os, socket, sys, threading
path, out = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(path); s.listen(64)
n = 0
def handle(c, i):
    with open(os.path.join(out, "%d.log" % i), "ab", buffering=0) as f:
        while True:
            d = c.recv(65536)
            if not d:
                break
            f.write(d)
while True:
    c, _ = s.accept(); n += 1
    threading.Thread(target=handle, args=(c, n), daemon=True).start()
' "$R/jstdout" "$R/journal" &
echo $! > "$W/pids"
sleep 0.3
"$GEN" $C preset notifier.service >/dev/null
"$GEN" $C reload --no-update

# The fd store runs apart from the daemon, like the uinitconverter-fdstore service.
mkdir -p "$R/run"
"$FDSTORE" --socket "$R/run/fdstore" --ready-fd 3 3>/dev/null >"$W/fdstore.log" 2>&1 &
echo $! >> "$W/pids"
sleep 0.3

# JOURNAL=no: the journal-relay service, forwarding to a stand-in /dev/log
# that writes what it gets to $R/devlog.out.
if [ "${SANDBOX_JOURNAL:-yes}" = no ]; then
    python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(sys.argv[1])
with open(sys.argv[2], "ab", buffering=0) as f:
    while True:
        f.write(s.recv(65536) + b"\n")
' "$R/devlog" "$R/devlog.out" >/dev/null 2>&1 &
    echo $! >> "$W/pids"
    # Its run and finish with the paths of here. The relay and the store are
    # links, which check.sh points elsewhere.
    mkdir -p "$W/jrelay-sv"
    ln -s "$RELAY" "$W/jrelay-bin"
    ln -s "$R/run/fdstore" "$W/jrelay-store"
    echo 3 > "$W/jrelay-sv/notification-fd"
    for a in run:journal-relay finish:journal-relay-finish; do
        printf '#!/bin/sh\nexec "%s" svc %s "%s" "%s" "%s" --dir "%s" --syslog "%s"\n' "$BIN/initconvert" "${a#*:}" \
            "$W/jrelay-store" "$R/jrelay" "$W/jrelay-bin" "$R/jrelay" "$R/devlog" >"$W/jrelay-sv/${a%%:*}"
        chmod +x "$W/jrelay-sv/${a%%:*}"
    done
    s6-supervise "$W/jrelay-sv" >"$W/jrelay.log" 2>&1 &
    echo $! >> "$W/pids"
    sleep 0.3
    s6-svwait -U -t 5000 "$W/jrelay-sv"
fi

s6-svscan "$W/scan" >"$W/svscan.log" 2>&1 &
echo $! >> "$W/pids"
sleep 0.3
# As rc.init: the database itself, not the boot link; the firewalls first.
s6-rc-init -c "$(readlink -f "$W/state/compiled")" -l "$R/live" "$W/scan"
"$BIN/initconvert" rc start-before-network default 30000 --live "$R/live"
s6-rc -l "$R/live" -u change default || true

cat > "$W/bus.conf" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path=$R/bus</listen>
  <servicedir>$W/dbus-services</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF
if [ "${SANDBOX_BUS:-daemon}" = broker ]; then
    # dbus-broker-launch takes its listening socket the systemd way and
    # always logs to /run/systemd/journal/socket. It gets a private mount
    # namespace (same uid, so the bus sees real peer credentials) with a
    # tmpfs /run holding a stand-in journal: the relay's socket with
    # JOURNAL=no, else a sink writing to broker-journal.log.
    JDIR=$R/jrelay
    if [ "${SANDBOX_JOURNAL:-yes}" != no ]; then
        JDIR=$R/jnative
        mkdir -p "$JDIR"
        python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(sys.argv[1])
with open(sys.argv[2], "ab", buffering=0) as f:
    while True:
        f.write(s.recv(65536) + b"\n")
' "$JDIR/socket" "$W/broker-journal.log" >/dev/null 2>&1 &
        echo $! >> "$W/pids"
    fi
    cat > "$W/listen-fd.py" <<'PYT'
import os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sys.argv[1])
s.listen(64)
os.dup2(s.fileno(), 3)
os.set_inheritable(3, True)
os.environ.update(LISTEN_FDS="1", LISTEN_PID=str(os.getpid()))
os.execvp(sys.argv[2], sys.argv[2:])
PYT
    mkdir -p "$W/oldrun"
    # unshare and sh exec, so the PID in pids is the launcher's.
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$R/bus" \
    unshare -U --map-current-user -m --keep-caps sh -c '
        mount --rbind /run "$1/oldrun" && mount -t tmpfs tmpfs /run &&
        mkdir -p /run/user /run/systemd/journal &&
        mount --rbind "$1/oldrun/user" /run/user &&
        mount --bind "$2" /run/systemd/journal || exit 1
        exec python3 "$1/listen-fd.py" "$3" dbus-broker-launch --scope system --config-file "$1/bus.conf"
    ' sh "$W" "$JDIR" "$R/bus" >"$W/dbus.log" 2>&1 &
    echo $! >> "$W/pids"
    sleep 0.5
    kill -0 $! 2>/dev/null || { cat "$W/dbus.log" >&2; echo "dbus-broker-launch failed" >&2; exit 1; }
else
    dbus-daemon --config-file="$W/bus.conf" --systemd-activation --nofork --nopidfile >"$W/dbus.log" 2>&1 &
    echo $! >> "$W/pids"
    sleep 0.3
fi
"$DAEMON" $C daemon --address "unix:path=$R/bus" >"$W/daemon.log" 2>&1 &
echo $! > "$W/daemon.pid"
sleep 0.5
# The units devices want (the uinitconverter-devices s6 service on a real boot).
"$BIN/initconvert-devices" $C >>"$W/daemon.log" 2>&1 &
echo $! > "$W/devices.pid"

echo "sandbox ready"
echo "  bus:     unix:path=$R/bus"
echo "  config:  $W/uinitconverter.conf"
echo "  live:    $R/live"
