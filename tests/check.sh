#!/bin/sh
# Scenario checks against a running sandbox (see tests/sandbox.sh).
#   tests/check.sh WORKDIR
set -u

W=$1
R=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/sdc-test
# Programs in $W/bin run from here on.
"$(dirname "$0")/private-dir.sh" "$W" || exit 2
# The unlabelled s6-rc-update copies (see sandbox.sh), for the daemon this
# script starts and its own s6-rc-set-* calls.
PATH=$W/bin:$PATH
export PATH
B="busctl --address=unix:path=$R/bus"
DEST=org.freedesktop.systemd1
MGR="$DEST /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager"
pass=0
fail=0

# The checks expect the state right after tests/sandbox.sh (bad.service
# failed, output files empty, ...), so each sandbox can be checked once.
if [ -e "$W/checked" ]; then
    echo "check.sh: $W was already checked; recreate the sandbox first:" >&2
    echo "  tests/sandbox.sh $W stop && tests/sandbox.sh $W" >&2
    exit 2
fi
touch "$W/checked"

ok() { pass=$((pass + 1)); echo "PASS $*"; }
bad() { fail=$((fail + 1)); echo "FAIL $*"; }

upath() { $B call $MGR GetUnit s "$1" | cut -d'"' -f2; }
prop() { $B get-property $DEST "$(upath "$1")" "org.freedesktop.systemd1.$2" "$3" | cut -d' ' -f2- | tr -d '"'; }
# The unit names in a reply, one per line.
listed() { $B --json=short call $MGR "$@" | python3 -c 'import json, sys
for u in json.load(sys.stdin)["data"][0]: print(u[0].split("/")[-1])' 2>&1; }
state() { echo "$(prop "$1" Unit ActiveState)/$(prop "$1" Unit SubState)"; }
call() { $B call $MGR "$@" >/dev/null 2>"$W/last-error" || { cat "$W/last-error"; return 1; }; }

expect_state() {
    unit=$1 want=$2 tries=${3:-30}
    while [ "$tries" -gt 0 ]; do
        got=$(state "$unit")
        [ "$got" = "$want" ] && { ok "$unit is $want"; return; }
        tries=$((tries - 1))
        sleep 0.2
    done
    bad "$unit: expected $want, got $got"
}

expect_eq() {
    [ "$2" = "$3" ] && ok "$1" || bad "$1: expected '$3', got '$2'"
}

# own_procs REGEX: this sandbox's processes with such a command line, by
# their working directory (another sandbox beside it has the same units).
own_procs() {
    for p in $(pgrep -u "$(id -u)" -f "$1"); do
        case $(readlink "/proc/$p/cwd") in "$(readlink -f "$R")"/*) echo "$p" ;; esac
    done
}

lines() { wc -l 2>/dev/null <"$1" || echo 0; }
# last_new FILE COUNT: FILE's last line if it grew past COUNT lines, so a
# line left by an earlier run doesn't pass for the new one.
last_new() {
    if [ "$(lines "$1")" -gt "$2" ]; then tail -1 "$1"; else echo "(no new line)"; fi
}

# SANDBOX_JOURNAL=no: output goes to per-service s6-log directories.
grep -qx 'JOURNAL=no' "$W/uinitconverter.conf" && journal=no || journal=yes
expect_log() {
    unit=$1 text=$2 tries=25
    while [ $tries -gt 0 ] && ! grep -q "$text" "$W/logs/$unit/current" 2>/dev/null; do
        tries=$((tries - 1))
        sleep 0.2
    done
    grep -q "$text" "$W/logs/$unit/current" 2>/dev/null && ok "$unit output in its s6-log" || bad "no '$text' in $W/logs/$unit/current"
}

# Damage one failure leaves behind for everything after it. On the real
# boot a failed s6-rc-update moved a service directory out of the live
# directory: its scan-directory link dangled, s6-svscan aborted every
# scan, stops waited for it forever, and so did sudo. Prints one line per
# problem found.
damage() {
    live=$(readlink "$R/live")
    for d in "$R"/live:*; do
        [ -e "$d" ] && [ "${d##*/}" != "$live" ] && echo "s6-rc live directory left over: ${d##*/}"
    done
    [ "$(ls "$R/live/compiled/servicedirs")" = "$(ls "$R/live/servicedirs")" ] \
        || echo "live service directories differ from the compiled database"
    # -L then -e is two looks: a stop that removes the link between them
    # (s6-svunlink, then the directory) looked dangling. A real dangling
    # entry stays until something repairs it, so look again after a pause.
    dangling() { [ -L "$1" ] && [ ! -e "$1" ]; }
    for l in "$(readlink -f "$R/live/scandir")"/*; do
        dangling "$l" && sleep 0.5 && dangling "$l" && echo "dangling scan directory entry: ${l##*/}"
    done
    # s6-rc's own services never stop by themselves (units may: s6-rc
    # doesn't follow deaths, and a failed unit stays "up" for it). After
    # a failed then retried s6-rc-update, s6rc-fdholder stayed down and
    # every logger start failed. s6-rc doesn't wait for its lock here:
    # while a section holds it, skip.
    up=$(s6-rc -l "$R/live" -a list 2>/dev/null) || return 0
    for s in $up; do
        case $s in s6rc-*) ;; *) continue ;; esac
        [ "$(s6-svstat -o up "$R/live/servicedirs/$s" 2>/dev/null)" = true ] \
            || echo "s6-rc has $s up, but its supervisor doesn't run it"
    done
}
# Each kind of damage fails once, at the first section boundary it shows at.
: > "$W/damage.seen"
report_damage() {
    damage > "$W/damage.now"
    while IFS= read -r line; do
        grep -qxF "$line" "$W/damage.seen" && continue
        echo "$line" >> "$W/damage.seen"
        bad "damage before \"$1\": $line"
    done < "$W/damage.now"
}
wait_file() {
    tries=50
    while [ $tries -gt 0 ] && ! grep -q "$2" "$1" 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
    grep -q "$2" "$1" 2>/dev/null
}
section() {
    report_damage "$1"
    echo "== $1"
}

section "boot state"
expect_state hello.service active/running
expect_state notifier.service active/running
expect_eq "notify STATUS= relayed" "$(prop notifier.service Service StatusText)" "all good"
# The notify helper re-executes the runner, so it doesn't keep the whole
# runner's memory, and keeps only its socket (not the service's fds).
helper=$(own_procs 'initconvert-runner notify-helper .*--unit notifier\.service$' | head -1)
[ -n "$helper" ] && ok "notify helper re-executed" || bad "no notify-helper process for notifier.service"
anon=$(awk '/^RssAnon:/ {print $2}' "/proc/$helper/status" 2>/dev/null)
[ "${anon:-99999}" -lt 1024 ] && ok "notify helper small (RssAnon ${anon} kB)" || bad "notify helper RssAnon ${anon:-?} kB"
nfd=$(find "/proc/$helper/fd" -mindepth 1 2>/dev/null | wc -l)
# stdio, its socket and the main process's pidfd.
[ "$nfd" -le 5 ] && ok "notify helper holds $nfd fds" || bad "notify helper holds $nfd fds: $(ls -l "/proc/$helper/fd" 2>&1 | tail -n +2)"
# Other users may send to the socket but are shown its path nowhere.
nstate=$R/run/units/notifier.service/notify
nsock=$(cat "$nstate" 2>/dev/null)
ndir=${nsock%/*}
[ -S "$nsock" ] && ok "notify socket is there" || bad "no notify socket at '$nsock'"
expect_eq "modes of its state file and directories" "$(stat -c %a "$nstate" "$ndir" "${ndir%/*}" 2>&1 | tr '\n' ' ')" "600 711 711 "
case "$(tr '\0' ' ' < "/proc/$helper/cmdline") $(cat /proc/net/unix)" in
*"${ndir##*/}"*) bad "the notify socket's path shows in the helper's command line or /proc/net/unix" ;;
*) ok "notify socket's path not shown" ;;
esac
expect_eq "ExecStartPost= ran with \$MAINPID" "$(cat "$R/notifier-post.out" 2>/dev/null)" "post $(prop notifier.service Service MainPID)"
# The notify helper must block in poll() after READY=1, not spin.
ticks() {
    t=0
    for p in $(own_procs 'initconvert-runner notify-helper .*--unit notifier\.service$'); do
        t=$((t + $(awk '{print $14 + $15}' "/proc/$p/stat" 2>/dev/null || echo 0)))
    done
    echo "$t"
}
t0=$(ticks)
sleep 1
t1=$(ticks)
[ $((t1 - t0)) -lt 10 ] && ok "notify helper idle" || bad "notify helper used $((t1 - t0)) ticks in 1 s"
expect_eq "alias resolves" "$(upath hello-alias.service)" "/org/freedesktop/systemd1/unit/hello_2eservice"
expect_eq "UnitFileState enabled" "$(prop hello.service Unit UnitFileState)" "enabled"
expect_eq "preset disabled" "$(prop failing.service Unit UnitFilePreset)" "disabled"

# sock.socket is enabled, sock.service is not: listening, not started.
expect_state sock.service inactive/dead
[ -S "$R/test.sock" ] && ok "sock.socket listens at boot" || bad "no $R/test.sock at boot"
[ ! -e "$R/sock.out" ] && ok "sock.service not started at boot (on demand)" || bad "sock.service ran at boot"

# jobs STEP...: see tests/jobs.py.
jobs() { python3 "$(dirname "$0")/jobs.py" "unix:path=$R/bus" "$@"; }
section "start jobs (in parallel)"
for u in dep.service failing.service flappy.service cond.service sock.service forking.service reloadable.service; do
    call StartUnit ss "$u" replace &
done
wait
expect_state dep.service active/running
expect_state once.service active/exited
expect_eq "oneshot ran" "$(cat "$R/once.out" 2>/dev/null)" "once"
expect_state failing.service failed/failed
expect_eq "failing Result" "$(prop failing.service Service Result)" "exit-code"
expect_eq "failing ExecMainStatus" "$(prop failing.service Service ExecMainStatus)" "3"
expect_state flappy.service failed/failed 60
call StartUnit ss second.service replace >/dev/null
expect_state second.service failed/failed
call StartUnit ss second.service replace >/dev/null
expect_state second.service inactive/dead
expect_eq "second run's Result" "$(prop second.service Service Result)" "success"
expect_eq "flappy hit start limit" "$(prop flappy.service Service Result)" "start-limit-hit"
expect_eq "StartLimitInterval= is StartLimitIntervalSec=" "$(prop flappy.service Unit StartLimitIntervalUSec)" "60000000"
expect_state cond.service inactive/dead
expect_eq "condition result" "$(prop cond.service Unit ConditionResult)" "false"
# Asking for a unit's checks makes none: only a start does.
checks() { $B get-property $DEST "$(upath "$1")" org.freedesktop.systemd1.Unit Conditions; }
expect_eq "a condition that was not checked" "$(checks condpath@etc.service)" \
    'a(sbbsi) 1 "ConditionPathExists" false false "/etc" 0'
call StartUnit ss condpath@etc.service replace
expect_state condpath@etc.service active/exited
expect_eq "a condition that was met" "$(checks condpath@etc.service)" \
    'a(sbbsi) 1 "ConditionPathExists" false false "/etc" 1'
call StartUnit ss condpath@none.service replace
expect_state condpath@none.service inactive/dead
expect_eq "a condition that was not met" "$(checks condpath@none.service)" \
    'a(sbbsi) 1 "ConditionPathExists" false false "/none" -1'
call StopUnit ss condpath@etc.service replace
expect_state sock.service active/running
case "$(cat "$R/sock.out" 2>/dev/null)" in
    "fds=1 names=sock.socket"*) ok "LISTEN_FDS passed" ;;
    *) bad "LISTEN_FDS: $(cat "$R/sock.out" 2>/dev/null)" ;;
esac
expect_state forking.service active/running
expect_eq "forking MainPID from PIDFile" "$(prop forking.service Service MainPID)" "$(cat "$R/fork.pid")"

section "MemoryPressureWatch="
call StartUnit ss psi-off.service replace
call StartUnit ss psi-auto.service replace
expect_state psi-off.service inactive/dead
expect_eq "off: MEMORY_PRESSURE_WATCH=/dev/null" "$(cat "$R/psi-off.out" 2>/dev/null)" "/dev/null"
expect_state psi-auto.service inactive/dead
expect_eq "auto without a cgroup: unset" "$(cat "$R/psi-auto.out" 2>/dev/null)" "unset"

section "StandardOutput= through a symlink"
call StartUnit ss stdio-link.service replace
call StartUnit ss stdio-planted.service replace
expect_state stdio-link.service inactive/dead
expect_eq "followed in the user's own directory" "$(cat "$W/stdio/svc/real" 2>/dev/null)" "written"
expect_state stdio-planted.service failed/failed
[ -e "$W/stdio/target" ] && bad "a planted symlink was followed" || ok "a planted symlink isn't followed"
call ResetFailedUnit s stdio-planted.service

section "SystemCallFilter="
call StartUnit ss scf-deny.service replace
call StartUnit ss scf-allow.service replace
expect_state scf-deny.service inactive/dead
expect_eq "deny list blocks kill with EPERM" "$(cat "$R/scf-deny.out" 2>/dev/null)" "blocked"
expect_eq "'+' command is not filtered" "$(cat "$R/scf-plus.out" 2>/dev/null)" "allowed"
expect_state scf-allow.service inactive/dead
expect_eq "fwupd's allow list: mlock fails with EPERM" "$(cat "$R/scf-allow.out" 2>/dev/null)" "errno 1"

section "initconvert-runner confine"
RN=$(dirname "$0")/../target/debug/initconvert-runner
CF=$W/uinitconverter.conf
out=$(CONFINE_VAR=kept "$RN" --config "$CF" confine confined.service -- sh -c \
    'echo "$CONFINE_VAR $(ulimit -n) $(sed -n "s/^Seccomp_filters:\t//p" /proc/self/status)"; echo fd >&9' 9>"$R/confine.fd")
expect_eq "confine: runs the command with the unit's limits and filters, keeps its environment" "$out" "kept 512 6"
expect_eq "confine: keeps its file descriptors" "$(cat "$R/confine.fd" 2>/dev/null)" "fd"
"$RN" --config "$CF" confine no-such.service -- true 2>/dev/null
expect_eq "confine: fails for a unit that doesn't load" "$?" "1"
expect_eq "confine: without a command, the unit's own, a variable split as systemd does" \
    "$("$RN" --config "$CF" confine confined.service)" '[one][^(two words|x)$][three]'
if unshare -Urm true 2>/dev/null; then
    # shellcheck disable=SC2016  # expanded by the inner shell
    unshare -Urm "$RN" --config "$CF" confine confined.service -- sh -c '
        cat /proc/self/mountinfo >"$0"
        echo x >/dev/null && echo devnull-ok >>"$0"' "$R/confine.mnt" 2>"$R/confine.err"
    top() { awk -v p="$1" '$5 == p { l = $6 " " $(NF - 2) } END { print l }' "$R/confine.mnt" 2>/dev/null; }
    case $(top /dev) in ro,*tmpfs) ok "confine as root: private /dev, read-only" ;; *) bad "confine as root: /dev is $(top /dev): $(cat "$R/confine.err")" ;; esac
    case $(top /usr) in ro,*) ok "confine as root: ProtectSystem=full" ;; *) bad "confine as root: /usr is $(top /usr)" ;; esac
    grep -q '^devnull-ok$' "$R/confine.mnt" && ok "confine as root: /dev/null writable" || bad "confine as root: /dev/null not writable"
    awk '$5 == "/tmp" && $4 != "/"' "$R/confine.mnt" | grep -q . && ok "confine as root: private /tmp" || bad "confine as root: /tmp not private"
    # On /tmp and /var/tmp, not in RUN_DIR (/run). confine has no finish that
    # would remove them.
    for d in tmp var-tmp; do
        l=$(readlink "$R/run/units/confined.service/private/$d")
        case $l in
        /tmp/systemd-private-*/tmp | /var/tmp/systemd-private-*/tmp)
            ok "confine as root: private $d not in RUN_DIR"
            rmdir "$l" "${l%/tmp}"
            ;;
        *) bad "confine as root: private $d is '$l'" ;;
        esac
    done
else
    echo "SKIP confine as root (no user namespaces)"
fi

section "other sandboxing settings"
call StartUnit ss harden.service replace
expect_state harden.service inactive/dead
h() { sed -n "s/^$1 //p" "$R/harden.out" 2>/dev/null; }
expect_eq "RestrictAddressFamilies=AF_UNIX: AF_INET refused" "$(h inet)" "EAFNOSUPPORT"
expect_eq "RestrictAddressFamilies=AF_UNIX: AF_UNIX allowed" "$(h unix)" "allowed"
# PR_SET_MDWE gives EACCES, the seccomp fallback EPERM.
case $(h mmap-wx) in EACCES|EPERM) ok "MemoryDenyWriteExecute=: W+X mmap refused" ;; *) bad "MemoryDenyWriteExecute=: mmap W+X $(h mmap-wx)" ;; esac
expect_eq "RestrictSUIDSGID=: chmod u+s refused" "$(h chmod-suid)" "EPERM"
expect_eq "RestrictNamespaces=yes: unshare refused" "$(h unshare-user)" "EPERM"
if [ "$(id -u)" = 0 ]; then
    expect_eq "ProtectKernelTunables=: /proc/sys read-only" "$(h procsys)" "EROFS"
    expect_eq "PrivateDevices=: only pseudo devices" "$(h dev)" "fd full hugepages log mqueue null ptmx pts random shm stderr stdin stdout tty urandom zero"
    expect_eq "PrivateNetwork=: only lo" "$(h netdevs)" "lo"
    expect_eq "PrivateNetwork=: /sys remounted, only lo" "$(h sysnet)" "lo"
    [ "$(h mntns)" != "$(readlink /proc/self/ns/mnt)" ] && ok "PrivateNetwork=: own mount namespace" || bad "PrivateNetwork=: host mount namespace"
else
    echo "SKIP namespace and mount settings (need root)"
fi

section "system state"
expect_eq "SystemState degraded" "$($B get-property $MGR SystemState | cut -d'"' -f2)" "degraded"
# These fail at boot on purpose; the mount is "a mount that failed" below.
expect_eq "failed units" "$(listed ListUnitsFiltered as 1 failed | sed 's/.*mnt\.d\.mount$/mnt.d.mount/' | sort | tr '\n' ' ')" "bad.service badacc.socket failing.service flappy.service mnt.d.mount "
expect_eq "NFailedUnits" "$($B get-property $MGR NFailedUnits | cut -d' ' -f2)" "5"

section "reload / restart / stop"
call ReloadUnit ss reloadable.service replace && sleep 1.5
expect_eq "ExecReload ran" "$(cat "$R/reload.out" 2>/dev/null)" "reloaded"
call ReloadUnit ss hello.service replace 2>/dev/null && bad "reload without ExecReload accepted" || ok "reload without ExecReload rejected"
old=$(prop hello.service Service MainPID)
call RestartUnit ss hello.service replace
sleep 0.3
expect_state hello.service active/running
new=$(prop hello.service Service MainPID)
[ "$old" != "$new" ] && [ "$new" != 0 ] && ok "restart changed MainPID ($old -> $new)" || bad "restart: $old -> $new"
call StopUnit ss once.service replace
expect_state once.service inactive/dead
expect_eq "ExecStop ran" "$(tail -1 "$R/once.out")" "stopped"
expect_state dep.service inactive/dead
call ResetFailedUnit s failing.service
expect_state failing.service inactive/dead

section "ExecStop= when s6-rc stops a longrun"
L="s6-rc -l $R/live"
in_s6rc() { $L -a list | grep -qx "$1"; }
in_s6rc stopper.service.stop && ok "the .stop oneshot is up after boot" || bad "stopper.service.stop not up after boot"
pid=$(prop stopper.service Service MainPID)
$L -d change stopper.service
expect_eq "s6-rc -d ran ExecStop= with \$MAINPID" "$(tail -1 "$R/stopper.out" 2>/dev/null)" "stop $pid"
expect_state stopper.service inactive/dead
$L -u change stopper.service
tries=25
while [ $tries -gt 0 ] && ! in_s6rc stopper.service.stop; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc stopper.service.stop && ok "started by name, its .stop oneshot follows" || bad "stopper.service.stop not brought up"
n=$(lines "$R/stopper.out")
call StopUnit ss stopper.service replace
expect_state stopper.service inactive/dead
expect_eq "StopUnit ran ExecStop= once" "$(($(lines "$R/stopper.out") - n))" "1"
call StartUnit ss stopper.service replace
expect_state stopper.service active/running
$L -d change stopcond.service
[ ! -e "$R/stopcond.out" ] && ok "no ExecStop= for a unit whose condition failed" || bad "stopcond.service ran ExecStop="

section "User= gone before the stop"
call StartUnit ss userless.service replace
expect_state userless.service active/running
sed -i 's/^User=.*/User=sdc-no-such-user/' "$W/units/userless.service"
# The tools run the database's unit: the edit takes effect with a reload.
call Reload
call StopUnit ss userless.service replace
expect_state userless.service inactive/dead
expect_eq "the stop recorded the exit (MainPID)" "$(prop userless.service Service MainPID)" "0"
expect_eq "the stop recorded the exit (Result)" "$(prop userless.service Service Result)" "success"
[ "$(prop userless.service Unit InactiveEnterTimestamp)" != 0 ] && ok "InactiveEnterTimestamp set" || bad "InactiveEnterTimestamp not set"
call StartUnit ss userless.service replace 2>/dev/null
expect_state userless.service failed/failed
expect_eq "a start still needs the user" "$(prop userless.service Service Result)" "resources"
call ResetFailedUnit s userless.service

section "markers (package updates)"
# systemd-update-helper marks units at a package update and then enqueues
# them: needs-restart try-restarts, needs-reload reloads if active.
old=$(prop hello.service Service MainPID)
rm -f "$R/reload.out"
for n in ../../etc /etc; do
    call RefUnit s "$n" >/dev/null && bad "RefUnit took $n" || ok "RefUnit refuses $n"
done
call SetUnitProperties 'sba(sv)' hello.service true 1 MemoryMax t 1000000 >/dev/null \
    && bad "MemoryMax= of a loaded unit: success without effect" || ok "MemoryMax= of a loaded unit is refused"
