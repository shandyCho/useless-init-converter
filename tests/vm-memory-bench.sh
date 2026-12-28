#!/bin/bash
# Memory use of the systemd boot and the s6 boot, measured in the GNOME VM of
# tests/gnome-vm.sh. Three configurations, each its own disk image:
#
#   systemd    Fedora Workstation as it is, nothing of uinitconverter installed
#   s6         the s6 boot with `initconvert init`'s defaults (rsyslog and
#              s6-log, NetworkManager's DNS, dbus-daemon)
#   s6-same    the s6 boot with Fedora's journal, resolver and bus
#              (--journal=yes --resolved=yes --bus=broker)
#
#   tests/vm-memory-bench.sh DIR prepare   # DIR/bench/CONFIG.qcow2: set up, then booted once
#   tests/vm-memory-bench.sh DIR run [N]   # N rounds (default 6) into DIR/bench/results
#   tests/vm-memory-bench.sh DIR report    # medians and ranges, from the results
#
# A round boots all three at the same time, each from its prepared image (a
# fresh overlay, so no boot sees what another one wrote), with GDM's autologin
# of tester. A tests/memcompare.sh snapshot is taken WAIT seconds after boot
# with nothing opened (default 420: about 370 s after boot dnf5daemon-server
# gives back some 115 MiB, with either init, and then nothing moves). The same
# in all three images: no screen blanking and no suspend, and none of the
# background work that starts at its own time (dnf's makecache, GNOME
# Software's downloads).
#
# CORE_RPMS, STANDALONE_RPMS, SKARNET_RPMS: as in tests/vm-s6-boot.sh.
# VM_MEM: each VM's memory (default 3072 MiB; three run at a time).
set -euo pipefail

TOP=$(cd "$(dirname "$0")/.." && pwd)
VM=$TOP/tests/gnome-vm.sh
usage() { sed -n '2,27s/^# \{0,1\}//p' "$0" >&2; exit 2; }
[ $# -ge 2 ] || usage
D=$(cd "$1" && pwd)
CMD=$2 N=${3:-6}
B=$D/bench R=$D/bench/results
WAIT=${WAIT:-420}
export VM_MEM=${VM_MEM:-3072}
CONFIGS="systemd s6 s6-same"
S=$(mktemp -d)
cleanup() {
    local c
    for c in $CONFIGS; do
        [ ! -s "$B/$c/qemu.pid" ] || "$VM" stop "$B/$c" >/dev/null 2>&1 || true
    done
    rm -rf "$S"
}
trap cleanup EXIT

# CONFIG's VM directory, booting IMAGE.
vm_dir() {
    mkdir -p "$B/$1"
    ln -sfn "$2" "$B/$1/base.qcow2"
    ln -sfn "$D/id_ed25519" "$B/$1/id_ed25519"
}

# The boot is the configuration it should be.
right_boot() {
    local want
    case $1 in
        systemd) want="systemd no yes yes dbus-broker" ;;
        s6) want="s6-svscan yes no no dbus-daemon" ;;
        s6-same) want="s6-svscan yes yes yes dbus-broker" ;;
    esac
    local got
    # shellcheck disable=SC2016
    got=$("$VM" ssh "$B/$1" '
        has() { pgrep -x "$1" >/dev/null && echo yes || echo no; }
        for b in dbus-broker dbus-daemon; do pgrep -u dbus -x "$b" >/dev/null && bus=$b; done
        echo "$(cat /proc/1/comm) $(has initconvertd) $(has systemd-journal) $(has systemd-resolve) ${bus:-none}"')
    [ "$got" = "$want" ] || { echo "$1: PID 1, initconvertd, journald, resolved, bus: '$got', not '$want'" >&2; return 1; }
}

