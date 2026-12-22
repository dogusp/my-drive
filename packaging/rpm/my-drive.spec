# SPDX-License-Identifier: GPL-3.0-or-later
#
# my-drive for Fedora and openSUSE. packaging/package.py sources renders this file (the version and
# the date) next to the two archives it names; packaging/README.md says how it is built.
#
# Three packages: my-drive-daemon (the service, no Qt), my-drive (the window) and my-drive-cli (the
# command line, no Qt); the last two need the first. A machine without a desktop takes the service
# and the command line.

# qmake6 is there when the package is built; without it (reading the spec elsewhere) the value is
# a harmless 0.
%global qt_version %(qmake6 -query QT_VERSION 2>/dev/null || echo 0)
%global qt_next %(echo %{qt_version} | awk -F. '{ print $1 "." $2 + 1 }')
%if 0%{?suse_version}
%global qt_gui libQt6Gui6
%global qt_qml qt6-declarative-imports
%global dbus_common dbus-1-common
%else
%global qt_gui qt6-qtbase-gui%{?_isa}
%global qt_qml qt6-qtdeclarative%{?_isa}
%global dbus_common dbus-common
%endif

# The window is linked with lld (cxx-qt), which cannot read GCC's LTO objects. Rust does its own
# LTO (Cargo.toml).
%global _lto_cflags %{nil}
%{!?build_rustflags:%global build_rustflags -Cdebuginfo=2 -Cstrip=none -Cforce-frame-pointers=yes}

%global app_id io.github.dogusp.MyDrive

Name:           my-drive
Version:        @NATIVE_VERSION@
Release:        %{?my_drive_release}%{!?my_drive_release:1}%{?dist}
Summary:        Cloud drive client for OneDrive
License:        GPL-3.0-or-later AND Apache-2.0 AND BSD-3-Clause AND ISC AND MIT AND MIT-0 AND OFL-1.1 AND Unicode-3.0 AND Zlib
%if 0%{?suse_version}
Group:          Productivity/Networking/File-Sharing
%endif
URL:            https://github.com/dogusp/my-drive
# Both are attached to the GitHub release of the version.
Source0:        %{url}/releases/download/v@VERSION@/%{name}-@VERSION@.tar.xz
# Every crate of Cargo.lock, for a build without a network: cargo vendor --locked.
Source1:        %{url}/releases/download/v@VERSION@/%{name}-@VERSION@-vendor.tar.xz

BuildRequires:  cargo >= 1.89
BuildRequires:  desktop-file-utils
BuildRequires:  gcc-c++
BuildRequires:  lld
BuildRequires:  pkgconfig
BuildRequires:  rust >= 1.89
BuildRequires:  systemd-rpm-macros
%if 0%{?suse_version}
BuildRequires:  AppStream
BuildRequires:  hicolor-icon-theme
BuildRequires:  libxcb-devel
BuildRequires:  qt6-base-devel >= 6.8
BuildRequires:  qt6-base-private-devel
BuildRequires:  qt6-declarative-devel
%else
BuildRequires:  appstream
# Lists the crates built in as Provides: bundled(crate(...)).
BuildRequires:  cargo-rpm-macros
BuildRequires:  libxcb-devel
BuildRequires:  qt6-qtbase-devel >= 6.8
BuildRequires:  qt6-qtbase-private-devel
BuildRequires:  qt6-qtdeclarative-devel
%endif
BuildRequires:  wayland-devel

Requires:       %{name}-daemon%{?_isa} = %{version}-%{release}
Requires:       hicolor-icon-theme
# The window uses Qt's QPA interface, stable only within one Qt minor version (ARCHITECTURE §9):
# at least the Qt it was built with, below the next minor.
Requires:       (%{qt_gui} >= %{qt_version} with %{qt_gui} < %{qt_next}~)
# The QML modules it loads at run time, which no library dependency shows.
Requires:       (%{qt_qml} >= %{qt_version} with %{qt_qml} < %{qt_next}~)

%description
my-drive is a free cloud drive client for Linux, the same on every distribution
and every desktop. It starts with OneDrive.

This is an early development version: it does not sync files yet.

This package holds the window.

%package daemon
Summary:        Background service of the my-drive cloud drive client
%if 0%{?suse_version}
Group:          Productivity/Networking/File-Sharing
%endif
Requires:       %{dbus_common}
Requires:       hicolor-icon-theme
# Sign-ins are kept in the Secret Service, whichever one the desktop brings.
%if 0%{?suse_version}
Recommends:     (gnome-keyring or kwalletd6 or keepassxc)
%else
Recommends:     (gnome-keyring or kf6-kwallet or keepassxc)
%endif
Recommends:     xdg-desktop-portal
Recommends:     xdg-utils
%{?systemd_requires}

%description daemon
The background service of my-drive, a cloud drive client: a systemd user
service that the session bus starts when it is needed. It needs no desktop.

%package cli
Summary:        Command line of the my-drive cloud drive client
%if 0%{?suse_version}
Group:          Productivity/Networking/File-Sharing
%endif
Requires:       %{name}-daemon%{?_isa} = %{version}-%{release}

%description cli
The command line of my-drive, a cloud drive client: shows the accounts and the
folders on their drives. It needs no desktop.

%prep
%autosetup -n %{name}-@VERSION@ -a 1

%build
export CFLAGS="%{build_cflags}" CXXFLAGS="%{build_cxxflags}" LDFLAGS="%{build_ldflags}"
export RUSTFLAGS="%{build_rustflags}"
export CARGO_BUILD_JOBS="%{_smp_build_ncpus}"
sh packaging/build-programs.sh
%if 0%{?fedora}
%cargo_vendor_manifest
%endif

%install
sh packaging/install.sh %{buildroot} %{_prefix}

%check
# The project's own tests run in its CI, on Debian and Fedora, for the same commit: they need a
# session bus, a keyring and the development-only crates. Here: what the package adds.
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop
appstreamcli validate --no-net %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml
%{buildroot}%{_bindir}/my-drived --version | grep -q -F -w -- '@VERSION@'
%{buildroot}%{_bindir}/my-drive-cli --version | grep -q -F -w -- '@VERSION@'

%post daemon
%systemd_user_post my-drived.service

%preun daemon
%systemd_user_preun my-drived.service

%postun daemon
%systemd_user_postun_with_restart my-drived.service

%files
%license LICENSE THIRD-PARTY-LICENSES
%if 0%{?fedora}
%license cargo-vendor.txt
%endif
%{_bindir}/my-drive
%{_datadir}/applications/%{app_id}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
%{_datadir}/metainfo/%{app_id}.metainfo.xml
%{_mandir}/man1/my-drive.1*

%files daemon
%license LICENSE THIRD-PARTY-LICENSES
%if 0%{?fedora}
%license cargo-vendor.txt
%endif
%doc CHANGELOG.md README.md
%{_bindir}/my-drived
%{_datadir}/dbus-1/services/%{app_id}.Daemon.service
%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-tray-*-symbolic.svg
%{_mandir}/man1/my-drived.1*
%{_userunitdir}/my-drived.service

%files cli
%license LICENSE THIRD-PARTY-LICENSES
%if 0%{?fedora}
%license cargo-vendor.txt
%endif
%{_bindir}/my-drive-cli
%{_mandir}/man1/my-drive-cli.1*

%changelog
* @RPM_DATE@ @MAINTAINER@ - @NATIVE_VERSION@-1
- See CHANGELOG.md.