# uresourced's weights go to the unit's cgroup, which it has none of here
# (tests/vm-user-manager.sh looks at the real ones).
refused() {
    what=$1 why=$2
    shift 2
    e=$(call SetUnitProperties 'sba(sv)' "$@") && bad "$what: success without effect" && return
    case $e in *"$why"*) ok "$what is refused" ;; *) bad "$what: $e" ;; esac
}
refused "CPUWeight= without a cgroup" "isn't running" hello.service true 1 CPUWeight t 50
refused "CPUWeight=20000" "not between 1 and 10000" hello.service true 1 CPUWeight t 20000
refused "a CPUWeight= that is no number" "takes a number" hello.service true 1 CPUWeight s x
refused "Description= of a loaded unit" "does not change" hello.service true 1 Description s x
call SetUnitProperties 'sba(sv)' hello.service true 1 Markers as 1 +needs-restart
call SetUnitProperties 'sba(sv)' reloadable.service true 1 Markers as 1 +needs-reload
call SetUnitProperties 'sba(sv)' once.service true 1 Markers as 1 +needs-restart
expect_eq "Markers set" "$(prop hello.service Unit Markers)" "1 needs-restart"
call SetUnitProperties 'sba(sv)' hello.service true 1 Markers as 2 +needs-restart needs-reload 2>/dev/null \
    && bad "mixed marker syntax accepted" || ok "mixed marker syntax rejected"
call EnqueueMarkedJobs
sleep 1.5
new=$(prop hello.service Service MainPID)
[ "$old" != "$new" ] && [ "$new" != 0 ] && ok "needs-restart restarted ($old -> $new)" || bad "needs-restart: $old -> $new"
expect_eq "needs-reload ran ExecReload" "$(cat "$R/reload.out" 2>/dev/null)" "reloaded"
expect_state once.service inactive/dead
expect_eq "Markers cleared" "$(prop hello.service Unit Markers)" "0"
# In After= order, as systemd's transaction (work_history part 269).
expect_state mk-after.service active/running
old=$(prop mk-after.service Service MainPID)
rm -f "$R/mk-after.out"
call SetUnitProperties 'sba(sv)' mk-after.service true 1 Markers as 1 +needs-restart
call SetUnitProperties 'sba(sv)' mk-slow.service true 1 Markers as 1 +needs-restart
call EnqueueMarkedJobs
sleep 3
new=$(prop mk-after.service Service MainPID)
expect_state mk-after.service active/running
[ "$old" != "$new" ] && [ "$new" != 0 ] && ok "mk-after restarted ($old -> $new)" || bad "mk-after: $old -> $new"
# Started beside mk-slow, it found it not ready and exited (s6-supervise
# then starts it again, so being up afterwards proves nothing).
expect_eq "marked restarts in After= order" "$(cat "$R/mk-after.out" 2>/dev/null)" ""
# A package update marks a socket beside its service (cups.socket and
# cups.service). The socket is bound by the service's runner, so its
# try-restart is the service's: one restart, and no "cannot be managed"
# (work_history part 270).
expect_state sock.service active/running
old=$(prop sock.service Service MainPID)
call SetUnitProperties 'sba(sv)' sock.socket true 1 Markers as 1 +needs-restart
call SetUnitProperties 'sba(sv)' sock.service true 1 Markers as 1 +needs-restart
jobs=$($B call $MGR EnqueueMarkedJobs | awk '{print $2}')
sleep 1.5
new=$(prop sock.service Service MainPID)
expect_state sock.service active/running
[ "$old" != "$new" ] && [ "$new" != 0 ] && ok "marked socket restarted its service ($old -> $new)" || bad "marked sock.socket: $old -> $new"
expect_eq "one job for the socket and its service" "$jobs" "1"
grep -q "marked sock.socket" "$W/daemon.log" && bad "marked sock.socket logged an error" || ok "marked socket: no error"
# Marked, but not running: nothing is started, neither the skipped service
# (even if its condition holds by now) nor what is bound to it (sssd).
rm -f "$R/mk-bound.out"
touch "$R/mk-main.conf"
for u in mk-main.service mk-bound.socket; do
    call SetUnitProperties 'sba(sv)' $u true 1 Markers as 1 +needs-restart
done
call EnqueueMarkedJobs
sleep 1.5
expect_eq "marked units that don't run stay off" "$(cat "$R/mk-bound.out" 2>/dev/null)" ""
expect_state mk-main.service inactive/dead
expect_state mk-bound.service inactive/dead
rm -f "$R/mk-main.conf"

section "errors"
$B call $MGR StartUnit ss nope.service replace 2>&1 | grep -q "not found" && ok "unknown unit error" || bad "unknown unit error"
# Names that aren't unit names, "../../leak.service" here: the daemon used
# them as the unit's id, i.e. its state directory RUN_DIR/units/ID, and any
# caller could read files elsewhere as properties (status -> StatusText).
mkdir -p "$R/leak.service" && echo leak-secret > "$R/leak.service/status"
out=$($B call $DEST /org/freedesktop/systemd1/unit/_2e_2e_2f_2e_2e_2fleak_2eservice \
    org.freedesktop.DBus.Properties GetAll s "" 2>&1)
case "$out" in *leak-secret*) bad "unit object path left RUN_DIR: $out" ;;
    *"Unknown object"*) ok "unit object path with ../ refused" ;; *) bad "unit object path with ../: $out" ;; esac
$B call $MGR GetUnit s ../../leak.service 2>&1 | grep -q "not loaded" && ok "GetUnit refuses ../" || bad "GetUnit accepted ../"
# What systemd's unit_name_is_valid() refuses, answered and not only dropped.
long=$(printf '%0250d' 0).service
for n in 'a@\x€.service' 'a b.service' "$(printf 'a\nb.service')" "$long"; do
    out=$($B call $MGR LoadUnit s "$n" 2>&1)
    case "$out" in *"is not valid"*) ok "an invalid name is refused (${#n} characters)" ;; *) bad "LoadUnit $n: $out" ;; esac
done
expect_eq "ListUnitsByNames skips ../" "$($B call $MGR ListUnitsByNames as 1 ../../leak.service)" "a(ssssssouso) 0"
$B call $MGR GetUnitProcesses s ../../leak.service 2>&1 | grep -q "not loaded" && ok "GetUnitProcesses refuses ../" || bad "GetUnitProcesses accepted ../"
$B call $MGR StartUnit ss ../../leak.service replace 2>&1 | grep -q "is not valid" && ok "StartUnit refuses ../" || bad "StartUnit accepted ../"
rm -rf "$R/leak.service"
# AttachProcessesToUnit's subcgroup is joined onto the unit's cgroup: no
# ".." out of it (systemd: "not normalized").
sleep 30 &
sp=$!
$B call $MGR AttachProcessesToUnit ssau hello.service ../../x 1 $sp 2>&1 | grep -q "not normalized" \
    && ok "AttachProcessesToUnit refuses a subcgroup with .." || bad "AttachProcessesToUnit accepted a subcgroup with .."
kill $sp 2>/dev/null

section "list methods"
# They take up to 4096 entries (LIST_MAX in daemon/manager.rs).
some() { seq -f 'list@%g.service' "$1"; }
over() { $B call $MGR "$@" 2>&1 | grep -q "has more than\|have more than"; }
for n in 300 4096; do
    { echo once.service; some $((n - 2)); echo hello.service; } > "$W/list"
    # shellcheck disable=SC2046
    listed ListUnitsByNames as "$n" $(cat "$W/list") | cmp -s - "$W/list" \
        && ok "ListUnitsByNames: $n names, in their order" || bad "ListUnitsByNames of $n names"
done
expect_eq "a name given twice is listed once" \
    "$(listed ListUnitsByNames as 4 hello.service once.service hello.service hello.service | tr '\n' ' ')" "hello.service once.service "
expect_eq "a name that is too long is skipped" "$(listed ListUnitsByNames as 2 "$long$long" hello.service)" "hello.service"
# shellcheck disable=SC2046
{
    over ListUnitsByNames as 4097 $(some 4097) && ok "4097 names are refused" || bad "4097 names accepted"
    listed ListUnitsFiltered as 4096 $(some 4095) active > "$W/list"
    grep -qx hello.service "$W/list" && ! grep -qx bad.service "$W/list" \
        && ok "ListUnitsFiltered: 4096 states" || bad "ListUnitsFiltered of 4096 states: $(tr '\n' ' ' <"$W/list")"
    over ListUnitsFiltered as 4097 $(some 4097) && ok "4097 states are refused" || bad "4097 states accepted"
    for m in ListUnitsByPatterns ListUnitFilesByPatterns; do
        expect_eq "$m: 4096 patterns" "$(listed $m asas 0 4096 $(some 4095) 'hell[o].*')" "hello.service"
        over $m asas 0 4097 $(some 4097) && ok "$m: 4097 patterns are refused" || bad "$m: 4097 patterns accepted"
        over $m asas 4097 $(some 4097) 0 && ok "$m: 4097 states are refused" || bad "$m: 4097 states accepted"
        over $m asas 0 1 "*$long" && ok "$m: a pattern of $((${#long} + 1)) bytes is refused" || bad "$m: long pattern accepted"
        over $m asas 0 1366 $(some 1366 | sed 's/.*/*[,/') && ok "$m: too much after [ is refused" || bad "$m: long [ patterns accepted"
    done
}

section "unit files"
out=$($B call $MGR EnableUnitFiles asbb 1 forking.service false false)
expect_eq "enable without [Install]" "$out" "ba(sss) false 0"
out=$($B call $MGR DisableUnitFiles asb 1 hello.service false)
case "$out" in *unlink*) ok "disable removed links" ;; *) bad "disable: $out" ;; esac
# The s6 set decides what boots; systemctl disable only removes the links.
expect_eq "UnitFileState after disable follows the s6 set" "$(prop hello.service Unit UnitFileState)" "enabled"
out=$($B call $MGR EnableUnitFiles asbb 1 hello.service false false)
case "$out" in *symlink*) ok "enable created links" ;; *) bad "enable: $out" ;; esac
call Reload && ok "daemon-reload"
expect_state hello.service active/running
# With a live state, `initconvert-gen reload` goes through initconvertd (from a
# login shell s6-rc-update would label the scan directory for that shell).
out=$("$(dirname "$0")/../target/debug/initconvert-gen" --config "$W/uinitconverter.conf" reload 2>&1)
case "$out" in "reloaded by initconvertd"*) ok "initconvert-gen reload through initconvertd" ;; *) bad "initconvert-gen reload: $out" ;; esac
expect_state hello.service active/running

section "timers"
expect_state tick.timer active/waiting
sleep 6
n=$(wc -l < "$R/tick.out" 2>/dev/null || echo 0)
[ "$n" -ge 2 ] && ok "OnBootSec + OnUnitActiveSec fired $n times" || bad "tick.timer fired $n times"
n=$(wc -l < "$R/cal.out" 2>/dev/null || echo 0)
[ "$n" -ge 1 ] && ok "OnCalendar fired $n times" || bad "cal.timer fired $n times"
[ -s "$R/persist.out" ] && ok "Persistent= caught up a missed run" || bad "persist.timer did not catch up"
expect_eq "Triggers" "$(prop cal.timer Unit Triggers)" "1 cal.service"
expect_eq "TriggeredBy" "$(prop cal.service Unit TriggeredBy)" "1 cal.timer"
call StartUnit ss later.timer replace
expect_state later.timer active/waiting
next=$(prop later.timer Timer NextElapseUSecRealtime)
[ "$next" -ge 4070800000000000 ] && ok "far-future NextElapseUSecRealtime=$next" || bad "later.timer next=$next"
call StartUnit ss refused.timer replace
# Apart: what two processes write to the log at once mixes within a line.
sleep 0.5
call StartUnit ss refused.path replace
sleep 5
expect_state refused.timer active/waiting
expect_eq "a refused start is no trigger" "$(prop refused.timer Timer LastTriggerUSec) $(cat "$W/state/timers/refused.timer")" "1000000000000000 1000000000000000"
grep -q 'uinitconverter\[refused.timer\]: starting no-such-unit.service failed' "$W/svscan.log" && ok "the timer says that its start was refused" || bad "refused.timer says nothing"
expect_eq "the path unit says it once, not at every try" "$(grep -c 'uinitconverter\[refused.path\]: .*no-such-unit.service' "$W/svscan.log")" 1
call StopUnit ss refused.timer replace
call StopUnit ss refused.path replace
n=$(lines "$R/persist.out")
t0=$(date +%s%6N)
call StartUnit ss fresh.timer replace
expect_state fresh.timer active/waiting
x=$(cat "$W/state/timers/fresh.timer" 2>/dev/null || echo 0)
[ "$x" -ge "$t0" ] && ok "Persistent= counts from its first start" || bad "fresh.timer: stamp $x, started at $t0"
expect_eq "which starts nothing" "$(lines "$R/persist.out") $(prop fresh.timer Timer LastTriggerUSec)" "$n 0"
call StopUnit ss fresh.timer replace
call StartUnit ss atboot.timer replace
wait_file "$R/atboot.out" ran
sleep 1
expect_eq "OnBootSec=0 fires once" "$(lines "$R/atboot.out")" 1
call StopUnit ss atboot.timer replace

section "on-demand instances"
call StartUnit ss inst@a.service replace
expect_state inst@a.service active/running
expect_state prep@a.service active/exited
expect_eq "BindsTo dependency ran first" "$(head -1 "$R/prep.out" 2>/dev/null)" "up a"
$B call $MGR ListUnits | grep -q '"inst@a.service"' && ok "instance listed" || bad "instance not in ListUnits"
# Started outside the database: the daemon wrote the unit it loaded for
# the runner, and a reload loads it again (snapshot.rs, runtime_file).
grep -q 'Instance %i (like user@)' "$R/run/units/inst@a.service/snapshot" 2>/dev/null \
    && ok "the daemon wrote the instance's unit for its runner" || bad "no runtime snapshot of inst@a.service"
sed -i 's/^Description=Instance %i (like user@)$/Description=Instance %i (reloaded)/' "$W/units/inst@.service"
call Reload
grep -q 'Instance %i (reloaded)' "$R/run/units/inst@a.service/snapshot" 2>/dev/null \
    && ok "a reload rewrote it from the unit file" || bad "after a reload: $(grep Description "$R/run/units/inst@a.service/snapshot" 2>&1)"
sed -i 's/^Description=Instance %i (reloaded)$/Description=Instance %i (like user@)/' "$W/units/inst@.service"
call Reload
# s6-svlink -d leaves the instance's logger down unless started too.
[ $journal = no ] && expect_log inst@a.service "instance a up"
call StopUnit ss prep@a.service replace
expect_state inst@a.service inactive/dead
expect_state prep@a.service inactive/dead
expect_eq "ExecStop of the instance ran" "$(tail -1 "$R/prep.out")" "down a"
# A slow stop is logged for the unit that was slow, not for what it binds to
# (user@UID's time was logged as user-runtime-dir@UID's).
call StartUnit ss slowdep@s.service replace
expect_state slowdep@s.service active/exited
call StopUnit ss prep@s.service replace
expect_state prep@s.service inactive/dead
expect_eq "a slow stop is logged for its own unit only" \
    "$(grep -oE 'stopping (slowdep|prep)@s\.service took' "$W/daemon.log")" "stopping slowdep@s.service took"
# logind starts user-runtime-dir@UID, then user@UID (BindsTo= it), without
# waiting: the dependency start must wait for the running job, not run
# ExecStart= a second time (/run/user/UID was mounted twice).
call StartUnit ss prep@d.service replace
call StartUnit ss inst@d.service replace
expect_state inst@d.service active/running
expect_eq "concurrent starts ran prep@d once" "$(grep -cx "up d" "$R/prep.out")" "1"
call StopUnit ss prep@d.service replace
expect_state inst@d.service inactive/dead
# A restart brings back what is bound to the unit, which needs the unit: the
# job must not wait for its own lock. Nor two jobs for each other's.
call StartUnit ss inst@e.service replace
expect_state inst@e.service active/running
call RestartUnit ss prep@e.service replace
expect_state inst@e.service active/running 75
expect_eq "restart of prep@e ran it again" "$(grep -cx "up e" "$R/prep.out")" "2"
call StopUnit ss prep@e.service replace
expect_state prep@e.service inactive/dead
call StartUnit ss ma@1.service replace
call StartUnit ss mb@1.service replace
expect_state ma@1.service active/exited 75
expect_state mb@1.service active/exited 75
expect_eq "units that need each other ran once" "$(sort "$R/mutual.out" | uniq -c | awk '{print $1}' | sort -u)" "1"
call StopUnit ss ma@1.service replace
expect_state ma@1.service inactive/dead
# While s6-svscan can't stat an entry of the scan directory (a failed
# s6-rc-update left one dangling) it aborts every scan and ends no
# supervisor: the stop must not wait for that forever (logind's stop of
# user@0 did, and every sudo after it waited for logind).
call StartUnit ss inst@h.service replace
expect_state inst@h.service active/running
scan=$(readlink -f "$R/live/scandir")
ln -s "$R/no-such-service" "$scan/dangling"
t0=$(date +%s)
call StopUnit ss prep@h.service replace
expect_state prep@h.service inactive/dead 75
t1=$(date +%s)
[ $((t1 - t0)) -lt 12 ] && ok "stop ends while s6-svscan can't scan" || bad "stop with a broken scan directory took $((t1 - t0)) s"
expect_state inst@h.service inactive/dead
grep -q "inst@h.service: s6-svscan did not release" "$W/daemon.log" && ok "the stuck release is logged" || bad "no warning for the stuck release"
# Repaired, the next scan completes and ends the supervisor left behind.
rm -f "$scan/dangling"
s6-svscanctl -an "$scan"
left() { own_procs '^s6-supervise inst@h\.service(/log)?$' | grep -q .; }
tries=25
while [ $tries -gt 0 ] && left; do tries=$((tries - 1)); sleep 0.2; done
left && bad "inst@h's supervisor still runs after the scan directory was repaired" || ok "repaired scan directory ends the leftover supervisor"
# An instance whose service ended on its own loses its supervisor after
# 10 s; its result stays, and so does what requires it.
call StartUnit ss quitter@0.service replace
call StartUnit ss quit@3.service replace
expect_state quitter@0.service active/running
expect_state quit@0.service inactive/dead
expect_state quit@3.service failed/failed
gone() { [ ! -e "$R/run/dyn/$1" ] && ! own_procs "^s6-supervise $1\$" | grep -q .; }
tries=100
while [ $tries -gt 0 ] && ! { gone quit@0.service && gone quit@3.service; }; do tries=$((tries - 1)); sleep 0.2; done
gone quit@0.service && ok "an ended instance's supervisor goes" || bad "quit@0's supervisor still there"
gone quit@3.service && ok "a failed one's too" || bad "quit@3's supervisor still there"
gone quitter@0.service && bad "quitter@0 was removed with quit@0" || ok "what requires it keeps its supervisor"
expect_state quit@0.service inactive/dead
expect_state quit@3.service failed/failed
expect_state quitter@0.service active/running
call StartUnit ss quit@0.service replace
tries=25
while [ $tries -gt 0 ] && [ ! -d "$R/run/dyn/quit@0.service" ]; do tries=$((tries - 1)); sleep 0.2; done
[ -d "$R/run/dyn/quit@0.service" ] && ok "a new start creates it again" || bad "quit@0 not started again"
call StopUnit ss quitter@0.service replace
call ResetFailedUnit s quit@3.service

section "KillMode=control-group"
for u in waitkid.service waitkid@a.service; do
    call StartUnit ss $u replace
    expect_state $u active/running
    sleep 0.5
    t0=$(date +%s%N)
    call StopUnit ss $u replace
    tries=50
    while [ $tries -gt 0 ] && [ "$(state $u)" != inactive/dead ]; do tries=$((tries - 1)); sleep 0.1; done
    ms=$((($(date +%s%N) - t0) / 1000000))
    [ "$(state $u)" = inactive/dead ] && [ $ms -lt 3000 ] && ok "$u: its child got SIGTERM with it, stopped in $ms ms" \
        || bad "$u: $(state $u) after $ms ms (the child got no SIGTERM at the stop's start?)"
done

