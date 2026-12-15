# SPDX-License-Identifier: GPL-3.0-or-later
#
# An X11 session to run the my-drive window in, driven by tools/desktop-tests/run.sh: a virtual X
# server (Xvfb) and a small window manager that follows EWMH (Openbox), checked by
# scripts/x11_checks.py over the X protocol. Nothing of my-drive is in the image: the binaries
# are mounted read-only when the container runs, so one image serves every build.
#
# The Qt runtime is the distribution's, the same one the binaries were built against on a Fedora
# host of the same release. Mesa's software renderer draws everything; no GPU is needed.
ARG FEDORA_RELEASE=45
FROM registry.fedoraproject.org/fedora:${FEDORA_RELEASE}

# - xorg-x11-server-Xvfb: the X server, with no display of its own.
# - openbox: the window manager (EWMH: _NET_ACTIVE_WINDOW, _NET_WM_STATE, _NET_CLIENT_LIST,
#   _NET_MOVERESIZE_WINDOW), as a light X11 desktop runs one.
# - qt6-qtbase-gui, qt6-qtdeclarative, qt6-qtsvg: the window's Qt, with its xcb plugin.
# - mesa-*: software OpenGL (llvmpipe) for Qt Quick.
# - google-noto-sans-fonts: a system font; the window bundles Inter.
# - dbus-daemon, dbus-tools: the session bus the window claims its application id on.
# - python3-xlib: the checks read window properties and catch root-window messages with it.
RUN dnf --assumeyes --setopt=install_weak_deps=False install \
        xorg-x11-server-Xvfb openbox \
        dbus-daemon dbus-tools \
        qt6-qtbase-gui qt6-qtdeclarative qt6-qtsvg \
        mesa-dri-drivers mesa-libEGL mesa-libgbm \
        google-noto-sans-fonts \
        python3 python3-xlib \
        procps-ng util-linux psmisc \
    && dnf clean all

# The Qt the window runs with here. run.sh compares it with the host's, which the binaries were
# built against, and rebuilds the image when they differ (README: "The images").
RUN install -d /usr/share/my-drive-desktop-tests \
    && rpm -q --queryformat '%{VERSION}-%{RELEASE}\n' qt6-qtbase | sort -u \
        > /usr/share/my-drive-desktop-tests/qt6-qtbase.version

# The user the session runs as: nobody runs my-drive as root.
RUN useradd --create-home --uid 1000 --user-group tester
