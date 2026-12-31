//! Minimal client for the uinitconverter daemon (used by timers and the CLI).
//! Prefers the private socket, like systemctl does as root.

use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::unix::OwnedReadHalf;
use tokio::net::UnixStream;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::connection::socket::{ReadHalf, Split};
use zbus::connection::Builder;
use zbus::{Address, Connection};

use uinitconverter_base::config::Config;

/// The reading end of a bus connection that takes no file descriptors. zbus
/// asks the bus for them only if can_pass_unix_fd() says so (the default is
/// no), and a bus passes no message with descriptors on to who didn't ask
/// (dbus-daemon 1.16 and dbus-broker 37: tests/check.sh).
#[derive(Debug)]
struct NoFds(OwnedReadHalf);

impl ReadHalf for NoFds {
    fn recvmsg<'a, 'b, 'f>(
        &'a mut self,
        buf: &'b mut [u8],
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = io::Result<(usize, Vec<OwnedFd>)>> + Send + 'f>,
    >
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move { Ok((self.0.read(buf).await?, Vec::new())) })
    }
}

/// Connect to a bus for what needs no file descriptors. Any local user may
/// send some to any name on the system bus, and closing one can block for as
/// long as its sender wants: a client that gets them can be made to hang.
async fn without_fds(address: &Address) -> zbus::Result<Connection> {
    let path = match address.transport() {
        Transport::Unix(unix) => match unix.path() {
            UnixSocket::File(p) => Some(p.as_os_str().to_os_string()),
            UnixSocket::Abstract(n) => {
                let mut name = vec![0];
                name.extend(n.as_encoded_bytes());
                Some(OsString::from_vec(name))
            }
            _ => None,
        },
        _ => None,
    };
    // No descriptors come over what isn't a Unix socket.
    let Some(path) = path else {
        return Builder::address(address.clone())?.build().await;
    };
    let stream = loop {
        match UnixStream::connect(&path).await {
            // The bus has no room for one more: any user may have filled its
            // queue.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            r => break r?,
        }
    };
    let (read, write) = stream.into_split();
    let socket = Split::new(
        Box::new(NoFds(read)) as Box<dyn ReadHalf>,
        Box::new(write) as Box<dyn zbus::connection::socket::WriteHalf>,
    );
    Builder::socket(socket).build().await
}

pub async fn connect(cfg: &Config) -> Result<Connection, String> {
    if let Some(sock) = &cfg.private_socket {
        if sock.exists() {
            match UnixStream::connect(sock).await {
                Ok(stream) => match Builder::unix_stream(stream).p2p().build().await {
                    Ok(c) => return Ok(c),
                    Err(e) => eprintln!("uinitconverter: {}: {e}", sock.display()),
                },
                Err(e) => eprintln!("uinitconverter: {}: {e}", sock.display()),
            }
        }
    }
    connect_bus(cfg).await
}

/// The bus itself: the system bus, or BUS_ADDRESS=.
pub async fn connect_bus(cfg: &Config) -> Result<Connection, String> {
    let address = match &cfg.bus_address {
        Some(a) => a.parse(),
        None => Address::system(),
    }
    .map_err(|e| e.to_string())?;
    without_fds(&address)
        .await
        .map_err(|e| format!("connecting to D-Bus: {e}"))
}

pub use uinitconverter_base::config::UINITCONVERTER_IFACE;

pub async fn manager_call<B>(
    conn: &Connection,
    method: &str,
    body: &B,
) -> Result<zbus::Message, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    conn.call_method(
        Some("org.freedesktop.systemd1"),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        method,
        body,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Whether an error of manager_call() is the daemon's answer (no such unit,
/// masked, access denied), not that it couldn't be reached.
pub fn answered(e: &str) -> bool {
    const GONE: [&str; 5] = [
        "ServiceUnknown",
        "NameHasNoOwner",
        "NoReply",
        "Disconnected",
        "Timeout",
    ];
    e.contains("org.freedesktop")
        && !GONE
            .iter()
            .any(|n| e.contains(&format!("org.freedesktop.DBus.Error.{n}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_and_a_daemon_that_is_away() {
        assert!(answered("org.freedesktop.systemd1.NoSuchUnit: x"));
        assert!(answered("org.freedesktop.DBus.Error.AccessDenied: x"));
        assert!(!answered("org.freedesktop.DBus.Error.ServiceUnknown: x"));
        assert!(!answered("org.freedesktop.DBus.Error.NoReply: x"));
        assert!(!answered("I/O error: Broken pipe"));
    }
    use std::io::{Read, Write};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};

    /// What a client says to a bus until its first call. A bus passes
    /// descriptors on only after NEGOTIATE_UNIX_FD.
    fn said(l: UnixListener) -> String {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut all, mut answered) = (Vec::new(), false);
        let mut buf = [0; 4096];
        loop {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "it left: {}", String::from_utf8_lossy(&all));
            all.extend(&buf[..n]);
            let text = String::from_utf8_lossy(&all).into_owned();
            if text.contains("Hello") {
                return text;
            }
            if !answered && text.contains("AUTH EXTERNAL") {
                answered = true;
                s.write_all(b"OK 0123456789abcdef0123456789abcdef\r\n")
                    .unwrap();
            }
        }
    }

    #[tokio::test]
    async fn asks_the_bus_for_no_descriptors() {
        let name = format!("uinitconverter-client-test-{}", std::process::id());
        let addr = SocketAddr::from_abstract_name(&name).unwrap();
        let l = UnixListener::bind_addr(&addr).unwrap();
        let bus = std::thread::spawn(move || said(l));
        let address = format!("unix:abstract={name}").parse().unwrap();
        // The other end leaves after the first call.
        assert!(without_fds(&address).await.is_err());
        let said = bus.join().unwrap();
        assert!(said.contains("BEGIN"), "{said}");
        assert!(!said.contains("NEGOTIATE_UNIX_FD"), "{said}");
    }
}