section "a failed first try with a long RestartSec="
# job TYPE UNIT: runs it, waits up to 10 s for its end; prints "RESULT SECONDS".
job() {
    python3 - "$R/bus" "$1" "$2" <<'EOF'
import re, subprocess, sys, threading, time
bus, member, unit = sys.argv[1:]
b = ["busctl", "--address=unix:path=" + bus]
mon = subprocess.Popen(b + ["monitor", "--match=type='signal',member='JobRemoved'"],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
end = threading.Timer(10, mon.kill)
end.start()
for line in mon.stdout:
    if "Monitoring bus" in line:
        break
t = time.time()
reply = subprocess.run(b + ["call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1",
                            "org.freedesktop.systemd1.Manager", member, "ss", unit, "replace"],
                       stdout=subprocess.PIPE, text=True).stdout
path = reply.split('"')[1] if '"' in reply else "none"
result, ours = "none", False
for line in mon.stdout:
    ours = ours or 'OBJECT_PATH "%s"' % path in line
    m = re.search(r'STRING "(.*)";', line)
    if ours and m and m[1] != unit:
        result = m[1]
        break
print(result, round(time.time() - t, 1))
end.cancel()
mon.kill()
EOF
}
# ends_soon NAME RESULT "RESULT SECONDS": that result within 3 s.
ends_soon() {
    [ "${3% *}" = "$2" ] && awk "BEGIN { exit !(${3#* } < 3) }" && ok "$1: $3 s" || bad "$1: expected $2 within 3 s, got $3"
}
for i in "" @x; do
    ends_soon "start of a failing Type=simple$i" "done" "$(job StartUnit "again-simple$i.service")"
    expect_state "again-simple$i.service" activating/auto-restart
    n=$(wc -l < "$R/again-simple${i%x}.runs")
    ends_soon "another start doesn't wait for RestartSec=$i" "done" "$(job StartUnit "again-simple$i.service")"
    [ "$(wc -l < "$R/again-simple${i%x}.runs")" -gt "$n" ] && ok "it ran again$i" || bad "it did not run again$i"
    ends_soon "stop during RestartSec=$i" "done" "$(job StopUnit "again-simple$i.service")"
    expect_state "again-simple$i.service" inactive/dead
    ends_soon "start of a failing Type=notify$i" failed "$(job StartUnit "again-notify$i.service")"
    expect_state "again-notify$i.service" activating/auto-restart
    if [ -z "$i" ]; then
        call Reload
        expect_state "again-notify.service" activating/auto-restart
    fi
    ends_soon "its stop$i" "done" "$(job StopUnit "again-notify$i.service")"
    expect_state "again-notify$i.service" inactive/dead
    ends_soon "start with a failing ExecStartPre=$i" failed "$(job StartUnit "again-pre$i.service")"
    expect_state "again-pre$i.service" activating/auto-restart
    ends_soon "its stop$i" "done" "$(job StopUnit "again-pre$i.service")"
    expect_state "again-pre$i.service" inactive/dead
    job StartUnit "again-slow$i.service" > "$W/again-slow.out" &
    slow=$!
    expect_state "again-slow$i.service" activating/start
    ends_soon "a stop doesn't wait for the start$i" "done" "$(sleep 0.3; job StopUnit "again-slow$i.service")"
    wait $slow
    expect_eq "and ends it$i" "$(cut -d' ' -f1 "$W/again-slow.out")" canceled
    expect_state "again-slow$i.service" inactive/dead
    ends_soon "start that fails once$i" failed "$(job StartUnit "again-once$i.service")"
    expect_state "again-once$i.service" active/running 40
done
# A reload while a start beside another one runs, whose first try fails:
# recording it in s6-rc waited for the next try.
again_fails() { printf '[Service]\nType=notify\nExecStart=/bin/sh -c "sleep %s; exit 1"\nRestart=on-failure\nRestartSec=20\n' "$2" > "$W/units/$1.service"; }
again_fails again-notify 1
again_fails again-pre 3
call Reload
call StartUnit ss again-notify.service replace
sleep 0.3
call StartUnit ss again-pre.service replace
sleep 0.3
again_fails again-simple 1
t0=$(date +%s)
call Reload
took=$(($(date +%s) - t0))
[ $took -lt 10 ] && ok "a reload doesn't wait for a next try ($took s)" || bad "a reload took $took s beside a failing start"
for i in notify pre; do
    n=$(s6-svstat -o wantedup "$R/live/servicedirs/again-$i.service")
    expect_eq "again-$i.service is still tried again after the reload" "$n" true
    call StopUnit ss again-$i.service replace
    expect_state again-$i.service inactive/dead
done
tries=30
while [ $tries -gt 0 ] && ! s6-rc -l "$R/live" -b -a list | grep -qx again-once.service; do tries=$((tries - 1)); sleep 0.2; done
[ $tries -gt 0 ] && ok "recorded in s6-rc once it is ready" || bad "again-once.service is not in s6-rc -a list"
for i in "" @x; do call StopUnit ss "again-once$i.service" replace; expect_state "again-once$i.service" inactive/dead; done
s6-rc -l "$R/live" -b -a list | grep '^again-.*service$' && bad "left up in s6-rc" || ok "none left up in s6-rc"

section "conflicts"
expect_state winner.service active/running
expect_state loser.service inactive/dead
call StartUnit ss loser.service replace
expect_state loser.service active/running
call RestartUnit ss winner.service replace
expect_state loser.service inactive/dead

section "Service= sockets"
call StartUnit ss vl.service replace
expect_state vl.service active/running
expect_eq "socket found via Service=" "$(cat "$R/vl.out" 2>/dev/null)" "fds=1 names=varlink"

section "logind shutdown request"
call StartUnit ss poweroff.target replace-irreversibly
sleep 0.5
[ -e "$R/poweroff-requested" ] && ok "poweroff.target ran POWEROFF_CMD" || bad "poweroff.target did nothing"

section "OnFailure= / FailureAction="
call StartUnit ss upd.service replace
sleep 2
expect_eq "OnFailure= unit ran" "$(cat "$R/cleanup.out" 2>/dev/null)" "cleaned"
[ -e "$R/reboot-requested" ] && ok "FailureAction=reboot ran REBOOT_CMD" || bad "FailureAction did nothing"

if [ $journal = no ]; then
if [ $journal = no ]; then
    section "the syslog daemon's unit"
    d=$W/syslog-sv
    mkdir -p "$d"
    printf '#!/bin/sh\ntrap "echo hup >> %s" HUP\nwhile :; do sleep 0.1; done\n' "$R/syslog.out" > "$d/run"
    chmod +x "$d/run"
    pid() { s6-svstat -o pid "$d"; }
    call ReloadUnit ss rsyslog.service replace && bad "a reload without the daemon" || ok "no reload without the daemon"
    s6-svlink "$(readlink -f "$R/live/scandir")" "$d" syslog
    s6-svwait -u -t 5000 "$d"
    sleep 0.3
    x=$(pid)
    call ReloadUnit ss rsyslog.service replace && ok "logrotate's reload" || bad "logrotate's reload"
    wait_file "$R/syslog.out" hup && ok "reaches the daemon" || bad "no SIGHUP for the daemon"
    call RestartUnit ss rsyslog.service replace && bad "a restart is taken" || ok "a restart is refused"
    call SetUnitProperties 'sba(sv)' syslog-ng.service true 1 Markers as 1 +needs-restart
    call EnqueueMarkedJobs
    sleep 0.5
    expect_eq "an update of the other daemon" "$(pid)" "$x"
    call SetUnitProperties 'sba(sv)' rsyslog.service true 1 Markers as 1 +needs-restart
    call EnqueueMarkedJobs
    sleep 2
    [ "$(pid)" != "$x" ] && [ "$(s6-svstat -o up "$d")" = true ] && ok "its own update restarts it" || bad "after an update: PID $x, now $(pid)"
    expect_eq "its unit stays inactive" "$(state rsyslog.service)" inactive/dead
    s6-svunlink "$(readlink -f "$R/live/scandir")" syslog
fi

section "s6-log"
expect_log hello.service "hello from"
else
section "journal stream"
f=$(grep -l "^sh\$" "$R"/journal/*.log 2>/dev/null | xargs grep -l "hello.service" 2>/dev/null | head -1)
if [ -n "$f" ] && head -7 "$f" | tr '\n' ' ' | grep -q "^sh hello.service 6 1 0 0 0 " && grep -q "hello from" "$f"; then
    ok "service output arrives on the journal stream with the stdout header"
else
    bad "no journal stream for hello.service: $(ls "$R/journal" | wc -l) streams"
fi
fi

section "path units"
expect_state watch.path active/waiting
touch "$R/flag"
sleep 3
expect_eq "PathExists= started the unit" "$(head -1 "$R/watch.out" 2>/dev/null)" "started"
touch "$R/lvl-flag"
touch "$R/chgdir/file1"
sleep 3
[ -s "$R/chg.out" ] && ok "PathChanged= started the unit" || bad "PathChanged= did nothing"
expect_eq "path Triggers" "$(prop chg.path Unit Triggers)" "1 chg.service"
expect_eq "MakeDirectory= with DirectoryMode=" "$(stat -c %a "$R/chgdir" "$R/mkdir/new/dir" | tr '\n' ' ')" "770 770 "
expect_eq "nothing changes behind a planted symlink" "$(stat -c %a "$R/mkdir-target")$(ls "$R/mkdir-target")" "700"

section "systemd-run"
SR=""
if [ -n "${SYSTEMD_ROOT:-}" ]; then SR=$SYSTEMD_ROOT/usr/bin/systemd-run; elif command -v systemd-run >/dev/null; then SR=$(command -v systemd-run); fi
if [ -n "$SR" ]; then
    run_sr() { SYSTEMCTL=$SR "$(dirname "$0")/systemctl.sh" "$@"; }
    out=$(run_sr --unit=sr-wait --wait /bin/sh -c 'echo ran > '"$R"'/sr.out; exit 3' 2>&1); rc=$?
    case "$out" in *"status=3"*) ok "systemd-run --wait reports the exit status" ;; *) bad "systemd-run --wait: rc=$rc $out" ;; esac
    expect_eq "transient service ran" "$(cat "$R/sr.out" 2>/dev/null)" "ran"
    run_sr --unit=sr-long /bin/sleep 1000 >/dev/null 2>&1 && ok "systemd-run started sr-long" || bad "systemd-run sr-long"
    expect_state sr-long.service active/running
    expect_eq "UnitFileState transient" "$(prop sr-long.service Unit UnitFileState)" "transient"
    call StopUnit ss sr-long.service replace
    sleep 0.5
    # Like systemd, a stopped transient unit is unloaded.
    $B call $MGR GetUnit s sr-long.service >/dev/null 2>&1 && bad "sr-long still loaded" || ok "stopped transient unit unloaded"
    [ ! -e "$R/transient/sr-long.service" ] && ok "transient unit file removed" || bad "transient file left behind"
    # A stop that doesn't get it down (its supervisor is held): checked below.
    run_sr --unit=sr-held -p TimeoutStopSec=1 /bin/sleep 1000 >/dev/null 2>&1
    expect_state sr-held.service active/running
    held=$(s6-svstat -o pid "$R/live/scandir/sr-held.service")
    held_sv=$(ps -o ppid= -p "$held" | tr -d ' ')
    kill -STOP "$held_sv"
    jobs StopUnit:sr-held.service 10 > "$W/held.out" 2>&1 &
    held_job=$!
    # A confinement that the unit wouldn't get fails the call, in the D-Bus
    # types systemd-run sends; what confines nothing doesn't.
    for p in SystemCallFilter=@system-service RestrictAddressFamilies=AF_UNIX RestrictNamespaces=yes \
        IPAddressDeny=any DeviceAllow=/dev/null PrivateTmp=disconnected InaccessibleDirectories=/home \
        KeyringMode=private TemporaryFileSystem=/var; do
        out=$(run_sr --unit=sr-refused -p "$p" /bin/sh -c 'echo ran > '"$R"'/srr.out' 2>&1)
        case "$out" in *"${p%%=*}"*"not supported"*) ok "transient $p is refused" ;; *) bad "transient $p: $out" ;; esac
    done
    out=$(run_sr --unit=sr-refused -p RootDirectory=/x -p ReadOnlyPaths=+/etc /bin/true 2>&1)
    case "$out" in *ReadOnlyPaths*"not supported"*) ok "a + path below RootDirectory= is refused" ;; *) bad "+ path: $out" ;; esac
    out=$(run_sr --unit=sr-refused -p ProtectProc=invisble /bin/true 2>&1)
    case "$out" in *"Invalid value"*ProtectProc*) ok "an unknown word is refused" ;; *) bad "ProtectProc=invisble: $out" ;; esac
    [ ! -e "$R/srr.out" ] && [ ! -e "$R/transient/sr-refused.service" ] \
        && ok "a refused unit isn't started" || bad "a refused unit left something behind"
    run_sr --unit=sr-other --wait -p StandardOutput=file:"$R/sro.file" -p StandardError=append:"$R/sro.file" \
        -p SuccessExitStatus=3 -p CPUAffinity=0 -p RestrictNamespaces=no -p KeyringMode=inherit \
        -p RestrictFileSystems= -p RestrictNetworkInterfaces= -p SELinuxContext=- -p AppArmorProfile=- \
        -p SmackProcessLabel=- -p MountFlags=slave -p RuntimeMaxSec=1h -p MemorySwapMax=1G \
        /bin/sh -c 'echo ran > '"$R"'/sro.out' >/dev/null 2>&1
    expect_eq "transient service with settings that are left out" "$(cat "$R/sro.out" 2>/dev/null)" "ran"
    run_sr --unit=sr-dyn --wait -p DynamicUser=yes -p User="$(id -un)" -p ProtectSystem=full -p ProtectHome=tmpfs \
        /bin/sh -c 'grep NoNewPrivs /proc/self/status > '"$R"'/sr-dyn.out' >/dev/null 2>&1
    expect_eq "DynamicUser= brings what it implies" "$(tr -d '\t' < "$R/sr-dyn.out" 2>/dev/null)" \
        "NoNewPrivs:1"
    run_sr --unit=sr-timer --on-active=1 /bin/sh -c 'echo fired > '"$R"'/srt.out' >/dev/null 2>&1 \
        && ok "systemd-run --on-active created a timer" || bad "systemd-run --on-active"
    sleep 4
    expect_eq "transient timer fired its service" "$(cat "$R/srt.out" 2>/dev/null)" "fired"
    # What the systemd RPM's file trigger runs after a package update.
    sc() { SYSTEMCTL=$(dirname "$SR")/systemctl "$(dirname "$0")/systemctl.sh" "$@"; }
    old=$(prop hello.service Service MainPID)
    sc set-property hello.service Markers=+needs-restart >/dev/null 2>&1 \
        && ok "systemctl set-property Markers" || bad "systemctl set-property Markers"
    sc enqueue-marked >/dev/null 2>&1 && ok "systemctl enqueue-marked" || bad "systemctl enqueue-marked"
    sleep 0.5
    new=$(prop hello.service Service MainPID)
    [ "$old" != "$new" ] && [ "$new" != 0 ] && ok "enqueue-marked restarted hello ($old -> $new)" || bad "enqueue-marked: $old -> $new"
    # What the file trigger for user units runs (systemd-update-helper
    # user-reload-restart): reload user@*.service, then reach each user
    # manager through systemd-run -PGq --wait ... systemd-stdio-bridge.
    call StartUnit ss notreload.service replace
    expect_state notreload.service active/running
    expect_eq "ReloadSignal property" "$(prop notreload.service Service ReloadSignal)" "10"
    expect_eq "systemctl list-units by pattern" "$(sc list-units 'notrel*' --legend=no --plain 2>&1 | cut -d' ' -f1)" "notreload.service"
    sc reload 'notrel*.service' >/dev/null 2>&1 && ok "systemctl reload with a glob" || bad "systemctl reload notrel*"
    expect_eq "notify-reload waits for READY=1" "$(cat "$R/notreload.out" 2>/dev/null)" "reloaded"
    expect_state notreload.service active/running
    expect_eq "systemd-run -PGq --wait pipes stdio" "$(echo piped | timeout 30 env SYSTEMCTL="$SR" "$(dirname "$0")/systemctl.sh" -PGq --wait /bin/cat 2>&1)" "piped"
    expect_eq "a lone ; is an argument, not a second command" "$(timeout 30 env SYSTEMCTL="$SR" "$(dirname "$0")/systemctl.sh" -PGq --wait -p Type=oneshot /bin/echo a ";" +/bin/echo b 2>&1)" "a ; +/bin/echo b"
    # stdin and stdout one socket, as sd-bus's unixexec socketpair for
    # systemctl --user -M UID@: both must reach the unit.
    out=$(SYSTEMCTL=$SR timeout 30 python3 -c '
import socket, subprocess, sys
a, b = socket.socketpair()
p = subprocess.Popen(sys.argv[1:], stdin=b, stdout=b, stderr=subprocess.DEVNULL)
b.close()
a.sendall(b"piped\n")
a.shutdown(socket.SHUT_WR)
print(a.makefile().read().strip())
p.wait()
' "$(dirname "$0")/systemctl.sh" -PGq --wait /bin/sed 's/^/got /')
    expect_eq "systemd-run -P with stdin and stdout one socket" "$out" "got piped"
    # A start that fails before the unit is an instance: its stored stdio must
    # not hold the caller's pipe, or dnf waits for good on a scriptlet's output.
    # Reads through a pipe that ends only when every holder has closed it.
    timeout 40 sh -c 'SYSTEMCTL=$1 "$2" --unit=sr-dead -p Requires=bad.service -PGq --wait /bin/true 2>/dev/null; :' sh "$SR" "$(dirname "$0")/systemctl.sh" | cat >/dev/null &
    sr_pipe=$!
    i=0; while kill -0 "$sr_pipe" 2>/dev/null && [ $i -lt 50 ]; do sleep 0.5; i=$((i+1)); done
    if kill -0 "$sr_pipe" 2>/dev/null; then bad "failed transient start keeps the pipe open"; kill "$sr_pipe" 2>/dev/null; else ok "failed transient start releases the pipe"; fi
    i=0; while [ -e "$R/transient/sr-dead.service" ] && [ $i -lt 60 ]; do sleep 0.5; i=$((i+1)); done
    [ ! -e "$R/transient/sr-dead.service" ] && ok "failed transient start is unloaded" || bad "sr-dead.service left behind"
    # The failed sr-wait.service stays loaded; a reload must not put it into
    # the s6-rc database (its service directory collided with the daemon's).
    call Reload && ok "daemon-reload with a failed transient unit loaded"
    expect_state hello.service active/running
    expect_state tick.timer active/waiting
else
    echo "SKIP systemd-run (set SYSTEMD_ROOT or install systemd-run)"
fi

section "failure propagation"
expect_state bad.service failed/failed
expect_state after-bad.service active/running
call StartUnit ss consumer.service replace
expect_state consumer.service active/running
out=$($B call $MGR StartUnit ss needs-bad.service replace 2>&1)
sleep 1
expect_state needs-bad.service inactive/dead
touch "$R/bad-ok"
call StartUnit ss needs-bad.service replace
expect_state needs-bad.service active/running
expect_state bad.service active/exited

section "a mount that failed"
expect_state on-mount.service inactive/dead
expect_eq "the boot tried it once" "$(lines "$R/mount.out")" 1
call StartUnit ss late-mount.service replace >/dev/null
for _ in $(seq 50); do [ "$(lines "$R/mount.out")" -ge 2 ] && break; sleep 0.1; done
expect_state late-mount.service inactive/dead
[ "$(lines "$R/mount.out")" -ge 2 ] && ok "a start tries the mount again" || bad "mount(8) ran $(lines "$R/mount.out") times"
touch "$R/mount-ok"
for u in on-mount late-mount; do
    call StartUnit ss "$u.service" replace
    expect_state "$u.service" active/running
done

call StartUnit ss dev-shm.mount replace
expect_state dev-shm.mount active/mounted
for k in dependency-failed start-failed; do
    echo x > "$R/run/units/dev-shm.mount/$k"
    call StartUnit ss dev-shm.mount replace
    sleep 0.3
    [ ! -e "$R/run/units/dev-shm.mount/$k" ] && ok "a mounted unit's $k is over" || bad "$k of a mounted unit stays"
done
$L -b -d change dev-shm.mount || bad "s6-rc can't take dev-shm.mount down"

section "conditions are re-checked on start"
call StartUnit ss cond2.service replace
expect_state cond2.service inactive/dead
touch "$R/cond-flag"
call StartUnit ss cond2.service replace
expect_state cond2.service active/running

section "states as systemd shows them"
# A oneshot with RemainAfterExit= that its condition skipped is inactive, so
# a later start checks the condition again (it was "active (exited)", and
# the start did nothing).
for u in shown-cond.service shown-cond@a.service; do
    out="$R/shown-cond.out"
    [ $u = shown-cond.service ] || out="$R/shown-cond@.out"
    rm -f "$R/shown-cond-flag"
    call StartUnit ss $u replace
    expect_state $u inactive/dead
    expect_eq "$u: ConditionResult" "$(prop $u Unit ConditionResult)" "false"
    touch "$R/shown-cond-flag"
    call StartUnit ss $u replace
    expect_state $u active/exited
    expect_eq "$u: ran once" "$(cat "$out" 2>/dev/null)" "ran"
    call StopUnit ss $u replace
    expect_state $u inactive/dead
done
# What a change that isn't the daemon's (the boot's) is starting.
$L -u change shown-long.service shown-one.service shown-skip.service shown-after.service >/dev/null 2>&1 &
hold=$!
expect_state shown-long.service activating/start
expect_state shown-one.service activating/start
expect_state shown-skip.service inactive/dead
expect_state shown-after.service inactive/dead
$B call $MGR ListUnitsByNames as 1 shown-long.service | grep -q '"activating" "start"' && ok "in the unit list too" || bad "ListUnitsByNames: $($B call $MGR ListUnitsByNames as 1 shown-long.service)"
kill -0 $hold 2>/dev/null && ok "the change was still running" || bad "the change ended early"
touch "$R/shown-ready"
wait $hold
expect_eq "the change's exit code" "$?" "0"
expect_state shown-long.service active/running
expect_state shown-one.service active/exited
expect_state shown-skip.service inactive/dead
expect_state shown-after.service active/running
$L -d change shown-long.service shown-one.service shown-skip.service
expect_state shown-long.service inactive/dead
expect_state shown-one.service inactive/dead

section "a stop ends a start of another change"
# `systemctl stop` of a unit that the boot's change was starting said "done",
# and the unit came up all the same.
$L -u change endst-notify.service endst-notify-req.service endst-oneshot.service endst-oneshot-req.service endst-after.service > "$W/endst.out" 2>&1 &
hold=$!
expect_state endst-notify.service activating/start
expect_state endst-oneshot.service activating/start
call StopUnit ss endst-notify.service replace
expect_state endst-notify.service inactive/dead
expect_eq "Result of a longrun" "$(prop endst-notify.service Service Result)" "success"
expect_eq "its stop commands" "$(cat "$R/endst-notify.out" 2>/dev/null)" "post success"
kill -0 $hold 2>/dev/null && ok "the change goes on" || bad "the change ended: $(cat "$W/endst.out")"
expect_state endst-oneshot.service activating/start
call StopUnit ss endst-oneshot.service replace
# As systemd shows a oneshot ended by the stop's signal.
expect_state endst-oneshot.service failed/failed
expect_eq "Result of a oneshot" "$(prop endst-oneshot.service Service Result)" "signal"
expect_eq "its stop commands" "$(cat "$R/endst-oneshot.out" 2>/dev/null)" "post signal"
tries=50
while [ $tries -gt 0 ] && kill -0 $hold 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
[ $tries -gt 0 ] && ok "the change ended" || { bad "the change still runs"; kill $hold; }
wait $hold
expect_eq "the change's exit code" "$?" "0"
expect_state endst-after.service active/running
expect_state endst-notify-req.service inactive/dead
expect_state endst-oneshot-req.service inactive/dead
expect_state endst-notify.service inactive/dead
[ -z "$(find "$R/run/units" -name park-requested)" ] && ok "no request left behind" || bad "park-requested left"
# A later start of what requires them starts them too, and a stop is a stop.
touch "$R/endst-ready"
call StartUnit ss endst-notify-req.service replace
expect_state endst-notify-req.service active/running
expect_state endst-notify.service active/running
: > "$R/endst-notify.out"
call StopUnit ss endst-notify.service replace
expect_state endst-notify.service inactive/dead
expect_state endst-notify-req.service inactive/dead
expect_eq "stop commands once it ran" "$(tr '\n' ' ' < "$R/endst-notify.out")" "stop post success "
# Parked, then stopped by s6-rc: its commands ran at the first stop.
rm -f "$R/endst-ready" "$R/endst-notify.out"
$L -u change endst-notify.service > /dev/null 2>&1 &
hold=$!
expect_state endst-notify.service activating/start
call StopUnit ss endst-notify.service replace
expect_state endst-notify.service inactive/dead
wait $hold
$L -b -d change endst-notify.service endst-oneshot.service endst-after.service
expect_eq "stop commands ran once" "$(cat "$R/endst-notify.out" 2>/dev/null)" "post success"

if [ -n "${held_job:-}" ]; then
    section "a stop that fails"
    wait "$held_job"
    expect_eq "its job" "$(cat "$W/held.out")" timeout
    expect_state sr-held.service active/running
    [ -e "$R/transient/sr-held.service" ] && [ -e "$R/live/scandir/sr-held.service/run" ] && ok "the unit stays" || bad "sr-held.service is gone"
    kill -CONT "$held_sv"
    expect_eq "a start waits for the process that ends" "$(jobs StartUnit:sr-held.service)" "done"
    x=$(s6-svstat -o pid "$R/live/scandir/sr-held.service")
    [ "$x" -gt 0 ] && [ "$x" != "$held" ] && ok "and is a new one" || bad "PID $held before, $x now"
    expect_eq "the next stop" "$(jobs StopUnit:sr-held.service)" "done"
    [ ! -e "$R/transient/sr-held.service" ] && ok "removes it" || bad "sr-held.service stays"
fi

section "stops that take their time"
call StartUnit ss slowpost.service replace &
call StartUnit ss deaf.service replace &
call StartUnit ss hangstop.service replace
expect_state deaf.service active/running
jobs StopUnit:deaf.service > "$W/deaf.out" &
x=$!
jobs StopUnit:hangstop.service > "$W/hangstop.out" &
expect_eq "a start during ExecStopPost=" "$(jobs StartUnit:latestart.service 1 StartUnit:latestart.service)" "done done"
expect_state latestart.service active/running
wait $x $!
expect_eq "the stop of a service that ignores SIGTERM" "$(cat "$W/deaf.out") $(cat "$R/deaf.out")" "done post"
in_s6rc deaf.service && bad "s6-rc has it up" || ok "s6-rc has it down"
expect_eq "TimeoutStopSec= ends the ExecStop= list" "$(cat "$W/hangstop.out") $(cat "$R/hangstop.out")" "done post"
expect_state hangstop.service inactive/dead
wait
expect_state slowpost.service inactive/dead 50
expect_eq "an ExecStopPost= of 7 s, once" "$(tr '\n' ' ' < "$R/slowpost.out")" "run post "

section "RemainAfterExit= of a service that isn't a oneshot"
for u in remain remain@a; do
    f="$R/${u%a}.out"
    call StartUnit ss $u.service replace
    expect_state $u.service active/exited
    expect_eq "no main process" "$(prop $u.service Service MainPID) $(prop $u.service Service ExecMainCode)" "0 1"
    call KillUnit ssi $u.service main 9 && bad "main of $u" || ok "none to kill"
    expect_eq "another start" "$(jobs StartUnit:$u.service)" "done"
    expect_eq "reload, restart, stop" "$(jobs ReloadUnit:$u.service RestartUnit:$u.service 1.5 StopUnit:$u.service)" "done done done"
    expect_state $u.service inactive/dead
    expect_eq "what $u ran" "$(tr '\n' ' ' < "$f")" "run reload none stop none post success run stop none post success "
done
call StartUnit ss remain.service replace
expect_state remain.service active/exited
: > "$R/remain.out"
$L -b -d change remain.service
expect_eq "stopped by s6-rc" "$(tr '\n' ' ' < "$R/remain.out")" "stop none post success "
call StartUnit ss remain-usr1.service replace
expect_state remain-usr1.service active/running
sleep 0.3
x=$(date +%s)
expect_eq "a stop with another KillSignal=" "$(jobs StopUnit:remain-usr1.service)" "done"
expect_eq "KillSignal= reaches the main process" "$(cat "$R/remain-usr1.out")" usr1
: > "$R/remain-usr1.quick"
call StartUnit ss remain-usr1.service replace
expect_state remain-usr1.service active/exited
call StopUnit ss remain-usr1.service replace
expect_state remain-usr1.service inactive/dead
[ $(($(date +%s) - x)) -lt 10 ] && ok "and ends the wait after it" || bad "the stops took $(($(date +%s) - x)) s"
call StartUnit ss remain-fork.service replace
expect_state remain-fork.service active/running
wait_file "$R/remain-fork.out" end
expect_state remain-fork.service active/exited
call StopUnit ss remain-fork.service replace
expect_state remain-fork.service inactive/dead
call StartUnit ss remain-bad.service replace
expect_state remain-bad.service failed/failed
call StartUnit ss remain-sock.socket replace
call StartUnit ss remain-sock.service replace
expect_state remain-sock.service active/exited
expect_eq "LISTEN_PID is the service's own" "$(cat "$R/remain-sock.out")" "1 0"

section "job queue"
call StartUnit ss slow.service replace &
sleep 0.3
job=$($B call $MGR RestartUnit ss slow.service replace | cut -d'"' -f2)
jid=${job##*/}
$B get-property $DEST "$job" org.freedesktop.systemd1.Job State | grep -q waiting && ok "second job waits for the first" || bad "job not queued"
$B call $MGR CancelJob u "$jid" >/dev/null 2>&1 && ok "CancelJob on a queued job" || bad "CancelJob failed"
wait
# logind polls its stop jobs this way and lets a user go only on
# UnknownObject; NoSuchJob kept users "closing" forever.
if command -v dbus-send >/dev/null; then
    tries=30
    while [ $tries -gt 0 ]; do
        e=$(dbus-send --bus="unix:path=$R/bus" --print-reply --dest=$DEST "$job" \
            org.freedesktop.DBus.Properties.Get string:org.freedesktop.systemd1.Job string:State 2>&1)
        case $e in *Error.UnknownObject*) break ;; esac
        tries=$((tries - 1)); sleep 0.2
    done
    case $e in
        *Error.UnknownObject*) ok "finished job's object is UnknownObject" ;;
        *) bad "finished job's object: $e" ;;
    esac