newest() { find "$1" -maxdepth 1 -name "$2-[0-9]*.rpm" | sort | tail -1; }
rpms() {
    local core=${CORE_RPMS:-$D/rpmbuild/core/rpms} standalone=${STANDALONE_RPMS:-$D/rpmbuild/standalone/rpms}
    local skarnet=${SKARNET_RPMS:-$HOME/rpmbuild-skarnet/rpms} p dir f
    mkdir "$S/rpms"
    for p in uinitconverter uinitconverterd uinitconverter-{gen,runner,timers,devices,fdstore,notify,linkwatch,journal-relay} \
        skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd s6-dns s6-networking; do
        case $p in
            uinitconverter-fdstore | uinitconverter-notify | uinitconverter-linkwatch | uinitconverter-journal-relay) dir=$standalone ;;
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
    case $c in s6-same) opts=(--journal=yes --resolved=yes --bus=broker) ;; esac
    "$VM" copy "$B/$c" "$S/setup.sh"
    [ "$c" = systemd ] || "$VM" copy "$B/$c" "$S"/rpms/*.rpm
    "$VM" ssh "$B/$c" sudo bash in/setup.sh "$c" "${opts[@]}"
    "$VM" stop "$B/$c"
    # One boot of it, so what a first boot does once is done.
    "$VM" start "$B/$c" --keep
    "$VM" wait "$B/$c"
    right_boot "$c"
    sleep 120
    "$VM" stop "$B/$c"
    # The overlay's backing file is the link in the VM's directory, which will
    # lead to this image itself: name what the link leads to now.
    qemu-img rebase -u -f qcow2 -F qcow2 -b "$(readlink -f "$D/base.qcow2")" "$B/$c/run.qcow2"
    mv "$B/$c/run.qcow2" "$B/$c.qcow2"
    echo "$c: ready"
}

snap_one() {
    local c=$1 n=$2 f
    vm_dir "$c" "$B/$c.qcow2"
    "$VM" start "$B/$c"
    "$VM" wait "$B/$c"
    right_boot "$c"
    "$VM" copy "$B/$c" "$TOP/tests/memcompare.sh" "$TOP/tests/as-user.sh"
    f=$("$VM" ssh "$B/$c" sudo bash in/memcompare.sh snap --wait "$WAIT" /home/tester/mem | tail -1)
    "$VM" ssh "$B/$c" cat "$f" >"$S/$c.tsv"
    grep -q '^proc' "$S/$c.tsv"
    # mcelog.service fails in a VM without its device, with either init.
    f=$("$VM" ssh "$B/$c" systemctl --failed --no-legend --plain | grep -v '^mcelog.service' || true)
    [ -z "$f" ] || echo "$c, round $n: failed units: $f" >&2
    mv "$S/$c.tsv" "$R/$c-$n.tsv"
    "$VM" stop "$B/$c"
}

# FUNCTION for every configuration at once; fails if one did.
all() {
    local c pids=() bad=0 p f=$1
    shift
    for c in $CONFIGS; do
        ("$f" "$c" "$@") >"$B/$f-$c.log" 2>&1 &
        pids+=($!)
    done
    for p in "${pids[@]}"; do wait "$p" || bad=1; done
    [ $bad = 0 ] || { tail -n 5 "$B/$f"-*.log >&2; return 1; }
}

report() {
    python3 -I - "$R" <<'PY'
import collections, glob, os, statistics as st, sys
C = ["systemd", "s6", "s6-same"]
data = {}
for c in C:
    data[c] = []
    for f in sorted(glob.glob(os.path.join(sys.argv[1], c + "-[0-9]*.tsv"))):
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
if not all(data.values()): sys.exit("no results for: " + " ".join(c for c in C if not data[c]))
def row(label, get, unit=1024, fmt="%.1f"):
    v = {c: [get(s) / unit for s in data[c]] for c in C}
    m = {c: st.median(v[c]) for c in C}
    cells = [f"{fmt % m[c]} ({fmt % min(v[c])}-{fmt % max(v[c])})" for c in C]
    diff = [("%+" + fmt[1:]) % (m[c] - m["systemd"]) for c in C[1:]]
    print(f"| {label} | " + " | ".join(cells + diff) + " |")
def head(title):
    print(f"\n{title}\n\n| | " + " | ".join(C) + " | s6 - systemd | s6-same - systemd |\n|---|---|---|---|---|---|")
meta = data["s6"][0][0]
print("Boots: " + ", ".join(f"{c} {len(data[c])}" for c in C) + f"; kernel {meta['kernel']}; uptime at the snapshot "
      f"{min(int(s[0]['uptime_s']) for c in C for s in data[c])}-{max(int(s[0]['uptime_s']) for c in C for s in data[c])} s. Median (lowest-highest).")
head("System, MiB")
row("total - available", lambda s: s[1]["MemTotal"] - s[1]["MemAvailable"])
row("total - free - cache", lambda s: s[1]["MemTotal"] - s[1]["MemFree"] - s[1]["Buffers"] - s[1]["Cached"] - s[1]["SReclaimable"])
for k in "AnonPages Shmem SUnreclaim SReclaimable KernelStack PageTables Percpu".split(): row(k, lambda s: s[1][k])
# In the page cache but on no list the kernel frees from: what is left of the initramfs.
row("cache never freed", lambda s: s[1]["Cached"] + s[1]["Buffers"] - s[1]["Shmem"] - s[1]["Active(file)"] - s[1]["Inactive(file)"])
row("swap used", lambda s: s[1]["SwapTotal"] - s[1]["SwapFree"])
head("Processes by group, PSS in MiB")
for g in "init logging user-manager other all".split(): row(g, lambda s: s[2][g])
head("Number of processes")
for g in "init logging user-manager other all".split(): row(g, lambda s: s[4][g], 1, "%.0f")
row("kernel threads", lambda s: int(s[0]["kernel_threads"]), 1, "%.0f")
head("Commands whose medians differ by 1 MiB or more, PSS in MiB")
med = lambda c, k: st.median(s[3][k] for s in data[c])
names = {k for c in C for s in data[c] for k in s[3]}
d = {k: max(abs(med(c, k) - med("systemd", k)) for c in C[1:]) for k in names}
for k in sorted((k for k in d if d[k] >= 1024), key=lambda k: -d[k]): row(f"`{k}`", lambda s: s[3][k])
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
        all prepare_one
        ls -l "$B"/*.qcow2
        ;;
    run)
        mkdir -p "$R"
        for ((n = 1; n <= N; n++)); do
            all snap_one "$n"
            echo "round $n of $N done"
        done
        report
        ;;
    report) report ;;
    *) usage ;;
esac
