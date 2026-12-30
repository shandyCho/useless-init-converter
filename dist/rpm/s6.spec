Name:           s6
# Version and release come from dist/skarnet.versions (build-skarnet-rpms.sh
# defines them); build with that script, not with rpmbuild directly.
Version:        %{skarnet_version}
Release:        %{skarnet_release}%{?dist}
Summary:        skarnet.org's small and secure supervision software suite
License:        ISC
URL:            https://skarnet.org/software/s6/
Source0:        https://skarnet.org/software/%{name}/%{name}-%{version}.tar.gz

BuildRequires:  gcc
BuildRequires:  make
BuildRequires:  skalibs-devel execline-devel

%description
s6 is a small suite of programs for UNIX, designed to allow process
supervision (a.k.a. service supervision), in the line of daemontools and runit,
as well as various operations on processes and daemons.

%package devel
Summary:        Development files for s6
Requires:       %{name}%{?_isa} = %{version}-%{release}

%description devel
Headers, shared library links and pkg-config files for s6.

%prep
%autosetup

%build
%set_build_flags
# skarnet_sysroot: build-skarnet-rpms.sh builds against the RPMs it just made,
# unpacked there, instead of what is installed.
./configure \
    --prefix=%{_prefix} \
    --bindir=%{_bindir} \
    --libexecdir=%{_libexecdir}/%{name} \
    --dynlibdir=%{_libdir} \
    --libdir=%{_libdir} \
    --includedir=%{_includedir} \
    --pkgconfdir=%{_libdir}/pkgconfig \
    --with-sysdeps=%{?skarnet_sysroot}%{_libdir}/skalibs/sysdeps \
    %{?skarnet_sysroot:--with-include=%{skarnet_sysroot}%{_includedir} --with-dynlib=%{skarnet_sysroot}%{_libdir} --with-lib=%{skarnet_sysroot}%{_libdir}} \
    --enable-shared \
    --disable-static \
    --disable-allstatic \
    --disable-rpath \
    --enable-pkgconfig
%make_build
# Again with skalibs in the program (not libc), for the two that run once per
# service: hundreds of them, and each has less memory of its own that way.
# After a skalibs update they need this package built again.
mkdir with-skalibs
cp -a configure Makefile package src tools with-skalibs/
cd with-skalibs
./configure \
    --prefix=%{_prefix} \
    --libexecdir=%{_libexecdir}/%{name} \
    --with-sysdeps=%{?skarnet_sysroot}%{_libdir}/skalibs/sysdeps \
    --with-lib=%{?skarnet_sysroot}%{_libdir} \
    %{?skarnet_sysroot:--with-include=%{skarnet_sysroot}%{_includedir} --with-dynlib=%{skarnet_sysroot}%{_libdir}} \
    --enable-allstatic \
    --disable-static-libc \
    --disable-shared
%make_build s6-supervise s6-log

%install
# Not %make_install: it sets INSTALL=/usr/bin/install, which lacks the -l
# (symlink) option of the bundled tools/install.sh.
%{__make} install DESTDIR=%{buildroot}
for p in s6-supervise s6-log; do
    if readelf -d with-skalibs/$p | grep libskarnet; then exit 1; fi
    install -m0755 with-skalibs/$p %{buildroot}%{_bindir}/$p
done

%files
%license COPYING
%doc AUTHORS NEWS README
%{_bindir}/*
%{_libdir}/lib*.so.*
%{_libexecdir}/%{name}/

%files devel
%{_includedir}/*/
%{_libdir}/lib*.so
%{_libdir}/pkgconfig/*.pc

%changelog
* Sun Oct 18 2026 uinitconverter - 2.15.1.0-1
- Initial package