else
    echo "SKIP finished job's object (no dbus-send)"
fi

# The first start still ends when the last comes, which takes the waiting stop's
# place. It merged into the first one, which the stop had canceled.
for i in 1 2; do
    expect_eq "a start after a stop that ended a start" \
        "$(jobs StartUnit:requeue.service 0.3 StopUnit:requeue.service 0.4 StartUnit:requeue.service)" "canceled canceled done"
    expect_state requeue.service active/running
    call StopUnit ss requeue.service replace
    expect_state requeue.service inactive/dead
done
expect_eq "a start after a stop that ran" \
    "$(jobs StartUnit:requeue.service 1.5 StopUnit:requeue.service 0.3 StartUnit:requeue.service)" "done done done"
expect_state requeue.service active/running
call StopUnit ss requeue.service replace
# Starts behind a running one are that one, also beside one that was canceled.
expect_eq "starts that merge" \
    "$(jobs StartUnit:counted.service 0.2 StartUnit:counted.service cancel:2 StartUnit:counted.service)" "done canceled done"
expect_eq "ran once" "$(lines "$R/counted.out")" 1

section "reload-or-restart"
for u in crashed crashed@a; do
    call StartUnit ss $u.service replace
    expect_state $u.service active/running
    pid=$(prop $u.service Service MainPID)
    : > "$R/crashed.out"
    expect_eq "reload-or-restart of $u" "$(jobs ReloadOrRestartUnit:$u.service)" "done"
    expect_eq "reloads what runs" "$(cat "$R/crashed.out") $(prop $u.service Service MainPID)" "${u%a} $pid $pid"
    kill -9 "$pid"
    expect_state $u.service failed/failed
    expect_eq "reload-or-try-restart of a crashed $u" "$(jobs ReloadOrTryRestartUnit:$u.service)" "done"
    expect_state $u.service failed/failed
    expect_eq "reload-or-restart of a crashed $u" "$(jobs ReloadOrRestartUnit:$u.service)" "done"
    expect_state $u.service active/running
    expect_eq "without a reload" "$(lines "$R/crashed.out")" 1
done

section "kill --kill-whom="
for u in crashed crashed@a; do
    pid=$(prop $u.service Service MainPID)
    e=$(call KillUnit ssi $u.service nobody 9) && bad "an unknown whom kills" || expect_eq "an unknown whom" "$e" "Call failed: Invalid whom argument: nobody"
    e=$(call KillUnit ssi $u.service control 9) && bad "control kills" || expect_eq "no control process" "$e" "Call failed: No control process to kill"
    expect_eq "the service runs on" "$(prop $u.service Service MainPID)" "$pid"
    call KillUnit ssi $u.service main 9 && ok "main of $u" || bad "main of $u"
    expect_state $u.service failed/failed
    e=$(call KillUnit ssi $u.service main 9) && bad "main of a dead service" || expect_eq "without a main process" "$e" "Call failed: No main process to kill"
    call KillUnit ssi $u.service "" 9 && ok 'an empty whom is "all"' || bad "an empty whom"
    call ResetFailedUnit s $u.service
    call StopUnit ss $u.service replace
done
call KillUnit ssi mk-main.service main 10 && bad "main of a skipped service" || ok "a skipped service has no main process"
expect_state mk-main.service inactive/dead

section "notify socket"
nsock_path() { cat "$R/run/units/nsock.service/notify" 2>/dev/null; }
rm -f "$R/nsock.crash"
call StartUnit ss nsock.service replace
expect_state nsock.service active/running
first=$(nsock_path)
[ -S "$first" ] && ok "a notify socket for the run" || bad "no notify socket at '$first'"
: > "$R/nsock.crash"
expect_state nsock.service failed/failed
[ ! -e "${first%/*}" ] && ok "gone after a crash" || bad "left after a crash: $first"
rm -f "$R/nsock.crash"
call ResetFailedUnit s nsock.service
call StartUnit ss nsock.service replace
expect_state nsock.service active/running
second=$(nsock_path)
[ -S "$second" ] && [ "$second" != "$first" ] && ok "another one for the next run" || bad "notify socket of the next run: '$second'"
call StopUnit ss nsock.service replace
expect_state nsock.service inactive/dead
[ ! -e "${second%/*}" ] && ok "gone after a stop" || bad "left after a stop: $second"

section "start timeout"
call StartUnit ss extend.service replace
expect_state extend.service active/running 40
call StartUnit ss noextend.service replace
expect_state noextend.service failed/failed 40
expect_eq "start timeout result" "$(prop noextend.service Service Result)" "timeout"
call StopUnit ss extend.service replace
call ResetFailedUnit s noextend.service

section "fd store"
call StartUnit ss fdkeep.service replace
expect_state fdkeep.service active/running
n=$(lines "$R/fdkeep.out")
call RestartUnit ss fdkeep.service replace
sleep 1
expect_eq "FDSTORE=1 fd handed back after restart" "$(last_new "$R/fdkeep.out" "$n")" "start names=kept"
i1=$(stat -c %i "$R/test.sock")
call RestartUnit ss sock.service replace
sleep 1
# With RemoveOnStop=, as cups.socket: a restart is not a stop.
expect_eq "listening socket kept across restart" "$(stat -c %i "$R/test.sock" 2>&1)" "$i1"
# Stopped and started without initconvertd: a new socket at the path.
$L -d change sock.service
[ ! -e "$R/test.sock" ] && ok "RemoveOnStop= with s6-rc -d" || bad "$R/test.sock still there after s6-rc -d"
$L -u change sock.service
sleep 1
i1=$(stat -c %i "$R/test.sock")
python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])' "$R/test.sock" \
    && ok "s6-rc -u binds the socket anew" || bad "can't connect to $R/test.sock after s6-rc -u"

section "D-Bus activation"
$B emit /org/freedesktop/DBus org.freedesktop.systemd1.Activator ActivationRequest s act.service
sleep 1.5
[ ! -e "$R/act.out" ] && ok "forged ActivationRequest ignored" || bad "forged ActivationRequest started act.service"
$B --timeout=3 call org.example.Act / org.example.Act Ping >/dev/null 2>&1
sleep 1
expect_eq "real activation through the bus" "$(cat "$R/act.out" 2>/dev/null)" "activated"
# No SystemdService=: dbus-broker-launch starts a transient unit through
# StartTransientUnit (its own cgroup), dbus-daemon runs Exec= itself.
$B --timeout=3 call org.example.Trans / org.example.Trans Ping >/dev/null 2>&1
sleep 1
expect_eq "activation without SystemdService= ran Exec=" "$(cat "$R/trans.out" 2>/dev/null)" "transient"
if [ "${SANDBOX_BUS:-daemon}" = broker ]; then
    $B call $MGR ListUnits | grep -q 'dbus-.*org.example.Trans@[0-9]*.service" "[^"]*" "loaded" "active"' &&
        ok "it runs as a transient unit (StartTransientUnit)" || bad "no active transient dbus-*-org.example.Trans@N.service"
fi
t0=$(date +%s)
e=$($B --timeout=20 call org.example.Fail / org.example.Fail Ping 2>&1)
t=$(($(date +%s) - t0))
[ "$t" -lt 10 ] && ok "failed activation answered in ${t}s ($e)" || bad "failed activation took ${t}s ($e)"

# A unit file newer than the last reload. The refusal's reason is in the
# report of that reload; gen, which any user could have run so, isn't started.
printf '[Service]\nExecStart=/bin/sh -c "echo new >> %s/newact.out; exec sleep 1000"\n' "$R" > "$W/units/newact.service"
activate_new() { $B --timeout=10 call org.example.New / org.example.New Ping 2>&1; }
report=$W/state/current/report.txt
e1=$(activate_new)
cp "$report" "$R/report.orig"
printf '    newact.service: a reason only in the report\n' >> "$report"
e2=$(activate_new)
cat "$R/report.orig" > "$report"
[ ! -e "$R/newact.out" ] && ok "activation of a unit newer than the last reload is refused" || bad "newact.service was started ($e1)"
if [ "${SANDBOX_BUS:-daemon}" = daemon ]; then # the broker has an error of its own
    case $e1 in *"the last reload didn't translate it"*) ok "it says that a reload may be needed" ;; *) bad "refused activation: $e1" ;; esac
    case $e2 in *"a reason only in the report"*) ok "the reason is the last reload's, without running gen" ;; *) bad "refused activation: $e2" ;; esac
fi
call Reload
activate_new >/dev/null
sleep 1
expect_eq "after a reload it is started" "$(cat "$R/newact.out" 2>/dev/null)" "new"
call StopUnit ss newact.service replace >/dev/null
rm -f "$W/units/newact.service" "$R/report.orig"
call Reload
# With JOURNAL=no its logger still ran: that held back this and every later
# reload.
s6-rc-db -l "$R/live" list all | grep -q '^newact\.' && bad "a stopped unit that is gone is still in the live database" || ok "a stopped unit that is gone leaves the live database"

section "start beside a busy s6-rc change"
L="s6-rc -l $R/live"
in_s6rc() { $L -a list | grep -qx "$1"; }
# Without this, beside1 waits for the lock, which hold1's change keeps
# until beside1 runs: a deadlock until hold1's start timeout.
$L -u change hold1.service &
hold=$!
sleep 0.5
call StartUnit ss beside1.service replace
expect_state beside1.service active/running
# JOURNAL=no: beside1.service.log is a dependency that is down, as polkit's
# logger was at boot; it has to start beside the change too.
[ $journal = no ] && expect_log beside1.service "beside1 up"
tries=50
while [ $tries -gt 0 ] && kill -0 $hold 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
if kill -0 $hold 2>/dev/null; then
    bad "the holding change did not finish"
    kill $hold
else
    ok "the holding change finished"
fi
wait $hold 2>/dev/null
tries=30
while [ $tries -gt 0 ] && ! in_s6rc beside1.service; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc beside1.service && ok "beside1 recorded in s6-rc afterwards" || bad "beside1 not in s6-rc -a list"
call StopUnit ss beside1.service replace
expect_state beside1.service inactive/dead
in_s6rc beside1.service && bad "beside1 still up in s6-rc after stop" || ok "beside1 down in s6-rc after stop"
# Stopped before s6-rc knew about it: s6-rc -d change would do nothing.
$L -u change hold2.service &
hold=$!
sleep 0.5
timeout 10 $B call $MGR StartUnit ss beside2.service replace >/dev/null 2>&1
expect_state beside2.service active/running
timeout 10 $B call $MGR StopUnit ss beside2.service replace >/dev/null 2>&1
expect_state beside2.service inactive/dead
touch "$R/hold2-ready"
wait $hold
sleep 1.5
in_s6rc beside2.service && bad "beside2 recorded in s6-rc after its stop" || ok "beside2 stopped beside the change stays down"
# A target: its longrun starts beside the change, not after it.
$L -u change hold3.service &
hold=$!
sleep 0.5
timeout 10 $B call $MGR StartUnit ss beside.target replace >/dev/null 2>&1
expect_state beside3.service active/running
if kill -0 $hold 2>/dev/null && ! in_s6rc beside3.service; then
    ok "beside3 started beside the change, s6-rc not told yet"
else
    bad "beside3 not started beside the holding change"
fi
touch "$R/hold3-ready"
wait $hold
tries=30
while [ $tries -gt 0 ] && ! in_s6rc beside3.service; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc beside3.service && ok "beside3 recorded in s6-rc afterwards" || bad "beside3 not in s6-rc -a list"
# -b: the daemon may be recording beside3 in s6-rc right now.
$L -b -d change hold1.service hold2.service hold3.service beside3.service

section "start between another s6-rc's stop and its record of it"
# `s6 set apply` stopped bluetoothd, and D-Bus wanted it again at once: s6-rc
# still had it up, so the daemon only ran s6-svc -u, and then s6-rc wrote it
# down as stopped: bluetoothd ran, inactive for everybody, without its logger.
call StartUnit ss restop.service replace
expect_state restop.service active/running
[ $journal = no ] && restop="restop.service.log" || restop="restop.service"
$L -b -d change $restop &
change=$!
sleep 0.4
kill -STOP $change
s6-svwait -D -t 5000 "$R/live/servicedirs/restop.service"
in_s6rc_now() { $L --no-lock -a list | grep -qx "$1"; }
in_s6rc_now restop.service && ok "s6-rc hasn't written the stop down yet" || bad "s6-rc already has restop down"
call StartUnit ss restop.service replace
s6-svwait -u -t 5000 "$R/live/servicedirs/restop.service" && ok "started meanwhile" || bad "restop not started"
kill -CONT $change
wait $change
tries=30
while [ $tries -gt 0 ] && ! in_s6rc_now restop.service; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc_now restop.service && ok "restop recorded in s6-rc afterwards" || bad "restop runs, but s6-rc has it down"
expect_state restop.service active/running
if [ $journal = no ]; then
    in_s6rc_now restop.service.log && ok "its logger runs too" || bad "restop's logger is down"
fi
# While the old process still ends: it isn't the answer to the new start.
old=$(s6-svstat -o pid "$R/live/servicedirs/restop.service")
$L -b -d change $restop &
change=$!
sleep 0.4
call StartUnit ss restop.service replace
wait $change
tries=30
while [ $tries -gt 0 ] && ! in_s6rc_now restop.service; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc_now restop.service && ok "recorded after a start during the stop" || bad "started during the stop, but s6-rc has it down"
expect_state restop.service active/running
new=$(s6-svstat -o pid "$R/live/servicedirs/restop.service")
[ "$new" -gt 0 ] && [ "$new" != "$old" ] && ok "with a new process" || bad "restop's process: $new, was $old"
call StopUnit ss restop.service replace
expect_state restop.service inactive/dead

