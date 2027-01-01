//! Socket units: bind the listening sockets and hand them over with
//! LISTEN_FDS / LISTEN_FDNAMES (sd_listen_fds protocol, Accept=no).

use std::ffi::CString;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

use uinitconverter_base::owndir;

use crate::loader::{Unit, DEFAULT_TIMEOUT_USEC};
use crate::util::{self, errno};

pub struct BoundSocket {
    pub fd: i32,
    pub name: String,
    /// Filesystem path to remove on stop (RemoveOnStop=).
    pub path: Option<String>,
}

/// The settings that name sockets, in the order bind_all() binds them.
const LISTEN_KEYS: [(&str, i32); 3] = [
    ("ListenStream", libc::SOCK_STREAM),
    ("ListenDatagram", libc::SOCK_DGRAM),
    ("ListenSequentialPacket", libc::SOCK_SEQPACKET),
];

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

fn get_opt(fd: i32, opt: i32) -> io::Result<i32> {
    let mut val = 0i32;
    let mut len = std::mem::size_of::<i32>() as u32;
    let p = &mut val as *mut i32 as *mut libc::c_void;
    if unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, opt, p, &mut len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(val)
}

fn is_path(spec: &str) -> bool {
    spec.starts_with('/') || spec.starts_with('@')
}

/// The name a unit's descriptors get in LISTEN_FDNAMES.
fn fd_name(sock: &Unit) -> String {
    sock.get("Socket", "FileDescriptorName")
        .unwrap_or_else(|| sock.id.clone())
}

/// BindToDevice=: the interface the unit's network sockets are limited to.
/// None: every interface (unset, empty or "*", as systemd), or the unit has
/// no network socket. A name no interface can have is an error: systemd
/// ignores it, and the socket then listens on every interface.
fn bind_device(sock: &Unit) -> Result<Option<String>, String> {
    let Some(dev) = sock.get("Socket", "BindToDevice").filter(|d| d != "*") else {
        return Ok(None);
    };
    if !LISTEN_KEYS
        .iter()
        .flat_map(|(k, _)| sock.get_all("Socket", k))
        .any(|spec| !is_path(&spec))
    {
        return Ok(None);
    }
    // The kernel takes "" for every interface and cuts a longer name short.
    if dev.is_empty()
        || dev.len() >= libc::IFNAMSIZ
        || dev.contains(|c: char| c == '/' || c == ':' || c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "{}: BindToDevice={dev:?} is not an interface name",
            sock.id
        ));
    }
    Ok(Some(dev))
}

