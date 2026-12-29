#!/bin/bash
# The systemd boot and the s6 boot side by side in the GNOME VM of
# tests/gnome-vm.sh: memory use, and the time a boot and a shutdown take.
# The configurations, each its own disk image:
#
#   systemd    Fedora Workstation as it is, nothing of uinitconverter installed
#   s6         the s6 boot with `initconvert init`'s defaults (rsyslog and
#              s6-log, NetworkManager's DNS, dbus-daemon)
#   s6-same    the s6 boot with Fedora's journal, resolver and bus
#              (--journal=yes --resolved=yes --bus=broker)
#   s6-dracut  as s6, with Fedora's initramfs (--boot-only-s6=no)
#
#   tests/vm-bench.sh DIR prepare     # DIR/bench/CONFIG.qcow2: set up, then booted once
#   tests/vm-bench.sh DIR memory [N]  # N boots of each (default 6)
#   tests/vm-bench.sh DIR boot [N]    # N boots and shutdowns of each (default 10)
#   tests/vm-bench.sh DIR report      # medians and ranges, from DIR/bench/results
#
# CONFIGS="s6 s6-dracut" limits prepare, memory and boot to these; RESULTS is
# another directory for the results. Prepare what is to be compared in one
# run: it ends by giving every image the same downloads (Fedora's update list,
# app ratings, firmware list). GNOME Software keeps them in memory, and with
# another mirror's newer list it used 90 MiB more. Measure within 6 hours, or
# dnf downloads the list again. report warns when GNOME Software differs.
#
# memory: three VMs at a time, each boot from the prepared image (a fresh
# overlay, so no boot sees what another one wrote), with GDM's autologin of
# tester. A tests/memcompare.sh snapshot is taken WAIT seconds after boot
# with nothing opened (default 420: about 370 s after boot dnf5daemon-server
# gives back some 115 MiB, with either init, and then nothing moves). The same
# in all the images: no screen blanking and no suspend, and none of the
# background work that starts at its own time (dnf's makecache, GNOME
# Software's downloads).
#
# boot: one VM at a time, the configurations in turn, each on one overlay for
# all its boots; the first boot of each isn't counted. Times are the VM's
# monotonic clock, which starts with the kernel: GDM's start, and tester's
# GNOME Shell ready (its unit in systemd --user, the same with either init).
# The shutdown is from `systemctl poweroff`, 10 s after that, to QEMU's exit.
# At the end the core dumps of each overlay are listed.
#
# CORE_RPMS, STANDALONE_RPMS, SKARNET_RPMS: as in tests/vm-s6-boot.sh.
# VM_MEM: each VM's memory (default 3072 MiB; three run at a time).
set -euo pipefail