section "socket started on its own, re-activated on activity"
call StartUnit ss react.socket replace
tries=30
while [ $tries -gt 0 ] && [ ! -s "$R/react.out" ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "starting react.socket ran react.service with the FIFO" "$(cat "$R/react.out" 2>/dev/null)" "-"
expect_state react.service inactive/dead
echo a > "$R/react.fifo"
tries=30
while [ $tries -gt 0 ] && [ "$(wc -l < "$R/react.out")" -lt 2 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "activity on the FIFO started it again" "$(sed -n 2p "$R/react.out")" "a"
expect_state react.service inactive/dead
echo b > "$R/react.fifo"
tries=30
while [ $tries -gt 0 ] && [ "$(wc -l < "$R/react.out")" -lt 3 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "and again" "$(sed -n 3p "$R/react.out")" "b"
# An explicit start while it waits runs it now, without activity.
expect_state react.service inactive/dead
call StartUnit ss react.service replace
tries=30
while [ $tries -gt 0 ] && [ "$(wc -l < "$R/react.out")" -lt 4 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "StartUnit while waiting runs it at once" "$(sed -n 4p "$R/react.out")" "-"
call StopUnit ss react.service replace
expect_state react.service inactive/dead
# The stop closed the held FIFO: without a reader, opening it would block.
timeout 2 sh -c 'echo c > "$1"' sh "$R/react.fifo" 2>/dev/null
sleep 2
expect_eq "stopped: no re-activation" "$(wc -l < "$R/react.out")" "4"
# Started beside a change, it exits and waits for its socket before s6-rc
# is told: recording it must not wait for readiness (systemd-rfkill was
# brought down at boot after s6-rc's timeout).
$L -u change hold4.service &
hold=$!
sleep 0.5
call StartUnit ss react2.socket replace
tries=30
while [ $tries -gt 0 ] && [ ! -s "$R/react2.out" ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "react2.service ran beside the change" "$(cat "$R/react2.out" 2>/dev/null)" "-"
expect_state react2.service inactive/dead
touch "$R/hold4-ready"
wait $hold
tries=30
while [ $tries -gt 0 ] && ! in_s6rc react2.service; do tries=$((tries - 1)); sleep 0.2; done
in_s6rc react2.service && ok "react2 recorded in s6-rc while waiting for its socket" || bad "react2 not in s6-rc -a list"
echo a > "$R/react2.fifo"
tries=30
while [ $tries -gt 0 ] && [ "$(wc -l < "$R/react2.out")" -lt 2 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "and still re-activated on activity" "$(sed -n 2p "$R/react2.out")" "a"
call StopUnit ss react2.service replace
expect_state react2.service inactive/dead
in_s6rc react2.service && bad "react2 still up in s6-rc after stop" || ok "react2 down in s6-rc after stop"
$L -b -d change hold4.service

section "on-demand services"
expect_state lazy.service inactive/dead
expect_state lazydep.service inactive/dead
[ ! -e "$R/lazy.out" ] && [ ! -e "$R/lazydep.out" ] && ok "lazy and lazydep not started at boot" || bad "on-demand services ran at boot"
python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])' "$R/lazy.sock"
expect_state lazy.service active/running
expect_eq "first connection started lazy.service with its socket" "$(cat "$R/lazy.out" 2>/dev/null)" "fds=1"
expect_state lazydep.service active/running
expect_eq "and the on-demand service it requires" "$(cat "$R/lazydep.out" 2>/dev/null)" "started"
# Restarted by a job, not stopped: starts again without activity.
call RestartUnit ss lazy.service replace
expect_state lazy.service active/running
expect_eq "restart runs it at once" "$(lines "$R/lazy.out")" "2"
call StopUnit ss lazy.service replace
expect_state lazy.service inactive/dead
# Stopped, a start by a job does not wait for a connection.
call StartUnit ss lazy.service replace
expect_state lazy.service active/running
expect_eq "StartUnit after stop runs it at once" "$(lines "$R/lazy.out")" "3"
call StopUnit ss lazy.service replace
call StopUnit ss lazydep.service replace

section "BindToDevice="
dev_cli() { python3 -c 'import socket, sys; print(socket.create_connection(("127.0.0.1", int(sys.argv[1])), 10).recv(99).decode())' "$1" 2>&1 | tail -n 1; }
read -r dev_a dev_b dev_c < "$W/dev.ports"
# On demand: the client that starts the service is served, not reset.
expect_eq "BindToDevice=lo: the first client is served" "$(dev_cli "$dev_c")" "dev=lo"
expect_eq "a socket of the same name without it: every interface" "$(dev_cli "$dev_b")" "dev="
# A port moves to the unit with the setting: its held socket is not reused.
printf 'ListenStream=\nListenStream=127.0.0.1:%s\n' "$dev_a" >> "$W/units/dev.socket"
echo "ListenStream=127.0.0.1:$dev_b" >> "$W/units/dev-lo.socket"
call Reload
call RestartUnit ss dev.service replace
tries=30
while [ $tries -gt 0 ] && [ "$(lines "$R/dev.out")" -lt 2 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "a port moved to BindToDevice=lo: bound anew" "$(dev_cli "$dev_b")" "dev=lo"
expect_eq "and the other one still on every interface" "$(dev_cli "$dev_a")" "dev="
echo "BindToDevice=uinitconv-none" >> "$W/units/dev-lo.socket"
call Reload
call RestartUnit ss dev.service replace
expect_state dev.service failed/failed
expect_eq "an interface that is not there: not started" "$(lines "$R/dev.out")" "2"
refused="ConnectionRefusedError: [Errno 111] Connection refused"
expect_eq "and nothing listens" "$(dev_cli "$dev_b")" "$refused"

section "IPAddressDeny= of a socket unit"
echo "BindToDevice=lo" >> "$W/units/dev-lo.socket"
call Reload
call RestartUnit ss dev.service replace
expect_state dev.service active/running
expect_eq "without it the port is open" "$(dev_cli "$dev_b")" "dev=lo"
# From here on the unit denies an address that the kernel would still let in.
mkdir -p "$W/units/dev-lo.socket.d"
deny() { printf '[Socket]\nIPAddressDeny=any\n' > "$W/units/dev-lo.socket.d/deny.conf"; call Reload; }
# Taken back: the service runs, with the port open.
undeny() {
    rm "$W/units/dev-lo.socket.d/deny.conf"
    call Reload
    call StartUnit ss dev.service replace
    expect_state dev.service active/running
}
# end_dev STATUS STATE: the service exits, and the fd store has its sockets.
end_dev() {
    echo "$1" > "$R/dev.out.exit"
    dev_cli "$dev_b" >/dev/null
    expect_state dev.service "$2"
    rm "$R/dev.out.exit"
}
# refuses METHOD WHAT
refuses() {
    call "$1" ss dev-lo.socket replace >/dev/null && bad "$2: accepted" || ok "$2: refused"
    grep -q 'IPAddressDeny= can.t be enforced' "$W/last-error" && ok "the error names the setting" || bad "error: $(cat "$W/last-error")"
}
deny
call RestartUnit ss dev-lo.socket replace
expect_state dev.service failed/failed
expect_eq "its service isn't started without it" "$(lines "$R/dev.out")" "3"
expect_eq "nor is the port open" "$(dev_cli "$dev_b")" "$refused"
refuses StartUnit "starting the socket"
refuses RestartUnit "restarting it with nothing open"
[ -e "$R/run/sockets/dev-lo.socket" ] && bad "dev-lo.socket is marked as requested" || ok "it isn't marked as requested"
# Open from before the setting: a restart of the socket closes it, also when
# the service could reload instead, waits for activity or has failed.
echo "ExecReload=/bin/true" >> "$W/units/dev.service"
undeny
deny
call ReloadOrRestartUnit ss dev-lo.socket replace
expect_state dev.service failed/failed
expect_eq "reload-or-restart of the socket closes the port" "$(dev_cli "$dev_b")" "$refused"
undeny
end_dev 0 inactive/dead
deny
call RestartUnit ss dev-lo.socket replace
expect_state dev.service failed/failed
expect_eq "a restart does, when the service waits for activity" "$(dev_cli "$dev_b")" "$refused"
undeny
end_dev 1 failed/failed
deny
refuses RestartUnit "restarting it when only the fd store has it"
expect_eq "but that closes the port" "$(dev_cli "$dev_b")" "$refused"
undeny
call StopUnit ss dev.service replace

section "transient scope"
sleep 1000 &
spid=$!
# With the device settings and limits that container tools send.
if call StartTransientUnit 'ssa(sv)a(sa(sv))' test-scope.scope fail 5 PIDs au 1 "$spid" DevicePolicy s strict \
    DeviceAllow 'a(ss)' 1 /dev/null rw TasksMax t 100 MemoryMax t 18446744073709551615 0 2>/dev/null; then
    expect_state test-scope.scope active/running
else
    echo "SKIP transient scope (needs a writable cgroup: $(cat "$W/last-error"))"
fi
# They aren't applied, only logged (before the cgroup is made).
grep -q "test-scope.scope: not applied to a scope: DevicePolicy, DeviceAllow, TasksMax$" "$W/daemon.log" \
    && ok "a scope's device settings and limits are logged" || bad "a scope's device settings and limits aren't logged"
kill $spid 2>/dev/null

section "units wanted by devices"
expect_state devwant.service active/running
expect_state devnotready.service inactive/dead 1
expect_state devuntagged.service inactive/dead 1
expect_eq "devices recorded" "$(cat "$R/run/devices")" "+test:dev0 devwant.service"
# A restarted initconvert-devices starts only what is new: devwant stays stopped.
call StopUnit ss devwant.service replace
expect_state devwant.service inactive/dead
touch "$W/udev/tags/systemd/+test:dev3"
printf 'E:SYSTEMD_WANTS=devlater.service\nG:systemd\n' > "$W/udev/data/+test:dev3"

section "unprivileged caller (ALLOW_UIDS empty, no polkit)"
# Swap the daemon for one with config $1; its PID goes to daemon.pid so that
# tests/sandbox.sh stop finds it.
restart_daemon() {
    kill "$(cat "$W/daemon.pid")" 2>/dev/null
    sleep 0.5
    "$DAEMON" --config "$1" daemon --address "unix:path=$R/bus" >>"$W/daemon.log" 2>&1 &
    echo $! > "$W/daemon.pid"
    sleep 1
    # initconvert-devices with it (it reads udev's database when it starts).
    kill "$(cat "$W/devices.pid")" 2>/dev/null
    "$(dirname "$DAEMON")/initconvert-devices" --config "$1" >>"$W/daemon.log" 2>&1 &
    echo $! > "$W/devices.pid"
}
grep -v '^ALLOW_UIDS=' "$W/uinitconverter.conf" > "$W/unpriv.conf"
DAEMON=$(dirname "$(sed -n 's/^RUNNER=//p' "$W/uinitconverter.conf")")/initconvertd
IC=$(dirname "$DAEMON")/initconvert
BUSADDR=$(sed -n 's/^BUS_ADDRESS=//p' "$W/uinitconverter.conf")
# On-demand instances outlive the daemon: a longrun (like user@UID) with the
# oneshot it is bound to, and a oneshot alone (like systemd-backlight@).
call StartUnit ss inst@b.service replace
call StartUnit ss prep@c.service replace
call StartUnit ss prepl@d.service replace
expect_state inst@b.service active/running
expect_state prep@c.service active/exited
# And a scope (like a logind session scope), where cgroups are writable.
sleep 1000 &
kpid=$!
kscope=no
call StartTransientUnit 'ssa(sv)a(sa(sv))' keep-scope.scope fail 1 PIDs au 1 "$kpid" 0 2>/dev/null && kscope=yes
restart_daemon "$W/unpriv.conf"
expect_state inst@b.service active/running
expect_state prep@b.service active/exited
expect_state prep@c.service active/exited
$B call $MGR ListUnits | grep -q '"inst@b.service"' && ok "inst@b listed by the new daemon" || bad "inst@b not in ListUnits"
if [ $kscope = yes ]; then
    expect_state keep-scope.scope active/running
else
    echo "SKIP scope across a daemon restart (needs a writable cgroup)"
fi
denied() { $B call $MGR "$@" 2>&1 | grep -q "Access denied"; }
expect_state devlater.service active/running
expect_state devwant.service inactive/dead 1

# Root is always allowed, as with systemd: these only mean something when
# the suite runs as an ordinary user.
unpriv=yes
[ "$(id -u)" -eq 0 ] && unpriv=no
if [ $unpriv = yes ]; then
    denied StartUnit ss once.service replace && ok "StartUnit denied" || bad "StartUnit allowed"
    denied StopUnit ss hello.service replace && ok "StopUnit denied" || bad "StopUnit allowed"
    denied EnableUnitFiles asbb 1 once.service false false && ok "EnableUnitFiles denied" || bad "EnableUnitFiles allowed"
    denied Reload && ok "Reload denied" || bad "Reload allowed"
    denied SetEnvironment as 1 X=1 && ok "SetEnvironment denied" || bad "SetEnvironment allowed"
    denied KillUnit ssi hello.service all 15 && ok "KillUnit denied" || bad "KillUnit allowed"
    denied StartTransientUnit 'ssa(sv)a(sa(sv))' x.service fail 1 ExecStart 'a(sasb)' 1 /bin/true 1 /bin/true false 0 \
        && ok "StartTransientUnit denied" || bad "StartTransientUnit allowed"
    expect_state hello.service active/running
else
    echo "SKIP denied calls (running as root, which is always allowed)"
fi
$B call $MGR ListUnits >/dev/null && ok "read-only ListUnits allowed" || bad "ListUnits denied"
# Any user may send these. A flag that isn't in the specification: the bus
# passes it on, and the daemon must go on reading.
r=$(timeout 20 python3 -c '
import sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def call(flags):
    m = Gio.DBusMessage.new_method_call("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "GetUnit")
    m.set_body(GLib.Variant("(s)", ("hello.service",)))
    m.set_flags(Gio.DBusMessageFlags(flags))
    r = c.send_message_with_reply_sync(m, Gio.DBusSendMessageFlags.NONE, 5000, None)[0]
    return r.get_error_name() or "answers"
print(call(0x80), call(0))' "unix:path=$R/bus" 2>&1)
expect_eq "a message with an unknown flag, and the next one" "$r" "answers answers"
kill -0 "$(cat "$W/daemon.pid")" 2>/dev/null && ok "the daemon still runs" || bad "the daemon has ended"
# Property values take many times their message's size. They must not be kept
# while polkit decides; this one never does.
if [ $unpriv = yes ]; then
    r=$(timeout 60 python3 -c '
import sys, time
from gi.repository import Gio, GLib
def connect(): return Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def memory():
    with open("/proc/%s/status" % sys.argv[2]) as f: return next(int(l.split()[1]) for l in f if l.startswith("VmRSS")) // 1024
polkit, c = connect(), connect()
asked = []
def question(conn, m, incoming):
    if not incoming or m.get_member() != "CheckAuthorization": return m
    # initconvert-devices may ask for something, too.
    if m.get_body().unpack()[2].get("verb") == "set-property": asked.append(m)
polkit.add_filter(question)
owned = polkit.call_sync("org.freedesktop.DBus", "/", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", ("org.freedesktop.PolicyKit1", 4)), None, 0, 5000, None).unpack()[0]
deep = 30
one = GLib.Variant("y", 1)
for _ in range(deep): one = GLib.Variant.new_tuple(one)
value = GLib.Variant.new_array(one.get_type(), [one] * 1900)
props = GLib.Variant.new_array(None, [GLib.Variant.new_tuple(GLib.Variant("s", "CPUWeight"), GLib.Variant.new_variant(value))])
body = GLib.Variant.new_tuple(GLib.Variant("s", "hello.service"), GLib.Variant("b", True), props)
before = memory()
for _ in range(8):
    m = Gio.DBusMessage.new_method_call("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "SetUnitProperties")
    m.set_body(body)
    size = int.from_bytes(m.to_blob(Gio.DBusCapabilityFlags.NONE)[4:8], sys.byteorder)
    c.send_message(m, Gio.DBusSendMessageFlags.NONE)
end = time.time() + 20
while len(asked) < 8 and time.time() < end: time.sleep(0.1)
time.sleep(0.5)
grown = memory() - before
print("asked", len(asked), "small" if grown < 60 else "%d MiB more" % grown, "" if owned == 1 and 15000 < size <= 16384 else "name %d size %d" % (owned, size))' \
        "unix:path=$R/bus" "$(cat "$W/daemon.pid")" 2>&1)
    expect_eq "8 calls that wait for polkit" "$r" "asked 8 small "
fi
# systemd-sleep's exit code after a suspend depends on this error's name.
for m in FreezeUnit ThawUnit; do
    dbus-send --bus="unix:path=$R/bus" --print-reply --dest=org.freedesktop.systemd1 /org/freedesktop/systemd1 \
        org.freedesktop.systemd1.Manager.$m string:user.slice 2>&1 | grep -q "org.freedesktop.DBus.Error.NotSupported" \
        && ok "$m is not supported" || bad "$m: another answer than NotSupported"
done
rm -f "$R/act.out"
$B emit /org/freedesktop/DBus org.freedesktop.systemd1.Activator ActivationRequest s act.service
sleep 1.5
expect_state act.service active/running  # still running from the real activation
[ ! -e "$R/act.out" ] && ok "forged ActivationRequest ignored for unprivileged caller" || bad "forged activation worked"
if [ -n "$SR" ] && [ $unpriv = yes ]; then
    SYSTEMCTL=$(dirname "$SR")/systemctl "$(dirname "$0")/systemctl.sh" start once.service >/dev/null 2>&1 \
        && bad "private socket accepted an unprivileged peer" || ok "private socket refuses an unprivileged peer"
fi
# Back to the normal daemon, so the sandbox stays usable.
restart_daemon "$W/uinitconverter.conf"
# Stopping the oneshot stops the longrun bound to it: the daemon knows both.
call StopUnit ss prep@b.service replace
expect_state inst@b.service inactive/dead
# The store is its own process: what units stored survived both daemon swaps.
n=$(lines "$R/fdkeep.out")
call RestartUnit ss fdkeep.service replace
sleep 1
call RestartUnit ss sock.service replace
sleep 1
expect_eq "FDSTORE=1 fd kept across daemon restarts" "$(last_new "$R/fdkeep.out" "$n")" "start names=kept"
expect_eq "listening socket kept across daemon restarts" "$(stat -c %i "$R/test.sock")" "$i1"
expect_state prep@b.service inactive/dead
[ ! -e "$R/run/dyn/inst@b.service" ] && ok "inst@b's service directory removed" || bad "inst@b's service directory left"
if [ $kscope = yes ]; then
    # The restarted daemon still knows its cgroup: stopping it ends the process.
    call StopUnit ss keep-scope.scope replace
    tries=30
    while [ $tries -gt 0 ] && kill -0 $kpid 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
    kill -0 $kpid 2>/dev/null && bad "keep-scope's process survived StopUnit" || ok "StopUnit on a scope from an earlier daemon"
fi
kill $kpid 2>/dev/null

if [ $journal = no ]; then
    section "journal-relay"
    # The native protocol (a text and a binary field), then a stdout stream
    # with a level prefix, as systemd --user connects its units.
    python3 -c '
import socket, struct, sys, time
d = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
d.sendto(b"SYSLOG_IDENTIFIER=nat\nPRIORITY=3\nMESSAGE\n" + struct.pack("<Q", 9) + b"two\nlines\n", sys.argv[1] + "/socket")
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1] + "/stdout")
s.sendall(b"strm\nstrm.service\n6\n1\n0\n0\n0\nplain line\n<4>warned\n")
time.sleep(0.3)
' "$R/jrelay"
    tries=25
    while [ $tries -gt 0 ] && ! grep -q 'warned' "$R/devlog.out" 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
    grep -q '^<11>nat\[[0-9]*\]: two$' "$R/devlog.out" && ok "native entry forwarded" || bad "native entry not in $R/devlog.out"
    grep -q '^<14>strm\[[0-9]*\]: plain line$' "$R/devlog.out" && ok "stream line forwarded" || bad "stream line not in $R/devlog.out"
    grep -q '^<12>strm\[[0-9]*\]: warned$' "$R/devlog.out" && ok "stream level prefix" || bad "stream <4> line not in $R/devlog.out"

    # Its sockets outlive it: journald's clients connect once, dbus-broker's
    # launcher for one. A supervisor of its own runs the service's run and
    # finish, and all signals go through s6-svc to it.
    sv=$W/jrelay-sv
    jlog() { tail -3 "$W/jrelay.log" | tr '\n' ' '; }
    jkeeps() { # what the fd store holds for it
        python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
s.settimeout(5); s.connect(sys.argv[1]); s.send(b"GET\0journal-relay#sockets")
n = []
while (d := s.recv(4096)).startswith(b"FD\0"): n.append(d[3:].decode())
print(" ".join(sorted(n)))' "$R/run/fdstore"
    }
    # One client for all of it: a line "N TEXT" makes it send TEXT N times.
    mkfifo "$W/jclient.in"
    python3 -uc '
import socket, sys
d = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
d.connect(sys.argv[1] + "/socket"); d.settimeout(3)
for l in sys.stdin:
    n, text = l.split()
    try:
        for i in range(int(n)): d.send(b"SYSLOG_IDENTIFIER=held\nMESSAGE=" + text.encode() + b"\n")
        print(text, "sent")
    except OSError as e: print(text, type(e).__name__)
' "$R/jrelay" <"$W/jclient.in" >"$W/jclient.out" 2>&1 &
    jclient=$!
    exec 9>"$W/jclient.in"
    jsends() { # N TEXT RESULT LABEL
        echo "$1 $2" >&9
        wait_file "$W/jclient.out" "^$2 "
        expect_eq "$4" "$(grep "^$2 " "$W/jclient.out")" "$2 $3"
    }
    jarrives() { wait_file "$R/devlog.out" "held.*: $1\$" && ok "$2" || bad "$2: $1 isn't in $R/devlog.out; $(jlog)"; }
    jstream() { python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try: s.connect(sys.argv[1] + "/stdout"); print("open")
except OSError as e: print(type(e).__name__)' "$R/jrelay"; }
    expect_eq "the fd store holds journald's sockets" "$(jkeeps)" "socket stdout"
    expect_eq "they are open to everyone" "$(stat -c %a "$R/jrelay/socket" "$R/jrelay/stdout" | xargs)" "666 666"
    jsends 1 first sent "a client sends"
    jarrives first "its message arrives"
    s6-svc -p "$sv"
    jsends 5 between sent "it sends while the relay stands still"
    s6-svc -k "$sv"
    jarrives between "the next relay gets what the killed one hadn't read"

    # A store that doesn't answer is waited for: with new sockets instead, the
    # held ones would lose their reader for good.
    mkfifo "$W/jmute.in"
    python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
s.bind(sys.argv[1]); s.listen(64); sys.stdin.read()' "$W/jmute" <"$W/jmute.in" &
    jmute=$!
    exec 8>"$W/jmute.in"
    tries=25
    while [ $tries -gt 0 ] && [ ! -S "$W/jmute" ]; do tries=$((tries - 1)); sleep 0.2; done
    ln -sfn "$W/jmute" "$W/jrelay-store"
    s6-svc -k "$sv"
    wait_file "$W/jrelay.log" "waiting for the store" && ok "a store that doesn't answer is waited for" || bad "jrelay.log: $(jlog)"
    expect_eq "the relay isn't ready meanwhile" "$(s6-svstat -o up,ready "$sv")" "true false"
    jsends 1 unread sent "the client sends while no relay runs"
    # The mute one stays until then: a store that ends has lost what it held.
    ln -sfn "$R/run/fdstore" "$W/jrelay-store"
    s6-svwait -U -t 8000 "$sv"
    exec 8>&-
    wait $jmute
    jarrives unread "its message arrives once the store answers"

    # A relay that can't run: nobody who logs may wait for it.
    relaybin=$(readlink "$W/jrelay-bin")
    ln -sfn /bin/false "$W/jrelay-bin"
    s6-svc -k "$sv"
    wait_file "$W/jrelay.log" "ended 3 times" && s6-svwait -U -t 5000 "$sv" && ok "a reader takes the place of a relay that can't run" || bad "no reader: $(jlog)"
    jsends 100 discarded sent "100 messages don't wait"
    expect_eq "a stream that nobody would read isn't taken" "$(jstream)" "ConnectionRefusedError"
    ln -sfn "$W/none" "$W/jrelay-bin"
    s6-svc -wR -T 5000 -r "$sv"
    wait_file "$W/jrelay.log" "relay is not installed" && ok "nor is one that isn't installed" || bad "jrelay.log: $(jlog)"
    jsends 100 uninstalled sent "100 messages don't wait then either"
    # Older deaths than 10 s don't count.
    sleep 10
    ln -sfn "$relaybin" "$W/jrelay-bin"
    s6-svc -wR -T 5000 -r "$sv"
    jsends 1 back sent "the same client goes on with the relay back"
    jarrives back "its message arrives again"
    expect_eq "streams are taken again" "$(jstream)" "open"
    expect_eq "both sockets are held again" "$(jkeeps)" "socket stdout"
    grep -qE "held.*: (discarded|uninstalled)$" "$R/devlog.out" && bad "a discarded message arrived" || ok "what was discarded stays lost"

    # Stopped, it leaves no socket without a reader.
    s6-svc -wD -T 8000 -d "$sv"
    expect_eq "a stopped relay's sockets aren't held" "$(jkeeps)" ""
    jsends 1 stopped ConnectionRefusedError "who sends then is refused"
    exec 9>&-
    wait $jclient
    s6-svc -wU -T 5000 -u "$sv" && ok "the relay starts again" || bad "the relay doesn't start: $(jlog)"
fi

section "shutdown stops on-demand oneshots"
call StartUnit ss atend@a.service replace
call StartUnit ss outlives@a.service replace
expect_state atend@a.service active/running
expect_state outlives@a.service active/running
# As rc.shutdown: the marker, then s6-rc takes initconvertd down (SIGTERM).
: > "$R/run/shutting-down"
# Starts are refused at once: rc.shutdown holds the s6-rc lock, and a D-Bus
# caller would otherwise wait for the bus's activation timeout.
t0=$(date +%s)
$B --timeout=10 call org.example.Late / org.example.Late Ping >/dev/null 2>&1
t1=$(date +%s)
[ $((t1 - t0)) -lt 5 ] && ok "activation during shutdown fails at once" || bad "activation during shutdown took $((t1 - t0)) s"
if call StartUnit ss late.service replace >/dev/null; then
    bad "StartUnit accepted during shutdown"
else
    grep -q "is destructive" "$W/last-error" && ok "StartUnit refused during shutdown" || bad "StartUnit failed otherwise: $(cat "$W/last-error")"
fi
sleep 0.5
[ ! -e "$R/late.out" ] && ok "nothing started during shutdown" || bad "late.service started during shutdown"
t0=$(date +%s)
# As rc.shutdown: first stop-instances, while the daemon (and, on a real
# system, logind) still runs.
"$IC" rc stop-instances --bus "$BUSADDR" > "$W/stop-instances.out" 2>&1 &
sipid=$!
# A StopUnit for the same unit while the daemon stops it (the bus is still
# served then) waits for that stop instead of running ExecStop= again.
call StopUnit ss prep@c.service replace >/dev/null 2>&1
wait $sipid
expect_eq "stop-instances" "$?:$(cat "$W/stop-instances.out")" "0:"
t1=$(date +%s)
sleep 1.5
expect_eq "the display manager is asked down and stays down" "$(s6-svstat -o up,wantedup "$R/live/servicedirs/fake-dm.service" 2>/dev/null)" "false false"
expect_eq "other services wait for s6-rc" "$(s6-svstat -o up "$R/live/servicedirs/hello.service" 2>/dev/null)" "true"
s6-svc -u "$R/live/servicedirs/fake-dm.service"
kill -0 "$(cat "$W/daemon.pid")" && ok "the daemon still runs after stop-instances" || bad "daemon gone after stop-instances"
# Its ExecStop= made an activation: answered while the daemon stops units.
[ $((t1 - t0)) -lt 5 ] && ok "bus answered while stopping at shutdown" || bad "prep@c's stop took $((t1 - t0)) s"
sleep 0.5
expect_eq "prep@c's ExecStop= ran once" "$(grep -cx "down c" "$R/prep.out")" "1"
grep -qx "down c" "$R/prep.out" && ok "prep@c's ExecStop= ran, started by an earlier daemon" || bad "prep@c not stopped at shutdown"
[ ! -e "$R/run/dyn-oneshot/prep@c.service" ] && ok "its marker is gone" || bad "prep@c marker left"
expect_eq "on-demand longrun's ExecStop= ran at shutdown" "$(cat "$R/prepl.out" 2>/dev/null)" "down d"
expect_eq "one without ExecStop= is stopped too" "$(cat "$R/atend.out" 2>/dev/null)" "end"
expect_eq "one that no shutdown conflicts with isn't" "$(s6-svstat -o up,wantedup "$R/live/scandir/outlives@a.service" 2>/dev/null)" "true true"
rm -f "$R/run/shutting-down"
if "$IC" rc stop-instances --bus "$BUSADDR" 2>/dev/null; then
    bad "stop-instances accepted outside a shutdown"
else
    ok "stop-instances refused outside a shutdown"
fi
# What stop-instances left (it failed, or was killed after its time limit),
# the daemon stops when s6-rc takes it down.
call StartUnit ss prep@e.service replace
expect_state prep@e.service active/exited
: > "$R/run/shutting-down"
kill "$(cat "$W/daemon.pid")"
tries=60
while [ $tries -gt 0 ] && ! grep -qx "down e" "$R/prep.out"; do tries=$((tries - 1)); sleep 0.2; done
grep -qx "down e" "$R/prep.out" && ok "the daemon's SIGTERM stops what is left" || bad "prep@e not stopped at the daemon's SIGTERM"
expect_eq "prep@c's ExecStop= not run again" "$(grep -cx "down c" "$R/prep.out")" "1"
rm -f "$R/run/shutting-down"
restart_daemon "$W/uinitconverter.conf"
expect_state prep@c.service inactive/dead
call StopUnit ss outlives@a.service replace

section "the SELinux label the bus has of a caller"
# As root the daemon asks for it, with the call whose reply has no descriptor
# (daemon/access.rs). Both buses must give the label that is also in
# GetConnectionCredentials, and an error for a caller that is gone.
if [ -e /sys/fs/selinux/enforce ]; then
    r=$(python3 -c '
import sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def ask(method, name):
    r, fds = c.call_with_unix_fd_list_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method, GLib.Variant("(s)", (name,)), None, 0, 10000, None, None)
    return r.unpack()[0], fds.get_length() if fds else 0
label, fds = ask("GetConnectionSELinuxSecurityContext", c.get_unique_name())
print(bytes(label).decode(), fds)
print(bytes(ask("GetConnectionCredentials", c.get_unique_name())[0]["LinuxSecurityLabel"]).rstrip(b"\0").decode())
try: print(ask("GetConnectionSELinuxSecurityContext", ":1.999999"))
except GLib.Error as e: print(Gio.DBusError.get_remote_error(e))
' "unix:path=$R/bus" 2>&1)
    own=$(tr -d '\0' </proc/self/attr/current)
    expect_eq "it is the caller's, without a descriptor" "$r" "$own 0
$own
org.freedesktop.DBus.Error.NameHasNoOwner"
else
    echo "SKIP a caller's SELinux label (no SELinux)"
fi

section "descriptors that take long to close"
# Any user may send them, with any message: here sockets that linger for 3 s
# each. The daemon answers meanwhile, and ends while more of them are unread.
# dbus-broker has its copies open until the daemon has read the message, so it
# may be the one that hangs: with it only the end is checked.
n=30
if [ "${SANDBOX_BUS:-daemon}" = broker ]; then
    n=0
    echo "SKIP answers while descriptors are closed (dbus-broker may hang itself)"
fi
r=$(timeout 60 python3 -c '
import os, select, signal, socket, struct, sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
pid = int(sys.argv[2])
l = socket.create_server(("127.0.0.1", 0))
l.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
keep = []
def send(messages):
    for _ in range(messages):
        fds = Gio.UnixFDList.new()
        for _ in range(4):
            s = socket.create_connection(l.getsockname())
            s.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
            s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 3))
            s.setblocking(False)
            try:
                while True: s.send(bytes(65536))
            except BlockingIOError: pass
            fds.append(s.fileno())
            keep.append((l.accept(), s.detach()))
        for _, fd in keep[-4:]: os.close(fd)
        m = Gio.DBusMessage.new_method_call("org.freedesktop.systemd1", "/", "a.b", "C")
        m.set_flags(Gio.DBusMessageFlags.NO_REPLY_EXPECTED)
        m.set_body(GLib.Variant("(h)", (0,)))
        m.set_unix_fd_list(fds)
        c.send_message(m, Gio.DBusSendMessageFlags.NONE)
        # The bus has passed it on once it answers.
        c.call_sync("org.freedesktop.DBus", "/", "org.freedesktop.DBus", "GetId", None, None, 0, 10000, None)
# Stopped meanwhile, it is the last to have them, not the bus.
os.kill(pid, signal.SIGSTOP)
send(int(sys.argv[3]))
os.kill(pid, signal.SIGCONT)
c.call_sync("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "GetUnit", GLib.Variant("(s)", ("hello.service",)), None, 0, 10000, None)
print("answers", end=" ")
p = select.poll()
p.register(os.pidfd_open(pid), select.POLLIN)
os.kill(pid, signal.SIGSTOP)
send(10)
os.kill(pid, signal.SIGTERM)
os.kill(pid, signal.SIGCONT)
print("ends" if p.poll(5000) else "still runs", flush=True)
os._exit(0)' "unix:path=$R/bus" "$(cat "$W/daemon.pid")" "$n" 2>&1)
expect_eq "the daemon closes nothing of them itself" "$r" "answers ends"
restart_daemon "$W/uinitconverter.conf"
expect_state hello.service active/running

section "Type=dbus"
call StartUnit ss busready.service replace
sleep 0.5
expect_state busready.service activating/start 1
expect_state busready.service active/running
call StopUnit ss busready.service replace
# While busnever.service starts, each new name on the bus (its helper's is one)
# gets a socket that takes 20 s to close. The start's timeout of 3 s must hold
# all the same: until it ends, s6-rc's lock is taken. The receivers are stopped
# until the sender is gone, as the last one to close it is who waits.
r=$(timeout 60 python3 -c '
import os, signal, socket, struct, sys, time
from gi.repository import Gio, GLib
l = socket.create_server(("127.0.0.1", 0))
l.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
if os.fork() == 0:
    # The other ends, which read nothing.
    null = os.open("/dev/null", os.O_RDWR)
    for fd in 0, 1, 2: os.dup2(null, fd)
    signal.alarm(25)
    peers = []
    while True: peers.append(l.accept())
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def call(dest, path, iface, method, *args):
    return c.call_sync(dest, path, iface, method, GLib.Variant("(%s)" % ("s" * len(args)), args), None, 0, 10000, None).unpack()[0]
def bus(method, *args): return call("org.freedesktop.DBus", "/", "org.freedesktop.DBus", method, *args)
def names(): return {n for n in bus("ListNames") if n[0] == ":"}
stopped = set()
def send(name):
    pid = bus("GetConnectionUnixProcessID", name)
    os.kill(pid, signal.SIGSTOP)
    stopped.add(pid)
    s = socket.create_connection(l.getsockname())
    s.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 20))
    s.setblocking(False)
    try:
        while True: s.send(bytes(65536))
    except BlockingIOError: pass
    m = Gio.DBusMessage.new_signal("/", "a.b", "C")
    m.set_destination(name)
    m.set_body(GLib.Variant("(h)", (0,)))
    m.set_unix_fd_list(Gio.UnixFDList.new_from_array([s.detach()]))
    keep.append(m)
    c.send_message(m, Gio.DBusSendMessageFlags.NONE)
    # The bus has passed it on, or dropped it, once it answers.
    bus("GetId")
keep = []
known = names()
call("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "StartUnit", "busnever.service", "replace")
end = time.monotonic() + 1.5
while time.monotonic() < end:
    for n in names() - known:
        known.add(n)
        send(n)
    time.sleep(0.05)
print(*stopped, flush=True)
# Closes without waiting, as every exit.
os._exit(0)' "unix:path=$R/bus" 2>&1)
# shellcheck disable=SC2086
kill -CONT $r && ok "the start's helper was sent a descriptor" || bad "no descriptor sent: $r"
expect_state busnever.service failed/failed 40
expect_eq "its start timed out" "$(prop busnever.service Service Result)" "timeout"
call ResetFailedUnit s busnever.service

section "s6-rc repository"
# The translated units are a store in an s6-rc repository; the set
# "current" decides what boots. systemd's enable state only gives a new
# service its first prescription; after that the set decides.
GEN="$(dirname "$0")/../target/debug/initconvert-gen"
rx() { s6-rc-set-status -r "$W/repo" current "$1" 2>/dev/null | cut -d/ -f2; }
in_default() { s6-rc-db -l "$R/live" contents default 2>/dev/null | grep -qx "$1"; }
expect_eq "enabled unit starts active in the set" "$(rx hello.service)" "active"
printf '[Service]\nExecStart=/bin/sleep 1000\n' > "$W/units/repo-helper.service"
call Reload && expect_eq "a new unit not enabled starts usable" "$(rx repo-helper.service)" "usable"
cat > "$W/units/repo-new.service" <<EOF
[Unit]
Requires=repo-helper.service
After=repo-helper.service
[Service]
ExecStart=/bin/sleep 1000
[Install]
WantedBy=multi-user.target
EOF
"$GEN" --config "$W/uinitconverter.conf" enable repo-new.service >/dev/null
call Reload && expect_eq "a new enabled unit starts active" "$(rx repo-new.service)" "active"
expect_eq "what an active service needs is made active (s6-rc-set-fix -u)" "$(rx repo-helper.service)" "active"
printf '[Service]\nExecStart=/bin/sleep 1000\n' > "$W/units/repo-lazy.service"
call Reload
# -p: with JOURNAL=no its logger is in the same pipeline.
s6-rc-set-change -r "$W/repo" -p current masked repo-lazy.service 2>/dev/null
call Reload
if call StartUnit ss repo-lazy.service replace >/dev/null 2>&1; then
    bad "a service the admin masked was started"
elif grep -q "masked" "$W/last-error"; then
    ok "a service the admin masked is refused"
else
    bad "admin-masked start: $(cat "$W/last-error")"
fi
# A new unit file started without a reload: the start reloads first.
printf '[Service]\nExecStart=/bin/sleep 1000\n' > "$W/units/repo-fresh.service"
call StartUnit ss repo-fresh.service replace
expect_state repo-fresh.service active/running
expect_eq "a new unit started without a reload is in the set" "$(rx repo-fresh.service)" "usable"
call StopUnit ss repo-fresh.service replace
in_default repo-new.service && ok "the default bundle has it" || bad "repo-new.service not in the default bundle"
s6-rc-set-change -r "$W/repo" current usable hello.service 2>/dev/null
call Reload
expect_eq "a reload keeps the set's choice" "$(rx hello.service)" "usable"
in_default hello.service && bad "a usable service is still in the default bundle" || ok "a usable service is not in the default bundle"
expect_eq "UnitFileState of a usable service" "$(prop hello.service Unit UnitFileState)" "disabled"
# JOURNAL=no: the service's logger follows it out of the boot.
[ -n "$(rx hello.service.log)" ] && expect_eq "the logger of a usable service is usable" "$(rx hello.service.log)" "usable"
"$GEN" --config "$W/uinitconverter.conf" disable repo-new.service >/dev/null
call Reload && expect_eq "systemctl disable leaves the set alone" "$(rx repo-new.service)" "active"
prev=$(readlink -f "$W/state/compiled.previous")
[ -d "$prev" ] && [ "$prev" != "$(readlink -f "$W/state/compiled")" ] && ok "the replaced database is kept as compiled.previous" || bad "compiled.previous: '$prev'"
expect_eq "older boot databases are removed" "$(find "$W/state" -maxdepth 1 -name '.current:*' | wc -l)" "2"
prop hello.service Unit UnitFileState >/dev/null
s6-rc-set-change -r "$W/repo" current active hello.service 2>/dev/null
# s6 set changes don't go through the daemon: no cached state is kept.
expect_eq "UnitFileState follows an s6 set change without a reload" "$(prop hello.service Unit UnitFileState)" "enabled"
call Reload
expect_eq "UnitFileState of an active service" "$(prop hello.service Unit UnitFileState)" "enabled"
[ -n "$(rx hello.service.log)" ] && expect_eq "the logger is active again with its service" "$(rx hello.service.log)" "active"
# A live s6-rc-set-install holds the repository's lock until the update is
# through; a service it starts may ask initconvertd. s6-rc-set-status waits.
s6-setlock -r "$W/repo/lock" sleep 20 & holder=$!
sleep 0.3
timeout 1 s6-rc-set-status -r "$W/repo" current >/dev/null 2>&1
[ $? = 124 ] && ok "s6-rc-set-status waits for the repository's lock" || bad "s6-rc-set-status did not wait: is the lock held?"
expect_eq "GetUnitFileState answers while the repository is locked" \
    "$(timeout 5 $B call $MGR GetUnitFileState s hello.service 2>&1)" 's "enabled"'
expect_eq "and is-enabled" "$(timeout 5 "$GEN" --config "$W/uinitconverter.conf" is-enabled hello.service 2>&1)" "enabled"
timeout 5 "$GEN" --config "$W/uinitconverter.conf" plan >/dev/null 2>&1 && ok "and the plan" || bad "initconvert-gen plan while the repository is locked"
kill "$holder"; wait "$holder" 2>/dev/null
# Only the early services are always.
s6-rc-set-change -r "$W/repo" -e current always repo-helper.service 2>/dev/null
expect_eq "a service moved to always by hand" "$(rx repo-helper.service)" "always"
call Reload
expect_eq "is active again after a reload: it is no early service" "$(rx repo-helper.service)" "active"
# A .stop oneshot follows its service, also when that was moved without -p.
s6-rc-set-change -r "$W/repo" current usable stopper.service 2>/dev/null
call Reload
expect_eq "the .stop oneshot of a usable service is usable" "$(rx stopper.service.stop)" "usable"
expect_eq "its service stays usable" "$(rx stopper.service)" "usable"
s6-rc-set-change -r "$W/repo" current active stopper.service 2>/dev/null
call Reload
expect_eq "the .stop oneshot is active again with its service" "$(rx stopper.service.stop)" "active"
in_default stopper.service.stop && ok "and in the default bundle" || bad "stopper.service.stop not in the default bundle"
# The database carries its units (snapshot.rs): each longrun its own in
# data/unit, the others and the index in the holder, which stays usable.
H=$R/live/servicedirs/uinitconverter-units
[ -s "$H/data/index" ] && [ -s "$H/data/units/multi-user.target" ] \
    && ok "the live database's holder carries the index and the other units" || bad "holder: $(ls -R "$H/data" 2>&1 | head -5)"
head -2 "$R/live/servicedirs/hello.service/data/unit" 2>/dev/null | tail -1 | grep -qx 'id	hello.service' \
    && ok "a longrun carries its unit in data/unit" || bad "hello.service/data/unit: $(head -3 "$R/live/servicedirs/hello.service/data/unit" 2>&1)"
expect_eq "the holder is usable, never started" "$(rx uinitconverter-units) $(s6-svstat -o up "$H" 2>/dev/null)" "usable false"
s6-rc-set-change -r "$W/repo" current masked uinitconverter-units 2>/dev/null
call Reload
expect_eq "a masked holder is usable again after a reload" "$(rx uinitconverter-units)" "usable"
[ -s "$H/data/index" ] && ok "and back in the live database" || bad "no $H/data/index after the reload"
# Edited without a reload, a unit keeps running what its database has
# (systemd runs the loaded unit until daemon-reload); after it, the new one.
snap_runs() {
    sn=$(wc -l <"$W/snap.out" 2>/dev/null || echo 0)
    call RestartUnit ss snap.service replace
    st=50
    while [ $st -gt 0 ] && [ "$(wc -l <"$W/snap.out" 2>/dev/null || echo 0)" = "$sn" ]; do st=$((st - 1)); sleep 0.2; done
    tail -1 "$W/snap.out" 2>/dev/null
}
expect_state by-alias.service active/running
expect_eq "a drop-in for a unit's alias counts" "$(prop by-alias.service Unit Description)" "From the alias"
expect_eq "snap.service runs its database's command" "$(snap_runs)" "one"
expect_eq "NeedDaemonReload is false while the files match" "$(prop snap.service Unit NeedDaemonReload)" "false"
sed -i 's/echo one/echo two/' "$W/units/snap.service"
# A different mtime even within the same second as the database's.
touch -d '+2 seconds' "$W/units/snap.service"
expect_eq "edited: NeedDaemonReload (systemctl warns \"changed on disk\")" "$(prop snap.service Unit NeedDaemonReload)" "true"
expect_eq "edited without a reload, the restart runs the database's command" "$(snap_runs)" "one"
call ResetFailedUnit s snap.service 2>/dev/null
$B get-property $DEST "$(upath snap.service)" org.freedesktop.systemd1.Service ExecStart | grep -q 'echo one' \
    && ok "the daemon shows the database's ExecStart= too" || bad "ExecStart: $($B get-property $DEST "$(upath snap.service)" org.freedesktop.systemd1.Service ExecStart)"
call Reload
expect_eq "after a reload, the edited command" "$(snap_runs)" "two"
expect_eq "after the reload, NeedDaemonReload is false again" "$(prop snap.service Unit NeedDaemonReload)" "false"
call StopUnit ss snap.service replace

section "a firewall starts before the network"
# sandbox.sh boots as rc.init does: the services to start before
# network-pre.target in changes of their own, then the default bundle.
FIRST=uinitconverter-before-network-
pid_ended() { # FILE: the process whose id is its last line has ended
    pid=$(tail -1 "$1")
    case $pid in '' | *[!0-9]*) echo "no process id in $1: $pid"; return 1 ;; esac
    ! ps -p "$pid" > /dev/null
}
# This database has no sysinit.target, as when the set masks something in it.
expect_eq "at boot, slow firewalls, the one after its set, and the network" \
    "$(tr '\n' ' ' < "$R/net-order.out")" "fw tab-with-set net "
expect_eq "the first step" "$(s6-rc-db -l "$R/live" contents ${FIRST}000 | sort | tr '\n' ' ')" \
    "$(printf 'fw%s.service\n' '' -gate -note -off -set -set-off | sort | tr '\n' ' ')"
expect_eq "the second" "$(s6-rc-db -l "$R/live" contents ${FIRST}001)" "fw-tab.service"
in_s6rc fw-off.service && bad "a disabled one was started" || ok "a disabled one stays down"
in_s6rc fw-set-off.service && bad "a disabled set was started" || ok "a disabled set too"
# Order only, not a dependency: nothing done to fw reaches net.
net=$(prop net.service Service MainPID)
call StopUnit ss fw.service replace
expect_state fw.service inactive/dead
call StartUnit ss fw.service replace
expect_state fw.service active/exited
: > "$R/fw-bad"
call RestartUnit ss fw.service replace
expect_state fw.service failed/failed
$L -b -d change fw.service
in_s6rc fw.service && bad "s6-rc -d left fw up" || ok "s6-rc -d stops fw"
expect_eq "the network runs through a stop, a failed restart and s6-rc -d" \
    "$(prop net.service Service MainPID) $(prop net.service Unit ActiveState)" "$net active"
# start_first LIMIT_MS: rc.init's change again, and how long it took.
start_first() {
    t0=$(date +%s)
    timeout 60 "$IC" rc start-before-network default "$1" --live "$R/live" > "$W/first.out" 2>&1
    rc=$?
    took=$(($(date +%s) - t0))
}
start_first 30000
[ $rc = 0 ] && [ $took -lt 5 ] && ok "a firewall that fails doesn't hold the boot" || bad "exit $rc after $took s: $(cat "$W/first.out")"
grep -q 'the boot goes on' "$W/first.out" && bad "a failed start counted as not up: $(cat "$W/first.out")" || ok "for s6-rc it is up"
expect_state fw.service failed/failed
rm -f "$R/fw-bad"
# Two that hang: a oneshot and one that is never ready.
$L -b -d change fw-gate.service fw-note.service fw-tab.service
rm -f "$R/fw-gate.pids"
: > "$R/fw-hang"
start_first 1000
[ $rc = 0 ] && [ $took -lt 8 ] && ok "given up at the limit" || bad "exit $rc after $took s: $(cat "$W/first.out")"
grep -q 'not all up (.* the limit of 1000 ms), the boot goes on: .*fw-gate' "$W/first.out" && ok "and logged" || bad "no message: $(cat "$W/first.out")"
in_s6rc fw-gate.service && bad "fw-gate is up in s6-rc" || ok "down for s6-rc"
in_s6rc fw-tab.service && bad "the limit began again for the next step" || ok "one limit for all steps"
pid_ended "$R/fw-gate.pids" && ok "its command is gone before the next change" || bad "its command runs on"
rm -f "$R/fw-hang"
$L -b -u change fw-gate.service fw-note.service fw-tab.service
expect_state fw-gate.service active/exited
expect_state fw-note.service active/running
expect_eq "the boot's change ran the oneshot again" "$(lines "$R/fw-gate.pids")" "2"
expect_eq "the network still runs" "$(prop net.service Service MainPID)" "$net"
call StartUnit ss fw.service replace
expect_state fw.service active/exited
# A database of its own: the early steps (2 s) don't count for the limit, a
# firewall that needs the daemon is left out, one that fails doesn't stop the
# next step; another runlevel; a database from before the bundles; early steps
# that need the daemon; s6-rc-db fails.
D="$W/first"
mkdir -p "$D/scan"
bundle() { # DIR NAME CONTENTS...
    b=$1/$2
    mkdir -p "$b/contents.d"
    echo bundle > "$b/type"
    shift 2
    for s; do : > "$b/contents.d/$s"; done
}
tree() { # DIR
    mkdir -p "$1/early" "$1/fw" "$1/fw-d/dependencies.d" "$1/fw-f" "$1/uinitconverterd"
    echo oneshot | tee "$1/early/type" "$1/fw/type" "$1/fw-f/type" > "$1/fw-d/type"
    echo false > "$1/fw-f/up"
    echo longrun > "$1/uinitconverterd/type"
    printf '#!/bin/sh\nexec sleep 1000\n' > "$1/uinitconverterd/run"
    : > "$1/fw-d/dependencies.d/uinitconverterd"
    echo true > "$1/fw-d/up"
    echo "sh -c \"sleep 2; echo early >> $D/order\"" > "$1/early/up"
    echo "sh -c \"echo fw >> $D/order\"" > "$1/fw/up"
    bundle "$1" sysinit.target early
    bundle "$1" ${FIRST}000 fw-d fw-f
    bundle "$1" ${FIRST}001 fw
    bundle "$1" default early fw fw-d fw-f
    bundle "$1" rescue early
}
tree "$D/src"
s6-rc-compile "$D/db" "$D/src"
s6-svscan "$D/scan" > "$D/svscan.log" 2>&1 &
firstscan=$!
tries=50
while [ $tries -gt 0 ] && ! s6-svscanctl -a "$D/scan" 2>/dev/null; do tries=$((tries - 1)); sleep 0.1; done
s6-rc-init -c "$D/db" -l "$D/live" "$D/scan"
first() { timeout 60 "$IC" rc start-before-network "$1" 1000 --live "$2" 2>&1; }
expect_eq "a runlevel without them: nothing is started" "$(first rescue "$D/live")$(s6-rc -l "$D/live" -a list)" ""
first default "$D/live" > "$D/out"
expect_eq "early steps slower than the limit, then the firewall" "$(tr '\n' ' ' < "$D/order")" "early fw "
expect_eq "one that needs the daemon is left to the boot's change" "$(grep '^rc.init' "$D/out")" \
    "rc.init: fw-d not started before the network: it or sysinit.target needs uinitconverterd (or s6-rc-db failed)
rc.init: not all up (one failed, or the limit of 1000 ms), the boot goes on: fw-f fw"
expect_eq "a failed one doesn't stop the next step, and only that is up" "$(s6-rc -l "$D/live" -a list | grep -v '^s6rc-' | sort | tr '\n' ' ')" "early fw "
s6-rc -l "$D/live" -bDa change
s6-svscanctl -t "$D/scan"
wait $firstscan
# Only looked at, so a live directory needs no more than its database.
rm -r "$D/src/${FIRST:?}000" "$D/src/${FIRST:?}001"
s6-rc-compile "$D/db-old" "$D/src"
mkdir "$D/old" "$D/late"
ln -s ../db-old "$D/old/compiled"
expect_eq "an older database: nothing done, nothing said" "$(first default "$D/old")" ""
tree "$D/src2"
: > "$D/src2/sysinit.target/contents.d/uinitconverterd"
s6-rc-compile "$D/db-late" "$D/src2"
ln -s ../db-late "$D/late/compiled"
expect_eq "early steps that need it: none is started first" "$(first default "$D/late" | grep -c 'not started before the network')" "3"
# all-dependencies fails: nobody knows what they need.
mkdir "$D/bin" "$D/gone" "$D/same"
ln -s ../db "$D/same/compiled"
cat > "$D/bin/s6-rc-db" <<EOF
#!/bin/sh
case " \$* " in *' all-dependencies '*) exit 1 ;; esac
exec $(command -v s6-rc-db) "\$@"
EOF
chmod +x "$D/bin/s6-rc-db"
expect_eq "s6-rc-db fails for a service: it isn't started first" \
    "$(PATH="$D/bin:$PATH" first default "$D/same" | grep -c 'not started before the network')" "3"
ln -s ../db-gone "$D/gone/compiled"
expect_eq "s6-rc-db fails for the lists: logged" "$(first default "$D/gone" | grep -c 's6-rc-db .* failed$')" "2"

section "an instance beside a reload"
# Its s6-svlink makes s6-svscan scan, and a scan while s6-rc-update links its
# directories made the update fail and end every supervisor.
printf '[Service]\nExecStart=/bin/sleep 1002\n' > "$W/units/besidereload@.service"
call Reload
echo 'TimeoutStopSec=9' >> "$W/units/besidereload@.service"
old=$(readlink "$R/live")
call Reload &
reload=$!
sleep 0.2
call StartUnit ss besidereload@1.service replace
tries=200
while [ $tries -gt 0 ] && [ ! -L "$R/live/scandir/besidereload@1.service" ]; do tries=$((tries - 1)); sleep 0.05; done
new=$(readlink "$R/live")
[ $tries -gt 0 ] && [ "$new" != "$old" ] && ok "an instance is linked after the update" \
    || bad "an instance was linked during the update (or never): $old, $new"
wait $reload
expect_state besidereload@1.service active/running
call StopUnit ss besidereload@1.service replace

section "job side effects"
# ActiveState values from PropertiesChanged on a unit's object, for a while
# (the GNOME session leader waits on these for a target stopped by Conflicts=).
watch_state() {
    timeout "$2" python3 -c '
import sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def cb(conn, sender, path, iface, member, params):
    v = params.unpack()[1].get("ActiveState")
    if v:
        print(v, flush=True)
c.signal_subscribe(None, "org.freedesktop.DBus.Properties", "PropertiesChanged", sys.argv[2], None, 0, cb)
print("ready", flush=True)
GLib.MainLoop().run()' "unix:path=$R/bus" "$(upath "$1")" >"$3" 2>&1 &
    tries=25
    while [ $tries -gt 0 ] && ! grep -q ready "$3" 2>/dev/null; do tries=$((tries - 1)); sleep 0.2; done
}
call StartUnit ss cfa.service replace
expect_state cfa.service active/running
watch_state cfa.service 6 "$W/cfa-signals.out"
call StartUnit ss cfb.service replace
expect_state cfb.service active/running
expect_state cfa.service inactive/dead
tries=30
while [ $tries -gt 0 ] && ! grep -qx inactive "$W/cfa-signals.out"; do tries=$((tries - 1)); sleep 0.2; done
grep -qx inactive "$W/cfa-signals.out" && ok "PropertiesChanged ActiveState=inactive for the unit stopped by Conflicts=" \
    || bad "no inactive PropertiesChanged for cfa: $(tr '\n' ' ' < "$W/cfa-signals.out")"
call StopUnit ss cfb.service replace
call StartUnit ss pparent.service replace
call StartUnit ss pchild.service replace
expect_state pchild.service active/running
before=$(prop pchild.service Service MainPID)
call RestartUnit ss pparent.service replace
tries=25
while [ $tries -gt 0 ] && { a=$(prop pchild.service Service MainPID); [ "$a" = "$before" ] || [ "$a" = 0 ]; }; do tries=$((tries - 1)); sleep 0.2; done
after=$(prop pchild.service Service MainPID)
[ "$after" != "$before" ] && [ "$after" != 0 ] && ok "restarting the PartOf= target restarts the part ($before -> $after)" \
    || bad "pchild MainPID $before -> $after after restarting pparent"
call StopUnit ss pparent.service replace
expect_state pchild.service inactive/dead
call StartUnit ss swuuser.service replace
expect_state swu.service active/running
call StopUnit ss swuuser.service replace
tries=25
while [ $tries -gt 0 ] && [ "$(state swu.service)" != inactive/dead ]; do tries=$((tries - 1)); sleep 0.2; done
expect_state swu.service inactive/dead
watch_state swt.target 8 "$W/swt-signals.out"
call StartUnit ss swt.target replace
tries=25
while [ $tries -gt 0 ] && [ ! -s "$R/swtw.out" ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "the StopWhenUnneeded= target ran its Wants=" "$(cat "$R/swtw.out" 2>/dev/null)" "ran"
expect_state swt.target inactive/dead
tries=30
while [ $tries -gt 0 ] && ! grep -qx inactive "$W/swt-signals.out"; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "the target's PropertiesChanged: active, then inactive" "$(grep -x 'active\|inactive' "$W/swt-signals.out" | uniq | tr '\n' ' ')" "active inactive "
call StartUnit ss swt.target replace
tries=25
while [ $tries -gt 0 ] && [ "$(lines "$R/swtw.out")" -lt 2 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "and can be started again" "$(lines "$R/swtw.out")" "2"

call StartUnit ss nbound.service replace
expect_state nstop.service active/running
expect_state nbound.service active/running
touch "$R/nstop.go"
tries=50
while [ $tries -gt 0 ] && [ "$(state nbound.service)" != inactive/dead ]; do tries=$((tries - 1)); sleep 0.2; done
expect_state nstop.service inactive/dead
expect_state nbound.service inactive/dead
# The daemon sees it within about a second, when a restart is long over: it is
# the old run's, and the new one stays.
call StartUnit ss nrestart.service replace
expect_state nrestart.service active/running
for i in 1 2 3 4; do
    call RestartUnit ss nrestart.service replace
    sleep 2.5
    expect_state nrestart.service active/running
done
call StopUnit ss nrestart.service replace
expect_state nrestart.service inactive/dead
call StartUnit ss nworker.service replace
expect_state nworker.service active/running
touch "$R/nworker.go"
tries=50
while [ $tries -gt 0 ] && [ ! -e "$R/nworker.sent" ]; do tries=$((tries - 1)); sleep 0.2; done
[ -e "$R/nworker.sent" ] && ok "a worker sent STOPPING=1" || bad "nworker's worker did not send"
sleep 1
expect_state nworker.service active/running
expect_eq "NotifyAccess=main refuses a worker's message" "$(prop nworker.service Service StatusText)" "main"
call StopUnit ss nworker.service replace

# polkitd's question for every caller (GetUnitByPIDFD), here for hello's main process.
hp=$(prop hello.service Service MainPID)
r=$(python3 -c '
import os, sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
fds = Gio.UnixFDList.new()
fds.append(os.pidfd_open(int(sys.argv[2])))
r, _ = c.call_with_unix_fd_list_sync("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "GetUnitByPIDFD", GLib.Variant("(h)", (0,)), None, 0, -1, fds, None)
o, name, inv = r.unpack()
print(o, name)' "unix:path=$R/bus" "$hp" 2>&1)
# Unprivileged, the sandbox's services share the caller's cgroup, so the
# unit is the host's; the answer must be GetUnitByPID's (as root, hello's).
byp=$($B call $MGR GetUnitByPID u "$hp" | cut -d'"' -f2)
case $r in
    "$byp "*.service) ok "GetUnitByPIDFD answers as GetUnitByPID ($r)" ;;
    *) bad "GetUnitByPIDFD: $r (GetUnitByPID: $byp)" ;;
esac

section "Accept=yes sockets"
# One line to a unix socket, the first reply line back.
cli() {
    timeout 10 python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall((sys.argv[2] + "\n").encode())
print(s.makefile().readline().strip())' "$1" "$2" 2>&1
}
me=$(id -u)
expect_state echo.socket active/listening
expect_state rawfd.socket active/listening
"$(dirname "$0")/../target/debug/initconvert-gen" --config "$W/uinitconverter.conf" plan >"$W/accept-plan.out" 2>&1
r=$(cli "$R/echo.sock" hi)
case $r in
    "echo:hi fds=1 names=connection fd3=True pidok=True inst=0-"*"-$me") ok "connection on stdin/stdout and fd 3, LISTEN_*, instance name ($r)" ;;
    *) bad "echo reply: $r" ;;
esac
wait_file "$R/echo.post" "^0-.* success$" && ok "ExecStopPost= ran with SERVICE_RESULT=success" || bad "echo.post: $(cat "$R/echo.post" 2>/dev/null)"
grep -q "^pre 0-" "$R/echo.pre" 2>/dev/null && ok "ExecStartPre= ran for the connection" || bad "echo.pre: $(cat "$R/echo.pre" 2>/dev/null)"
r=$(cli "$R/echo.sock" fail)
case $r in echo:fail*) ok "failing instance answered" ;; *) bad "fail reply: $r" ;; esac
wait_file "$R/echo.post" "^1-.* exit-code$" && ok "failed instance: SERVICE_RESULT=exit-code" || bad "echo.post: $(cat "$R/echo.post" 2>/dev/null)"
expect_state echo.socket active/listening
expect_state badacc.socket failed/failed
p1=$(s6-svstat -p "$R/live/servicedirs/badacc.socket" 2>/dev/null)
sleep 1.5
p2=$(s6-svstat -p "$R/live/servicedirs/badacc.socket" 2>/dev/null)
[ -n "$p1" ] && [ "$p1" = "$p2" ] && [ "$p1" != -1 ] && ok "a socket that can't bind waits instead of restarting" \
    || bad "badacc.socket run pid $p1 then $p2"
r=$(cli "$R/rawfd.sock" x)
expect_eq "connection only on fd 3, stdin /dev/null (Type=oneshot)" "$r" "raw:x stdin=/dev/null"

cli "$R/echo.sock" hold >"$W/accept-hold.out" &
holdpid=$!
wait_file "$R/echo.hold" "^2-" && ok "held connection running" || bad "hold instance didn't start"
expect_eq "NConnections" "$(prop echo.socket Socket NConnections)" "1"
expect_eq "NAccepted" "$(prop echo.socket Socket NAccepted)" "3"
call StopUnit ss echo.socket replace
expect_state echo.socket inactive/dead
[ ! -e "$R/echo.sock" ] && ok "RemoveOnStop= removed the socket" || bad "$R/echo.sock still there after stop"
touch "$R/echo.release"
wait "$holdpid"
case $(cat "$W/accept-hold.out") in
    "echo:hold "*"inst=2-"*) ok "connection kept running after the socket stopped" ;;
    *) bad "hold reply: $(cat "$W/accept-hold.out")" ;;
esac
wait_file "$R/echo.post" "^2-.* success$" && ok "held instance finished" || bad "echo.post: $(cat "$R/echo.post" 2>/dev/null)"
call StartUnit ss echo.socket replace
expect_state echo.socket active/listening
r=$(cli "$R/echo.sock" again)
case $r in "echo:again "*"inst=3-"*) ok "restarted socket serves, numbering goes on" ;; *) bad "reply after restart: $r" ;; esac
# Connection instances as units: listed, with their state and main
# process while they run, and stopped by `systemctl stop`.
rm -f "$R/echo.release"
cli "$R/echo.sock" hold >"$W/accept-hold2.out" &
holdpid=$!
wait_file "$R/echo.hold" "^4-" && ok "second held connection running" || bad "hold instance 4 didn't start"
inst=echo@$(grep '^4-' "$R/echo.hold").service
expect_state "$inst" active/running
mainpid=$(prop "$inst" Service MainPID)
grep -q "echo.py" "/proc/$mainpid/cmdline" 2>/dev/null && ok "MainPID is the connection's ExecStart= process" \
    || bad "$inst MainPID $mainpid: $(tr '\0' ' ' < "/proc/$mainpid/cmdline" 2>/dev/null)"
$B call $MGR ListUnits | grep -q "\"$inst\"" && ok "ListUnits lists the running connection" || bad "$inst not in ListUnits"
if [ -n "$SR" ]; then
    scl() { SYSTEMCTL=$(dirname "$SR")/systemctl "$(dirname "$0")/systemctl.sh" "$@" 2>&1; }
    scl list-units 'echo@*' --plain --legend=no | grep -q "^$inst *loaded *active *running" \
        && ok "systemctl list-units shows the connection" || bad "list-units echo@*: $(scl list-units 'echo@*' --plain --legend=no)"
    scl status "$inst" | grep -q "Main PID: $mainpid" \
        && ok "systemctl status shows its main PID" || bad "status $inst: $(scl status "$inst")"
fi
call StopUnit ss "$inst" replace
wait "$holdpid"
expect_state "$inst" inactive/dead
wait_file "$R/echo.post" "^4-.* success$" && ok "stopped connection: ExecStopPost= ran, SERVICE_RESULT=success" || bad "echo.post: $(cat "$R/echo.post" 2>/dev/null)"
$B call $MGR ListUnits | grep -q "\"$inst\"" && bad "$inst still listed after it ended" || ok "an ended connection is no longer listed"
expect_eq "NConnections after the stop" "$(prop echo.socket Socket NConnections)" "0"
sleep 0.5
left=$(find "$R/run/units" -maxdepth 1 \( -name 'echo@*' -o -name 'rawfd@*' \) | wc -l)
expect_eq "no instance state left behind" "$left" "0"
expect_eq "no connection files left" "$(ls "$R/run/units/echo.socket/connections" | wc -l)" "0"
# TCP: the reply carries REMOTE_ADDR/REMOTE_PORT and the instance name
# systemd would give (n-LOCALIP:PORT-REMOTEIP:PORT).
tcp_cli() {
    timeout 10 python3 -c '
import socket, sys
s = socket.create_connection((sys.argv[1], int(sys.argv[2])))
s.sendall(b"hi\n")
print(s.makefile().readline().strip())' "$1" "$2" 2>&1
}
if [ -x "$W/bin/s6-tcpserverd" ] || command -v s6-tcpserverd >/dev/null; then
    port=$(cat "$W/tcp.port")
    expect_state tcpacc.socket active/listening
    r=$(tcp_cli 127.0.0.1 "$port")
    rport=$(echo "$r" | sed -n 's/.* port=\([0-9]*\) .*/\1/p')
    expect_eq "TCP connection: REMOTE_ADDR/PORT, fd 3, instance name" "$r" \
        "tcp:hi addr=127.0.0.1 port=$rport fds=1 fd3=True dev=lo inst=0-127.0.0.1:$port-127.0.0.1:$rport"
    if [ -e "$W/tcp6.port" ]; then
        port6=$(cat "$W/tcp6.port")
        r=$(tcp_cli ::1 "$port6")
        rport=$(echo "$r" | sed -n 's/.* port=\([0-9]*\) .*/\1/p')
        expect_eq "IPv6 connection: instance name without brackets" "$r" \
            "tcp:hi addr=::1 port=$rport fds=1 fd3=True dev= inst=0-::1:$port6-::1:$rport"
    else
        echo "SKIP IPv6 Accept=yes (no ::1 on the loopback)"
    fi
    tries=25
    while [ $tries -gt 0 ] && [ "$(find "$R/run/units" -maxdepth 1 -name 'tcp*acc@*' | wc -l)" != 0 ]; do tries=$((tries - 1)); sleep 0.2; done
    expect_eq "no TCP instance state left behind" "$(find "$R/run/units" -maxdepth 1 -name 'tcp*acc@*' | wc -l)" "0"
else
    grep tcpacc.socket "$W/accept-plan.out" | grep -q "s6-tcpserverd is not installed" \
        && ok "TCP Accept=yes socket skipped without s6-tcpserverd" || bad "tcpacc.socket in plan: $(grep tcpacc "$W/accept-plan.out")"
    echo "SKIP TCP Accept=yes connections (no s6-tcpserverd; SANDBOX_S6NET_BIN=DIR provides one)"
fi
# IPAddressDeny= on the TCP socket: skipped, and the runner refuses it too.
# Stopped first: a reload that would stop a running service isn't applied live.
call StopUnit ss tcpacc.socket replace >/dev/null
mkdir -p "$W/units/tcpacc.socket.d"
printf '[Socket]\nIPAddressDeny=any\n' > "$W/units/tcpacc.socket.d/deny.conf"
call Reload
BIN=$(dirname "$0")/../target/debug
"$BIN/initconvert-gen" --config "$W/uinitconverter.conf" plan 2>&1 | grep tcpacc.socket | grep -q 'IPAddressDeny= can.t be enforced' \
    && ok "TCP Accept=yes socket with IPAddressDeny= skipped" || bad "tcpacc.socket is not skipped for IPAddressDeny="
call StartUnit ss tcpacc.socket replace >/dev/null && bad "tcpacc.socket was started" || ok "starting it is refused"
grep -q 'IPAddressDeny= can.t be enforced' "$W/last-error" && ok "the error names the setting" || bad "error: $(cat "$W/last-error")"
for c in accept connection; do
    # `accept` waits after a failure, as badacc.socket's.
    timeout 2 "$BIN/initconvert-runner" $c --config "$W/uinitconverter.conf" -- tcpacc.socket </dev/null 2>&1 \
        | grep -q 'IPAddressDeny= can.t be enforced' && ok "the runner's $c refuses it" || bad "the runner's $c doesn't refuse tcpacc.socket"
done
expect_eq "its port is closed" "$(tcp_cli 127.0.0.1 "$(cat "$W/tcp.port")" | tail -n 1)" "ConnectionRefusedError: [Errno 111] Connection refused"
rm "$W/units/tcpacc.socket.d/deny.conf"
call Reload
if [ -n "$SR" ]; then
    st=$(SYSTEMCTL=$(dirname "$SR")/systemctl "$(dirname "$0")/systemctl.sh" status echo.socket 2>&1)
    echo "$st" | grep -q "Listen: $R/echo.sock (Stream)" && echo "$st" | grep -q "Accepted: 5; Connected: 0" \
        && ok "systemctl status shows Listen: and the connection counts" || bad "systemctl status echo.socket: $st"
fi

section "isolate"
# AllowIsolate=: t.target has none, so isolating it is refused and stops
# nothing; multi-user.target has it. IgnoreOnIsolate=yes keeps a unit up,
# the other one outside multi-user.target is stopped.
call StartUnit ss isokeep.service replace || bad "start isokeep.service"
call StartUnit ss isodrop.service replace || bad "start isodrop.service"
expect_state isokeep.service active/running
expect_state isodrop.service active/running
if $B call $MGR StartUnit ss t.target isolate >/dev/null 2>"$W/last-error"; then
    bad "isolate of t.target (no AllowIsolate=) accepted"
else
    grep -q 'may not be isolated' "$W/last-error" && ok "isolate refused without AllowIsolate=" \
        || bad "isolate of t.target: $(cat "$W/last-error")"
fi
if $B call $MGR StopUnit ss multi-user.target isolate >/dev/null 2>"$W/last-error"; then
    bad "isolate mode accepted for a stop"
else
    grep -q 'only valid for start' "$W/last-error" && ok "isolate refused for a stop" \
        || bad "isolate stop: $(cat "$W/last-error")"
fi
expect_state isodrop.service active/running
call StartUnit ss multi-user.target isolate || bad "isolate multi-user.target"
tries=100
while [ $tries -gt 0 ] && ! $B call $MGR ListJobs | grep -qx 'a(usssoo) 0'; do tries=$((tries - 1)); sleep 0.2; done
expect_state isodrop.service inactive/dead
expect_state isokeep.service active/running
expect_state hello.service active/running

# With JOURNAL=no a service's output goes through a pipe that s6rc-fdholder
# holds. When s6-ftrigrd dies while s6-rc-update links the service
# directories, the update ends before it makes the new loggers' pipes, and
# the new service's start waited for ever (work_history part 280).
if [ "$journal" = no ]; then
    section "a failed linking"
    fdh=$R/live/servicedirs/s6rc-fdholder/s
    pipes() { s6-fdholder-list "$fdh" | grep -c "^pipe:s6rc-[rw]-$1\.log\$"; }
    printf '[Service]\nExecStart=/bin/sh -c "echo linked anew; exec sleep 1000"\n' > "$W/units/pipe-new.service"
    s6-fdholder-list "$fdh" | sort > "$W/pipes.before"
    echo pipe-new.service.log > "$W/fail-linking"
    call Reload && ok "the reload recovers" || bad "Reload: $(cat "$W/last-error")"
    [ ! -e "$W/fail-linking" ] && grep -q "installing the set failed, retrying" "$W/daemon.log" \
        && ok "its first install failed" || bad "the install didn't fail"
    expect_eq "the new logger has its pipes" "$(pipes pipe-new.service)" "2"
    expect_eq "a removed logger's pipes are gone" "$(pipes gone.service)" "0"
    expect_eq "every other pipe stayed" "$(s6-fdholder-list "$fdh" | grep -v pipe-new | sort | comm -3 "$W/pipes.before" - | tr -d '\t' | tr '\n' ' ')" ""
    timeout 20 $B call $MGR StartUnit ss pipe-new.service replace >/dev/null 2>&1
    expect_state pipe-new.service active/running
    expect_log pipe-new.service "linked anew"
    call StopUnit ss pipe-new.service replace
fi

section "a reload leaves s6-svscan nothing to start again"
# A supervisor that s6-svscan starts again while s6-rc-update links the
# service directories ends its s6-ftrigrd, and at worst every service
# (work_history part 311): those of the services that are down go before.
unsupervised() {
    for d in "$R"/live/servicedirs/*; do s6-svok "$d" || echo "${d##*/}"; done
}
printf '[Service]\nExecStart=/bin/sleep 1000\n' > "$W/units/detach-new.service"
expect_eq "every service directory has a supervisor" "$(unsupervised)" ""
up=$(s6-svstat -o pid "$R/live/servicedirs/hello.service")
echo unset > "$W/watch-install"
call Reload && ok "the reload works" || bad "Reload: $(cat "$W/last-error")"
expect_eq "no supervisor of a service that is down in the update" "$(cat "$W/watch-install")" ""
rm "$W/watch-install"
expect_eq "every one has its supervisor again" "$(unsupervised)" ""
expect_eq "a running service goes on" "$(s6-svstat -o pid "$R/live/servicedirs/hello.service")" "$up"
# An update that fails for good leaves them startable.
printf '[Service]\nExecStart=/bin/sleep 1001\n' > "$W/units/detach-new.service"
: > "$W/fail-install"
call Reload >/dev/null && bad "the update didn't fail" || ok "the update fails"
rm "$W/fail-install"
expect_eq "every one has its supervisor after the failure" "$(unsupervised)" ""
call StartUnit ss detach-new.service replace
expect_state detach-new.service active/running
call StopUnit ss detach-new.service replace
call Reload && ok "the next reload works" || bad "Reload: $(cat "$W/last-error")"

