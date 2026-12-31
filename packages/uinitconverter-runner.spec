# One of the uinitconverter RPMs built from the core workspace (see packages/README-us.md).
# All of them build from the same tarball, which packages/build-rpms.sh makes:
#   Cargo.toml Cargo.lock crates dist vendor .cargo  under uinitconverter-VERSION/
# with .cargo/config.toml pointing [source.crates-io] at vendor/.
Name:           uinitconverter-runner
# Version comes from Cargo.toml and release from the build time and git
# commit (build-rpms.sh defines them); build with that script, not with
# rpmbuild directly.
Version:        %{uinitconverter_version}
Release:        %{uinitconverter_release}%{?dist}
Summary:        Runs services with systemd's execution semantics under s6
# Not chosen. The crates in the binary have theirs in THIRD-PARTY-LICENSES.
License:        TBD
Source0:        uinitconverter-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
Requires:       s6
Requires:       shadow-utils
# OnFailure= and OnSuccess= units are started through initconvertd.
Recommends:     uinitconverterd = %{version}-%{release}
# s6-tcpserverd for Accept=yes TCP sockets; without it they are not generated.
Recommends:     s6-networking

%description
Started by the s6 run and finish scripts initconvert-gen writes, and by
initconvertd: sets up the sandbox, credentials, cgroup, seccomp filter, sockets
and environment a unit asks for, then executes its commands.

%prep
%autosetup -n uinitconverter-%{version}

%build
# --version prints the package's version-release.
export UINITCONVERTER_BUILD=%{version}-%{release}
%if %{defined uinitconverter_target}
# build-rpms.sh --shared-target (test builds only): every package builds
# from one copy of the source at a fixed path into one target directory, so
# cargo reuses what an earlier package or build compiled (it rebuilds a
# crate whose source path changed). %%install reads target/ as usual.
rm -rf %{uinitconverter_target}/src
cp -a . %{uinitconverter_target}/src
ln -sfn %{uinitconverter_target}/target target
export CARGO_TARGET_DIR=%{uinitconverter_target}/target
cd %{uinitconverter_target}/src
%endif
cargo build --release --offline -p uinitconverter-runner

%check
# The tests' files: in a directory of their own, as other users can make names
# in /tmp first. Its path is short, for the sockets in it.
export TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT
export UINITCONVERTER_BUILD=%{version}-%{release}
# The library crates it is built from too: they are not packaged.
cargo test --release --offline -p uinitconverter-runner -p uinitconverter-base -p uinitconverter-client -p uinitconverter-exec -p uinitconverter-install -p uinitconverter-version

%install
install -Dm0755 target/release/initconvert-runner %{buildroot}%{_libexecdir}/uinitconverter/initconvert-runner

%files
%license THIRD-PARTY-LICENSES
%dir %{_libexecdir}/uinitconverter
%{_libexecdir}/uinitconverter/initconvert-runner

%changelog
* Fri Jan 01 2027 uinitconverter developers
- 0.7.0, see CHANGELOG-us.md

* Wed Dec 30 2026 uinitconverter developers
- 0.6.3, see CHANGELOG-us.md

* Wed Dec 30 2026 uinitconverter developers
- 0.6.2, see CHANGELOG-us.md

* Tue Dec 29 2026 uinitconverter developers
- 0.6.1, see CHANGELOG-us.md

* Tue Dec 29 2026 uinitconverter developers
- 0.6.0, see CHANGELOG-us.md

* Mon Dec 28 2026 uinitconverter developers
- 0.5.3, see CHANGELOG-us.md

* Sat Dec 26 2026 uinitconverter developers
- 0.5.2, see CHANGELOG-us.md

* Fri Dec 25 2026 uinitconverter developers
- 0.5.1, see CHANGELOG-us.md

* Fri Nov 13 2026 uinitconverter developers
- 0.5.0, see CHANGELOG-us.md

* Wed Nov 11 2026 uinitconverter developers
- 0.4.0, see CHANGELOG-us.md

* Mon Nov 09 2026 uinitconverter developers
- 0.3.0, see CHANGELOG-us.md

* Mon Nov 02 2026 uinitconverter developers
- 0.2.2, see CHANGELOG-us.md

* Mon Nov 02 2026 uinitconverter developers
- 0.2.1, see CHANGELOG-us.md

* Sun Nov 01 2026 uinitconverter developers
- 0.2.0, see CHANGELOG-us.md

* Wed Oct 21 2026 uinitconverter developers
- Split out of the uinitconverter package