TOP=$(cd "$(dirname "$0")/.." && pwd)
VM=$TOP/tests/gnome-vm.sh
usage() { sed -n '2,44s/^# \{0,1\}//p' "$0" >&2; exit 2; }
[ $# -ge 2 ] || usage
D=$(cd "$1" && pwd)
CMD=$2 N=${3:-}
B=$D/bench R=${RESULTS:-$D/bench/results}
WAIT=${WAIT:-420}
export VM_MEM=${VM_MEM:-3072}
read -ra CONFIGS <<<"${CONFIGS:-systemd s6 s6-same s6-dracut}"
S=$(mktemp -d)
cleanup() {
    local f
    for f in "$B"/*/qemu.pid; do
        [ ! -s "$f" ] || "$VM" stop "${f%/*}" >/dev/null 2>&1 || true
    done
    rm -rf "$S"
}
trap cleanup EXIT

# The VM directory NAME, booting IMAGE.
vm_dir() {
    mkdir -p "$B/$1"
    ln -sfn "$2" "$B/$1/base.qcow2"
    ln -sfn "$D/id_ed25519" "$B/$1/id_ed25519"
}

# The boot in the VM directory $2 is the configuration $1.
right_boot() {
    local want
    case $1 in
        systemd) want="systemd no yes yes dbus-broker yes" ;;
        s6) want="s6-svscan yes no no dbus-daemon no" ;;
        s6-same) want="s6-svscan yes yes yes dbus-broker no" ;;
        s6-dracut) want="s6-svscan yes no no dbus-daemon yes" ;;
        *) echo "unknown configuration $1" >&2; return 2 ;;
    esac
    local got
    # shellcheck disable=SC2016
    got=$("$VM" ssh "$B/$2" '
        has() { pgrep -x "$1" >/dev/null && echo yes || echo no; }
        for b in dbus-broker dbus-daemon; do pgrep -u dbus -x "$b" >/dev/null && bus=$b; done
        initrd=no; sudo dmesg | grep "Running in initrd" >/dev/null && initrd=yes
        echo "$(cat /proc/1/comm) $(has initconvertd) $(has systemd-journal) $(has systemd-resolve) ${bus:-none} $initrd"')
    [ "$got" = "$want" ] || { echo "$1: PID 1, initconvertd, journald, resolved, bus, systemd in the initramfs: '$got', not '$want'" >&2; return 1; }
}

newest() { find "$1" -maxdepth 1 -name "$2-[0-9]*.rpm" | sort | tail -1; }
rpms() {
    local core=${CORE_RPMS:-$D/rpmbuild/core/rpms} standalone=${STANDALONE_RPMS:-$D/rpmbuild/standalone/rpms}
    local skarnet=${SKARNET_RPMS:-$HOME/rpmbuild-skarnet/rpms} p dir f
    mkdir "$S/rpms"
    for p in uinitconverter uinitconverterd uinitconverter-{gen,runner,timers,devices,fdstore,linkwatch,journal-relay} \
        skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd s6-dns s6-networking; do
        case $p in
            uinitconverter-fdstore | uinitconverter-linkwatch | uinitconverter-journal-relay) dir=$standalone ;;
            uinitconverter*) dir=$core ;;
            *) dir=$skarnet ;;
        esac
        f=$(newest "$dir" "$p")
        [ -n "$f" ] || { echo "no $p RPM in $dir" >&2; return 1; }
        cp "$f" "$S/rpms/"
    done
}

prepare_one() {
    local c=$1 opts=()
    vm_dir "$c" "$D/base.qcow2"
    "$VM" start "$B/$c"
    "$VM" wait "$B/$c"
    case $c in
        s6-same) opts=(--journal=yes --resolved=yes --bus=broker) ;;
        s6-dracut) opts=(--boot-only-s6=no) ;;
    esac
    "$VM" copy "$B/$c" "$S/setup.sh"
    [ "$c" = systemd ] || "$VM" copy "$B/$c" "$S"/rpms/*.rpm
    "$VM" ssh "$B/$c" sudo bash in/setup.sh "$c" "${opts[@]}"
    "$VM" stop "$B/$c"
    # One boot of it, so what a first boot does once is done.
    "$VM" start "$B/$c" --keep
    "$VM" wait "$B/$c"
    right_boot "$c" "$c"
    sleep 120
    "$VM" stop "$B/$c"
    # The overlay's backing file is the link in the VM's directory, which will
    # lead to this image itself: name what the link leads to now.
    qemu-img rebase -u -f qcow2 -F qcow2 -b "$(readlink -f "$D/base.qcow2")" "$B/$c/run.qcow2"
    mv "$B/$c/run.qcow2" "$B/$c.qcow2"
    echo "$c: ready"
}

# The downloads of the first configuration's image, in all the others.
DOWNLOADS=(var/cache/dnf5daemon-server var/cache/fwupd/metadata.xmlb var/lib/fwupd/metadata
    home/tester/.cache/gnome-software/odrs)
same_downloads() {
    local c
    for c in "${CONFIGS[@]}"; do
        mv "$B/$c.qcow2" "$B/$c/run.qcow2"
        "$VM" start "$B/$c" --keep
        "$VM" wait "$B/$c"
        "$VM" ssh "$B/$c" "systemctl --user stop gnome-software; sudo pkill -x 'dnf5daemon-serv|fwupd'; true"
        if [ "$c" = "${CONFIGS[0]}" ]; then
            "$VM" ssh "$B/$c" "cd / && sudo find ${DOWNLOADS[*]} -maxdepth 0 2>/dev/null | sudo tar cz --selinux -T -" >"$S/downloads.tgz"
            tar tzf "$S/downloads.tgz" >/dev/null
        else
            "$VM" ssh "$B/$c" "cd / && sudo rm -rf ${DOWNLOADS[*]} && sudo tar xz --selinux" <"$S/downloads.tgz"
        fi
        "$VM" ssh "$B/$c" "sudo find /var/cache/dnf5daemon-server -name '*updateinfo.xml*' -printf '$c: %s %f\n'; sync"
        "$VM" stop "$B/$c"
        mv "$B/$c/run.qcow2" "$B/$c.qcow2"
    done
}

snap_one() {
    local c=$1 n=$2 v=$1-$2 f
    vm_dir "$v" "$B/$c.qcow2"
    "$VM" start "$B/$v"
    "$VM" wait "$B/$v"
    right_boot "$c" "$v"
    "$VM" copy "$B/$v" "$TOP/tests/memcompare.sh" "$TOP/tests/as-user.sh"
    f=$("$VM" ssh "$B/$v" sudo bash in/memcompare.sh snap --wait "$WAIT" /home/tester/mem | tail -1)
    "$VM" ssh "$B/$v" cat "$f" >"$S/$v.tsv"
    grep -q '^proc' "$S/$v.tsv"
    # mcelog.service fails in a VM without its device, with either init.
    f=$("$VM" ssh "$B/$v" systemctl --failed --no-legend --plain | grep -v '^mcelog.service' || true)
    [ -z "$f" ] || echo "$v: failed units: $f" >&2
    mv "$S/$v.tsv" "$R/$v.tsv"
    "$VM" stop "$B/$v"
    rm -rf "${B:?}/$v"
}

# One boot and shutdown of CONFIG; $2 is its number, 0 isn't counted.
boot_one() {
    local c=$1 n=$2 v=boot-$1 t0 pid line
    vm_dir "$v" "$B/$c.qcow2"
    if [ "$n" = 0 ]; then rm -f "$B/$v/run.qcow2"; fi
    "$VM" start "$B/$v" --keep >/dev/null
    "$VM" wait "$B/$v" >/dev/null
    right_boot "$c" "$v"
    # shellcheck disable=SC2016
    line=$("$VM" ssh "$B/$v" '
        export XDG_RUNTIME_DIR=/run/user/$(id -u)
        shell() { systemctl --user show -p ActiveEnterTimestampMonotonic --value org.gnome.Shell@user.service; }
        until [ "$(shell)" -gt 0 ]; do sleep 0.5; done
        gdm=$(cut -d" " -f22 "/proc/$(pgrep -o -x gdm)/stat")
        echo "$((gdm * 1000 / $(getconf CLK_TCK))) $(($(shell) / 1000))"')
    sleep 10
    pid=$(cat "$B/$v/qemu.pid")
    t0=$(date +%s%3N)
    "$VM" ssh "$B/$v" sudo systemctl poweroff >/dev/null 2>&1 || true
    while kill -0 "$pid" 2>/dev/null; do
        [ $(($(date +%s%3N) - t0)) -lt 300000 ] || { echo "$c: still up after 5 min" >&2; return 1; }
        sleep 0.05
    done
    line="$line $(($(date +%s%3N) - t0))"
    rm -f "$B/$v/qemu.pid"
    [ "$n" = 0 ] || echo "$c $line" >>"$R/boot.txt"
}

# The core dumps that CONFIG's boots left.
cores() {
    local v=boot-$1
    "$VM" start "$B/$v" --keep >/dev/null
    "$VM" wait "$B/$v" >/dev/null
    "$VM" ssh "$B/$v" sudo ls /var/lib/systemd/coredump | sed "s/^/$1 /" >>"$R/cores.txt"
    "$VM" stop "$B/$v" >/dev/null
    rm -rf "${B:?}/$v"
}

# FUNCTION for each "CONFIG N" argument, three at a time; fails if one did.
all() {
    local f=$1 job c n pids bad=0 p
    shift
    while [ $# -gt 0 ]; do
        pids=()
        for job in "${@:1:3}"; do
            read -r c n <<<"$job"
            ("$f" "$c" "$n") >"$B/$f-$c-$n.log" 2>&1 &
            pids+=($!)
        done
        shift $(($# < 3 ? $# : 3))
        for p in "${pids[@]}"; do wait "$p" || bad=1; done
        [ $bad = 0 ] || { tail -n 5 "$B/$f"-*.log >&2; return 1; }
        echo "$# to go"
    done
}
jobs_of() { # jobs_of N: every configuration N times, in turn
    local n c
    for ((n = 1; n <= $1; n++)); do for c in "${CONFIGS[@]}"; do echo "$c $n"; done; done
}

report() {
    python3 -I - "$R" <<'PY'
import collections, glob, os, statistics as st, sys
R = sys.argv[1]
ALL = ["systemd", "s6", "s6-same", "s6-dracut"]
C = [c for c in ALL if glob.glob(os.path.join(R, c + "-[0-9]*.tsv"))]
data = {}
for c in C:
    data[c] = []
    for f in sorted(glob.glob(os.path.join(R, c + "-[0-9]*.tsv"))):
        meta, mem, group, cmd, n = {}, {}, collections.Counter(), collections.Counter(), collections.Counter()
        for line in open(f):
            r = line.rstrip("\n").split("\t")
            if r[0] == "meta": meta[r[1]] = r[2]
            elif r[0] == "mem": mem[r[1]] = int(r[2])
            elif r[0] == "proc":
                # proc pid comm group rss anon shmem pss ("-": it ended meanwhile)
                pss = 0 if r[7] == "-" else int(r[7])
                for k, name in (group, r[3]), (cmd, r[2]): k[name] += pss
                group["all"] += pss
                for name in r[3], "all", "cmd " + r[2]: n[name] += 1
        data[c].append((meta, mem, group, cmd, n))
def row(label, get, unit=1024, fmt="%.1f", data=data):
    v = {c: [get(s) / unit for s in data[c]] for c in C}
    m = {c: st.median(v[c]) for c in C}
    cells = [f"{fmt % m[c]} ({fmt % min(v[c])}-{fmt % max(v[c])})" for c in C]
    diff = [("%+" + fmt[1:]) % (m[c] - m[C[0]]) for c in C[1:]]
    print(f"| {label} | " + " | ".join(cells + diff) + " |")
def head(title):
    print(f"\n{title}\n\n| | " + " | ".join(C + [f"{c} - {C[0]}" for c in C[1:]]) + " |\n" + "|---" * (2 * len(C)) + "|")
def boots():
    global C
    t = collections.defaultdict(list)
    for line in open(os.path.join(R, "boot.txt")):
        c, *ms = line.split()
        t[c].append([int(x) for x in ms])
    C = [c for c in ALL if c in t]
    print("\nBoots timed: " + ", ".join(f"{c} {len(t[c])}" for c in C))
    head("Seconds")
    for i, label in enumerate(("kernel start to GDM's start", "kernel start to GNOME Shell ready", "poweroff to the VM's exit")):
        row(label, lambda s: s[i], 1000, "%.1f", t)
    cores = [line.split(" ", 1) for line in open(os.path.join(R, "cores.txt"))]
    for c in C: print(f"\nCore dumps, {c}: " + (", ".join(x.split(".")[1] for k, x in cores if k == c) or "none"), end="")
    print()
if not C: boots(); sys.exit()
meta = data[C[0]][0][0]
print("Boots: " + ", ".join(f"{c} {len(data[c])}" for c in C) + f"; kernel {meta['kernel']}; uptime at the snapshot "
      f"{min(int(s[0]['uptime_s']) for c in C for s in data[c])}-{max(int(s[0]['uptime_s']) for c in C for s in data[c])} s. Median (lowest-highest).")
head("System, MiB")
row("total - available", lambda s: s[1]["MemTotal"] - s[1]["MemAvailable"])
row("total - free - cache", lambda s: s[1]["MemTotal"] - s[1]["MemFree"] - s[1]["Buffers"] - s[1]["Cached"] - s[1]["SReclaimable"])
for k in "AnonPages Shmem SUnreclaim SReclaimable KernelStack PageTables Percpu".split(): row(k, lambda s: s[1][k])
# In the page cache but on no list the kernel frees from: what is left of the initramfs.
row("cache never freed", lambda s: s[1]["Cached"] + s[1]["Buffers"] - s[1]["Shmem"] - s[1]["Active(file)"] - s[1]["Inactive(file)"])
row("swap used", lambda s: s[1]["SwapTotal"] - s[1]["SwapFree"])
gs = {c: st.median(s[3]["gnome-software"] for s in data[c]) / 1024 for c in C}
if max(gs.values()) - min(gs.values()) > 10:
    print("\nWARNING: GNOME Software differs by what the images downloaded, not by init: "
          + ", ".join(f"{c} {gs[c]:.0f} MiB" for c in C) + ". Prepare the images again.")
head("Processes by group, PSS in MiB")
for g in "init logging user-manager other all".split(): row(g, lambda s: s[2][g])
head("Number of processes")
for g in "init logging user-manager other all".split(): row(g, lambda s: s[4][g], 1, "%.0f")
row("kernel threads", lambda s: int(s[0]["kernel_threads"]), 1, "%.0f")
head("Commands whose medians differ by 1 MiB or more, PSS in MiB")
med = lambda c, k: st.median(s[3][k] for s in data[c])
names = {k for c in C for s in data[c] for k in s[3]}
d = {k: max(abs(med(c, k) - med(C[0], k)) for c in C[1:] or C) for k in names}
for k in sorted((k for k in d if d[k] >= 1024), key=lambda k: -d[k]): row(f"`{k}`", lambda s: s[3][k])
if os.path.exists(os.path.join(R, "cores.txt")): boots()
PY
}

case $CMD in
    prepare)
        [ -e "$D/base.qcow2" ] || { echo "no $D/base.qcow2 (tests/gnome-vm.sh provision)" >&2; exit 1; }
        mkdir -p "$B"
        rpms
        cat >"$S/setup.sh" <<'EOS'
#!/bin/bash
# As root in the VM: $1 is the configuration, the rest init's options.
set -euo pipefail
cd ~tester/in
cat >/etc/dconf/db/local.d/01-bench <<'EOF'
[org/gnome/software]
download-updates=false
[org/gnome/desktop/session]
idle-delay=uint32 0
[org/gnome/settings-daemon/plugins/power]
sleep-inactive-ac-type='nothing'
sleep-inactive-battery-type='nothing'
EOF
dconf update
for t in dnf-makecache.timer dnf5-makecache.timer; do
    [ ! -e "/usr/lib/systemd/system/$t" ] || systemctl mask "$t"
done
if [ "$1" != systemd ]; then
    dnf -y -q install --nogpgcheck ./*.rpm || { dnf clean metadata && dnf -y -q install --refresh --nogpgcheck ./*.rpm; }
    initconvert init --yes --default-s6 --selinux=enforcing "${@:2}"
fi
EOS
        mapfile -t jobs < <(jobs_of 1)
        all prepare_one "${jobs[@]}"
        same_downloads
        ls -l "$B"/*.qcow2
        ;;
    memory)
        mkdir -p "$R"
        mapfile -t jobs < <(jobs_of "${N:-6}")
        all snap_one "${jobs[@]}"
        report
        ;;
    boot)
        mkdir -p "$R"
        rm -f "$R/boot.txt" "$R/cores.txt"
        for ((n = 0; n <= ${N:-10}; n++)); do
            for c in "${CONFIGS[@]}"; do boot_one "$c" "$n"; done
            echo "boot $n of ${N:-10} done"
        done
        for c in "${CONFIGS[@]}"; do cores "$c"; done
        report
        ;;
    report) report ;;
    *) usage ;;
esac
