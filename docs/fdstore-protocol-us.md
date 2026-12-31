# The fd store protocol, version 1

**English** | [한국어](fdstore-protocol.md)

An fd store is a program that holds file descriptors for services, as systemd's
PID 1 does: what they send with `FDSTORE=1`, the listening sockets of
socket-activated services, and the stdio of `systemd-run --pipe`. uinitconverter
needs one and uses it only through this protocol, so anyone can write their own.
The default is [initconvert-fdstore](../standalone/uinitconverter-fdstore/README-us.md).

"Must" is what uinitconverter relies on. "Should" is what a good server does.

## How it is started

    PROGRAM --socket PATH --ready-fd N

- It starts as root and stays in the foreground (s6 supervises it). It may
  give up root once the socket is bound. Messages go to stderr.
- It must listen on `PATH` (`/run/uinitconverter/fdstore`), an `AF_UNIX`
  `SOCK_SEQPACKET` socket with mode 0600. The directory exists. It must replace a socket that is left
  there from before.
- Once it listens, it must write one newline to descriptor `N` and close it.
  Services wait for that.
- It holds the descriptors until it ends. Nothing is written to disk: when it
  ends, they are gone.
- It should raise its soft limit of open files to the hard one: journald alone
  may store 4224.

## Messages

A connection carries one request and its answer. A message is at most 8192
bytes, its fields are separated by a NUL byte (`\0`), and it carries at most one
descriptor (`SCM_RIGHTS`).

| Request | Answer |
|---|---|
| `PUT\0<key>\0<name>\0<max>` + descriptor | `OK` or `ERR <reason>` |
| `GET\0<key>` | `FD\0<name>` + descriptor for each, then `END` |
| `DEL\0<key>` or `DEL\0<key>\0<name>` | `OK` |
| anything else | `ERR <reason>` |

The client only tells `OK`, `ERR no fd` and other errors apart; the reason is
for the log. `initconvert-fdstore` says `ERR fd store full`, `ERR fd store busy`
and `ERR bad request`.

A key is a unit's name (`foo.service`), `<unit>#sockets` or `<unit>#stdio`.
`journal-relay#sockets` is the s6 service `journal-relay`, which isn't a unit.
Treat it as text, except for the two rules on `#` below.

**PUT** stores the descriptor under the key, after those stored before.
- Without a descriptor nothing is stored and the answer must be `ERR no fd`,
  or another error if the key takes no requests now. The client asks this way
  first and sends the descriptor only after `ERR no fd`.
- `<max>` is a decimal number, how many descriptors the key may hold. If it
  holds that many, the answer must be an error. The client sends it each time, so
  the server needs no configuration or unit files.
- Several may have the same name.
- The same open file (`kcmp()` with `KCMP_FILE`) must be kept once per key, and
  the answer is `OK`. Not for a `#stdio` key: one socket can be stdin and stdout.
- Before it counts, the server must drop descriptors of the key whose other end
  has hung up (`POLLHUP` or `POLLERR`), but not for a key with a `#`. journald
  never removes its streams, so its key would fill up. `poll()` on a file can
  wait for a FUSE server: ask only sockets, pipes and the like.

**GET** sends every descriptor of the key in the order they were stored, and
keeps them. An unknown key gets only `END`.

**DEL** drops the descriptors of the key, or those with the name. It must be
answered after they are closed: the client then binds the same address again. An
unknown key or name is `OK`.

## What a server must withstand

- **A request is carried out also when its client is gone.** initconvertd sends
  a `DEL` and may not wait for the answer. A request sent after the answer to
  another one must find that one done.
- **A `close()` that doesn't return holds up nobody else.** A service chooses
  what it stores: a socket with `SO_LINGER`, a file on a FUSE mount that never
  answers. Other keys must still be served at once. So must the same key: a
  removal takes the descriptors out first and closes them afterwards.
- **A key can't use up the server.** At most 32 requests for one key may be
  waiting (`initconvert-fdstore`: 16); more get an error at once. Except a
  `DEL` of the whole key (a stop, always carried out) and a `PUT` that brought
  its descriptor.
- **A client that connects and sends nothing holds up nobody.**

The client waits at most 5 seconds for an answer.

## Who may use it

Who can connect can take any service's descriptors. The server must only serve
root (`SO_PEERCRED`), or the user that started it when that isn't root (tests).
Under SELinux it should only serve its own domain (`SO_PEERSEC` against
`/proc/self/attr/current`), as the policy lets many confined root daemons
connect. The clients, initconvertd and the runner, run in `init_t`.

## Check a server

```sh
UINITCONVERTER_FDSTORE_BIN=/path/to/server \
    cargo test -p uinitconverter-base --test fdstore_server -- --nocapture
```

It starts the server as above, unprivileged, and prints PASS or FAIL per rule. Who
may use it isn't checked (only the socket's mode). To run the whole sandbox suite with it, see
`SANDBOX_FDSTORE_BIN` in [TESTING-us.md](../TESTING-us.md).

## Use it

The server is the program `/usr/libexec/uinitconverter/initconvert-fdstore`. The
`uinitconverter` package only recommends ours, so yours can be there instead:

```sh
sudo dnf remove uinitconverter-fdstore
sudo install -m 0755 my-fdstore /usr/libexec/uinitconverter/initconvert-fdstore
sudo restorecon /usr/libexec/uinitconverter/initconvert-fdstore
sudo initconvert init
```

`initconvert init` starts the program on a socket of its own and tries `PUT`, `GET`
and `DEL`. If there is no server, or it doesn't work, init says what to install and
ends before it changes anything. It asks only the basics; the check above covers
the rest.

- Reboot to change servers: descriptors aren't handed over from one to the other.
- When you update from a release's RPMs, leave out `uinitconverter-fdstore-*.rpm`, which
  would overwrite your program. An RPM of your own should have the same path and
  `Conflicts: uinitconverter-fdstore`.
- If the program is removed after init, the s6 boot still works, but
  nothing holds sockets and descriptors: on-demand services start at boot, and
  `systemd-run --pipe` fails.

## Versions

The version goes up when a server for the old one no longer works, and
`initconvert init` then refuses such a server.
