# Build with ./build-rpm.sh, which makes the source tarball (Cargo.toml
# Cargo.lock src vendor .cargo under uinitconverter-linkwatch-VERSION/, with .cargo/config.toml
# pointing [source.crates-io] at vendor/) and defines build_release from the
# build time and git commit, so each rebuild is an upgrade for dnf. Plain
# rpmbuild on such a tarball gives release 1.
Name:           uinitconverter-linkwatch
Version:        0.3.3
Release:        %{?build_release}%{!?build_release:1}%{?dist}
Summary:        Unblocks s6-rc-update waits that missed a supervisor's start
# Ours, and the crates in the binary (THIRD-PARTY-LICENSES).
License:        MIT AND (MIT OR Apache-2.0) AND (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT)
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust

%description
s6-rc-update (and s6-svlink) wait for each new supervisor's start event.
When s6-svscan starts a supervisor between their check and their
subscription, the event goes to nobody and the wait never ends, holding
s6-rc's lock. This watches /proc and sends the missed event to such a
wait once it has lasted 10 seconds, for directories whose supervisor runs.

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
install -Dm0755 target/release/initconvert-linkwatch %{buildroot}%{_libexecdir}/uinitconverter/initconvert-linkwatch

%files
%license LICENSE THIRD-PARTY-LICENSES
%dir %{_libexecdir}/uinitconverter
%{_libexecdir}/uinitconverter/initconvert-linkwatch

%changelog
* Tue Dec 29 2026 uinitconverter developers - 0.3.3-1
- MIT license; the licenses of the Rust crates in the program are included

* Mon Dec 28 2026 uinitconverter developers - 0.3.2-1
- Acts only on waits in its own namespaces, and opens the control and lock
  files it uses without following symlinks

* Fri Dec 25 2026 uinitconverter developers - 0.3.1-1
- Reads the name of each process twice instead of every 2 seconds: less CPU
  use at idle

* Thu Nov 12 2026 uinitconverter developers - 0.3.0-1
- Also unblocks a start whose s6-svc -u reached no supervisor (s6-svlisten
  waiting for a service nobody asked up): sends the s6-svc -u again

* Mon Nov 09 2026 uinitconverter developers - 0.2.0-1
- The command is now initconvert-linkwatch (the package keeps its name)

* Mon Oct 26 2026 uinitconverter developers - 0.1.0-1
- First version
