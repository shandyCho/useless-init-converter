#!/bin/bash
# Sourced by memcompare.sh, memtest.sh and hardencompare.sh. Root only measures
# there: whoever controls a directory decides where the names in it lead, so
# the user the results are for makes the directories and files, with no more
# than their own rights. That user is known (sudo's, or memtest.sh's --owner),
# never guessed from who owns a directory. Root writes only where they can't
# and nobody but root controls the directory (go_to_roots), also when that user
# is root itself.

# Run a command as USER if this is root, else as it is. USER can take the
# process over, so it gets nothing of root's: not the directory, environment,
# terminal or open files. The caller gives it a stdin; what it prints goes to
# stderr. Paths have to be absolute.
as_user() { # as_user USER COMMAND...
    local uid=0 gid fd
    if [ "$(id -u)" = 0 ]; then
        uid=$(id -u "$1") && gid=$(id -g "$1") || return
    fi
    shift
    if [ "$uid" = 0 ]; then
        "$@" >&2
        return
    fi
    (
        cd / || exit
        for fd in /proc/self/fd/*; do
            fd=${fd##*/}
            [ "$fd" -le 2 ] || exec {fd}>&-
        done
        exec env -i PATH=/usr/bin:/bin setsid -w \
            setpriv --reuid="$uid" --regid="$gid" --init-groups "$@"
    ) 2>&1 | head -c 4000 | LC_ALL=C tr -cd '[:print:]\n' >&2
    return "${PIPESTATUS[0]}"
}

# Whether nobody but root controls the directory we are in: it is root's and
# only root can write to it (group root too, unless there is an ACL (+): its
# mask is what ls then shows as the group's). That says nothing on a file system
# whose owners are what a user made them, or a server says: FUSE, SMB, what
# users may mount in fstab, and what was mounted for one (utab has the user, or
# udisks as uhelper; it mounts below /run/media or /media, always nosuid,nodev).
only_roots() {
    local mode uid gid
    read -r mode _ uid gid _ < <(ls -dn .)
    [[ $uid = 0 && ($mode = d????-??-* || $mode$gid = d???????-??(.)0) ]] || return
    # 3<. for the mount's ID, by which it is then found.
    cat /etc/fstab /run/mount/utab 2>/dev/null | awk '
        from == "tab" {
            sub(/\/+$/, "", $2)
            if ($4 ~ /(^|,)(users?|owner|group)(,|$)/) users[$2]
            if (/ OPTS=([^ ]*,)?(user|uhelper)=/)
                for (i = 1; i <= NF; i++) if ($i ~ /^TARGET=/) users[substr($i, 8)]
            next
        }
        from == "fd" { if ($1 == "mnt_id:") id = $2; next }
        $1 == id {
            for (i = 7; $i != "-"; i++);
            ok = !($5 in users) && $(i + 1) !~ /^(fuse|cifs|smb3)/ &&
                $5 " " $6 !~ /^(\/run)?\/media\/.* .*nosuid,nodev/
        }
        END { exit !ok }' from=tab - from=fd /proc/self/fdinfo/3 from= /proc/self/mountinfo 3<.
}

