#!/bin/bash
# Unprivileged check of tests/memtest.sh: install (on a systemd and on an
# s6 boot), the boot service's snapshot and report, run, uninstall, with a
# fake systemctl, initconvert and restorecon that only record their
# arguments; then the report's verdict on made-up snapshots. Nothing on the
# system is installed or changed.
#
#   tests/memtest-check.sh [WORKDIR]
set -u

TOP=$(cd "$(dirname "$0")/.." && pwd)
# $W/bin goes first in PATH, so it must not be another user's: a new private
# directory, removed at the end, or a WORKDIR of the caller's own.
if [ -n "${1:-}" ]; then
    W=$1
    rm -rf "$W"
    mkdir -p "$W/bin" "$W/units" || exit 1
    if ! { [ -O "$W" ] && [ -O "$W/bin" ] && [ -O "$W/units" ]; }; then
        echo "memtest-check: $W, or bin or units in it, belongs to another user" >&2
        exit 1
    fi
else
    mkdir -p "${TMPDIR:-/tmp}" || exit 1
    W=$(mktemp -d "${TMPDIR:-/tmp}/uinitconverter-memtest-check.XXXXXX") || exit 1
    trap 'rm -rf "$W"' EXIT
    mkdir "$W/bin" "$W/units" || exit 1
fi
pass=0 fail=0
ok() { echo "PASS $1"; pass=$((pass + 1)); }
bad() { echo "FAIL $1"; fail=$((fail + 1)); }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }

for c in systemctl initconvert restorecon; do
    printf '#!/bin/sh\necho "%s $*" >> "%s/calls"\n' "$c" "$W" >"$W/bin/$c"
    chmod +x "$W/bin/$c"
done
export PATH="$W/bin:$PATH" MEMTEST_TEST=1
export MEMTEST_LIB=$W/lib MEMTEST_LOG_DIR=$W/log MEMTEST_UNIT_DIR=$W/units
U=$W/units/memtest-uinitconverter.service
D=$W/out
calls() { cat "$W/calls" 2>/dev/null; }
# The boot service as the unit would start it.
service() { MEMTEST_INIT=$1 sh -c "$(sed -n 's/^ExecStart=//p' "$U")" >>"$W/log/log" 2>&1; }

echo "== install on the systemd boot"
: >"$W/calls"
# An install from before the rename, under the old name.
mkdir -p "$W/units" && : >"$W/units/uinitconverter-memtest.service"
MEMTEST_INIT=systemd "$TOP/tests/memtest.sh" install --wait 0 --dir "$D" --max-diff 40 >"$W/install.out" 2>&1
check "install exits 0" '[ $? = 0 ]'
check "scripts copied" '[ -x "$W/lib/memtest.sh" ] && [ -x "$W/lib/memcompare.sh" ] && [ -r "$W/lib/as-user.sh" ]'
check "unit runs the copy with the options" 'grep -qx "ExecStart=$W/lib/memtest.sh boot --wait 0 --dir $D --max-diff 40 --owner $(id -un)" "$U"'
check "unit logs to a file (no s6-log with JOURNAL=no)" 'grep -qx "StandardOutput=append:$W/log/log" "$U"'
check "unit enabled" 'calls | grep -qx "systemctl enable memtest-uinitconverter.service"'
check "old unit name disabled and removed" 'calls | grep -qx "systemctl disable uinitconverter-memtest.service" && [ ! -e "$W/units/uinitconverter-memtest.service" ]'
# The default EXCLUDE has uinitconverter*: a unit named so is never in the s6 database.
check "unit name outside the default EXCLUDE" 'case ${U##*/} in uinitconverter*) false ;; esac'
check "s6 boot database rebuilt" 'calls | grep -qx "initconvert reload --no-update"'

