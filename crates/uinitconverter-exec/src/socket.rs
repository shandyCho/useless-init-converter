//! Socket units: bind the listening sockets and hand them over with
//! LISTEN_FDS / LISTEN_FDNAMES (sd_listen_fds protocol, Accept=no).

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use uinitconverter_base::owndir;

use crate::loader::Unit;
use crate::util::{self, errno};

pub struct BoundSocket {
    pub fd: i32,
    pub name: String,
    /// Filesystem path to remove on stop (RemoveOnStop=).
    pub path: Option<String>,
}

fn set_opt(fd: i32, level: i32, opt: i32, val: i32) {
    unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            &val as *const i32 as *const libc::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn bind_unix(path: &str, ty: i32, unit: &Unit) -> Result<i32, String> {
    let abstract_ns = path.starts_with('@');
    if !abstract_ns {
        if let Some(parent) = Path::new(path).parent() {
            let mode = unit
                .get("Socket", "DirectoryMode")
                .and_then(|m| u32::from_str_radix(&m, 8).ok())
                .unwrap_or(0o755);
            if !parent.exists() {
                // Label and mode on the open directory, not on its path: the
                // one above it may belong to the service's user, who could
                // put a symlink there.
                let dir = owndir::make(Path::new("/"), parent)?;
                crate::selinux::restorecon_dir(dir.as_fd(), &parent.display().to_string());
                let _ = fs::File::from(dir).set_permissions(fs::Permissions::from_mode(mode));
            }
        }
        // Remove a stale socket from a previous run.
        if fs::symlink_metadata(path)
            .map(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()))
            .unwrap_or(false)
        {
            let _ = fs::remove_file(path);
        }
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, ty | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(format!("socket: {}", errno()));
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as u16;
    let bytes = path.as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        return Err(format!("{path}: socket path too long"));
    }
    for (i, b) in bytes.iter().enumerate() {
        addr.sun_path[i] = if abstract_ns && i == 0 {
            0
        } else {
            *b as libc::c_char
        };
    }
    let len =
        (std::mem::size_of::<libc::sa_family_t>() + bytes.len() + usize::from(!abstract_ns)) as u32;
    if unsafe { libc::bind(fd, &addr as *const _ as *const libc::sockaddr, len) } < 0 {
        return Err(format!("bind {path}: {}", errno()));
    }
    if !abstract_ns {
        crate::selinux::restorecon(path);
        let mode = unit
            .get("Socket", "SocketMode")
            .and_then(|m| u32::from_str_radix(&m, 8).ok())
            .unwrap_or(0o666);
        let uid = unit
            .get("Socket", "SocketUser")
            .and_then(|u| util::lookup_user(&u))
            .map(|u| u.uid);
        let gid = unit
            .get("Socket", "SocketGroup")
            .and_then(|g| util::lookup_group(&g));
        socket_access(path, mode, uid, gid).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(fd)
}

/// Mode and owner of the socket at `path`, on the inode found once: the
/// directory may belong to the service's user, who could put a symlink there.
fn socket_access(path: &str, mode: u32, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    if !f.metadata()?.file_type().is_socket() {
        return Err(io::Error::other("not the socket just bound"));
    }
    // An O_PATH descriptor takes no fchmod(); its /proc link does.
    fs::set_permissions(
        format!("/proc/self/fd/{}", f.as_raw_fd()),
        fs::Permissions::from_mode(mode),
    )?;
    if uid.is_some() || gid.is_some() {
        let r = unsafe {
            libc::fchownat(
                f.as_raw_fd(),
                c"".as_ptr(),
                uid.unwrap_or(u32::MAX),
                gid.unwrap_or(u32::MAX),
                libc::AT_EMPTY_PATH,
            )
        };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// systemd's socket_ipv6_is_supported() (no IPv6 with ipv6.disable=1).
fn ipv6_supported() -> bool {
    Path::new("/proc/net/if_inet6").exists()
}

/// None: an IPv6 address the kernel can't serve, skipped as systemd skips it.
fn bind_inet(spec: &str, ty: i32, unit: &Unit) -> Result<Option<i32>, String> {
    // Accepted forms: "80", "0.0.0.0:80", "[::1]:80", "[::]:80"
    let (host, port) = if let Ok(p) = spec.parse::<u16>() {
        (None, p)
    } else if let Some(rest) = spec.strip_prefix('[') {
        let (h, p) = rest
            .split_once("]:")
            .ok_or_else(|| format!("bad address {spec}"))?;
        (
            Some(h.to_string()),
            p.parse().map_err(|_| format!("bad port in {spec}"))?,
        )
    } else {
        let (h, p) = spec
            .rsplit_once(':')
            .ok_or_else(|| format!("bad address {spec}"))?;
        (
            Some(h.to_string()),
            p.parse().map_err(|_| format!("bad port in {spec}"))?,
        )
    };

    let mut v4: Option<std::net::Ipv4Addr> = host.as_deref().and_then(|h| h.parse().ok());
    if v4.is_none() && !ipv6_supported() {
        // As systemd's socket_address_parse(): a bare port is IPv4's any
        // address then; an IPv6 address is left out with a warning.
        if host.is_some() {
            eprintln!(
                "uinitconverter: {}: {spec}: IPv6 is not available, ignoring",
                unit.id
            );
            return Ok(None);
        }
        v4 = Some(std::net::Ipv4Addr::UNSPECIFIED);
    }
    let family = if v4.is_some() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    let fd = unsafe { libc::socket(family, ty | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(format!("socket: {}", errno()));
    }
    set_opt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1);
    if unit.get_bool("Socket", "ReusePort", false) {
        set_opt(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, 1);
    }
    if unit.get_bool("Socket", "FreeBind", false) {
        set_opt(fd, libc::IPPROTO_IP, libc::IP_FREEBIND, 1);
    }
    if unit.get_bool("Socket", "KeepAlive", false) {
        set_opt(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    }
    if ty == libc::SOCK_STREAM && unit.get_bool("Socket", "NoDelay", false) {
        set_opt(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
    }

    let r = if let Some(ip) = v4 {
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as u16,
            sin_port: port.to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from(ip).to_be(),
            },
            sin_zero: [0; 8],
        };
        unsafe {
            libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_in>() as u32,
            )
        }
    } else {
        let ip: std::net::Ipv6Addr = match host.as_deref() {
            None => std::net::Ipv6Addr::UNSPECIFIED,
            Some(h) => h.parse().map_err(|_| format!("bad address {spec}"))?,
        };
        let only = unit.get("Socket", "BindIPv6Only").unwrap_or_default() == "ipv6-only";
        set_opt(fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, i32::from(only));
        let mut addr: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
        addr.sin6_family = libc::AF_INET6 as u16;
        addr.sin6_port = port.to_be();
        addr.sin6_addr.s6_addr = ip.octets();
        unsafe {
            libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_in6>() as u32,
            )
        }
    };
    if r < 0 {
        let e = format!("bind {spec}: {}", errno());
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(Some(fd))
}

/// Bind all Listen*= entries of a socket unit.
pub fn bind_all(sock: &Unit) -> Result<Vec<BoundSocket>, String> {
    let name = sock
        .get("Socket", "FileDescriptorName")
        .unwrap_or_else(|| sock.id.clone());
    let backlog = sock
        .get("Socket", "Backlog")
        .and_then(|b| b.parse().ok())
        .unwrap_or(libc::SOMAXCONN);
    let pass_cred = sock.get_bool("Socket", "PassCredentials", false);
    let pass_sec = sock.get_bool("Socket", "PassSecurity", false);
    let size = |k: &str| -> Option<i32> {
        let v = sock.get("Socket", k)?;
        let (n, m) = match v.chars().last()? {
            'K' => (&v[..v.len() - 1], 1i64 << 10),
            'M' => (&v[..v.len() - 1], 1 << 20),
            'G' => (&v[..v.len() - 1], 1 << 30),
            _ => (v.as_str(), 1),
        };
        n.parse::<i64>()
            .ok()
            .map(|n| (n * m).min(i32::MAX as i64) as i32)
    };
    let (rcvbuf, sndbuf) = (size("ReceiveBuffer"), size("SendBuffer"));
    let mut out = Vec::new();

    for (key, ty) in [
        ("ListenStream", libc::SOCK_STREAM),
        ("ListenDatagram", libc::SOCK_DGRAM),
        ("ListenSequentialPacket", libc::SOCK_SEQPACKET),
    ] {
        for spec in sock.get_all("Socket", key) {
            let is_path = spec.starts_with('/') || spec.starts_with('@');
            let fd = if is_path {
                bind_unix(&spec, ty, sock)?
            } else {
                match bind_inet(&spec, ty, sock)? {
                    Some(fd) => fd,
                    None => continue,
                }
            };
            if pass_cred {
                set_opt(fd, libc::SOL_SOCKET, libc::SO_PASSCRED, 1);
            }
            if pass_sec {
                set_opt(fd, libc::SOL_SOCKET, libc::SO_PASSSEC, 1);
            }
            if let Some(b) = rcvbuf {
                // FORCE needs CAP_NET_ADMIN; fall back to the capped variant.
                set_opt(fd, libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, b);
                set_opt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, b);
            }
            if let Some(b) = sndbuf {
                set_opt(fd, libc::SOL_SOCKET, libc::SO_SNDBUFFORCE, b);
                set_opt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, b);
            }
            if ty != libc::SOCK_DGRAM && unsafe { libc::listen(fd, backlog) } < 0 {
                return Err(format!("listen {spec}: {}", errno()));
            }
            out.push(BoundSocket {
                fd,
                name: name.clone(),
                path: (spec.starts_with('/')).then(|| spec.clone()),
            });
        }
    }
    for spec in sock.get_all("Socket", "ListenFIFO") {
        let c = CString::new(spec.as_str()).map_err(|e| e.to_string())?;
        let mode = sock
            .get("Socket", "SocketMode")
            .and_then(|m| u32::from_str_radix(&m, 8).ok())
            .unwrap_or(0o666);
        unsafe { libc::mkfifo(c.as_ptr(), mode) };
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(format!("open fifo {spec}: {}", errno()));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } < 0 || st.st_mode & libc::S_IFMT != libc::S_IFIFO {
            unsafe { libc::close(fd) };
            return Err(format!("{spec}: not a fifo"));
        }
        out.push(BoundSocket {
            fd,
            name: name.clone(),
            path: Some(spec.clone()),
        });
    }
    // Character devices and files, e.g. /dev/rfkill for systemd-rfkill.
    for spec in sock.get_all("Socket", "ListenSpecial") {
        let c = CString::new(spec.as_str()).map_err(|e| e.to_string())?;
        let rw = if sock.get_bool("Socket", "Writable", false) {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
        let flags = rw | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let fd = unsafe { libc::open(c.as_ptr(), flags) };
        if fd < 0 {
            return Err(format!("open {spec}: {}", errno()));
        }
        out.push(BoundSocket {
            fd,
            name: name.clone(),
            path: None,
        });
    }
    // Symlinks= (e.g. /dev/log -> /run/systemd/journal/dev-log)
    let first_path = out.iter().find_map(|b| b.path.clone());
    if let Some(target) = first_path {
        for link in sock.get_words("Socket", "Symlinks") {
            // Left alone when already right, as systemd's symlink_idempotent:
            // init_t may create /run/varlink/registry links but not unlink them.
            if fs::read_link(&link).is_ok_and(|t| t == target) {
                continue;
            }
            let _ = fs::remove_file(&link);
            // Its directory too, as systemd's mkdir_parents_label (a user
            // manager's $XDG_RUNTIME_DIR/varlink/registry is not there yet).
            if let Some(dir) = Path::new(&link).parent() {
                let _ = fs::create_dir_all(dir);
            }
            if let Err(e) = std::os::unix::fs::symlink(&target, &link) {
                eprintln!("uinitconverter: {}: symlink {link}: {e}", sock.id);
            }
        }
    }
    for key in ["ListenNetlink", "ListenMessageQueue", "ListenUSBFunction"] {
        if sock.get("Socket", key).is_some() {
            eprintln!(
                "uinitconverter: {}: {key}= is not supported, skipped",
                sock.id
            );
        }
    }
    Ok(out)
}

