//! A stand-in for the fd store in the core's own tests, which use its client
//! side: just enough of docs/fdstore-protocol.md, one request after the other.
//! What a real server has to do is checked by tests/fdstore_server.rs.
//! The runner's and the daemon's tests include this file too.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;

use rustix::net::{self, SocketFlags};

use crate::fdstore::{recv, send};

/// Serve `path`. `stuck` is called for a request with the key "stuck"; while it
/// waits, nobody is answered.
pub fn serve(path: &Path, stuck: impl Fn() + Send + 'static) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (unix, kind) = (net::AddressFamily::UNIX, net::SocketType::SEQPACKET);
    let l = net::socket_with(unix, kind, SocketFlags::CLOEXEC, None).unwrap();
    net::bind(&l, &net::SocketAddrUnix::new(path).unwrap()).unwrap();
    net::listen(&l, 64).unwrap();
    std::thread::spawn(move || {
        let mut held: Vec<(String, String, OwnedFd)> = Vec::new();
        while let Ok(conn) = net::accept_with(&l, SocketFlags::CLOEXEC) {
            let Ok((data, mut fds, _)) = recv(conn.as_raw_fd()) else {
                continue;
            };
            let text = String::from_utf8(data).unwrap();
            let parts: Vec<&str> = text.split('\0').collect();
            let of = |key: &str| held.iter().filter(|h| h.0 == key).count();
            let answer: &[u8] = match parts[..] {
                [_, "stuck", ..] => {
                    stuck();
                    b"OK"
                }
                ["PUT", key, name, max] => match fds.pop() {
                    None => b"ERR no fd",
                    Some(_) if of(key) >= max.parse().unwrap() => b"ERR fd store full",
                    Some(fd) => {
                        held.push((key.into(), name.into(), fd));
                        b"OK"
                    }
                },
                ["GET", key] => {
                    for (_, name, fd) in held.iter().filter(|h| h.0 == key) {
                        let _ = send(&conn, format!("FD\0{name}").as_bytes(), Some(fd.as_fd()));
                    }
                    b"END"
                }
                ["DEL", key] => {
                    held.retain(|h| h.0 != key);
                    b"OK"
                }
                _ => b"ERR bad request",
            };
            let _ = send(&conn, answer, None);
        }
    });
}
