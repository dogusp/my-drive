#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs inside a desktop-test container, as the container's root: sets up what a login would (a
# system bus, the user's runtime folder, the daemon's D-Bus activation file), then runs the
# scenarios as the unprivileged user `tester` on a fresh session bus.
#
# Usage: entrypoint.sh gnome|kde|x11 [drive.py options...]
#   (x11 runs x11_checks.py, which takes no options)
#
# Expects, mounted read-only by run.sh:
#   /opt/my-drive/bin/my-drive, /opt/my-drive/bin/my-drived   the binaries under test
#   /opt/my-drive/bin/fake_daemon                             the daemon with made-up accounts
#   /opt/my-drive/share/io.github.dogusp.MyDrive.Daemon.service  the packaged activation file
#   /opt/my-drive/share/desktop/, /opt/my-drive/share/icons/    the packaged desktop entry and icons
#   /opt/desktop-tests/                                         this folder
# and /out, writable, for screenshots and logs.
set -euo pipefail

# Only ever in the throw-away container run.sh starts: as root on a real machine this would
# remove /run/systemd/seats, start a second system bus and install files under /usr/local.
# Podman writes /run/.containerenv into every container; run.sh passes the variable.
if [ ! -e /run/.containerenv ] || [ "${MY_DRIVE_DESKTOP_TESTS:-}" != 1 ]; then
    echo "entrypoint.sh: refusing to run outside a desktop-test container started by run.sh" \
        "(needs /run/.containerenv and MY_DRIVE_DESKTOP_TESTS=1)" >&2
    exit 2
fi

if [ $# -lt 1 ]; then
    echo "usage: entrypoint.sh gnome|kde|x11 [drive.py options...]" >&2
    exit 2
fi
desktop=$1
shift

# The session's type and the program that runs the checks in it.
session_type=wayland
display=(WAYLAND_DISPLAY=wayland-0)
checks=(/opt/desktop-tests/drive.py --desktop "$desktop")
case "$desktop" in
    gnome) current_desktop=GNOME ;;
    kde)
        current_desktop=KDE
        # kwin_wayland_wrapper names its socket itself, the first free one from wayland-1 up:
        # in this new runtime folder, wayland-1 (drive.py waits for it).
        display=(WAYLAND_DISPLAY=wayland-1)
        ;;
    x11)
        current_desktop=Openbox
        session_type=x11
        # x11_checks.py starts the X server on this display itself.
        display=(DISPLAY=:1)
        checks=(/opt/desktop-tests/x11_checks.py)
        ;;
    *) echo "entrypoint.sh: unknown desktop: $desktop" >&2; exit 2 ;;
esac

user=tester
home=/home/$user
uid=$(id -u "$user")
runtime=/run/user/$uid

# The system bus: GNOME Shell and the portals ask it for logind, accounts and the like, and
# behave as on a machine where those services are missing rather than failing outright.
install -d -m 0755 /run/dbus
dbus-daemon --system --fork

# No systemd or logind runs here. GNOME Shell takes /run/systemd/seats as the sign that logind
# does and then fails to start without it; without the folder it uses its stand-in for systems
# without logind, as on a non-systemd distribution.
rm -rf /run/systemd/seats

install -d -m 0700 -o "$user" -g "$user" "$runtime"

# The packaged activation file, with Exec= pointing at the mounted daemon. Its SystemdService=
# line stays: a dbus-daemon without systemd activation, like this session's, ignores it.
services=$home/.local/share/dbus-1/services
install -d -o "$user" -g "$user" "$home/.local" "$home/.local/share" "$home/.local/share/dbus-1" "$services"
sed 's|^Exec=.*|Exec=/opt/my-drive/bin/my-drived|' \
    /opt/my-drive/share/io.github.dogusp.MyDrive.Daemon.service \
    > "$services/io.github.dogusp.MyDrive.Daemon.service"
chown "$user:$user" "$services/io.github.dogusp.MyDrive.Daemon.service"

# The window as a package installs it, under /usr/local: the binary on PATH, the packaged desktop
# entry unchanged (Exec=my-drive) and the icons in hicolor, so the compositors and the portal find
# the window's name and icon by its app id. Then the caches packages refresh, where the tools are
# in the image.
ln -sf /opt/my-drive/bin/my-drive /usr/local/bin/my-drive
install -D -m 0644 /opt/my-drive/share/desktop/io.github.dogusp.MyDrive.desktop \
    /usr/local/share/applications/io.github.dogusp.MyDrive.desktop
install -D -m 0644 /opt/my-drive/share/icons/io.github.dogusp.MyDrive.svg \
    /usr/local/share/icons/hicolor/scalable/apps/io.github.dogusp.MyDrive.svg
install -D -m 0644 /opt/my-drive/share/icons/io.github.dogusp.MyDrive-symbolic.svg \
    /usr/local/share/icons/hicolor/symbolic/apps/io.github.dogusp.MyDrive-symbolic.svg
cp /usr/share/icons/hicolor/index.theme /usr/local/share/icons/hicolor/index.theme
if command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache --force --quiet /usr/local/share/icons/hicolor
fi
if command -v update-desktop-database >/dev/null; then
    update-desktop-database --quiet /usr/local/share/applications
fi

# The output folder is the host's, mounted as it is (0700 when run.sh made it): only its owner
# changes, to the user the scenarios run as (the host's user, through keep-id), never its mode.
chown "$user:$user" /out

# A clean environment, as a login would give: the session bus and everything activated on it
# (the portals, the daemon) inherit exactly this.
exec runuser -u "$user" -- env -i \
    HOME="$home" USER="$user" LOGNAME="$user" SHELL=/bin/bash \
    PATH=/usr/local/bin:/usr/bin \
    LANG=C.UTF-8 \
    XDG_RUNTIME_DIR="$runtime" \
    XDG_CURRENT_DESKTOP="$current_desktop" \
    XDG_SESSION_DESKTOP="$desktop" \
    XDG_SESSION_TYPE="$session_type" \
    "${display[@]}" \
    MY_DRIVE_DESKTOP_TESTS=1 \
    MY_DRIVE_BASE_IMAGE="${MY_DRIVE_BASE_IMAGE:-}" \
    MY_DRIVE_IMAGE="${MY_DRIVE_IMAGE:-}" \
    dbus-run-session -- python3 -I "${checks[@]}" "$@"
