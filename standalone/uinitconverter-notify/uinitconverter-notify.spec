# Build with ./build-rpm.sh, which makes the source tarball (Cargo.toml
# Cargo.lock src vendor .cargo under uinitconverter-notify-VERSION/, with .cargo/config.toml
# pointing [source.crates-io] at vendor/) and defines build_release from the
# build time and git commit, so each rebuild is an upgrade for dnf. Plain
# rpmbuild on such a tarball gives release 1.
Name:           uinitconverter-notify
Version:        0.2.0
Release:        %{?build_release}%{!?build_release:1}%{?dist}
Summary:        systemd-notify replacement
# Choose a license before distributing.
License:        TBD
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust

%description
Sends one sd_notify message (READY=1, STATUS=, ...) to the socket in
$NOTIFY_SOCKET. Works under any service manager that sets it.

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
install -Dm0755 target/release/initconvert-notify %{buildroot}%{_libexecdir}/uinitconverter/initconvert-notify

%files
%dir %{_libexecdir}/uinitconverter
%{_libexecdir}/uinitconverter/initconvert-notify

%changelog
* Mon Nov 09 2026 uinitconverter developers - 0.2.0-1
- The command is now initconvert-notify (the package keeps its name)

* Wed Oct 21 2026 uinitconverter developers - 0.1.0-1
- Split out of uinitconverter
