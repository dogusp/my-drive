# SPDX-License-Identifier: GPL-3.0-or-later
#
# A headless GNOME Shell (Wayland) to run the my-drive window and daemon in, driven by
# tools/desktop-tests/run.sh. Nothing of my-drive is in the image: the binaries are mounted
# read-only when the container runs, so one image serves every build.
#
# The Qt runtime is the distribution's, the same one the binaries were built against on a Fedora
# host of the same release. Mesa's software renderer draws everything; no GPU is needed.
ARG FEDORA_RELEASE=45
FROM registry.fedoraproject.org/fedora:${FEDORA_RELEASE}

# - gnome-shell, mutter: the compositor, run with --headless and a virtual monitor.
# - xdg-desktop-portal(-gnome, -gtk): the Settings portal the window reads light/dark and the
#   text scale from; dconf: where gsettings writes and the portal reads.
# - pipewire, wireplumber: Mutter's remote desktop (the keyboard) and screen cast need them.
# - qt6-qtbase-gui, qt6-qtdeclarative: the window's Qt (QtQuick, Templates, Layouts, Shapes,
#   Window, WorkerScript are all in qt6-qtdeclarative on Fedora); qt6-qtsvg for completeness of
#   a desktop install. qt6-qtwayland-adwaita-decoration: Qt's own Adwaita-style frame (Qt 6.8+)
#   for Qt programs on GNOME; the harness also runs without it (QT_WAYLAND_DECORATION=bradient).
# - mesa-*: software OpenGL (llvmpipe) for Mutter and for Qt Quick.
# - fonts: GNOME's own UI font and a fallback; the window bundles Inter.
# - python3-gobject, python3-pillow: the scenario driver (D-Bus calls, screenshots, pixel checks).
RUN dnf --assumeyes --setopt=install_weak_deps=False install \
        gnome-shell mutter gsettings-desktop-schemas dconf glib2 \
        xdg-desktop-portal xdg-desktop-portal-gnome xdg-desktop-portal-gtk \
        pipewire wireplumber \
        dbus-daemon dbus-tools \
        qt6-qtbase-gui qt6-qtdeclarative qt6-qtsvg qt6-qtwayland-adwaita-decoration \
        mesa-dri-drivers mesa-libEGL mesa-libgbm mesa-vulkan-drivers \
        adwaita-sans-fonts google-noto-sans-fonts \
        python3 python3-gobject python3-pillow \
        procps-ng util-linux psmisc \
    && dnf clean all

# The Qt the window runs with here. run.sh compares it with the host's, which the binaries were
# built against, and rebuilds the image when they differ (README: "The images").
RUN install -d /usr/share/my-drive-desktop-tests \
    && rpm -q --queryformat '%{VERSION}-%{RELEASE}\n' qt6-qtbase | sort -u \
        > /usr/share/my-drive-desktop-tests/qt6-qtbase.version

# The user the session runs as: nobody runs my-drive as root, and the daemon's checks of
# process ownership mean nothing as root.
RUN useradd --create-home --uid 1000 --user-group tester
