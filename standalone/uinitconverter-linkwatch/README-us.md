# uinitconverter-linkwatch

**English** | [한국어](README.md)

Unblocks `s6-rc-update` (a daemon-reload) and `s6-svlink` when they wait for a
new supervisor's start event that came before they listened, and a start
(`s6-rc change`) whose `s6-svc -u` reached no supervisor.

A standalone tool split out of uinitconverter. It reads no configuration and builds,
installs and runs without the other uinitconverter parts. Its only dependency is
rustix; what it watches is s6's.

## Why

`s6_supervise_link_names()` (s6 2.15), which both programs use, first notes
which service directories already have a supervisor, then subscribes to the
others' `event/` fifodirs, links them into the scan directory and waits for
each one's `s` event. If s6-svscan starts a supervisor in between (s6-rc-update
has just stopped the old one, s6-svscan respawns it and finds the new link),
the `s` goes to nobody. The wait never ends: s6-rc-update has no timeout unless
given `-t`, and it holds s6-rc's lock, so every s6-rc command after it waits
too.

## What it does

Every `--interval` seconds it looks in `/proc` for an `s6-ftrigrd` whose parent
is `s6-rc-update` or `s6-svlink` and which has run for `--after` seconds or
more (the subscribing takes milliseconds, so such a process is waiting). For
each `event/ftrig1:*` fifo that s6-ftrigrd holds, if the service directory's
`supervise/lock` is held (its supervisor runs, so its start event has been
sent), it writes `s` into that fifo, once. A fifo whose event already came
gets a duplicate that the waiter no longer looks at.

The same window has a second victim, a start. `s6-rc change` runs
`s6-svlisten ... DIR s6-svc -u -- DIR`; when DIR's supervisor isn't running at
that moment (s6-svscan is replacing it after an s6-rc-update), s6-svc only
warns ("supervisor not listening") and s6-svlisten waits for an up event of a
service nobody asked up, until its timeout (the unit's start timeout),
holding s6-rc's lock. So it also looks for an `s6-ftrigrd` whose parent is an
`s6-svlisten` that sent `s6-svc -u` and has waited `--after` seconds: if the
service's supervisor runs and `s6-svstat` says the service was never started
and isn't wanted up, it sends the command of `s6-svc -u -- DIR` again, once. A
service that ran and went down, or that is wanted up, is left alone. Nothing
else is touched: other programs' waits (s6-svwait, an s6-svlisten for a stop)
stay as they are. This part runs s6's `s6-svstat` (from `PATH`). It writes the
`u` into `supervise/control` itself, as `s6-svc` takes a path and follows
symlinks: only into a FIFO, in the directory that holds the waiter's own fifo,
and only if neither `supervise` nor `control` is a symlink.

It needs to read the waiting processes' `/proc/PID/fd`: run it as the same
user as they are (root on a real system). Waiters that don't run entirely
as that user (real, effective, saved and fs uid), or whose parent doesn't,
are ignored, since any process can take those names. The `s` is written
through the waiter's own descriptor (`/proc/PID/fd/N`), never by path, and
only into a FIFO owned by that user that is the same file as the path.

For a start it also ignores an `s6-svlisten`, or its `s6-ftrigrd`, in another
mount, PID or user namespace than its own: root in a container or in a
sandboxed service has the same uid. Run it in the namespaces that `s6-rc` is
run in; a start from a private mount namespace (`PrivateTmp=`, pam_namespace,
`unshare -m`) that lost its `s6-svc -u` waits until its timeout, if it has one.
`s6-rc-update` and `s6-svlink` are unblocked there too.

## Build

```sh
cargo build --release
cargo test
```

## Install

```sh
sudo install -Dm0755 target/release/initconvert-linkwatch /usr/libexec/uinitconverter/initconvert-linkwatch
```

RPM: `./build-rpm.sh [OUTDIR]` builds `uinitconverter-linkwatch.spec` into
`~/rpmbuild-uinitconverter-standalone/rpms` (no sudo; each rebuild gets a newer release, so
`sudo dnf upgrade` takes it). Install it with
`sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-linkwatch-*.rpm`. `./build-rpm.sh --srpm` makes only
the source RPM, to rebuild elsewhere (`rpmbuild --rebuild`, mock). `OUTDIR` must be a
directory that only you and root can write to, parent directories included (not one below
`/tmp`): cargo reads settings from all of them. uinitconverter runs it as the s6 service `uinitconverter-linkwatch`
(idle when the tool is not installed).

## Run

```sh
initconvert-linkwatch [--after SECONDS] [--interval SECONDS] [--under DIR] [--once]
```

| Option | Meaning |
|---|---|
| `--after SECONDS` | how long a wait lasts before it is unblocked (default 10) |
| `--interval SECONDS` | how often to look (default 2) |
| `--under DIR` | only service directories below DIR (for a test's own s6 tree) |
| `--once` | look once and exit |

Each event it sends is logged to stderr:
`initconvert-linkwatch: s6-rc-update (pid N) waited 12 s for DIR, whose supervisor runs: sent its start event`.

## License

`LGPL-2.1-or-later` ([LICENSE](LICENSE)). The RPM has the licenses of the Rust crates in the
program in `THIRD-PARTY-LICENSES`.
