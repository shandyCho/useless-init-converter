# Build with ./build-rpm.sh, which makes the source tarball (Cargo.toml
# Cargo.lock sysusers.conf src vendor .cargo under uinitconverter-journal-relay-VERSION/, with .cargo/config.toml
# pointing [source.crates-io] at vendor/) and defines build_release from the
# build time and git commit, so each rebuild is an upgrade for dnf. Plain
# rpmbuild on such a tarball gives release 1.
Name:           uinitconverter-journal-relay
Version:        0.4.0
Release:        %{?build_release}%{!?build_release:1}%{?dist}
Summary:        journald's client sockets, forwarded to syslog
# Not chosen. The crates in the binary have theirs in THIRD-PARTY-LICENSES.
License:        TBD
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
Recommends:     rsyslog

%description
Listens on journald's native and stdout stream sockets in
/run/systemd/journal and forwards what arrives to syslog (/dev/log), for
systems that run without systemd-journald. Some programs, such as
dbus-broker-launch, refuse to start when those sockets are missing.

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
install -Dm0755 target/release/initconvert-journal-relay %{buildroot}%{_libexecdir}/uinitconverter/initconvert-journal-relay
install -Dm0644 sysusers.conf %{buildroot}%{_prefix}/lib/sysusers.d/uinitconverter-journal-relay.conf

%files
%license THIRD-PARTY-LICENSES
%dir %{_libexecdir}/uinitconverter
%{_libexecdir}/uinitconverter/initconvert-journal-relay
%{_prefix}/lib/sysusers.d/uinitconverter-journal-relay.conf

%changelog
* Thu Dec 31 2026 uinitconverter developers - 0.4.0-1
- Takes its sockets from who starts it (LISTEN_FDS), so that they can outlive it
- Ends when one of its threads fails, instead of leaving a socket unread
- Cuts a sender's name to 128 characters: with a very long one the message was
  lost, and counted as lost for want of room; a name of blanks only is replaced

* Wed Dec 30 2026 uinitconverter developers - 0.3.2-1
- Asks for the senders' credentials before the socket is bound.

* Tue Dec 29 2026 uinitconverter developers - 0.3.1-1
- The licenses of the Rust crates in the program are included

* Tue Dec 29 2026 uinitconverter developers - 0.3.0-1
- Runs as the user uinitconverter-relay once its sockets are bound (--user)

* Mon Dec 28 2026 uinitconverter developers - 0.2.2-1
- Refuses file descriptors on its native socket (Linux 6.16 and newer)
- Limits the streams and messages of each user but root, and logs how many
  messages were left out or lost

* Fri Dec 25 2026 uinitconverter developers - 0.2.1-1
- Raises its own open file limit and waits when it is reached
- rustix 1.1.7

* Mon Nov 09 2026 uinitconverter developers - 0.2.0-1
- The command is now initconvert-journal-relay (the package keeps its name)

* Wed Oct 21 2026 uinitconverter developers - 0.1.0-1
- Split out of uinitconverter