echo "== the boot service"
service systemd
check "snapshot written" '[ "$(compgen -G "$D/mem-*.tsv" | wc -l)" = 1 ]'
check "report written" 'grep -q "^Memory comparison: " "$D/report.txt"'
check "logged" 'grep -q "boot: snapshot in 0 s" "$W/log/log" && grep -q "^report: " "$W/log/log"'
# Its own processes are left out of the snapshot.
"$W/lib/memcompare.sh" snap --wait 0 --exclude-cgroup "$(sed 's/^0::\///; s/.*\///' /proc/self/cgroup)" "$W/excl" >/dev/null
group() { (. "$TOP/tests/memcompare.sh" && group_of "$@"); }
check "groups by the tools' names, cut to 15 bytes" '[ "$(for c in initconvertd initconvert-run initconvert-tim s6-supervise initconvert-jou s6-log systemd systemd-udevd; do group 2 $c; done | xargs)" = "init init init init logging logging user-manager other" ] && [ "$(group 1 systemd)" = init ]'
check "--exclude-cgroup leaves out this cgroup" '! awk -F"\t" -v p=$$ "\$1 == \"proc\" && \$2 == p { f = 1 } END { exit !f }" "$W"/excl/*.tsv'

echo "== run, uninstall"
sleep 1  # a new file name (seconds)
MEMTEST_INIT=systemd "$TOP/tests/memtest.sh" run --wait 0 --dir "$D" >/dev/null 2>&1
check "run adds a snapshot" '[ "$(compgen -G "$D/mem-*.tsv" | wc -l)" = 2 ]'
: >"$W/calls"
MEMTEST_INIT=s6 "$TOP/tests/memtest.sh" uninstall >/dev/null 2>&1
check "uninstall removes the unit and scripts" '[ ! -e "$U" ] && [ ! -e "$W/lib" ]'
check "uninstall on s6: disable, daemon reload only" 'calls | grep -qx "systemctl disable memtest-uinitconverter.service" && calls | grep -qx "systemctl daemon-reload" && ! calls | grep -q "initconvert reload"'
check "snapshots kept" '[ -s "$D/report.txt" ]'
: >"$W/calls"
MEMTEST_INIT=s6 "$TOP/tests/memtest.sh" install --wait 0 --dir "$D" >/dev/null 2>&1
check "install on s6: daemon reload only" 'calls | grep -qx "systemctl daemon-reload" && ! calls | grep -q "initconvert reload"'
"$TOP/tests/memtest.sh" install --dir "$W/with space" >/dev/null 2>&1
check "refuses a --dir with spaces" '[ $? != 0 ]'

