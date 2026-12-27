#!/bin/bash
# Sourced by memtest-check.sh and hardencompare-check.sh, whose $TOP, $W, ok
# and bad it uses.

# Run the script on stdin as root of a user namespace, chrooted into a file
# system of its own. It has these scripts in /tests, the users u (1000, in the
# group team) and x (1001), a clock that makes a snapshot's name known ("now"),
# stand-ins for what would reach the system, which only record their arguments,
# and:
#   as UID COMMAND...    run a command as one of the users
#   owner FILE...        the files' owners, on one line
#   check NAME CONDITION
# What it starts ends with it: it is PID 1 there.
root_ns() {
    local r=$W/ns v n
    if ! unshare -Urmpf --map-auto mount -t proc proc /proc 2>/dev/null; then
        echo "SKIP as root: needs user namespaces and subordinate IDs (/etc/subuid)"
        return
    fi
    mkdir "$r"
    cat >"$W/ns-script"
    # shellcheck disable=SC2016  # expanded in there
    unshare -Urmpf --map-auto bash -c '
        set -e
        umask 022
        mount -t tmpfs -o mode=755 tmpfs "$1"
        cp -R "$2" "$1/tests" && cp "$3" "$1/script"
        cd "$1"
        chmod -R a+rX tests
        mkdir -p usr proc dev stub etc/target home/u home/x srv opt units
        mkdir -m 700 root
        mkdir -m 1777 tmp
        mount --rbind -o ro /usr usr
        mount -t proc proc proc
        : >dev/null
        mount --bind /dev/null dev/null
        ln -s /proc/self/fd dev/fd
        for d in bin sbin lib lib64; do ln -s "usr/$d" "$d"; done
        printf "%s\n" root:x:0:0::/root:/bin/sh u:x:1000:1000::/home/u:/bin/sh x:x:1001:1001::/home/x:/bin/sh >etc/passwd
        printf "%s\n" root:x:0: u:x:1000: x:x:1001: team:x:2000:u >etc/group
        chown 1000:1000 home/u
        chown 1001:1001 home/x
        printf "#!/bin/sh\n[ \"\$1\" = +%%Y%%m%%d-%%H%%M%%S ] && echo now || exec /usr/bin/date \"\$@\"\n" >stub/date
        for c in systemctl initconvert restorecon; do printf "#!/bin/sh\necho \"%s \$*\" >>/calls\n" $c >stub/$c; done
        chmod 755 stub/*
        exec chroot . /usr/bin/env -i PATH=/stub:/usr/bin HOME=/root bash -c "
            as() { setpriv --reuid=\$1 --regid=\$1 --clear-groups \"\${@:2}\"; }
            owner() { stat -c %U \"\$@\" | xargs; }
            check() { if eval \"\$2\"; then echo \"PASS \$1\"; else echo \"FAIL \$1\"; fi; }
            umask 022
            . /script
            echo done"' bash "$r" "$TOP/tests" "$W/ns-script" >"$W/ns.out" 2>"$W/ns.err"
    while read -r v n; do
        case $v in PASS) ok "$n" ;; FAIL) bad "$n" ;; esac
    done <"$W/ns.out"
    if [ "$(tail -n 1 "$W/ns.out")" != "done" ]; then
        bad "the script in the namespace ran to its end"
        tail -n 5 "$W/ns.err"
    fi
}
