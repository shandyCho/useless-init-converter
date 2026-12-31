# uinitconverter-journal-relay

**English** | [한국어](README.md)

For systems that run without systemd-journald. Listens on journald's client
sockets (the native protocol on `/run/systemd/journal/socket` and the
`stdout` stream) and forwards what arrives to syslog (`/dev/log`, usually
rsyslog). Some programs, such as dbus-broker-launch, refuse to start when
those sockets are missing.

A standalone tool split out of uinitconverter. It builds, installs and runs without
the other uinitconverter parts. It needs libc and rustix, and at run time a syslog daemon
(rsyslog or another) on `/dev/log`.

## Build

```sh
cargo build --release
cargo test
```

## Install

```sh
sudo install -Dm0755 target/release/initconvert-journal-relay /usr/libexec/uinitconverter/initconvert-journal-relay
```

RPM: `./build-rpm.sh [OUTDIR]` builds `uinitconverter-journal-relay.spec` into
`~/rpmbuild-uinitconverter-standalone/rpms` (no sudo; each rebuild gets a newer release, so
`sudo dnf upgrade` takes it). Install it with
`sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-journal-relay-*.rpm`. `./build-rpm.sh --srpm` makes only
the source RPM, to rebuild elsewhere (`rpmbuild --rebuild`, mock). `OUTDIR` must be a
directory that only you and root can write to, parent directories included (not one below
`/tmp`): cargo reads settings from all of them.

## Run

```sh
initconvert-journal-relay [--dir DIR] [--syslog PATH] [--ready-fd N] [--user NAME]
```

- `--dir DIR`: where to create journald's sockets (default `/run/systemd/journal`).
- `--syslog PATH`: the syslog socket to forward to (default `/dev/log`).
- `--ready-fd N`: write a newline to fd N once listening (s6 readiness).
- `--user NAME`: when it is started as root, the user it runs as once the sockets are bound
  (`root`: stay root). The default is `uinitconverter-relay`, which the RPM creates
  (`sysusers.conf`); if that user doesn't exist, the relay says so and stays root.

Started with `LISTEN_FDS=2` and its own PID in `LISTEN_PID` (as systemd passes
sockets), it serves the datagram and the stream socket on fds 3 and 4 instead of
binding its own. Who starts it can keep a copy, and programs stay connected
to the native socket when the relay is started again. Bind them with mode 0600: the relay sets its
options and then opens them to everyone (0666).

Don't run it where journald runs (they use the same sockets). With uinitconverter
installed as `JOURNAL=no`, the `journal-relay` s6 service runs it, and then it
must be installed (`initconvert init --journal=no` checks).

Every user can write to the sockets, so each one but root has a share: 1024 of
the 4096 streams, and 5000 messages in 30 seconds. The relay logs how many
messages it left out, and how many were lost because syslog had no room.

Only MESSAGE, PRIORITY, SYSLOG_FACILITY, SYSLOG_IDENTIFIER and SYSLOG_PID are
forwarded; other fields are dropped. Messages are dropped too when syslog is
not up or does not keep up, so that clients never block.

The kernel refuses file descriptors sent to the native socket (`SO_PASSRIGHTS`,
Linux 6.16 and newer): the sender gets an error (`EPERM`). So the relay doesn't
receive an entry too large for one datagram, which journald's clients send in a
memfd; they drop that entry and go on. The limit is the sender's send buffer:
about 200 KB by default, more with libsystemd, which raises it. The relay reads
the first 256 KB of a datagram: a larger entry that was sent as one can be lost
too, without an error for the sender. A forwarded message is cut to 16 KB in any
case, and its sender's name to 128 characters.

On an older kernel the relay logs that the kernel can't refuse them, and receives
such entries. There any local user can stop the native socket, and with it the
logs of every program that uses it, by sending a file descriptor that blocks when
it is read or closed (a file on their own FUSE mount, for example).
