#!/bin/bash
# Build the uinitconverter RPMs (uinitconverter, uinitconverter-gen, uinitconverter-runner,
# uinitconverter-timers, uinitconverter-devices, uinitconverterd) from the core workspace. They share one source
# tarball with the crates vendored, so rpmbuild needs no network.
#
#   packages/build-rpms.sh [OUTDIR]          # default: ~/rpmbuild-uinitconverter
#   packages/build-rpms.sh --srpm [OUTDIR]   # source RPMs only
#   packages/build-rpms.sh [--shared-target] [--nocheck] [--test] [OUTDIR]
#
# For RPMs only tested (in a VM, say), never published, two options make
# a rebuild much faster:
#   --shared-target  every spec builds from one copy of the source at a
#                    fixed path into one target directory, both under
#                    OUTDIR/cargo-target and kept for the next build, so
#                    cargo compiles a crate once, not once per spec and build;
#                    no debuginfo or debugsource packages
#   --nocheck        rpmbuild --nocheck: no %check (no cargo test in rpmbuild)
#   --test           both
# Published RPMs are built with neither (github-release.sh).
#
# With --srpm the five source RPMs go to OUTDIR/srpms, each with the version
# and release in its spec and the vendored tarball inside, so they rebuild
# offline as they are (rpmbuild --rebuild, mock). packages/github-release.sh
# builds the binary RPMs with the other packages' for a GitHub release.
# Nothing is installed and no sudo is needed.
# Afterwards:
#   sudo dnf install OUTDIR/rpms/*.rpm       (first time)
#   sudo dnf upgrade OUTDIR/rpms/*.rpm       (after a rebuild)
#
# The version is the workspace's (Cargo.toml [workspace.package]). Each build
# gets a newer release, 1.YYYYMMDDHHMMSS.gCOMMIT (.dirty with uncommitted
# changes), so dnf sees a rebuild of changed code as an upgrade even when the
# version did not change. UINITCONVERTER_RELEASE=N overrides it (e.g. for a
# published release).
#
# OUTDIR must be a directory that only you and root can write to, parent
# directories included, so not one below /tmp: cargo runs below it, and reads
# settings from every parent directory (check_dir).
set -euo pipefail

HERE=$(cd "$(dirname "$(readlink -f "$0")")" && pwd)
REPO=$(cd "$HERE/.." && pwd)
SRPM=0 SHARED=0 NOCHECK=0
while [ $# -gt 0 ]; do
    case $1 in
        --srpm) SRPM=1 ;;
        --shared-target) SHARED=1 ;;
        --nocheck) NOCHECK=1 ;;
        --test) SHARED=1 NOCHECK=1 ;;
        -*) echo "error: unknown option $1" >&2; exit 2 ;;
        *) break ;;
    esac
    shift
done
# The real path, so that what check_dir passes is what gets used.
OUT=$(realpath -m -- "${1:-$HOME/rpmbuild-uinitconverter}")
# Other users get no write permission on what is created below it.
umask go-w
PACKAGES=(uinitconverter-runner uinitconverterd uinitconverter-timers uinitconverter-devices uinitconverter-gen uinitconverter)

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
# What THIRD-PARTY-LICENSES says: the licence texts of the crates in the
# binaries and of Rust's library, which want them in every copy. Run in the
# source tree with its vendor/. Each crate must offer MIT, which goes with
# ours; look at any other one before letting it in.
third_party() {
    local list p l d f rust
    list=$(cargo tree --offline --locked --workspace -e normal,no-proc-macro --no-dedupe --prefix none -f '{p}|{l}' \
        | grep -v -e '^$' -e ' (/' | sort -u) || return 1
    echo "The programs in this package contain these Rust crates and Rust's standard library."
    while IFS='|' read -r p l; do
        [[ $l == *MIT* ]] || { echo "error: $p is under '$l': see third_party" >&2; return 1; }
        d=vendor/${p% v*}
        [ ! -d "$d-${p##* v}" ] || d+=-${p##* v}
        printf '\n======== %s (%s)\n' "$p" "$l"
        f=$(find "$d" -maxdepth 1 -type f \( -iname 'LICENSE*' -o -name 'COPYRIGHT*' \) \
            ! -name '*APACHE*' ! -name '*Apache*' | sort)
        [ -n "$f" ] || { echo "error: no licence text in $d" >&2; return 1; }
        while read -r f; do echo; cat "$f"; done <<<"$f"
    done <<<"$list"
    rust=$(rustc --print sysroot)/share
    for f in "$rust"/{licenses,doc}/rust/LICENSE-MIT ''; do [ ! -f "$f" ] || break; done
    [ -n "$f" ] || { echo "error: no LICENSE-MIT of Rust in $rust" >&2; return 1; }
    printf '\n======== Rust standard library (MIT OR Apache-2.0), The Rust Project Developers\n\n'
    cat "$f"
}
# A package that says MIT has none of our crates under the LGPL (those with
# code ported from systemd) in its program. Run in the source tree.
mit_is_mit() {
    local p list
    for p in "${PACKAGES[@]}"; do
        grep -q '^License: *MIT ' "$HERE/$p.spec" || continue
        list=$(cargo tree --offline --locked -p "$p" -e normal --prefix none -f '{p}|{l}') || return 1
        if list=$(grep ' (/.*|LGPL' <<<"$list"); then
            echo "error: $p.spec says MIT, but the program has ${list%% *} (LGPL)" >&2
            return 1
        fi
    done
}
command -v rpmbuild >/dev/null || die "rpmbuild missing: sudo dnf install rpm-build"
command -v cargo >/dev/null || die "cargo missing: sudo dnf install cargo rust"

VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$REPO/Cargo.toml")
[ -n "$VERSION" ] || die "no version in $REPO/Cargo.toml [workspace.package]"
if [ -n "${UINITCONVERTER_RELEASE:-}" ]; then
    RELEASE=$UINITCONVERTER_RELEASE
else
    RELEASE=1.$(date +%Y%m%d%H%M%S)
    if commit=$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null); then
        RELEASE+=.g$commit
        [ -z "$(git -C "$REPO" status --porcelain -- Cargo.toml Cargo.lock crates dist packages)" ] || RELEASE+=.dirty
    fi
