#!/bin/bash
# Build the uinitconverter-journal-relay RPM from this project. The source tarball has
# the crates vendored, so rpmbuild needs no network.
#
#   ./build-rpm.sh [OUTDIR]          # default: ~/rpmbuild-uinitconverter-standalone
#   ./build-rpm.sh --srpm [OUTDIR]   # the source RPM only
#
# With --srpm the source RPM goes to OUTDIR/srpms, with the release in its
# spec and the vendored tarball inside, so it rebuilds offline as it is
# (rpmbuild --rebuild, mock). Nothing is installed and no sudo is needed. Afterwards:
#   sudo dnf install OUTDIR/rpms/*.rpm       (first time)
#   sudo dnf upgrade OUTDIR/rpms/*.rpm       (after a rebuild)
#
# The version is Cargo.toml's (the spec's Version must match). Each build
# gets a newer release, 1.YYYYMMDDHHMMSS.gCOMMIT (.dirty with uncommitted
# changes), so dnf sees a rebuild as an upgrade. UINITCONVERTER_RELEASE=N
# overrides it (e.g. for a published release).
#
# OUTDIR must be a directory that only you and root can write to, parent
# directories included, so not one below /tmp: cargo runs below it, and reads
# settings from every parent directory (check_dir).
set -euo pipefail

NAME=uinitconverter-journal-relay
HERE=$(cd "$(dirname "$(readlink -f "$0")")" && pwd)
SRPM=0
if [ "${1:-}" = --srpm ]; then
    SRPM=1
    shift
fi
# The real path, so that what check_dir passes is what gets used.
OUT=$(realpath -m -- "${1:-$HOME/rpmbuild-uinitconverter-standalone}")
# Other users get no write permission on what is created below it.
umask go-w

die() { echo "error: $*" >&2; exit 1; }
# Whether nobody but the builder and root can change $1. A group that can
# write to it must be the builder's own (Fedora gives each user one) or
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
# cargo reads .cargo/config.toml, which can name programs for it to run, from
# the directory it runs in and from every parent, whoever owns the file (a
# rustup cargo does the same with rust-toolchain.toml). So it runs only in
# directories where, up to /, nobody but the builder and root can put one.
# The sticky bit of /tmp doesn't help: anyone can add files there.
check_dir() {
    local d=$1 p
    while :; do
        for p in "$d" "$d"/.cargo{,/config{,.toml}} "$d"/rust-toolchain{,.toml}; do
            [ -e "$p" ] || [ -L "$p" ] || continue
            only_ours "$p" || die "cargo would run in $1 and read settings that other users can change ($p): use an OUTDIR that only you and root can write to, parent directories included"
        done
        [ "$d" != / ] || return 0
        d=$(dirname -- "$d")
    done
}
command -v rpmbuild >/dev/null || die "rpmbuild missing: sudo dnf install rpm-build"
command -v cargo >/dev/null || die "cargo missing: sudo dnf install cargo rust"

VERSION=$(sed -n '/^\[package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$HERE/Cargo.toml")
[ -n "$VERSION" ] || die "no version in $HERE/Cargo.toml [package]"
SPEC_VERSION=$(sed -n 's/^Version: *//p' "$HERE/$NAME.spec")
[ "$SPEC_VERSION" = "$VERSION" ] || die "$NAME.spec has Version $SPEC_VERSION, Cargo.toml $VERSION"
if [ -n "${UINITCONVERTER_RELEASE:-}" ]; then
    RELEASE=$UINITCONVERTER_RELEASE
else
    RELEASE=1.$(date +%Y%m%d%H%M%S)
    if commit=$(git -C "$HERE" rev-parse --short HEAD 2>/dev/null); then
        RELEASE+=.g$commit
        [ -z "$(git -C "$HERE" status --porcelain -- Cargo.toml Cargo.lock sysusers.conf src "$NAME.spec")" ] || RELEASE+=.dirty
    fi
fi

mkdir -p "$OUT"/{SOURCES,SPECS,SRPMS,RPMS,BUILD,rpms,srpms}
# Where rpmbuild runs cargo: OUTDIR/BUILD, unless ~/.rpmmacros sets %_builddir.
BUILD=$(realpath -m -- "$(rpmbuild --define "_topdir $OUT" --eval '%{_builddir}')")
check_dir "$OUT"
[ "$SRPM" = 1 ] || check_dir "$BUILD"

echo "==> $NAME $VERSION-$RELEASE: making $NAME-$VERSION.tar.gz with vendored crates"
# Not in /tmp: cargo runs in it (see check_dir).
stage=$(mktemp -d "$OUT/stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
src=$stage/$NAME-$VERSION
mkdir -p "$src/.cargo"
cp -a "$HERE/Cargo.toml" "$HERE/Cargo.lock" "$HERE/sysusers.conf" "$HERE/src" "$src/"
(cd "$src" && cargo vendor --quiet --locked vendor)
cat >"$src/.cargo/config.toml" <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF
tar czf "$OUT/SOURCES/$NAME-$VERSION.tar.gz" -C "$stage" "$NAME-$VERSION"

# The release goes into the spec, so a source RPM carries it too.
{
    printf '%%global build_release %s\n' "$RELEASE"
    cat "$HERE/$NAME.spec"
} >"$OUT/SPECS/$NAME.spec"

if [ "$SRPM" = 1 ]; then
    echo "==> Source RPM $NAME"
    rpmbuild --define "_topdir $OUT" -bs "$OUT/SPECS/$NAME.spec" >"$OUT/$NAME.log" 2>&1 \
        || die "failed, see $OUT/$NAME.log"
    rm -f "$OUT/srpms/$NAME-"[0-9]*.src.rpm
    find "$OUT/SRPMS" -name "$NAME-$VERSION-$RELEASE.*src.rpm" -exec cp {} "$OUT/srpms/" \;
    echo "==> Source RPM in $OUT/srpms:"
    ls "$OUT/srpms/$NAME-$VERSION-$RELEASE".*src.rpm
    exit 0
fi

echo "==> Building $NAME"
rpmbuild --define "_topdir $OUT" --define "_builddir $BUILD" -bb "$OUT/SPECS/$NAME.spec" >"$OUT/$NAME.log" 2>&1 \
    || die "failed, see $OUT/$NAME.log"
# rpms/ holds the last build of each standalone tool; debuginfo stays in RPMS/.
rm -f "$OUT/rpms/$NAME-"[0-9]*.rpm
find "$OUT/RPMS" -name "$NAME-$VERSION-$RELEASE.*.rpm" -exec cp {} "$OUT/rpms/" \;
echo "==> RPM in $OUT/rpms:"
ls "$OUT/rpms/$NAME-$VERSION-$RELEASE".*.rpm