section "s6-rc changes by hand beside reloads"
# One got the lock between the reload's taking services off s6-svscan and its
# s6-rc-update, and waited for a supervisor that nobody started.
: > "$W/by-hand"
while [ -e "$W/by-hand" ]; do
    timeout 15 s6-rc -l "$R/live" -b -u change loser.service && timeout 15 s6-rc -l "$R/live" -b -d change loser.service \
        || echo failed >> "$W/by-hand.failed"
done >/dev/null 2>&1 &
hand=$!
for i in 1 2 3 4; do
    printf '[Service]\nExecStart=/bin/sleep 100%s\n' "$i" > "$W/units/detach-new.service"
    timeout 20 $B call $MGR Reload >/dev/null 2>&1 && ok "reload $i beside them" || bad "reload $i beside them hangs or fails"
done
rm "$W/by-hand"
wait $hand
[ ! -e "$W/by-hand.failed" ] && ok "none of them failed" || bad "$(wc -l < "$W/by-hand.failed") failed or hung"

section "a path unit's service ends after a quiet time"
# lvl.path looks every 60 s by now: the daemon's signal tells it.
expect_state lvl.service active/running
pid=$(prop lvl.service Service MainPID)
kill "$pid"
tries=20
while [ $tries -gt 0 ]; do
    new=$(prop lvl.service Service MainPID)
    [ -n "$new" ] && [ "$new" != 0 ] && [ "$new" != "$pid" ] && break
    tries=$((tries - 1)); sleep 0.2
