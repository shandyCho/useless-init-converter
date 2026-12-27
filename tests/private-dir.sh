#!/bin/bash
# Whether nobody but you and root can change DIR or a directory above it.
#
#   tests/private-dir.sh DIR     # exit status 0, or 1 and a message
#
# sandbox.sh and check.sh run programs from their work directory. Where others
# can create names (/tmp: its sticky bit doesn't help), somebody can take that
# directory's name when it is deleted, or before it is made, and have their own
# programs run. What doesn't exist yet passes if its parents do.
set -euo pipefail
[ -n "${1:-}" ] || { echo "usage: $0 DIR" >&2; exit 1; }

# As in packages/build-rpms.sh.
# Whether nobody but the caller and root can change $1. A group that can
# write to it must be the caller's own (Fedora gives each user one) or
# root's, with nobody else in it, and there must be no ACL then.
only_ours() {
    local uid gid mode group me
    me=$(id -un)
    read -r uid gid mode group <<<"$(stat -Lc '%u %g %a %G' -- "$1")"
    # / belongs to root, also where a user namespace shows it as nobody's.
    case $uid in 0 | "$(id -u)" | "$(stat -c %u /)") ;; *) return 1 ;; esac
    [ $((8#$mode & 8#002)) = 0 ] || return 1
    [ $((8#$mode & 8#020)) != 0 ] || return 0
    [ "$gid" = 0 ] || [ "$group" = "$me" ] || return 1
    [[ $(ls -Lld -- "$1") != ??????????+* ]] || return 1
    # Members, and users whose primary group it is; the system accounts in
    # root's (operator, halt, ...) don't count.
    [ -z "$({ getent group "$gid" | cut -d: -f4 | tr , '\n'
        getent passwd | awk -F: -v g="$gid" '$4 == g && (g > 0 || $3 >= 1000) { print $1 }'
    } | grep -vxF -e '' -e root -e "$me")" ]
}

# As written and as resolved: a symlink on the way must be in such a
# directory too, and so must what it leads to.
for d in "$(realpath -ms -- "$1")" "$(realpath -m -- "$1")"; do
    while :; do
        if { [ -e "$d" ] || [ -L "$d" ]; } && ! only_ours "$d"; then
            echo "error: other users can change $d: use a directory that only you and root can write to, parent directories included, so not one below /tmp (~/.cache/uinitconverter-sandbox, say)" >&2
            exit 1
        fi
        [ "$d" != / ] || break
        d=$(dirname -- "$d")
    done
done
