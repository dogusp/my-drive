# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fedora as it boots: systemd as PID 1, a user manager for the test user, and that user's session
# bus run by dbus-broker, which starts services through systemd (`SystemdService=`), as on every
# Fedora desktop. tools/desktop-tests/run.sh starts it with `podman run --systemd=always` and
# runs scripts/systemd_checks.py in it: the packaged user unit and D-Bus activation file, with
# the window offscreen. Nothing of my-drive is in the image: the binaries are mounted read-only.
ARG FEDORA_RELEASE=45
FROM registry.fedoraproject.org/fedora:${FEDORA_RELEASE}

# - systemd, systemd-pam, dbus-broker: the init system, the user manager (pam_systemd gives it
#   its runtime folder) and the session bus of a Fedora login.
# - qt6-qtbase-gui, qt6-qtdeclarative: the window's Qt, run offscreen; a font for its text.
# - gnome-keyring: a Secret Service the session bus starts on demand, so the checks see the
#   sandboxed daemon reach it (no keyring is made: nothing is stored).
# - python3: the checks.
RUN dnf --assumeyes --setopt=install_weak_deps=False install \
        systemd systemd-pam dbus-broker dbus-tools gnome-keyring \
        qt6-qtbase-gui qt6-qtdeclarative mesa-dri-drivers mesa-libEGL google-noto-sans-fonts \
        python3 procps-ng util-linux \
    && dnf clean all

# The Qt the window runs with here. run.sh compares it with the host's, which the binaries were
# built against, and rebuilds the image when they differ (README: "The images").
RUN install -d /usr/share/my-drive-desktop-tests \
    && rpm -q --queryformat '%{VERSION}-%{RELEASE}\n' qt6-qtbase | sort -u \
        > /usr/share/my-drive-desktop-tests/qt6-qtbase.version

# The user whose user manager runs the daemon.
RUN useradd --create-home --uid 1000 --user-group tester

STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