done
[ $tries -gt 0 ] && ok "started again ($((20 - tries)) x 0.2 s)" || bad "lvl.service not started again: MainPID $new, was $pid"

section "a path unit whose service ends at once, again and again"
# It stopped looking after 64 signals of the service.
printf '[Service]\nExecStart=/bin/sh -c "echo x >> %s/again.runs"\n' "$R" > "$W/units/pathagain.service"
printf '[Unit]\nStartLimitIntervalSec=0\n' >> "$W/units/pathagain.service"
printf '[Path]\nPathExists=%s/again-flag\n' "$R" > "$W/units/pathagain.path"
touch "$R/again-flag"
call Reload
call StartUnit ss pathagain.path replace
sleep 26
n=$(wc -l < "$R/again.runs")
sleep 2
[ "$(wc -l < "$R/again.runs")" -gt "$n" ] && ok "still started after $n times" || bad "not started any more after $n times"
rm "$R/again-flag"
call StopUnit ss pathagain.path replace

section "stop commands of a service that never started"
# As systemd 262 does (work_history part 283): "after the start|after the stop".
sp() { [ ! -e "$R/sp-$1.out" ] || tr '\n' ' ' < "$R/sp-$1.out"; }
sp_check() {
    call StartUnit ss "$2.service" replace
    # The daemon answers the stop once the start is over.
    sleep 0.7
    a=$(sp "$1")
    call StopUnit ss "$2.service" replace
    tries=30
    while [ $tries -gt 0 ] && ! $B call $MGR ListJobs | grep -qx 'a(usssoo) 0'; do tries=$((tries - 1)); sleep 0.1; done
    sleep 0.3
    expect_eq "$2" "$a|$(sp "$1")" "$3"
}
for t in long one; do
    sp_check $t-ok sp-$t-ok "|stop post "
    sp_check $t-cond sp-$t-cond "|"
    sp_check $t-cond@ sp-$t-cond@a "|"
    sp_check $t-assert sp-$t-assert "|"
    sp_check $t-dep sp-$t-dep "|"
    sp_check $t-execcond sp-$t-execcond "post |post "
    sp_check $t-pre sp-$t-pre "post |post "
    sp_check $t-fail sp-$t-fail "post |post "
