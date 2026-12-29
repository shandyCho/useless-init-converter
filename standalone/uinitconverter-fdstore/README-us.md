# uinitconverter-fdstore

**English** | [한국어](README.md)

A small server that holds file descriptors for services. Like systemd's
`FDSTORE=1` and `FileDescriptorStoreMax=`, it keeps the fds services hand over,
and the listening sockets of socket-activated services, in its own process and
gives them back after the service or the service manager restarts.

A standalone tool split out of uinitconverter. It reads no configuration and no
unit files, and builds, installs and runs without the other uinitconverter parts.
It depends on libc and rustix.

## Build

```sh
cargo build --release
cargo test
```

## Install

```sh
sudo install -Dm0755 target/release/initconvert-fdstore /usr/libexec/uinitconverter/initconvert-fdstore
```

RPM: `./build-rpm.sh [OUTDIR]` builds `uinitconverter-fdstore.spec` into
`~/rpmbuild-uinitconverter-standalone/rpms` (no sudo; each rebuild gets a newer release, so
`sudo dnf upgrade` takes it). Install it with
`sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-fdstore-*.rpm`. `./build-rpm.sh --srpm` makes only
the source RPM, to rebuild elsewhere (`rpmbuild --rebuild`, mock). `OUTDIR` must be a
directory that only you and root can write to, parent directories included (not one below
`/tmp`): cargo reads settings from all of them.

## Run

```sh
initconvert-fdstore [--socket PATH] [--ready-fd N] [--user NAME]
```

- `--socket PATH`: where to listen (default `/run/uinitconverter/fdstore`).
- `--ready-fd N`: write a newline to fd N once listening (s6 readiness).
- `--user NAME`: when it is started as root, the user it runs as once the socket is bound
  (`root`: stay root). The default is `uinitconverter-fdstore`, which the RPM creates
  (`sysusers.conf`); if that user doesn't exist, the store says so and stays root.

Only root may use it (and, when it isn't started as root, the user running it), and under SELinux only
peers in the server's own domain (with uinitconverter: `init_t`, the domain of
initconvertd and the runner, its only clients; many confined root daemons may
connect to `init_t`'s sockets). With uinitconverter, the
`/etc/uinitconverter/s6/uinitconverter-fdstore` s6 service runs it, and
`initconvert init` checks for it, or for another server with the same protocol.

## Protocol

It implements [the fd store protocol, version 1](../../docs/fdstore-protocol-us.md), which another
server can implement to take its place. This one answers each request in a
thread of its own, and up to 16 requests for one key may be waiting.

## License

`LGPL-2.1-or-later` ([LICENSE](LICENSE)). The RPM has the licenses of the Rust crates in the
program in `THIRD-PARTY-LICENSES`.