/// SO_BINDTODEVICE; the kernel wants no capability for a socket's first.
fn bind_to_device(fd: i32, dev: &str) -> io::Result<()> {
    let p = dev.as_ptr() as *const libc::c_void;
    let len = dev.len() as u32;
    if unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_BINDTODEVICE, p, len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The index of interface `dev`, found with SO_BINDTODEVICE on a socket of
/// its own: if_nametoindex() has the kernel run modprobe for a missing one.
fn device_index(dev: &str) -> io::Result<i32> {
    let s = std::os::unix::net::UnixDatagram::unbound()?;
    bind_to_device(s.as_raw_fd(), dev)?;
    get_opt(s.as_raw_fd(), libc::SO_BINDTOIFINDEX)
}

/// How long a start waits for BindToDevice='s interface: systemd's
/// DefaultDeviceTimeoutSec=, within the start timeout of `unit`.
pub fn device_deadline(unit: &Unit) -> Instant {
    Instant::now() + Duration::from_micros(unit.start_timeout_usec().min(DEFAULT_TIMEOUT_USEC))
}

/// Wait for the interfaces the units are limited to, as systemd's sockets
/// wait for the device unit: a VPN's appears during the boot.
pub fn wait_for_devices(socks: &[Unit], deadline: Instant) -> Result<(), String> {
    for sock in socks {
        let Some(dev) = bind_device(sock)? else {
            continue;
        };
        let mut told = false;
        while let Err(e) = device_index(&dev) {
            if e.raw_os_error() != Some(libc::ENODEV) || Instant::now() >= deadline {
                return Err(format!("{}: BindToDevice={dev}: {e}", sock.id));
            }
            if !told {
                eprintln!("uinitconverter: {}: waiting for interface {dev}", sock.id);
                told = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

/// Whether every IP socket the fd store holds for `socks` is one they
/// describe now: name, type, address and the interface of BindToDevice=. A
/// held one may be from before the setting was there, or from before its
/// port moved to a unit with the setting, or on an interface that was
/// removed and made anew since. Only looked at when a unit has the setting.
pub fn held_on_devices(socks: &[Unit], held: &[(String, OwnedFd)]) -> bool {
    if socks.iter().all(|s| matches!(bind_device(s), Ok(None))) {
        return true;
    }
    // In bind_all()'s order, which is the store's too.
    let mut listeners = Vec::new();
    for sock in socks {
        // Index 0: no limit; -1: an interface no held socket can be on.
        let on = match bind_device(sock) {
            Ok(None) => 0,
            Ok(Some(dev)) => device_index(&dev).unwrap_or(-1),
            Err(_) => -1,
        };
        for (key, ty) in LISTEN_KEYS {
            for spec in sock.get_all("Socket", key) {
                if let (false, Ok(Some(addr))) = (is_path(&spec), inet_addr(&spec)) {
                    listeners.push((fd_name(sock), ty, on, addr));
                }
            }
        }
    }
    held.iter().all(|(name, fd)| {
        let raw = fd.as_raw_fd();
        match get_opt(raw, libc::SO_DOMAIN) {
            Ok(libc::AF_UNIX) => return true,
            // A FIFO or a device.
            Err(e) if e.raw_os_error() == Some(libc::ENOTSOCK) => return true,
            _ => {}
        }
        let socket = || -> io::Result<_> {
            // std reads the address of any IP socket this way.
            let addr = std::net::UdpSocket::from(fd.try_clone()?).local_addr()?;
            let on = get_opt(raw, libc::SO_BINDTOIFINDEX)?;
            Ok((get_opt(raw, libc::SO_TYPE)?, on, addr))
        };
        let Ok((ty, on, addr)) = socket() else {
            return false;
        };
        let own = listeners.iter().position(|(n, t, o, a)| {
            // For port 0 the kernel chose one.
            let port = a.port() == addr.port() || a.port() == 0;
            (n, *t, *o, a.ip()) == (name, ty, on, addr.ip()) && port
        });
        // Each listener once: two of a name can share an address.
        own.map(|i| listeners.remove(i)).is_some()
    })
}

/// A path in a directory held open: whoever may rename that directory (the
/// one above it can be the service's user's: /var/lib/sss/pipes) leads
/// nothing done here elsewhere.
struct Held {
    _dir: OwnedFd,
    /// The path by way of the descriptor.
    at: String,
}

impl Held {
    /// A symlink above `path` is followed as owndir::open_file() does.
    fn open(path: &str) -> io::Result<Held> {
        let p = Path::new(path);
        let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let dir = owndir::open_file(dir, libc::O_PATH | libc::O_DIRECTORY)?;
        let at = format!("/proc/self/fd/{}/{}", dir.as_raw_fd(), name.display());
        Ok(Held { _dir: dir, at })
    }

    /// Remove the socket or FIFO there; anything else stays.
    fn remove(&self) {
        let ours = |t: fs::FileType| t.is_socket() || t.is_fifo();
        if fs::symlink_metadata(&self.at).is_ok_and(|m| ours(m.file_type())) {
            let _ = fs::remove_file(&self.at);
        }
    }

    /// Whether `file` is what is there.
    fn is(&self, file: &fs::File) -> bool {
        let id = |m: io::Result<fs::Metadata>| m.ok().map(|m| (m.dev(), m.ino()));
        let file = id(file.metadata());
        file.is_some() && file == id(fs::symlink_metadata(&self.at))
    }
}

/// The file (O_PATH) that the socket `fd` was bound to. Only told to a
/// process with CAP_NET_ADMIN.
fn bound_file(fd: i32) -> Option<fs::File> {
    // linux/un.h; the libc crate hasn't got it.
    const SIOCUNIXFILE: libc::Ioctl = 0x89e0;
    let file = unsafe { libc::ioctl(fd, SIOCUNIXFILE) };
    (file >= 0).then(|| unsafe { fs::File::from_raw_fd(file) })
}

/// Remove `file`, a socket just made, wherever that is.
fn remove_bound(file: &fs::File) {
    let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let held = path.map(|p| Held::open(&p.to_string_lossy()));
    if let Ok(Ok(held)) = held {
        if held.is(file) {
            held.remove();
        }
    }
}

pub fn bind_unix(path: &str, ty: i32, unit: &Unit) -> Result<i32, String> {
    let held = (!path.starts_with('@')).then(|| make_place(path, unit));
    bind_at(path, held.transpose()?.as_ref(), ty, unit)
}

/// Make the directory `dir`, with the policy's label. The label (and what the
/// caller sets) goes on the open directory, not on its path: the one above it
/// may belong to the service's user, who could put a symlink there.
fn make_parent(dir: &Path) -> Result<OwnedFd, String> {
    let (fd, _) = owndir::make(Path::new("/"), dir)?;
    crate::selinux::restorecon_dir(fd.as_fd(), &dir.display().to_string());
    Ok(fd)
}

/// Make the directory of the socket `path` if it is missing, and remove a
/// stale socket from a previous run.
fn make_place(path: &str, unit: &Unit) -> Result<Held, String> {
    if let Some(parent) = Path::new(path).parent().filter(|p| !p.exists()) {
        let mode = unit
            .get("Socket", "DirectoryMode")
            .and_then(|m| u32::from_str_radix(&m, 8).ok())
            .unwrap_or(0o755);
        let dir = make_parent(parent)?;
        let _ = fs::File::from(dir).set_permissions(fs::Permissions::from_mode(mode));
    }
    let held = Held::open(path).map_err(|e| format!("bind {path}: {e}"))?;
    held.remove();
    Ok(held)
}

/// `held`: None for an abstract socket.
fn bind_at(path: &str, held: Option<&Held>, ty: i32, unit: &Unit) -> Result<i32, String> {
    let abstract_ns = held.is_none();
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
    // By the path itself: getsockname() shows the service what bind() was given.
    if unsafe { libc::bind(fd, &addr as *const _ as *const libc::sockaddr, len) } < 0 {
        return Err(format!("bind {path}: {}", errno()));
    }
    if let Some(held) = held {
        if let Some(file) = bound_file(fd).filter(|f| !held.is(f)) {
            remove_bound(&file);
            unsafe { libc::close(fd) };
            return Err(format!("bind {path}: its directory was replaced meanwhile"));
        }
        crate::selinux::label_as(&[(held.at.clone(), path.to_string())]);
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
        socket_access(&held.at, mode, uid, gid).map_err(|e| format!("{path}: {e}"))?;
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

/// The address a Listen*= without a path names. None: an IPv6 address the
/// kernel can't serve.
fn inet_addr(spec: &str) -> Result<Option<SocketAddr>, String> {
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

    let v4: Option<Ipv4Addr> = host.as_deref().and_then(|h| h.parse().ok());
    let ip = match (v4, host) {
        (Some(ip), _) => IpAddr::V4(ip),
        // As systemd's socket_address_parse(): a bare port is IPv4's any
        // address then; an IPv6 address is left out with a warning.
        (None, None) if !ipv6_supported() => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        (None, Some(_)) if !ipv6_supported() => return Ok(None),
        (None, None) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        (None, Some(h)) => IpAddr::V6(h.parse().map_err(|_| format!("bad address {spec}"))?),
    };
    Ok(Some(SocketAddr::new(ip, port)))
}

/// None: an IPv6 address the kernel can't serve, skipped as systemd skips it.
fn bind_inet(spec: &str, ty: i32, unit: &Unit) -> Result<Option<i32>, String> {
    let Some(addr) = inet_addr(spec)? else {
        eprintln!(
            "uinitconverter: {}: {spec}: IPv6 is not available, ignoring",
            unit.id
        );
        return Ok(None);
    };
    let port = addr.port();
    let family = if addr.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    let device = bind_device(unit)?;
    let fd = unsafe { libc::socket(family, ty | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(format!("socket: {}", errno()));
    }
    if let Some(dev) = device {
        if let Err(e) = bind_to_device(fd, &dev) {
            unsafe { libc::close(fd) };
            return Err(format!("bind {spec}: BindToDevice={dev}: {e}"));
        }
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

    let r = match addr.ip() {
        IpAddr::V4(ip) => {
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
        }
        IpAddr::V6(ip) => {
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
    let name = fd_name(sock);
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

    for (key, ty) in LISTEN_KEYS {
        for spec in sock.get_all("Socket", key) {
            let fd = if is_path(&spec) {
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
        let held = Held::open(&spec).map_err(|e| format!("open fifo {spec}: {e}"))?;
        let c = CString::new(held.at.as_str()).map_err(|e| e.to_string())?;
        let mode = sock
            .get("Socket", "SocketMode")
            .and_then(|m| u32::from_str_radix(&m, 8).ok())
            .unwrap_or(0o666);
        if unsafe { libc::mkfifo(c.as_ptr(), mode) } == 0 {
            crate::selinux::label_as(&[(held.at.clone(), spec.clone())]);
        }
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
        let held = Held::open(&spec).map_err(|e| format!("open {spec}: {e}"))?;
        let c = CString::new(held.at.as_str()).map_err(|e| e.to_string())?;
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
            if let Err(e) = make_link(&target, &link) {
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

/// One of Symlinks=.
fn make_link(target: &str, link: &str) -> io::Result<()> {
    // Its directory too, as systemd's mkdir_parents_label (a user manager's
    // $XDG_RUNTIME_DIR/varlink/registry is not there yet).
    let missing = |d: &&Path| d.is_absolute() && !d.exists();
    if let Some(dir) = Path::new(link).parent().filter(missing) {
        make_parent(dir).map_err(io::Error::other)?;
    }
    let held = Held::open(link)?;
    // Left alone when already right, as systemd's symlink_idempotent:
    // init_t may create /run/varlink/registry links but not unlink them.
    if fs::read_link(&held.at).is_ok_and(|t| t.as_os_str() == target) {
        return Ok(());
    }
    let _ = fs::remove_file(&held.at);
    std::os::unix::fs::symlink(target, &held.at)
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
                match Held::open(&spec) {
                    Ok(held) => held.remove(),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => eprintln!("uinitconverter: {}: {spec} stays: {e}", sock.id),
                }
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

    /// A directory for a test, with "target" and, for others to write as a
    /// service's user's, "svc".
    fn others_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("uinitconverter-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("target")).unwrap();
        fs::create_dir_all(d.join("svc/a")).unwrap();
        fs::set_permissions(d.join("svc"), fs::Permissions::from_mode(0o777)).unwrap();
        d
    }

    fn listen(p: &Path) -> std::os::unix::net::UnixListener {
        std::os::unix::net::UnixListener::bind(p).unwrap()
    }

    /// Nothing is bound or removed through a symlink that others could have
    /// put above the socket; through our own it is.
    #[test]
    fn socket_paths_do_not_follow_others_symlinks() {
        use std::os::unix::fs::symlink;
        let d = others_dir("slink");
        symlink(d.join("target"), d.join("svc/l")).unwrap();
        symlink(d.join("target"), d.join("own")).unwrap();
        let _old = listen(&d.join("target/s"));
        let ino = || {
            fs::symlink_metadata(d.join("target/s"))
                .map(|m| m.ino())
                .ok()
        };
        let old = ino();
        let none = crate::test_unit("[Socket]\n");
        let bind = |p: &str| {
            let fd = bind_unix(&d.join(p).to_string_lossy(), libc::SOCK_STREAM, &none);
            fd.map(|fd| unsafe { libc::close(fd) })
        };
        let stop = |p: &str| {
            let p = d.join(p);
            let text = format!("[Socket]\nRemoveOnStop=yes\nListenStream={}\n", p.display());
            remove_paths(&crate::test_unit(&text));
        };
        let e = bind("svc/l/s").unwrap_err();
        assert!(e.contains("symlink"), "{e}");
        stop("svc/l/s");
        assert_eq!(ino(), old);
        bind("own/s").unwrap();
        assert!(ino().is_some() && ino() != old);
        stop("own/s");
        assert_eq!(ino(), None);
        // Only a socket or a FIFO is removed, and a missing one is no error.
        fs::write(d.join("target/s"), "").unwrap();
        stop("own/s");
        assert!(bind("own/s").is_err() && ino().is_some());
        stop("own/none/s");
        fs::remove_dir_all(&d).unwrap();
    }

    /// The notify socket's way, and the name the service sees.
    #[test]
    fn bind_unix_keeps_the_name_it_was_given() {
        let d = others_dir("sname");
        let dir = fs::File::open(d.join("target")).unwrap();
        let none = crate::test_unit("[Socket]\n");
        let (by_fd, by_path) = (
            format!("/proc/self/fd/{}/s", dir.as_raw_fd()),
            d.join("target/p").display().to_string(),
        );
        for path in [by_fd, by_path] {
            let fd = bind_unix(&path, libc::SOCK_DGRAM, &none).unwrap();
            let s = unsafe { std::os::unix::net::UnixDatagram::from_raw_fd(fd) };
            let name = s.local_addr().unwrap();
            assert_eq!(name.as_pathname(), Some(Path::new(&path)));
        }
        assert!(d.join("target/s").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    /// The directory is swapped for a symlink between the steps: what the
    /// symlink leads to keeps its socket, with its mode.
    #[test]
    fn a_swapped_directory_leads_nothing_elsewhere() {
        let d = others_dir("swap");
        let path = d.join("svc/a/s").display().to_string();
        let unit = crate::test_unit("[Socket]\nSocketMode=0600\n");
        let _other = listen(&d.join("target/s"));
        let mode = |p: &str| fs::metadata(d.join(p)).unwrap().permissions().mode() & 0o777;
        let before = mode("target/s");
        let swap = || {
            fs::rename(d.join("svc/a"), d.join("svc/b")).unwrap();
            std::os::unix::fs::symlink(d.join("target"), d.join("svc/a")).unwrap();
        };

        // After the bind: removal, mode.
        let fd = bind_unix(&path, libc::SOCK_STREAM, &unit).unwrap();
        let held = Held::open(&path).unwrap();
        swap();
        socket_access(&held.at, 0o640, None, None).unwrap();
        assert_eq!((mode("svc/b/s"), mode("target/s")), (0o640, before));
        held.remove();
        assert!(!d.join("svc/b/s").exists() && d.join("target/s").exists());
        unsafe { libc::close(fd) };

        // Before it: nothing is where it should be.
        fs::remove_file(d.join("svc/a")).unwrap();
        fs::create_dir(d.join("svc/a")).unwrap();
        fs::remove_dir(d.join("svc/b")).unwrap();
        let held = make_place(&path, &unit).unwrap();
        swap();
        fs::remove_file(d.join("target/s")).unwrap();
        assert!(bind_at(&path, Some(&held), libc::SOCK_STREAM, &unit).is_err());
        // Gone again, where the process may find out where it is.
        if d.join("target/s").exists() {
            assert_ne!(mode("target/s"), 0o600);
            fs::remove_file(d.join("target/s")).unwrap();
        }

        // A FIFO, a device or file, and Symlinks= behind that symlink.
        fs::write(d.join("target/f"), "").unwrap();
        for key in ["ListenFIFO", "ListenSpecial"] {
            for name in ["s", "f"] {
                let text = format!("[Socket]\n{key}={}/svc/a/{name}\n", d.display());
                assert!(bind_all(&crate::test_unit(&text)).is_err(), "{text}");
            }
        }
        let link = |p: &str| make_link("to", &d.join(p).to_string_lossy());
        assert!(link("svc/a/f").is_err() && link("svc/a/new/l").is_err());
        assert_eq!(fs::read(d.join("target/f")).unwrap(), b"");
        assert_eq!(fs::read_dir(d.join("target")).unwrap().count(), 1);
        // Where they belong.
        std::os::unix::fs::symlink("old", d.join("svc/b/old")).unwrap();
        for p in ["target/f", "svc/b/new/l", "svc/b/old"] {
            link(p).unwrap();
            assert_eq!(fs::read_link(d.join(p)).unwrap(), Path::new("to"));
            // Already right: not made again (init_t may not unlink it).
            let inode = || fs::symlink_metadata(d.join(p)).unwrap().ino();
            let before = inode();
            link(p).unwrap();
            assert_eq!(inode(), before);
        }
        assert_eq!(fs::read_dir(d.join("svc/b/new")).unwrap().count(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Only the file itself is removed, not one that has the name the kernel
    /// gives for it.
    #[test]
    fn a_stray_socket_is_removed_and_no_other() {
        let d = others_dir("stray");
        let open = |n: &str| {
            let mut o = fs::OpenOptions::new();
            o.read(true).custom_flags(libc::O_PATH);
            o.open(d.join(n)).unwrap()
        };
        let _socket = listen(&d.join("s"));
        remove_bound(&open("s"));
        assert!(!d.join("s").exists());
        let _socket = listen(&d.join("s"));
        let file = open("s");
        fs::remove_file(d.join("s")).unwrap();
        let _other = listen(&d.join("s (deleted)"));
        remove_bound(&file);
        assert!(d.join("s (deleted)").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    /// As above, but the directory's owner has put a socket of their own
    /// there. For a process with CAP_NET_ADMIN: run by the test below.
    #[test]
    #[ignore]
    fn another_socket_in_its_place_as_admin() {
        let d = others_dir("other");
        let path = d.join("svc/a/s").display().to_string();
        let unit = crate::test_unit("[Socket]\nSocketMode=0600\n");
        let held = make_place(&path, &unit).unwrap();
        let _theirs = listen(&d.join("svc/a/s"));
        fs::rename(d.join("svc/a"), d.join("svc/b")).unwrap();
        std::os::unix::fs::symlink(d.join("target"), d.join("svc/a")).unwrap();
        let e = bind_at(&path, Some(&held), libc::SOCK_STREAM, &unit).unwrap_err();
        assert!(e.contains("replaced"), "{e}");
        let theirs = fs::metadata(d.join("svc/b/s")).unwrap();
        assert_ne!(theirs.permissions().mode() & 0o777, 0o600);
        // The one bound behind the symlink is gone again.
        assert!(!d.join("target/s").exists());
        assert!(bind_unix(
            &d.join("svc/b/s").to_string_lossy(),
            libc::SOCK_STREAM,
            &unit
        )
        .is_ok());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn another_socket_in_its_place_is_noticed() {
        let run = |args: &[&str]| {
            let mut c = std::process::Command::new("unshare");
            c.args(["--map-root-user", "--net"]).args(args).output()
        };
        if !run(&["true"]).is_ok_and(|o| o.status.success()) {
            eprintln!("skipped: no user namespaces here");
            return;
        }
        let me = std::env::current_exe().unwrap();
        let test = "socket::tests::another_socket_in_its_place_as_admin";
        let o = run(&[&me.to_string_lossy(), "--ignored", "--exact", test]).unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success() && out.contains("1 passed"), "{out}");
    }

    fn unit(id: &str, text: &str) -> Unit {
        let mut file = crate::unit::UnitFile::default();
        file.parse_str(text);
        Unit {
            id: id.into(),
            names: vec![id.into()],
            fragment: None,
            dropins: Vec::new(),
            load_state: crate::loader::LoadState::Loaded,
            load_error: None,
            file,
        }
    }

    /// Binds the unit's sockets as the runner would hold them.
    fn held(sock: &Unit) -> Result<Vec<(String, OwnedFd)>, String> {
        let own = |b: BoundSocket| (b.name, unsafe { OwnedFd::from_raw_fd(b.fd) });
        bind_all(sock).map(|v| v.into_iter().map(own).collect())
    }

    /// The interface index each of the unit's sockets is limited to, 0: none.
    fn limited_to(sock: &Unit) -> Vec<i32> {
        let index = |(_, fd): &(_, OwnedFd)| get_opt(fd.as_raw_fd(), libc::SO_BINDTOIFINDEX);
        let held = held(sock).unwrap();
        held.iter().map(|h| index(h).unwrap()).collect()
    }

    // No interface has this name.
    const NONE: &str = "uinitconv-none";

    #[test]
    fn bind_to_device_limits_network_sockets() {
        let lo = device_index("lo").unwrap();
        let sock = |set: &str| {
            let v6 = if ipv6_supported() {
                "ListenStream=[::1]:0\nListenDatagram=[::1]:0\n"
            } else {
                ""
            };
            let text = format!(
                "[Socket]\nListenStream=127.0.0.1:0\nListenDatagram=127.0.0.1:0\n{v6}{set}"
            );
            unit("t@lo.socket", &text)
        };
        for set in ["lo", "%i", "\nBindToDevice=lo", "*\nBindToDevice=lo"] {
            let l = limited_to(&sock(&format!("BindToDevice={set}\n")));
            assert!(l.len() >= 2 && l.iter().all(|i| *i == lo), "{set}: {l:?}");
        }
        for set in ["", "BindToDevice=*\n", "BindToDevice=lo\nBindToDevice=\n"] {
            let l = limited_to(&sock(set));
            assert!(l.iter().all(|i| *i == 0), "{set}: {l:?}");
        }
        // A unix socket next to it is bound as before.
        let name = format!("@uinitconverter-dev-{}", std::process::id());
        let mixed = sock(&format!("ListenSequentialPacket={name}\nBindToDevice=lo\n"));
        assert_eq!(limited_to(&mixed).last(), Some(&0));
    }

    #[test]
    fn bind_to_device_refuses_what_it_cannot_limit() {
        let sock = |listen: &str, dev: &str| {
            let text = format!("[Socket]\nListenStream={listen}\nBindToDevice={dev}\n");
            unit("t.socket", &text)
        };
        let now = Instant::now();
        // "%i" is empty here, which the kernel takes for every interface.
        for dev in [NONE, "lo lo", "lo:1", "%i", "lo/../lo", "lo45678901234567"] {
            let s = sock("127.0.0.1:0", dev);
            assert!(held(&s).is_err(), "{dev}");
            assert!(wait_for_devices(&[s], now).is_err(), "{dev}");
        }
        // Only a unix socket: nothing to limit, nothing to wait for.
        let name = format!("@uinitconverter-nodev-{}", std::process::id());
        let s = sock(&name, NONE);
        assert_eq!(limited_to(&s), [0]);
        assert!(wait_for_devices(&[s, sock("127.0.0.1:0", "lo")], now).is_ok());
    }

    #[test]
    fn listen_addresses() {
        let any: IpAddr = if ipv6_supported() {
            Ipv6Addr::UNSPECIFIED.into()
        } else {
            Ipv4Addr::UNSPECIFIED.into()
        };
        assert_eq!(inet_addr("80"), Ok(Some(SocketAddr::new(any, 80))));
        let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, 80));
        assert_eq!(inet_addr("127.0.0.1:80"), Ok(Some(v4)));
        let v6 = ipv6_supported().then(|| SocketAddr::from((Ipv6Addr::LOCALHOST, 80)));
        assert_eq!(inet_addr("[::1]:80"), Ok(v6));
        for bad in ["", "wg0", "127.0.0.1", "[::1]", "127.0.0.1:65536"] {
            assert!(inet_addr(bad).is_err(), "{bad}");
        }
    }

    /// A socket unit whose descriptors are named "web".
    fn web(listen: &str, set: &str) -> Unit {
        let text = format!("[Socket]\nFileDescriptorName=web\n{listen}\n{set}\n");
        unit("web.socket", &text)
    }

    fn held_by(socks: &[Unit]) -> Vec<(String, OwnedFd)> {
        socks.iter().flat_map(|s| held(s).unwrap()).collect()
    }

    const LO: &str = "BindToDevice=lo";

    #[test]
    fn held_sockets_follow_bind_to_device() {
        let mut any = "ListenStream=127.0.0.1:0\nListenDatagram=127.0.0.1:0\n".to_string();
        if ipv6_supported() {
            any += "ListenStream=[::1]:0\n";
        }
        let gone = format!("BindToDevice={NONE}");
        let (open, lo, gone) = (web(&any, ""), web(&any, LO), web(&any, &gone));
        // Another name each time: a test that forks meanwhile keeps the last
        // round's socket open for a moment.
        let unix = |n: u32| {
            let name = format!("@uinitconverter-held-{}-{n}", std::process::id());
            web(&format!("ListenStream={name}"), LO)
        };
        // Just bound, in any mix of units with one name: kept.
        for socks in [
            vec![lo.clone()],
            vec![open.clone(), lo.clone(), unix(1)],
            vec![unix(2), lo.clone(), open.clone()],
            vec![lo.clone(), lo.clone()],
        ] {
            assert!(held_on_devices(&socks, &held_by(&socks)));
        }
        // Bound before a unit had the setting, or for another interface.
        let (from_open, from_lo) = (held_by(&[open.clone()]), held_by(&[lo.clone()]));
        assert!(!held_on_devices(&[lo.clone()], &from_open));
        assert!(!held_on_devices(&[gone.clone()], &from_lo));
        let two = held_by(&[open.clone(), open.clone()]);
        assert!(!held_on_devices(&[open.clone(), lo.clone()], &two));
        assert!(!held_on_devices(&[lo.clone(), open.clone()], &two));
        // The other units' sockets stay when one's interface is not there.
        assert!(held_on_devices(&[open.clone(), gone], &from_open));
        // Another name is another socket.
        let other = unit("b.socket", &format!("[Socket]\n{any}{LO}\n"));
        assert!(!held_on_devices(&[other], &from_lo));
        // Without the setting nothing is looked at; nothing held is fine.
        assert!(held_on_devices(&[open.clone()], &two));
        assert!(held_on_devices(&[lo], &[]));
    }

    /// Units of one name that trade their ports, or a port that moves to
    /// the unit with the setting.
    #[test]
    fn held_sockets_are_matched_by_address() {
        let port = |(_, fd): &(String, OwnedFd)| {
            let s = std::net::UdpSocket::from(fd.try_clone().unwrap());
            s.local_addr().unwrap().port()
        };
        let tcp = |p: u16| format!("ListenStream=127.0.0.1:{p}\n");
        let udp = |p: u16| format!("ListenDatagram=127.0.0.1:{p}\n");

        let from = held_by(&[web(&(tcp(0) + &tcp(0)), "")]);
        let (a, b) = (port(&from[0]), port(&from[1]));
        for (open, lo) in [(a, b), (b, a)] {
            let now = [web(&tcp(open), ""), web(&tcp(lo), LO)];
            assert!(!held_on_devices(&now, &from));
        }

        let from = held_by(&[web(&tcp(0), ""), web(&tcp(0), LO)]);
        let (a, b) = (port(&from[0]), port(&from[1]));
        let now = |open: String, lo: String| [web(&open, ""), web(&lo, LO)];
        assert!(held_on_devices(&now(tcp(a), tcp(b)), &from));
        assert!(!held_on_devices(&now(tcp(b), tcp(a)), &from));
        assert!(!held_on_devices(&now(udp(a), tcp(b)), &from));
        // Listeners that are not held yet don't cost the held ones.
        assert!(held_on_devices(&now(tcp(a), tcp(b) + &tcp(1)), &from));

        // Two UDP sockets may share an address; each needs a unit's.
        let open = held_by(&[web(&udp(0), "")]);
        let p = port(&open[0]);
        let mut from = open;
        from.extend(held_by(&[web(&udp(p), LO)]));
        assert!(held_on_devices(&now(udp(p), udp(p)), &from));
        assert!(!held_on_devices(
            &[web(&udp(p), LO), web(&udp(p), LO)],
            &from
        ));
        assert!(!held_on_devices(&[web(&udp(p), LO)], &from));
    }
}