done

section "a shutdown ends running starts"
# A start holds s6-rc's lock until its service is ready, and rc.shutdown's
# `s6-rc -Da change` waited for it: 180 s, then every service was killed.
stop_starts() {
    t0=$(date +%s)
    timeout 60 "$IC" rc stop-starts --live "$R/live" > "$W/stop-starts.out" 2>&1
    rc=$?
    t1=$(date +%s)
    [ $rc = 0 ] && [ $((t1 - t0)) -lt 5 ] && ok "$1: ended at once" || bad "$1: exit $rc after $((t1 - t0)) s: $(cat "$W/stop-starts.out")"
}
wait_file() { tries=50; while [ $tries -gt 0 ] && [ ! -s "$1" ]; do tries=$((tries - 1)); sleep 0.1; done; }
svup() { s6-svstat -o up "$R/live/servicedirs/$1" 2>/dev/null; }
# As at boot: a change of several services, by s6-rc itself.
rm -f "$R/hold4-ready"
$L -up change default stuck.service stuck-after.service > /dev/null 2>&1 &
hold=$!
tries=50
while [ $tries -gt 0 ] && [ "$(svup stuck.service)" != true ]; do tries=$((tries - 1)); sleep 0.1; done
: > "$R/run/shutting-down"
# Running, but not recorded in s6-rc: one that is ready (beside2, as those
# initconvertd starts beside a change) and one that isn't (hold4).
# As start_beside(): with JOURNAL=no its logger, a dependency, first.
[ $journal = no ] && s6-svc -uwU -T 5000 "$R/live/servicedirs/beside2.service.log"
s6-svc -uwu -T 5000 "$R/live/servicedirs/beside2.service"
s6-svc -uwu -T 5000 "$R/live/servicedirs/hold4.service"
stop_starts "a longrun never ready"
wait $hold 2>/dev/null
expect_eq "its service is down" "$(svup stuck.service)" "false"
[ ! -e "$R/stuck-after.out" ] && ok "what waited for it didn't start" || bad "stuck-after.service started"
expect_eq "a service not ready is stopped too" "$(svup hold4.service)" "false"
expect_eq "a ready one is left to s6-rc" "$(svup beside2.service)" "true"
in_s6rc beside2.service && ok "recorded in it" || bad "beside2 isn't up in s6-rc: $(cat "$W/stop-starts.out")"
in_s6rc stuck-dep.service.stop && ok "the .stop oneshot of what the start needed is up" || bad "stuck-dep.service.stop isn't up: $(cat "$W/stop-starts.out")"
$L -b -d change beside2.service stuck-dep.service
expect_eq "its ExecStop= runs" "$(cat "$R/stuck-dep.out" 2>/dev/null)" "stop"
expect_eq "the others wait for s6-rc" "$(svup hello.service)" "true"
rm -f "$R/run/shutting-down"
# rc.init's change before the boot's: a firewall that hangs.
$L -b -d change fw-gate.service
rm -f "$R/fw-gate.pids"
: > "$R/fw-hang"
# At boot no initconvertd runs yet; here it can be reading s6-rc's state, and
# the change is refused then.
for _ in 1 2 3; do
    timeout 60 "$IC" rc start-before-network default 30000 --live "$R/live" > "$W/first.out" 2>&1 &
    hold=$!
    wait_file "$R/fw-gate.pids"
    [ ! -s "$R/fw-gate.pids" ] && grep -q 'unable to take locks' "$W/first.out" || break
    wait $hold
done
[ -s "$R/fw-gate.pids" ] || cat "$W/first.out"
: > "$R/run/shutting-down"
stop_starts "a firewall that hangs"
wait $hold
pid_ended "$R/fw-gate.pids" && ok "its command is gone" || bad "its command runs on"
expect_eq "it ran once" "$(lines "$R/fw-gate.pids")" "1"
rm -f "$R/run/shutting-down" "$R/fw-hang"
# A oneshot, started by the daemon: no start timeout by default.
call StartUnit ss stuck-oneshot.service replace
wait_file "$R/stuck-oneshot.pid"
kill -0 "$(cat "$R/stuck-oneshot.pid")" 2>/dev/null && ok "stuck-oneshot runs" || bad "stuck-oneshot: no process '$(cat "$R/stuck-oneshot.pid")'"
: > "$R/run/shutting-down"
stop_starts "a oneshot that never ends"
kill -0 "$(cat "$R/stuck-oneshot.pid")" 2>/dev/null && bad "its command runs on" || ok "its command is gone"
expect_eq "no further command, ExecStopPost= ran" "$(tr '\n' ' ' < "$R/stuck-oneshot.out")" "post "
# On-demand units: the daemon ends their starts, stop-instances doesn't wait.
rm -f "$R/run/shutting-down"
call StartUnit ss stuck@a.service replace
call StartUnit ss stuck-oneshot@a.service replace
wait_file "$R/stuck-oneshot@.pid"
kill -0 "$(cat "$R/stuck-oneshot@.pid")" 2>/dev/null && ok "stuck-oneshot@a runs" || bad "stuck-oneshot@a: no process"
sleep 0.5
: > "$R/run/shutting-down"
t0=$(date +%s)
timeout 60 "$IC" rc stop-instances --bus "$BUSADDR" > "$W/stop-instances.out" 2>&1
expect_eq "stop-instances with stuck instances" "$?:$(cat "$W/stop-instances.out")" "0:"
[ $(($(date +%s) - t0)) -lt 5 ] && ok "at once" || bad "stop-instances took $(($(date +%s) - t0)) s"
tries=20
while [ $tries -gt 0 ] && kill -0 "$(cat "$R/stuck-oneshot@.pid")" 2>/dev/null; do tries=$((tries - 1)); sleep 0.1; done
[ $tries -gt 0 ] && ok "the on-demand oneshot's command is gone" || bad "the on-demand oneshot runs on"
rm -f "$R/run/shutting-down"
# A stop in progress holds the lock too, and is left to finish.
$L -b -u change slow-stop.service
sleep 0.3
$L -b -d change slow-stop.service &
hold=$!
sleep 0.5
stop_starts "a stop in progress"
wait $hold
expect_eq "the stop finished by itself" "$?:$(cat "$R/slow-stop.out" 2>/dev/null)" "0:stopped"

section "a shutdown stops the bus's users before the daemon"
# NetworkManager called its dispatcher while stopping. initconvertd, with
# nothing of its own to stop, was gone, and the bus held the call for 25 s.
# A tree of its own: a bus, the daemon, and a client that is slow to stop.
D="$W/down"
mkdir -p "$D/src" "$D/scan"
for s in dbus uinitconverterd client; do
    mkdir -p "$D/src/$s/dependencies.d"
    echo longrun > "$D/src/$s/type"
    [ $s = dbus ] || : > "$D/src/$s/dependencies.d/dbus"
    printf '#!/bin/sh\nexec sleep 1000\n' > "$D/src/$s/run"
done
cat > "$D/src/client/run" <<EOF
#!/bin/sh
trap 'sleep 1; s6-svstat -o up $D/live/servicedirs/uinitconverterd > $D/daemon-up; exit 0' TERM
: > $D/client-ready
while :; do sleep 0.1; done
EOF
s6-rc-compile "$D/db" "$D/src"
s6-svscan "$D/scan" > "$D/svscan.log" 2>&1 &
downscan=$!
tries=50
while [ $tries -gt 0 ] && ! s6-svscanctl -a "$D/scan" 2>/dev/null; do tries=$((tries - 1)); sleep 0.1; done
s6-rc-init -c "$D/db" -l "$D/live" "$D/scan"
s6-rc -l "$D/live" -u change client uinitconverterd
tries=50
while [ $tries -gt 0 ] && [ ! -e "$D/client-ready" ]; do tries=$((tries - 1)); sleep 0.1; done
timeout 60 "$IC" rc stop-services --live "$D/live" > "$D/stop.out" 2>&1
expect_eq "stop-services" "$?" "0"
expect_eq "the daemon runs until the bus's user is down" "$(cat "$D/daemon-up" 2>/dev/null)" "true"
expect_eq "then everything is down" "$(s6-rc -l "$D/live" -a list)" ""
# Without the daemon up, everything else is still stopped, and it isn't started.
s6-rc -l "$D/live" -u change dbus
timeout 60 "$IC" rc stop-services --live "$D/live" > "$D/stop2.out" 2>&1
expect_eq "stop-services without the daemon" "$?:$(s6-rc -l "$D/live" -a list)" "0:"
grep -q 'uinitconverterd: starting' "$D/stop2.out" && bad "the daemon was started" || ok "the daemon isn't started for it"
s6-svscanctl -t "$D/scan"
wait $downscan

section "work directories that others can change"
mkdir -p "$W/own" "$W/pub/sb"
chmod 1777 "$W/pub"
ln -s "$W/pub/sb" "$W/own/to-pub"
ln -s "$W/own" "$W/pub/to-own"
private() { "$(dirname "$0")/private-dir.sh" "$1" 2>/dev/null && echo yes || echo no; }
expect_eq "private-dir.sh: one's own directory, or one that isn't there yet" \
    "$(private "$W/own") $(private "$W/own/new/sb")" "yes yes"
expect_eq "private-dir.sh: no directory like /tmp, none in it, no symlink to or from there" \
    "$(private "$W/pub") $(private "$W/pub/sb") $(private "$W/pub/new") $(private "$W/own/to-pub") $(private "$W/pub/to-own/sb")" \
    "no no no no no"
# If they did go on, sandbox.sh would stop at its runtime directory (below a
# file here) and check.sh at the mark of an earlier check.
touch "$W/pub/sb/checked"
for s in sandbox check; do
    expect_eq "$s.sh refuses such a work directory" \
        "$(XDG_RUNTIME_DIR="$W/checked" "$(dirname "$0")/$s.sh" "$W/pub/sb" 2>&1 | cut -c1-29)" \
        "error: other users can change"
done
[ -e "$W/pub/sb/checked" ] && ok "and leaves it as it is" || bad "sandbox.sh deleted a work directory it refused"

section "end state"
# As `s6 live install` leaves it: closed at the next change.
chmod 0644 "$R/live/lock"
call RestartUnit ss hello.service replace
tries=25
while [ $tries -gt 0 ] && [ "$(stat -Lc %a "$R/live/lock")" != 600 ]; do tries=$((tries - 1)); sleep 0.2; done
expect_eq "the daemon closes an open live lock" "$(stat -Lc %a "$R/live/lock")" 600
expect_eq "unit texts are root's only" \
    "$(find -L "$R/live/servicedirs" "$R/run/units" \( -path '*/data/unit' -o -name snapshot \) -type f -perm /077 2>/dev/null | wc -l)" 0
# A shared lock needs only a file one can read: another user could hold up
# every change (the reloads above made this live directory).
expect_eq "s6-rc's locks are for their owner only" "$(stat -c %a "$R/live/lock" "$W/repo/lock" | tr '\n' ' ')" "600 600 "
# A job that never finishes (logind's stop of user@0 did) holds everyone
# waiting behind it. Asked once per turn: cal.timer starts a job every 3 s.
tries=50
while jobs=$($B call $MGR ListJobs) && [ "$jobs" != "a(usssoo) 0" ] && [ $tries -gt 0 ]; do tries=$((tries - 1)); sleep 0.2; done
[ "$jobs" = "a(usssoo) 0" ] && ok "no job left" || bad "jobs left at the end: $jobs"
report_damage "the end"
# TOOLS= in the sandbox's config: the daemon's and runners' s6-svc calls
# (restarts, stops above) ran the logging wrapper.
[ -s "$W/tools-s6-svc.log" ] && ok "TOOLS= wrapper used for s6-svc" || bad "TOOLS=: s6-svc wrapper never ran"
[ -s "$W/damage.seen" ] && bad "damage seen: $(tr '\n' ';' < "$W/damage.seen")" || ok "no damage at any section boundary"

echo
echo "passed: $pass  failed: $fail"
[ "$fail" -eq 0 ]