fi

mkdir -p "$OUT"/{SOURCES,SPECS,SRPMS,RPMS,BUILD,rpms,srpms}
# Where rpmbuild runs cargo: OUTDIR/BUILD, unless ~/.rpmmacros sets %_builddir.
BUILD=$(realpath -m -- "$(rpmbuild --define "_topdir $OUT" --eval '%{_builddir}')")
TARGET=$(realpath -m -- "$OUT/cargo-target")
TOP=(--define "_topdir $OUT" --define "_builddir $BUILD")
if [ "$SRPM" = 1 ] && [ $((SHARED + NOCHECK)) -gt 0 ]; then
    die "--shared-target, --nocheck and --test build binary RPMs; not with --srpm"
fi
# The specs link target to it (%{uinitconverter_target}, unset otherwise).
# No debuginfo or debugsource packages then: the sources are outside the
# package's build directory, so debugsource would be empty (an rpmbuild error).
[ "$SHARED" = 1 ] && TOP+=(--define "uinitconverter_target $TARGET" --define "debug_package %{nil}") \
    && mkdir -p "$TARGET"
[ "$NOCHECK" = 1 ] && TOP+=(--nocheck)
check_dir "$OUT"
[ "$SRPM" = 1 ] || check_dir "$BUILD"
[ "$SHARED" = 0 ] || check_dir "$TARGET"

echo "==> uinitconverter $VERSION-$RELEASE: making uinitconverter-$VERSION.tar.gz with vendored crates"
# Not in /tmp: cargo runs in it (see check_dir).
stage=$(mktemp -d "$OUT/stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
src=$stage/uinitconverter-$VERSION
mkdir -p "$src/.cargo"
cp -a "$REPO/Cargo.toml" "$REPO/Cargo.lock" "$REPO/crates" "$REPO/dist" "$REPO"/LICENSE-{MIT,LGPL-2.1} "$src/"
(cd "$src" && cargo vendor --quiet --locked vendor)
cat >"$src/.cargo/config.toml" <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF
(cd "$src" && third_party) >"$src/THIRD-PARTY-LICENSES" || die "no THIRD-PARTY-LICENSES"
(cd "$src" && mit_is_mit) || die "a License: tag is wrong"
tar czf "$OUT/SOURCES/uinitconverter-$VERSION.tar.gz" -C "$stage" "uinitconverter-$VERSION"

for p in "${PACKAGES[@]}"; do
    {
        printf '%%global uinitconverter_version %s\n%%global uinitconverter_release %s\n' "$VERSION" "$RELEASE"
        cat "$HERE/$p.spec"
    } >"$OUT/SPECS/$p.spec"
done

if [ "$SRPM" = 1 ]; then
    # Only this build's source RPMs in srpms/: the five go to the builder
    # together (they require each other's version-release).
    rm -f "$OUT"/srpms/*.src.rpm
    for p in "${PACKAGES[@]}"; do
        echo "==> Source RPM $p"
        rpmbuild "${TOP[@]}" -bs "$OUT/SPECS/$p.spec" >"$OUT/$p.log" 2>&1 \
            || die "$p failed, see $OUT/$p.log"
        find "$OUT/SRPMS" -name "$p-$VERSION-$RELEASE.*src.rpm" -exec cp {} "$OUT/srpms/" \;
    done
    echo "==> Source RPMs in $OUT/srpms:"
    ls "$OUT/srpms"
    exit 0
fi

[ "$SHARED" = 1 ] && echo "==> --shared-target: $OUT/cargo-target"
[ "$NOCHECK" = 1 ] && echo "==> --nocheck: no %check, no cargo test"
for p in "${PACKAGES[@]}"; do
    echo "==> Building $p"
    rpmbuild "${TOP[@]}" -bb "$OUT/SPECS/$p.spec" >"$OUT/$p.log" 2>&1 \
        || die "$p failed, see $OUT/$p.log"
done
# Only this build's RPMs in rpms/, so `dnf upgrade rpms/*.rpm` gets one set
# (the five are tied to one version-release); debuginfo and debugsource
# stay in RPMS/.
rm -f "$OUT"/rpms/*.rpm
find "$OUT/RPMS" -name "*-$VERSION-$RELEASE.*.rpm" ! -name '*-debuginfo-*' ! -name '*-debugsource-*' \
    -exec cp {} "$OUT/rpms/" \;
echo "==> RPMs in $OUT/rpms:"
ls "$OUT/rpms"
