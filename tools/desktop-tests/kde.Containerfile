# SPDX-License-Identifier: GPL-3.0-or-later
#
# A KWin (Plasma's compositor) on a virtual output, to run the my-drive window and daemon in,
# driven by tools/desktop-tests/run.sh. Nothing of my-drive is in the image: the binaries are
# mounted read-only when the container runs, so one image serves every build.
#
# The Qt runtime is the distribution's, the same one the binaries were built against on a Fedora
# host of the same release. KWin needs a GPU render node (see run.sh); the window draws with
# whatever Mesa offers.
ARG FEDORA_RELEASE=45
FROM registry.fedoraproject.org/fedora:${FEDORA_RELEASE}

# - kwin: kwin_wayland, run with --virtual under kwin_wayland_wrapper (which holds the socket and
#   restarts KWin when it crashes, as in a Plasma session); plasma-breeze: its window frame and
#   the Breeze colour schemes; plasma-integration: the Qt platform theme every Qt program gets on
#   Plasma.
# - xdg-desktop-portal(-kde): the Settings portal the window reads light/dark and the text scale
#   from (Plasma's portal relays kdeglobals); kf6-kconfig: kwriteconfig6.
# - qt6-qtbase-gui, qt6-qtdeclarative: the window's Qt (QtQuick, Templates, Layouts, Shapes,
#   Window, WorkerScript are all in qt6-qtdeclarative on Fedora).
# - mesa-*: OpenGL for KWin (on the GPU, below) and for Qt Quick.
# - google-noto-sans-fonts: Plasma's UI font; the window bundles Inter.
# - python3-gobject, python3-pillow: the scenario driver (D-Bus calls, screenshots, pixel checks).
# - gcc, wayland-devel, plasma-wayland-protocols, wayland-protocols-devel: to build the two
#   helpers below, kwin-key (types the keys, fake-input) and kwin-launch (starts a program the way
#   Plasma's launchers do, with an xdg-activation token).
RUN dnf --assumeyes --setopt=install_weak_deps=False install \
        kwin plasma-breeze plasma-integration kf6-kconfig \
        xdg-desktop-portal xdg-desktop-portal-kde \
        dbus-daemon dbus-tools \
        qt6-qtbase-gui qt6-qtdeclarative qt6-qtsvg \
        mesa-dri-drivers mesa-libEGL mesa-libgbm mesa-vulkan-drivers \
        google-noto-sans-fonts \
        python3 python3-gobject python3-pillow \
        procps-ng util-linux psmisc \
        gcc pkgconf-pkg-config wayland-devel wayland-protocols-devel plasma-wayland-protocols \
    && dnf clean all

# KWin's virtual output composites with OpenGL ES only, on a GPU render node that run.sh passes
# in (KWin has no software path: without a node it quits). libglvnd-gles: libGLESv2 for it; the
# Mesa drivers are above.
RUN dnf --assumeyes --setopt=install_weak_deps=False install libglvnd-gles \
    && dnf clean all

COPY kwin-key/kwin-key.c /usr/local/src/kwin-key/
RUN cd /usr/local/src/kwin-key \
    && protocol=/usr/share/plasma-wayland-protocols/fake-input.xml \
    && wayland-scanner client-header "$protocol" fake-input-client-protocol.h \
    && wayland-scanner private-code "$protocol" fake-input-protocol.c \
    && gcc -std=c17 -O2 -Wall -Wextra -Wpedantic -Werror -I. -o /usr/local/bin/kwin-key \
        kwin-key.c fake-input-protocol.c $(pkg-config --cflags --libs wayland-client)

# kwin-launch: asks KWin for an xdg-activation token and runs the window with it, as Plasma's
# launchers do (README, check 9).
COPY kwin-launch/kwin-launch.c /usr/local/src/kwin-launch/
RUN cd /usr/local/src/kwin-launch \
    && protocol=/usr/share/wayland-protocols/staging/xdg-activation/xdg-activation-v1.xml \
    && wayland-scanner client-header "$protocol" xdg-activation-v1-client-protocol.h \
    && wayland-scanner private-code "$protocol" xdg-activation-v1-protocol.c \
    && gcc -std=c17 -O2 -Wall -Wextra -Wpedantic -Werror -I. -o /usr/local/bin/kwin-launch \
        kwin-launch.c xdg-activation-v1-protocol.c $(pkg-config --cflags --libs wayland-client)

# The Qt the window runs with here. run.sh compares it with the host's, which the binaries were
# built against, and rebuilds the image when they differ (README: "The images").
RUN install -d /usr/share/my-drive-desktop-tests \
    && rpm -q --queryformat '%{VERSION}-%{RELEASE}\n' qt6-qtbase | sort -u \
        > /usr/share/my-drive-desktop-tests/qt6-qtbase.version

# The user the session runs as: nobody runs my-drive as root, and the daemon's checks of
# process ownership mean nothing as root.
RUN useradd --create-home --uid 1000 --user-group tester