/// Sockets started on their own (udev's SYSTEMD_WANTS, `systemctl start
/// x.socket`) are recorded here, so their service's runner binds them like
/// enabled ones. RUN_DIR is fresh at boot.
fn requested_marker(run_dir: &Path, name: &str) -> std::path::PathBuf {
    run_dir.join("sockets").join(name)
}

pub fn mark_requested(run_dir: &Path, name: &str) -> std::io::Result<()> {
    let p = requested_marker(run_dir, name);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(p, "")
}

pub fn is_requested(run_dir: &Path, name: &str) -> bool {
    requested_marker(run_dir, name).exists()
}

pub fn remove_paths(sock: &Unit) {
    if !sock.get_bool("Socket", "RemoveOnStop", false) {
        return;
    }
    for key in [
        "ListenStream",
        "ListenDatagram",
        "ListenSequentialPacket",
        "ListenFIFO",
    ] {
        for spec in sock.get_all("Socket", key) {
            if spec.starts_with('/') {
                let _ = fs::remove_file(&spec);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mode goes to the socket itself; a symlink someone put in its
    /// place is refused, and what it names stays as it was.
    #[test]
    fn socket_access_does_not_follow_symlinks() {
        let d = std::env::temp_dir().join(format!("uinitconverter-sock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let (sock, file, link) = (d.join("s"), d.join("f"), d.join("l"));
        let _l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        socket_access(&sock.to_string_lossy(), 0o640, None, None).unwrap();
        assert_eq!(mode(&sock), 0o640);
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        for target in [&file, &sock] {
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(socket_access(&link.to_string_lossy(), 0o666, None, None).is_err());
        }
        assert_eq!((mode(&file), mode(&sock)), (0o600, 0o640));
        fs::remove_dir_all(&d).unwrap();
    }

    /// The socket's directory is made with DirectoryMode=, but not through a
    /// symlink in a directory that others can write.
    #[test]
    fn bind_unix_makes_no_directory_through_others_symlinks() {
        let d = std::env::temp_dir().join(format!("uinitconverter-sdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("target")).unwrap();
        fs::create_dir_all(d.join("svc")).unwrap();
        fs::set_permissions(d.join("target"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(d.join("svc"), fs::Permissions::from_mode(0o777)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let unit = crate::test_unit("[Socket]\nDirectoryMode=0710\n");
        let bind = |p: &Path| bind_unix(&p.to_string_lossy(), libc::SOCK_STREAM, &unit);

        let fd = bind(&d.join("svc/a/b/s")).unwrap();
        unsafe { libc::close(fd) };
        assert_eq!(mode(&d.join("svc/a/b")), 0o710);

        std::os::unix::fs::symlink(d.join("target"), d.join("svc/l")).unwrap();
        assert!(bind(&d.join("svc/l/b/s")).is_err());
        assert!(!d.join("target/b").exists());
        assert_eq!(mode(&d.join("target")), 0o700);
        fs::remove_dir_all(&d).unwrap();
    }
}
