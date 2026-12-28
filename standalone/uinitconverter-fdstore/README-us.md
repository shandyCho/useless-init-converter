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
`/etc/uinitconverter/s6/uinitconverter-fdstore` s6 service runs it; when this tool is not
installed that service idles and a child process of initconvertd holds the fds.

## Protocol

A `SOCK_SEQPACKET` socket, one fd per message (SCM_RIGHTS):

| Request | Reply |
|---|---|
| `PUT\0<key>\0<name>\0<max>` + fd | `OK` or `ERR <msg>` |
| `GET\0<key>` | `FD\0<name>` + fd for each, then `END` |
| `DEL\0<key>[\0<name>]` | `OK` |

`<max>` is how many fds the key may hold (the service's
`FileDescriptorStoreMax=`). The client sends it so the server needs no unit
files. Without it only the `<unit>#sockets` (1024) and `<unit>#stdio` (3) keys
are accepted.

Each request has its own thread, since closing a descriptor can wait for as long
as the service that stored it likes. When 16 requests for one key are waiting,
further ones for that key get `ERR fd store busy`, except a `DEL` of the whole
key and a `PUT` that carries its fd. So a client sends a `PUT` without the fd
first, and with it only after the answer `ERR no fd`.