echo "== as root: only the owner's rights are used where others than root have a say"
. "$TOP/tests/root-ns.sh"
root_ns <<'EOF'
M=/home/u/uinitconverter-mem F=mem-$(cat /proc/1/comm)-now.tsv
snap() { SUDO_USER=u /tests/memcompare.sh snap --wait 0 "$@"; }
snap_root() { /tests/memcompare.sh snap --wait 0 "$@"; }
intact() {
    [ "$(cat /victim /home/u/rc)" = "keep
keep" ] && [ "$(owner /victim /home/u/rc /etc/target /etc/target/memtest)" = "root u root root" ] &&
        [ "$(ls -A /etc/target /etc/target/memtest | xargs)" = "/etc/target: memtest /etc/target/memtest:" ]
}
mkdir /etc/target/memtest
echo keep >/victim
as 1000 sh -c 'echo keep >/home/u/rc'

# What a process that runs as the user has of root's.
mkdir -m 700 /root/private && echo secret >/root/secret
(
    . /tests/as-user.sh
    cd /root/private && exec 7</root/secret
    SECRET=1 as_user u sh -c 'id -u; id -G; pwd; readlink /proc/$$/fd/*; env; cut -d" " -f6 /proc/$$/stat; echo $$' </dev/null 2>/inherited
)
check "a process of the user's: their ids and groups, / as directory" '[ "$(head -n 3 /inherited | xargs)" = "1000 1000 2000 /" ]'
check "no file, directory or variable of root's" '! grep -Eq "/root|SECRET" /inherited && [ "$(grep -c -e /dev/null -e "^pipe:" /inherited)" = 3 ]'
check "a session of its own, so no terminal" '[ "$(tail -n 2 /inherited | uniq | wc -l)" = 1 ]'
check "what it prints can't control the terminal" '[ "$(. /tests/as-user.sh; as_user u printf "a\\033]b" </dev/null 2>&1)" = "a]b" ]'

for mask in 022 027 077; do
    umask $mask
    check "umask $mask: the default directory and the snapshot are the user's" 'snap && [ "$(owner "$M" "$M/$F")" = "u u" ] && as 1000 grep -q "^meta.kernel_threads" "$M/$F" && as 1000 rm -r "$M"'
done
umask 022
as 1000 mkdir "$M"
as 1000 ln -s /victim "$M/$F"
check "a link under the snapshot's name is replaced" 'snap && intact && [ ! -L "$M/$F" ] && [ "$(owner "$M/$F")" = u ]'
as 1000 ln -s /victim "$M/$F.tmp"
check "a link under the temporary name isn't followed" '! snap && intact'
as 1000 rm -r "$M" && as 1000 ln -s /etc/target "$M"
check "nothing through a link to root's directory" '! snap && ! snap "$M/new" && intact'
as 1000 rm "$M"
as 1001 sh -c "mkdir -m 777 /tmp/x && ln -s /home/u/rc /tmp/x/$F && ln -s /home/u/rc /tmp/x/report.txt"
check "another user's directory: written as the one who ran sudo" 'snap /tmp/x && intact && [ "$(owner "/tmp/x/$F")" = u ]'
check "and no report through their link" 'SUDO_USER=u /tests/memtest.sh run --wait 0 --dir /tmp/x && intact && [ "$(owner /tmp/x/report.txt)" = u ]'
as 1001 ln -s /home/u/rc "/tmp/x/$F.tmp"
check "nor a snapshot through one under the temporary name" '! snap /tmp/x && intact'

# Where nobody but root controls the path, root helps out.
readable() { as 1000 grep -q "^meta.kernel_threads" "$1/$F"; }
umask 077
check "a new directory below root's: only that one is the user's" 'snap /srv/new/mem 2>/err && [ ! -s /err ] && [ "$(owner /srv /srv/new /srv/new/mem "/srv/new/mem/$F")" = "root root u u" ] && readable /srv/new/mem'
mkdir -m 755 /srv/existing && echo old >/srv/existing/old
check "one of root's: only the snapshot is the user's" 'snap /srv/existing 2>/err && [ ! -s /err ] && [ "$(owner /srv/existing /srv/existing/old "/srv/existing/$F")" = "root root u" ] && readable /srv/existing'
umask 022
check "one that the user can't enter stays root's" 'snap /root/mem && [ "$(owner /root/mem "/root/mem/$F")" = "root u" ]'
mkdir -p /srv/x/mem /srv/group/mem /srv/world/mem /srv/acl/mem /run
chown 1001 /srv/x && chgrp 1001 /srv/group && chmod 775 /srv/group && chmod 777 /srv/world
setfacl -m u:1001:rwx /srv/acl 2>/dev/null || chmod 777 /srv/acl
ln -s /etc/target /srv/link && chown -h 1001 /srv/link
ln -s x/mem /srv/to-x && ln -s loop /srv/loop
# Mounted as an administrator does, then as users' drives are, all with a
# directory and a link of root's.
fs() { mkdir -p "$1" && mount -t tmpfs -o nosuid,nodev,mode=755 tmpfs "$1" && mkdir "$1/mem" && ln -s /etc/target "$1/link"; }
fs /run && fs /srv/disk
drives="/run/media/u/DRIVE /mnt/udisks /mnt/user /mnt/fstab"
for d in $drives; do fs $d; done
mkdir /run/mount
printf '%s\n' 'SRC=/dev/sda1 TARGET=/srv/disk ROOT=/ OPTS=x-gvfs-show' 'SRC=/dev/sdb1 TARGET=/mnt/udisks ROOT=/ OPTS=uhelper=udisks2' \
    'ID=9 SRC=/dev/sdc1 TARGET=/mnt/user ROOT=/ OPTS=x-a,user=x' >/run/mount/utab
printf '%s\n' '/dev/sda1 /srv/disk ext4 nosuid,nodev,nofail,x-gvfs-show 0 2' '/dev/sdd1 /mnt/fstab/ auto noauto,users 0 0' >/etc/fstab
refused() { # refused SNAP DIR
    ! $1 "$2" 2>/err && grep -q "^memcompare.sh: .*$2.* isn.t a place that only root controls" /err &&
        ! compgen -G "$2/mem-*" >/dev/null && intact
}
for who in snap snap_root; do
    check "$who: no directory below another user's" 'refused $who /srv/x/mem && refused $who /srv/x/new && [ ! -e /srv/x/new ]'
    check "$who: none through another user's link, nor by root's to a place of theirs" 'refused $who /srv/link && refused $who /srv/link/memtest && refused $who /srv/link/new && refused $who /srv/to-x && refused $who /srv/loop'
    check "$who: none below one that a group can write to" 'refused $who /srv/group/mem'
    check "$who: none below one that all, or one more user, can write to" 'refused $who /srv/world/mem && refused $who /srv/acl/mem'
    for d in $drives; do
        check "$who: none on a user's drive, root's by its owners: $d" 'refused $who $d/mem && refused $who $d/new && [ ! -e $d/new ] && refused $who $d/link && refused $who $d/link/memtest'
    done
    check "$who: but where root mounted it" '$who /run/$who && $who /srv/disk/$who && $who /srv/disk/mem && [ "$(owner /srv/disk/mem)" = root ]'
done
mkdir /srv/data && ln -s srv/data /data && ln -s /data/../data/a /srv/data/abs
check "a link of root's to a directory of root's" 'snap /data/mem 2>/err && [ ! -s /err ] && [ "$(owner /srv/data /srv/data/mem "/srv/data/mem/$F")" = "root u u" ] && snap_root /data'
check "and one by an absolute path to what is new" 'snap /srv/data/abs/b && [ "$(owner /srv/data/a /srv/data/a/b)" = "root u" ]'
mkdir -m 775 /srv/wheel
check "one that group root can write to" 'snap_root /srv/wheel/mem'
mkdir -m 755 /srv/own && chown 1000 /srv/own && ln -s /srv/own /own
check "a link of root's to a directory of the user's" 'snap /own && [ "$(owner "/srv/own/$F")" = u ]'
mkdir -m 775 /srv/team && chgrp 2000 /srv/team
check "a directory of root's that the user's group can write to" 'snap /srv/team/mem && [ "$(owner /srv/team/mem "/srv/team/mem/$F")" = "u u" ]'
ln -s /tests/memcompare.sh /stub/link
check "started through a link" 'SUDO_USER=u /stub/link snap --wait 0 /home/u/l && [ "$(owner "/home/u/l/$F")" = u ]'
check "a relative DIR" 'cd /home/u && snap out && [ "$(owner "/home/u/out/$F")" = u ]; cd /'
check "root without sudo: its own home" 'snap_root && [ "$(owner "/root/uinitconverter-mem/$F")" = root ]'
check "and a directory of root's, new or not" 'snap_root /srv/r/mem && snap_root /srv/r/mem && [ "$(owner /srv/r/mem "/srv/r/mem/$F")" = "root root" ]'
as 1000 mkdir /home/u/mem
check "but none in a user's home, and what to do is said" 'refused snap_root /home/u/mem && refused snap_root /home/u/new && grep -q "use sudo from the account it is for" /err'
as 1000 rmdir /home/u/mem && as 1000 ln -s /etc/target /home/u/mem
check "nor through a link there" '! snap_root /home/u/mem && ! snap_root /home/u/mem/memtest && intact'
check "that is looked at again before writing" '! (. /tests/as-user.sh; echo x | save root /home/u/mem/x) && intact'
as 1000 rm /home/u/mem

# What earlier versions left: ~/uinitconverter-mem root's, harden in it not.
old() { mkdir -m "$1" "$M" && mkdir "$M/harden" && echo old >"$M/harden/a.tsv" && chown -R 1000:1000 "$M/harden"; }
clean() { rm -r "$M" "$M".root*; }
old 755
check "a directory left to root: untouched when DIR is elsewhere" 'snap /srv/else 2>/err && snap /home/u/else 2>>/err && [ ! -s /err ] && ! snap /srv/x/mem && [ "$(owner "$M")" = root ] && [ ! -e "$M.root" ]'
check "else the user goes on with a copy" 'snap 2>/err && [ "$(owner "$M" "$M/$F" "$M/harden/a.tsv" "$M.root")" = "u u u root" ] && [ "$(cat "$M/harden/a.tsv")" = old ]'
check "and is told" '[ "$(cat /err)" = "$M is not owned by u: renamed to $M.root, going on with a copy" ]'
rm -r "$M" && old 700
check "where they can't read it, they are told where the results are" 'snap 2>/err && [ "$(owner "$M" "$M/$F" "$M.root2/harden/a.tsv")" = "u u u" ] && grep -q "copy is not complete.* all of $M.root2, where the old results" /err'
clean
as 1000 mkdir "$M" && mkdir -p "$M/a/b"
check "only what DIR lies in, also below" 'snap "$M/a/b/c/" 2>/err && [ "$(owner "$M" "$M/a/b/c/$F" "$M/a.root")" = "u u root" ] && [ ! -e "$M.root" ]'
rm -r "$M"
old 755 && mkdir -m 555 "$M/ro" && chown 1000 "$M/ro"
check "told too when it is refused after all" '! snap "$M/ro" 2>/err && grep -q "renamed to $M.root" /err && grep -q "isn.t a place that only root controls" /err'
clean

export MEMTEST_LIB=/opt/memtest MEMTEST_LOG_DIR=/opt/log MEMTEST_UNIT_DIR=/units MEMTEST_INIT=systemd
memtest() { SUDO_USER=u /tests/memtest.sh "$@"; }
service() { sh -c "$(sed -n 's/^ExecStart=//p' /units/memtest-uinitconverter.service)"; }
none_installed() { [ -z "$(ls -A /units /opt | grep -v :)" ]; }
check "install refuses a DIR that others than root control" '! memtest install --dir /srv/x/new && none_installed && [ ! -e /srv/x/new ]'
check "also for root without sudo" '! /tests/memtest.sh install --dir /home/u/mem && ! /tests/memtest.sh run --wait 0 --dir /home/u/mem && none_installed && [ ! -e /home/u/mem ]'
check "which can name the user" '/tests/memtest.sh install --wait 0 --dir /home/u/mem --owner u && service && [ "$(owner /home/u/mem "/home/u/mem/$F" /home/u/mem/report.txt)" = "u u u" ]'
for d in /srv/data/memtest /srv/existing; do
    was=$(owner $d 2>/dev/null)
    check "the boot service in $d: the user can read the results" 'memtest install --wait 0 --dir $d && service && [ "$(owner $d "$d/$F" $d/report.txt)" = "${was:-u} u u" ] && readable $d && as 1000 grep -q "^Memory comparison: " $d/report.txt'
done
old 755
check "a DIR elsewhere leaves ~/uinitconverter-mem alone" 'memtest install --wait 0 --dir /srv/mt && service && [ "$(owner "$M" /srv/mt/report.txt)" = "root u" ] && [ ! -e "$M.root" ]'
rm -r "$M"
# The report of both inits, from a checkout that its owner can't read.
mkdir -p /root/private/co && cp -R /tests /root/private/co
sed "s/^meta.init.*/meta\tinit\tsystemd/" "/srv/mt/$F" >/home/u/mem/mem-systemd-1.tsv
sed "s/^meta.init.*/meta\tinit\ts6/" "/srv/mt/$F" >/home/u/mem/mem-s6-1.tsv
check "run from a checkout in /root" '/root/private/co/tests/memtest.sh run --wait 0 --dir /home/u/mem --owner u 2>/err | grep -q "^report: PASS" && [ ! -s /err ]'
check "makes the whole report, as the owner" '[ "$(owner /home/u/mem/report.txt)" = u ] && grep -q "^Result: PASS" /home/u/mem/report.txt && grep -q "^Latest pair in detail" /home/u/mem/report.txt && grep -q "^By group, " /home/u/mem/report.txt && ! grep -qi "denied\|not found\|/root" /home/u/mem/report.txt'
check "root's own in /srv/r/mem" '/tests/memtest.sh install --wait 0 --dir /srv/r/mem && service && [ "$(owner /srv/r/mem/report.txt)" = root ]'
chown 1000 /srv/r && as 1000 sh -c 'mv /srv/r/mem /srv/r/old && ln -s /etc/target /srv/r/mem'
check "but no longer when a user controls the path" '! service && intact'
old 755
umask 077
check "install in a directory left to root, umask 077" 'memtest install --wait 0 && [ "$(owner "$M" "$M/memtest")" = "u u" ]'
check "the boot service: snapshot and report are the user's" 'service && [ "$(owner "$M/memtest/$F" "$M/memtest/report.txt")" = "u u" ] && as 1000 grep -q "^Memory comparison: " "$M/memtest/report.txt"'
umask 022
as 1000 ln -sf /victim "$M/memtest/report.txt"
printf 'meta\tinit\tSECRET\n' >/root/secret.tsv
as 1000 ln -s /root/secret.tsv "$M/memtest/z.tsv"
check "a link under the report's name isn't followed" 'service; intact && [ ! -L "$M/memtest/report.txt" ] && [ "$(owner "$M/memtest/report.txt")" = u ]'
check "nor is one to a snapshot that only root can read" '[ -s "$M/memtest/report.txt" ] && ! grep -q SECRET "$M/memtest/report.txt"'
as 1000 sh -c "mv $M $M.mine && ln -s /etc/target $M"
check "nothing made or given away through a link in the home" '! service && ! memtest run --wait 0 && intact'
as 1000 rm "$M" && as 1000 mv "$M.mine" "$M"
check "uninstall keeps the results" 'memtest uninstall && [ ! -e /opt/memtest ] && [ -s "$M/memtest/$F" ]'
EOF

echo "== report"
# Made-up snapshots: MiB not available.
snapshot() { # FILE INIT UNAVAIL_MIB
    {
        printf 'meta\tinit\t%s\nmeta\tuptime_s\t600\n' "$2"
        printf 'mem\tMemTotal\t%d\nmem\tMemAvailable\t%d\n' $((8192 * 1024)) $(((8192 - $3) * 1024))
        for m in MemFree Buffers Cached SReclaimable; do printf 'mem\t%s\t0\n' "$m"; done
        printf 'proc\t1\tinit\tinit\t100\t50\t0\t%d\n' $(($3 * 1024))
    } >"$1"
}
R=$W/rep
mkdir -p "$R"
snapshot "$R/mem-systemd-1.tsv" systemd 1000
snapshot "$R/mem-s6-1.tsv" s6 1030
snapshot "$R/mem-systemd-2.tsv" systemd 1010
snapshot "$R/mem-s6-2.tsv" s6 1200   # an outlier: the median stays 1040
snapshot "$R/mem-systemd-3.tsv" systemd 990
snapshot "$R/mem-s6-3.tsv" s6 1040
"$TOP/tests/memtest.sh" report "$R" >"$W/rep.out" 2>&1
check "passes at +40 MiB with the default limit (50)" '[ $? = 0 ] && grep -q "^Result: PASS: s6 total - available +40.0 MiB" "$W/rep.out"'
check "medians: systemd 1000, s6 1040" 'grep -Eq "^  total - available +1000.0 +1040.0 +\+40.0$" "$W/rep.out"'
check "details of the latest pair" 'grep -q "^Latest pair in detail (mem-systemd-3.tsv, mem-s6-3.tsv)" "$W/rep.out"'
"$TOP/tests/memtest.sh" report "$R" --max-diff 30 >"$W/rep.out" 2>&1
check "fails with --max-diff 30" '[ $? = 1 ] && grep -q "^Result: FAIL" "$W/rep.out"'
rm "$R"/mem-s6-*.tsv
"$TOP/tests/memtest.sh" report "$R" >"$W/rep.out" 2>&1
check "incomplete without s6 snapshots" '[ $? = 2 ] && grep -q "^Result: INCOMPLETE" "$W/rep.out"'
check "a missing init shows -" 'grep -Eq "^  total - available +1000.0 +- +-$" "$W/rep.out"'

echo "passed: $pass  failed: $fail"
[ "$fail" = 0 ]
