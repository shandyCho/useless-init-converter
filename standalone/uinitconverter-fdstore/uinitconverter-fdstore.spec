# Build with ./build-rpm.sh, which makes the source tarball (Cargo.toml
# Cargo.lock sysusers.conf src vendor .cargo under uinitconverter-fdstore-VERSION/, with .cargo/config.toml
# pointing [source.crates-io] at vendor/) and defines build_release from the
# build time and git commit, so each rebuild is an upgrade for dnf. Plain
# rpmbuild on such a tarball gives release 1.
Name:           uinitconverter-fdstore
Version:        0.3.1
Release:        %{?build_release}%{!?build_release:1}%{?dist}
Summary:        Holds file descriptors for services across restarts
# Ours, and the crates in the binary (THIRD-PARTY-LICENSES).
License:        MIT AND (MIT OR Apache-2.0) AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT)
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust

%description
Keeps file descriptors that services hand over with FDSTORE=1, and the
listening sockets of socket-activated services, in a process of its own, so
they survive restarts of the service and of the service manager. Reads no
configuration or unit files; the client says how many fds a key may hold.

%prep
%autosetup

%build
cargo build --release --offline

%check
# The tests' files: in a directory of their own, as other users can make names
# in /tmp first. Its path is short, for the sockets in it.
export TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT
cargo test --release --offline

%install
install -Dm0755 target/release/initconvert-fdstore %{buildroot}%{_libexecdir}/uinitconverter/initconvert-fdstore
install -Dm0644 sysusers.conf %{buildroot}%{_prefix}/lib/sysusers.d/uinitconverter-fdstore.conf

%files
%license LICENSE THIRD-PARTY-LICENSES
%dir %{_libexecdir}/uinitconverter
%{_libexecdir}/uinitconverter/initconvert-fdstore
%{_prefix}/lib/sysusers.d/uinitconverter-fdstore.conf

%changelog
* Tue Dec 29 2026 uinitconverter developers - 0.3.1-1
- MIT license; the licenses of the Rust crates in the program are included

* Tue Dec 29 2026 uinitconverter developers - 0.3.0-1
- Runs as the user uinitconverter-fdstore once its socket is bound (--user)
- PUT needs <max>; the protocol is docs/fdstore-protocol.md

* Mon Dec 28 2026 uinitconverter developers - 0.2.2-1
- Answers each request by itself, so that one that waits holds up nobody
- Doesn't poll files, whose file system could keep it waiting

* Fri Dec 25 2026 uinitconverter developers - 0.2.1-1
- Raises its own open file limit
- rustix 1.1.7

* Mon Nov 09 2026 uinitconverter developers - 0.2.0-1
- The command is now initconvert-fdstore (the package keeps its name)

* Wed Oct 21 2026 uinitconverter developers - 0.1.0-1
- Split out of uinitconverter