# Go to DIR and make what is missing of it (MADE: DIR itself was), if nobody but
# root controls where it leads (only_roots, for every part of it). Each is
# looked at from the inside, so that nothing can take its place meanwhile. In a
# directory of root's its own links are followed, by the same rules.
go_to_roots() { # go_to_roots DIR
    local rest=$1/ name links=0
    cd / || return
    while :; do
        only_roots || return
        [ -n "$rest" ] || return 0
        name=${rest%%/*} rest=${rest#*/}
        [ -n "$name" ] || continue
        MADE=""
        if [ -L "./$name" ]; then
            [ "$(stat -c %u "./$name")" = 0 ] && [ $((links += 1)) -le 40 ] || return
            name=$(readlink "./$name") || return
            rest=$name/$rest
            [[ $name != /* ]] || cd / || return
            continue
        fi
        [ -e "./$name" ] || { (umask 022 && mkdir "./$name") && MADE=yes; } || return
        cd -P "./$name" || return
    done
}

# Make DIR as USER; fails if they can't, or can't write to it.
user_dir() { # user_dir USER DIR
    # shellcheck disable=SC2016  # expanded in there
    as_user "$1" sh -c 'mkdir -p "$1" && [ -w "$1" ] && [ -x "$1" ]' sh "$2" </dev/null
}

# Earlier versions could leave ~/uinitconverter-mem, or a directory in it, to
# root. If DIR is or lies in one, its place is USER's, so they can rename it
# and go on with a copy. Fails if nothing was renamed.
set_aside() { # set_aside USER DIR
    # shellcheck disable=SC2016  # expanded in there
    as_user "$1" bash -c '
        dir=$(realpath -m "$1") mem=$(realpath -m "$2") dirs=() rc=1
        while [[ $dir/ = "$mem"/* ]]; do dirs=("$dir" "${dirs[@]}") dir=${dir%/*}; done
        for d in "${dirs[@]}"; do
            [ -d "$d" ] && [ ! -O "$d" ] && [ ! -w "$d" ] || continue
            old=$d.root n=1
            while [ -e "$old" ]; do old=$d.root$((n += 1)); done
            mv -T "$d" "$old" || exit
            rc=0
            echo "$d is not owned by $(id -un): renamed to $old, going on with a copy"
            cp -a "$old" "$d" 2>/dev/null ||
                echo "The copy is not complete: $(id -un) can not read all of $old, where the old results still are"
        done
        exit $rc' bash "$2" "$(getent passwd "$1" | cut -d: -f6)/uinitconverter-mem" </dev/null
}

# Run COMMAND, which makes FILE (a name, "" for none), in DIR: as USER, or as
# root where they can't write and go_to_roots leads. USER gets what that makes:
# a new DIR, or else FILE. 3 if neither can write there.
in_dir() { # in_dir USER DIR FILE COMMAND...
    local user=$1 dir=$2 file=$3 uid rc why="" MADE=""
    uid=$(id -u "$user") || return 3
    if [ "$uid" != 0 ] && { why=$(user_dir "$user" "$dir" 2>&1) ||
        { set_aside "$user" "$dir" && why=$(user_dir "$user" "$dir" 2>&1); }; }; then
        # shellcheck disable=SC2016  # expanded in there
        as_user "$user" sh -c 'cd "$1" || exit 3; shift; exec "$@"' sh "$dir" "${@:4}"
        return
    fi
    (
        if [ "$(id -u)" != 0 ]; then
            echo "${0##*/}: $user can't write to $dir${why:+: $why}" >&2
            exit 3
        fi
        if ! go_to_roots "$dir"; then
            if [ "$uid" = 0 ]; then
                why="use sudo from the account it is for (or --owner USER of memtest.sh)"
            else
                dir="$user can't write to $dir, and it"
            fi
            echo "${0##*/}: $dir isn't a place that only root controls (stopped in $PWD)${why:+: $why}" >&2
            exit 3
        fi
        # Where they can't get to it, it stays root's; also on a file system
        # that has no owners.
        if [ "$uid" != 0 ] && [ -n "$MADE" ] && as_user "$user" test -x "$dir" </dev/null &&
            chown "$user:" .; then
            in_dir "$@"
            exit
        fi
        "${@:4}" >&2
        rc=$?
        [ ! -f "./$file" ] || chown -h "$user:" "./$file"
        exit "$rc"
    )
}

# Whether in_dir can write in DIR; makes it.
make_dir() { # make_dir USER DIR
    in_dir "$1" "$2" "" true </dev/null
}

# Write stdin to FILE for USER: a new file that takes the name when it is
# complete, never what a link under either name leads to.
save() { # save USER FILE
    # shellcheck disable=SC2016  # expanded in there
    in_dir "$1" "${2%/*}" "${2##*/}" \
        sh -c 'dd of="./$1.tmp" conv=excl status=none && mv -fT "./$1.tmp" "./$1"' sh "${2##*/}"
}
