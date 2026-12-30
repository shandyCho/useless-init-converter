//! /run/systemd/private: peer-to-peer D-Bus without a bus daemon.
//!
//! systemctl run as root talks only to this socket (systemd >= 25x no longer
//! falls back to the system bus). We do the SASL EXTERNAL handshake
//! ourselves and authorize by SO_PEERCRED, like systemd does, then hand the
//! authenticated socket to zbus.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures_util::StreamExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use zbus::message::Type as MsgType;
use zbus::MessageStream;

use super::{received, Daemon, Peer};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub async fn listen(d: Arc<Daemon>, path: PathBuf) {
    let _ = std::fs::remove_file(&path);
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("initconvertd: cannot listen on {}: {e}", path.display());
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(serve(d.clone(), stream));
            }
            Err(e) => {
                eprintln!("initconvertd: accept on {}: {e}", path.display());
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

async fn read_line<S: AsyncRead + Unpin>(s: &mut S) -> std::io::Result<String> {
    let mut buf = Vec::new();
    loop {
        let b = s.read_u8().await?;
        buf.push(b);
        if buf.ends_with(b"\r\n") {
            buf.truncate(buf.len() - 2);
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        if buf.len() > 16384 {
            return Err(std::io::Error::other("SASL line too long"));
        }
    }
}

/// The server's states of the D-Bus specification's authentication.
#[derive(Clone, Copy, PartialEq)]
enum Sasl {
    WaitingForAuth,
    WaitingForData,
    WaitingForBegin,
}

/// The peer's uid is known and allowed already: what it says it is doesn't
/// matter, only the order of what it says.
async fn handshake<S>(s: &mut S, guid: &str) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    use Sasl::*;
    let e = |e: std::io::Error| e.to_string();
    if s.read_u8().await.map_err(e)? != 0 {
        return Err("missing leading NUL byte".into());
    }
    let ok = format!("OK {guid}\r\n");
    let rejected: &[u8] = b"REJECTED EXTERNAL\r\n";
    let mut state = WaitingForAuth;
    loop {
        let line = read_line(s).await.map_err(e)?;
        let mut words = line.split_whitespace();
        let command = (words.next(), words.next(), words.next());
        let (next, reply): (_, &[u8]) = match (state, command) {
            (WaitingForAuth, (Some("AUTH"), Some("EXTERNAL"), Some(_))) => {
                (WaitingForBegin, ok.as_bytes())
            }
            (WaitingForAuth, (Some("AUTH"), Some("EXTERNAL"), None)) => {
                (WaitingForData, b"DATA\r\n")
            }
            (WaitingForAuth, (Some("AUTH"), ..)) => (WaitingForAuth, rejected),
            (WaitingForData, (Some("DATA"), ..)) => (WaitingForBegin, ok.as_bytes()),
            (WaitingForBegin, (Some("NEGOTIATE_UNIX_FD"), ..)) => {
                (WaitingForBegin, b"AGREE_UNIX_FD\r\n")
            }
            (WaitingForBegin, (Some("BEGIN"), ..)) => return Ok(()),
            (_, (Some("BEGIN"), ..)) => return Err("BEGIN before authentication".into()),
            (_, (Some("CANCEL" | "ERROR"), ..)) => (WaitingForAuth, rejected),
            _ => (state, b"ERROR\r\n"),
        };
        state = next;
        s.write_all(reply).await.map_err(e)?;
    }
}

async fn serve(d: Arc<Daemon>, mut stream: UnixStream) {
    let Ok(cred) = stream.peer_cred() else { return };
    let uid = cred.uid();
    if uid != 0 && !d.cfg.allow_uids.contains(&uid) {
        return;
    }
    let pid = cred.pid().map(|p| p as u32);
    let label = {
        use std::os::fd::AsRawFd;
        super::access::peer_label(stream.as_raw_fd())
    };
    let guid = zbus::Guid::generate();
    if let Err(e) = handshake(&mut stream, guid.as_str()).await {
        eprintln!("initconvertd: private socket handshake: {e}");
        return;
    }
    let (socket, arrived) = received::socket(stream);
    let conn = match zbus::connection::Builder::authenticated_socket(socket, guid).map(|b| b.p2p())
    {
        Ok(b) => match b.build().await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("initconvertd: private connection: {e}");
                return;
            }
        },
        Err(e) => {
            eprintln!("initconvertd: private connection: {e}");
            return;
        }
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    d.private.lock().unwrap().push((id, conn.clone()));

    let mut msgs = MessageStream::from(&conn);
    while let Some(m) = msgs.next().await {
        let Ok(msg) = m else { break };
        if msg.message_type() == MsgType::MethodCall {
            let peer = Peer {
                conn: conn.clone(),
                uid: Some(uid),
                pid,
                label: label.clone(),
                fds: arrived.take(&msg),
            };
            tokio::spawn(d.clone().handle_call(peer, msg));
        }
    }
    d.private.lock().unwrap().retain(|(i, _)| *i != id);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The handshake's end and its replies to `lines`, sent at once as
    /// sd-bus does.
    async fn said(lines: &str) -> (Result<(), String>, String) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let sent = format!("\0{}\r\n", lines.replace('|', "\r\n"));
        client.write_all(sent.as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();
        let end = handshake(&mut server, "g").await;
        drop(server);
        let mut replies = String::new();
        client.read_to_string(&mut replies).await.unwrap();
        (end, replies.trim_end().replace("\r\n", "|"))
    }

    #[tokio::test]
    async fn the_handshake_keeps_its_order() {
        for (lines, replies) in [
            // sd-bus, GDBus, and one that tries another mechanism first.
            (
                "AUTH EXTERNAL|DATA|NEGOTIATE_UNIX_FD|BEGIN",
                "DATA|OK g|AGREE_UNIX_FD",
            ),
            (
                "AUTH|AUTH EXTERNAL 30|NEGOTIATE_UNIX_FD|BEGIN",
                "REJECTED EXTERNAL|OK g|AGREE_UNIX_FD",
            ),
            (
                "AUTH ANONYMOUS|AUTH EXTERNAL 30|BEGIN",
                "REJECTED EXTERNAL|OK g",
            ),
            (
                "AUTH EXTERNAL 30|CANCEL|AUTH EXTERNAL 30|BEGIN",
                "OK g|REJECTED EXTERNAL|OK g",
            ),
        ] {
            assert_eq!(said(lines).await, (Ok(()), replies.to_string()), "{lines}");
        }
        for (lines, replies) in [
            ("DATA|BEGIN", "ERROR"),
            ("NEGOTIATE_UNIX_FD|BEGIN", "ERROR"),
            ("AUTH EXTERNAL|BEGIN", "DATA"),
            ("AUTH EXTERNAL 30|CANCEL|BEGIN", "OK g|REJECTED EXTERNAL"),
            ("AUTH EXTERNAL 30|ERROR|BEGIN", "OK g|REJECTED EXTERNAL"),
        ] {
            let (end, got) = said(lines).await;
            assert!(end.is_err(), "{lines}");
            assert_eq!(got, replies, "{lines}");
        }
    }
}
