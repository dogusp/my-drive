#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Drives the my-drive window and daemon on a real compositor and checks what happens.

Runs inside a desktop-test container, on the session bus `entrypoint.sh` started. It starts the
compositor (GNOME Shell headless, or KWin on a virtual output), then plays the keyboard scenarios
of docs/DESIGN.md §4.3 and §4.5 with real key events sent through the compositor, in light and
in dark, the desktop entry and icon checks (the portal takes the app id, the compositor matches
the window to the entry), and the text scale checks. Every step is checked by what can be
observed from outside the window: the window's process, its log, the daemon's name on the bus,
the portal's answers on the bus, what the compositor reports, and the pixels of a screenshot.
Screenshots and logs go to the output folder; `results.json` lists every check.

Exit status: 0 every check passed, 1 a check failed, 2 the harness itself could not run.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import traceback
from dataclasses import dataclass, field
from pathlib import Path


def refuse_outside_container() -> None:
    """Exits with status 2 unless this runs in a desktop-test container started by run.sh.

    On a real session this script would change the user's appearance settings (gsettings,
    kdeglobals), start a second compositor and SIGTERM the user's own my-drive daemon. Podman
    writes /run/.containerenv into every container; run.sh passes MY_DRIVE_DESKTOP_TESTS=1."""
    if not Path("/run/.containerenv").exists() or os.environ.get("MY_DRIVE_DESKTOP_TESTS") != "1":
        print("drive.py: refusing to run outside a desktop-test container started by run.sh "
              "(needs /run/.containerenv and MY_DRIVE_DESKTOP_TESTS=1)", file=sys.stderr)
        sys.exit(2)


# Before anything else, the imports included.
refuse_outside_container()

import gi  # noqa: E402

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib  # noqa: E402
from PIL import Image, ImageChops  # noqa: E402

WINDOW = "/opt/my-drive/bin/my-drive"
DAEMON = "/opt/my-drive/bin/my-drived"
FAKE_DAEMON = "/opt/my-drive/bin/fake_daemon"
DAEMON_NAME = "io.github.dogusp.MyDrive.Daemon"
# This session has no systemd user manager (entrypoint.sh), so the window's owner check
# (ARCHITECTURE §4) refuses every owner here (it fails closed): the windows of the scenarios run
# with the development opt-in, which only a debug build made with the `dev-unchecked-daemon`
# feature honours; `not_our_service` runs one without it.
DEVELOPMENT_VARIABLE = "MY_DRIVE_DEV_UNCHECKED_DAEMON"
APP_ID = "io.github.dogusp.MyDrive"

# Theme.qml: the window's surface and accent colours.
SURFACE = {"light": (0xFF, 0xFF, 0xFF), "dark": (0x20, 0x23, 0x28)}
ACCENT = {"light": (0x24, 0x57, 0xD6), "dark": (0x7E, 0xA2, 0xFF)}
# How many pixels of the surface colour a screenshot must hold for the window to count as drawn
# in that scheme: the 820×600 window has about 490,000 pixels, nearly all surface.
MIN_SURFACE_PIXELS = 250_000
# The least contrast between title and title bar of an active window (see `title_contrast`).
ACTIVE_TITLE_CONTRAST = 7.0
# How many more accent pixels the focus ring adds around the 38 px high button: its outline is
# 2 px wide and about 400 px long.
MIN_RING_PIXELS = 300

WINDOW_LOG_PHASE = re.compile(r'daemon status changed.*phase="?([A-Za-z]+)')
WINDOW_LOG_APPEARANCE = re.compile(
    r"appearance (?:from the Settings portal|changed).*?"
    r"scheme: (\w+).*?text_scale: ([0-9.]+)"
)

TIMEOUT = 20.0


class HarnessError(Exception):
    """The harness itself cannot go on (a compositor that does not start, a missing tool)."""


class CheckFailed(Exception):
    """A check of the window's behaviour failed."""


# --- D-Bus -----------------------------------------------------------------------------------

BUS: Gio.DBusConnection | None = None


def bus() -> Gio.DBusConnection:
    global BUS
    if BUS is None:
        BUS = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    return BUS


def call(dest, path, iface, method, args=None, reply=None, timeout_ms=10_000, fds=None):
    """A synchronous D-Bus call; returns the unpacked reply tuple."""
    if fds is None:
        result = bus().call_sync(
            dest, path, iface, method, args,
            GLib.VariantType(reply) if reply else None,
            Gio.DBusCallFlags.NO_AUTO_START, timeout_ms, None,
        )
        return result.unpack() if result else ()
    # The list holds duplicates; the caller still owns (and closes) its own descriptors.
    fd_list = Gio.UnixFDList.new()
    for fd in fds:
        fd_list.append(fd)
    result, _ = bus().call_with_unix_fd_list_sync(
        dest, path, iface, method, args,
        GLib.VariantType(reply) if reply else None,
        Gio.DBusCallFlags.NO_AUTO_START, timeout_ms, fd_list, None,
    )
    return result.unpack() if result else ()


def has_owner(name: str) -> bool:
    (owned,) = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                    "NameHasOwner", GLib.Variant("(s)", (name,)), "(b)")
    return owned


def owner_pid(name: str) -> int | None:
    if not has_owner(name):
        return None
    try:
        (pid,) = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                      "GetConnectionUnixProcessID", GLib.Variant("(s)", (name,)), "(u)")
    except GLib.Error:
        return None  # it went away between the two calls
    return pid


def wait_for(predicate, what: str, timeout: float = TIMEOUT, interval: float = 0.1):
    """Polls `predicate` until it returns something true; returns that or raises."""
    deadline = time.monotonic() + timeout
    while True:
        value = predicate()
        if value:
            return value
        if time.monotonic() > deadline:
            raise CheckFailed(f"timed out after {timeout:.0f} s waiting for {what}")
        time.sleep(interval)


# --- Screenshots -----------------------------------------------------------------------------

def read_exactly(fd: int, size: int, timeout: float, what: str) -> bytes:
    """Reads `size` bytes from a pipe within `timeout` seconds; a writer that stops, or closes
    its end early, is a harness error rather than a hang."""
    deadline = time.monotonic() + timeout
    poller = select.poll()
    poller.register(fd, select.POLLIN)
    data = bytearray()
    while len(data) < size:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise HarnessError(f"{what}: timed out after {timeout:.0f} s with {len(data)} of "
                               f"{size} bytes")
        if not poller.poll(remaining * 1000):
            continue
        chunk = os.read(fd, min(size - len(data), 1 << 20))
        if not chunk:
            raise HarnessError(f"{what} ended after {len(data)} of {size} bytes")
        data.extend(chunk)
    return bytes(data)


def count_close(image: Image.Image, colour, tolerance: int) -> int:
    """How many pixels are within `tolerance` of `colour` in every channel."""
    bands = image.convert("RGB").split()
    masks = [
        band.point(lambda value, c=c: 255 if abs(value - c) <= tolerance else 0)
        for band, c in zip(bands, colour)
    ]
    combined = masks[0]
    for mask in masks[1:]:
        combined = Image.composite(mask, Image.new("L", mask.size, 0), combined)
    return combined.histogram()[255]


def title_contrast(image: Image.Image) -> float:
    """The WCAG contrast between the title in a frame's title bar and the bar behind it. Qt's
    decorations draw the title of a window without the focus in a faint grey: with `adwaita`,
    2.8:1 instead of 12.6:1 or more."""
    def luminance(colour):
        linear = [v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4
                  for v in (channel / 255 for channel in colour)]
        return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]

    middle = image.width // 2
    title = image.crop((middle - 100, 14, middle + 100, 38))
    colours = title.getcolors(title.width * title.height)
    bar = luminance(max(colours)[1])
    others = [luminance(colour) for _, colour in colours]
    return max((max(other, bar) + 0.05) / (min(other, bar) + 0.05) for other in others)


# --- Desktops --------------------------------------------------------------------------------

def gsettings(*args: str) -> None:
    subprocess.run(["gsettings", *args], check=True)


class Desktop:
    """What differs between the compositors: starting, appearance, keys and screenshots."""

    name = ""
    process: subprocess.Popen | None = None

    def __init__(self, out: Path):
        self.out = out

    def start(self, scheme: str, text_scale: float) -> None:
        raise NotImplementedError

    # Whether the desktop's portal, in this container, tells open windows about a change.
    follows_live = True
    follows_live_note = ""

    def set_appearance(self, scheme: str, text_scale: float) -> None:
        raise NotImplementedError

    def set_appearance_live(self, scheme: str, text_scale: float) -> None:
        """Changes the appearance while a window is open, the way the user would."""
        self.set_appearance(scheme, text_scale)

    def keys(self, *chords: str) -> None:
        raise NotImplementedError

    def park_pointer(self) -> None:
        raise NotImplementedError

    def screenshot(self, path: Path) -> None:
        """The whole screen."""
        raise NotImplementedError

    def window_screenshot(self, path: Path) -> None:
        """The focused window with its frame, without its shadow."""
        raise NotImplementedError

    def focused_window(self) -> str | None:
        """The app id of the focused window, where the compositor says; None where it does not."""
        return None

    def app_identity(self) -> list[tuple[str, str, str]]:
        """What the compositor matched the focused window to: (what, seen, expected)."""
        raise NotImplementedError

    def show_icon(self, shot) -> None:
        """Takes `shot(label)` where the desktop shows the app's icon beyond the title bar."""
        raise NotImplementedError

    # The window under test as the compositor sees it, found by its app id (focused or not).

    def window_state(self) -> dict | None:
        """{"width", "height"} of its frame, "minimized", "maximized", "attention" (it demands
        attention: the desktop says it is ready), "focused"; None when the compositor has no
        such window."""
        raise NotImplementedError

    def minimize(self) -> None:
        raise NotImplementedError

    def resize(self, width: int, height: int) -> None:
        """Gives its frame this size, as the user dragging an edge would."""
        raise NotImplementedError

    def maximize(self) -> None:
        raise NotImplementedError

    def launch(self) -> bool:
        """Starts the app as the desktop's launcher does, with the activation token the
        compositor gives a launcher; False where this harness has no such launcher."""
        return False

    def launch_log(self) -> Path:
        """Where the output of a program started by `launch` goes."""
        raise NotImplementedError

    def stop(self) -> None:
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(10)
            except subprocess.TimeoutExpired:
                self.process.kill()

    def wait_for_socket(self) -> None:
        socket = Path(os.environ["XDG_RUNTIME_DIR"]) / os.environ["WAYLAND_DISPLAY"]

        def ready():
            if self.process.poll() is not None:
                raise HarnessError(f"{self.name} exited with status {self.process.returncode}; "
                                   f"see {self.name}.log")
            return socket.exists()

        wait_for(ready, f"the {self.name} Wayland socket", timeout=60)


# GNOME: keysyms for Mutter's remote desktop.
KEYSYMS = {
    "tab": 0xFF09, "space": 0x20, "enter": 0xFF0D, "return": 0xFF0D, "escape": 0xFF1B,
    "ctrl": 0xFFE3, "shift": 0xFFE1, "alt": 0xFFE9, "super": 0xFFEB,
    "w": 0x77, "q": 0x71, "n": 0x6E, "comma": 0x2C, "slash": 0x2F, "f5": 0xFFC2, "f6": 0xFFC3,
    "up": 0xFF52, "down": 0xFF54, "left": 0xFF51, "right": 0xFF53,
}


class Gnome(Desktop):
    name = "gnome-shell"

    def start(self, scheme, text_scale):
        self.set_appearance(scheme, text_scale)
        # The Shell's own start-up notice (no screen lock without GDM) would cover the overview.
        gsettings("set", "org.gnome.desktop.notifications", "show-banners", "false")
        with open(self.out / "gnome-shell.log", "w") as log:
            self.process = subprocess.Popen(
                ["gnome-shell", "--headless", "--wayland", "--unsafe-mode",
                 "--virtual-monitor", "1280x800",
                 "--wayland-display", os.environ["WAYLAND_DISPLAY"]],
                stdout=log, stderr=subprocess.STDOUT,
            )
        self.wait_for_socket()
        wait_for(lambda: (has_owner("org.gnome.Shell")
                          and has_owner("org.gnome.Mutter.RemoteDesktop")),
                 "GNOME Shell on the bus", timeout=60)
        # GNOME starts in the overview; a session that has finished logging in leaves it. The
        # Shell owns its name a moment before it exports its objects.
        wait_for(lambda: self.try_eval("Main.layoutManager._startingUp === false") == "true",
                 "GNOME Shell to finish starting", timeout=60)
        self.eval("Main.overview.hide()")
        wait_for(lambda: self.eval("Main.overview.visible") == "false", "the overview to close")
        # One remote desktop session for the whole run: a keyboard that is always plugged in.
        (path,) = call("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop",
                       "org.gnome.Mutter.RemoteDesktop", "CreateSession", None, "(o)")
        self.session = path
        self.session_call("Start")

    def eval(self, script: str) -> str:
        ok, result = call("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell", "Eval",
                          GLib.Variant("(s)", (script,)), "(bs)")
        if not ok:
            raise HarnessError(f"GNOME Shell could not run {script!r}: {result}")
        # The Shell answers with the value in JSON; a bare value for undefined.
        try:
            value = json.loads(result)
        except ValueError:
            return result
        return value if isinstance(value, str) else json.dumps(value)

    def try_eval(self, script: str) -> str | None:
        try:
            return self.eval(script)
        except GLib.Error:
            return None

    def session_call(self, method, args=None):
        return call("org.gnome.Mutter.RemoteDesktop", self.session,
                    "org.gnome.Mutter.RemoteDesktop.Session", method, args)

    def set_appearance(self, scheme, text_scale):
        # A parked pointer must never open the overview.
        gsettings("set", "org.gnome.desktop.interface", "enable-hot-corners", "false")
        gsettings("set", "org.gnome.desktop.interface", "color-scheme",
                  "prefer-dark" if scheme == "dark" else "default")
        gsettings("set", "org.gnome.desktop.interface", "text-scaling-factor", str(text_scale))

    def keys(self, *chords):
        for chord in chords:
            syms = [KEYSYMS[name] for name in chord.split("+")]
            for sym in syms:
                self.session_call("NotifyKeyboardKeysym", GLib.Variant("(ub)", (sym, True)))
                time.sleep(0.02)
            for sym in reversed(syms):
                self.session_call("NotifyKeyboardKeysym", GLib.Variant("(ub)", (sym, False)))
                time.sleep(0.02)
            time.sleep(0.15)

    def park_pointer(self):
        # Relative motion needs no screen cast stream; Mutter clamps it to the bottom right.
        self.session_call("NotifyPointerMotionRelative", GLib.Variant("(dd)", (20000.0, 20000.0)))
        time.sleep(0.15)

    def screenshot(self, path):
        ok, used = call("org.gnome.Shell.Screenshot", "/org/gnome/Shell/Screenshot",
                        "org.gnome.Shell.Screenshot", "Screenshot",
                        GLib.Variant("(bbs)", (False, False, str(path))), "(bs)")
        if not ok:
            raise HarnessError(f"GNOME Shell could not take a screenshot to {path}")

    def window_screenshot(self, path):
        ok, used = call("org.gnome.Shell.Screenshot", "/org/gnome/Shell/Screenshot",
                        "org.gnome.Shell.Screenshot", "ScreenshotWindow",
                        GLib.Variant("(bbbs)", (True, False, False, str(path))), "(bs)")
        if not ok:
            raise HarnessError(f"GNOME Shell could not take a window screenshot to {path}")

    def focused_window(self):
        return self.eval("global.display.focus_window ? "
                         "global.display.focus_window.get_wm_class() : ''")

    def app_identity(self):
        seen = self.eval(
            "(() => { const w = global.display.focus_window; if (!w) return '';"
            " const app = imports.gi.Shell.WindowTracker.get_default().get_window_app(w);"
            " if (!app) return '';"
            " const icon = app.get_icon(); return app.get_id() + '|' +"
            " (icon ? icon.to_string() : ''); })()")
        app_id, _, icon = seen.partition("|")
        return [("GNOME Shell's app for the window", app_id, f"{APP_ID}.desktop"),
                ("GNOME Shell's icon for the app", icon, APP_ID)]

    def show_icon(self, shot):
        # The overview: the window's thumbnail carries the app icon, and the dash lists it.
        self.eval("Main.overview.show()")
        wait_for(lambda: self.eval("Main.overview.visible && !Main.overview.animationInProgress")
                 == "true", "the overview to open")
        time.sleep(0.5)
        shot("overview", window=False)
        self.eval("Main.overview.hide()")
        wait_for(lambda: self.eval("Main.overview.visible") == "false", "the overview to close")
        time.sleep(0.5)

    # The window under test, focused or not.
    OURS = (f"global.get_window_actors().map(a => a.meta_window)"
            f".find(w => w.get_wm_class() === '{APP_ID}')")

    def window_state(self):
        seen = self.eval(
            f"(() => {{ const w = {self.OURS}; if (!w) return ''; const r = w.get_frame_rect();"
            " return JSON.stringify({width: r.width, height: r.height,"
            " minimized: w.minimized, maximized: w.is_maximized(),"
            " attention: w.demands_attention || w.urgent,"
            " focused: global.display.focus_window === w}); })()")
        return json.loads(seen) if seen else None

    def minimize(self):
        self.eval(f"{self.OURS}.minimize()")

    def resize(self, width, height):
        self.eval(f"(() => {{ const w = {self.OURS}; const r = w.get_frame_rect();"
                  f" w.move_resize_frame(true, r.x, r.y, {width}, {height}); }})()")

    def maximize(self):
        # Super+Up, GNOME's own shortcut for it.
        self.keys("super+up")

    def launch(self):
        # What the dash's "New window" does: Shell.App starts the program with a launch
        # context, which gives it XDG_ACTIVATION_TOKEN (and DESKTOP_STARTUP_ID) carrying the time
        # of the click; here "now", the time of a click made at this moment.
        self.eval(f"Shell.AppSystem.get_default().lookup_app('{APP_ID}.desktop')"
                  ".launch(global.display.get_current_time_roundtrip(), -1,"
                  " Shell.AppLaunchGpu.APP_PREF)")
        return True

    def launch_log(self):
        # The Shell's children write to its own output.
        return self.out / "gnome-shell.log"

    def describe(self) -> dict:
        return {
            "gnome-shell": subprocess.run(["gnome-shell", "--version"], capture_output=True,
                                          text=True).stdout.strip(),
        }


# KDE: kdeglobals, as Plasma's System Settings writes it.
KDE_FONT = "Noto Sans,{size},-1,5,400,0,0,0,0,0,0,0,0,0,0,1"


class Kde(Desktop):
    name = "kwin_wayland"
    # The desktop entry's Exec line, which `kwin-launch` runs (set by the desktop entry check).
    launch_command: list[str] = [WINDOW]
    follows_live = False
    follows_live_note = (
        "Plasma's portal (xdg-desktop-portal-kde) receives KConfig's ConfigChanged for "
        "/kdeglobals in this container but keeps answering, and signalling, the values it "
        "read at start; a live change is not observable here")

    def start(self, scheme, text_scale):
        self.set_appearance(scheme, text_scale, notify=False)
        env = dict(os.environ)
        # Lets kwin-key (fake input) and the screenshot call in: KWin gives those interfaces
        # only to programs it trusts. Only ever in a throw-away container.
        env["KWIN_WAYLAND_NO_PERMISSION_CHECKS"] = "1"
        env["KWIN_SCREENSHOT_NO_PERMISSION_CHECKS"] = "1"
        # Qt sends a program's messages to the journal when it is not on a terminal; the
        # container has no journal, and KWin's messages belong in kwin_wayland.log.
        env["QT_FORCE_STDERR_LOGGING"] = "1"
        # The focus probe's answer (a KWin script's print()) is a debug message.
        env["QT_LOGGING_RULES"] = "js.debug=true"
        with open(self.out / "kwin_wayland.log", "w") as log:
            # As Plasma runs it: the wrapper holds the Wayland socket and starts KWin again when
            # it crashes, so clients can reconnect (`restart_compositor`). KWin's output is
            # forwarded to the wrapper's.
            self.process = subprocess.Popen(
                # Global shortcuts stay on: Alt+Tab shows the window switcher with the app's icon.
                # The wrapper names the socket itself (the entrypoint sets the name it takes).
                ["kwin_wayland_wrapper", "--virtual", "--width", "1280", "--height", "800",
                 "--no-lockscreen"],
                stdout=log, stderr=subprocess.STDOUT, env=env,
            )
        self.wait_for_socket()
        wait_for(lambda: has_owner("org.kde.KWin"), "KWin on the bus", timeout=60)

    def kwin_pid(self) -> int | None:
        """KWin's own process, the wrapper's child."""
        found = subprocess.run(["pgrep", "-P", str(self.process.pid), "-x", "kwin_wayland"],
                               capture_output=True, text=True, check=False).stdout.split()
        return int(found[0]) if found else None

    def restart_compositor(self) -> None:
        """KWin crashes (SIGKILL) and its wrapper starts it again on the same socket, as in a
        Plasma session; returns once the new KWin is on the bus."""
        old = self.kwin_pid()
        if old is None:
            raise HarnessError("KWin's process under its wrapper was not found")
        os.kill(old, signal.SIGKILL)
        wait_for(lambda: (pid := self.kwin_pid()) is not None and pid != old,
                 "the wrapper to start KWin again", timeout=30)
        wait_for(lambda: has_owner("org.kde.KWin"), "the new KWin on the bus", timeout=60)

    def set_appearance(self, scheme, text_scale, notify=True):
        colours = Path("/usr/share/color-schemes") / (
            "BreezeDark.colors" if scheme == "dark" else "BreezeLight.colors")
        if not colours.exists():
            raise HarnessError(f"{colours} is missing")
        name = colours.stem
        config = Path(os.environ["HOME"]) / ".config"
        config.mkdir(parents=True, exist_ok=True)
        # What `plasma-apply-colorscheme` writes: the scheme's colour groups, and its name.
        text = colours.read_text()
        text = re.sub(r"(?ms)^\[General\].*?(?=^\[|\Z)", "", text)
        text = re.sub(r"(?ms)^\[KDE\].*?(?=^\[|\Z)", "", text)
        point_size = round(10 * text_scale, 1)
        size = int(point_size) if point_size.is_integer() else point_size
        text += (f"\n[General]\nColorScheme={name}\nfont={KDE_FONT.format(size=size)}\n"
                 f"\n[KDE]\nLookAndFeelPackage="
                 f"{'org.kde.breezedark.desktop' if scheme == 'dark' else 'org.kde.breeze.desktop'}\n")
        (config / "kdeglobals").write_text(text)
        if notify:
            self.notify_config_changed()
            # Plasma's portal receives that signal in this container but keeps answering with
            # the values it read at start (see `follows_live`). Between two windows, a fresh
            # portal backend, started again by the bus on the next call, reads the new file, as
            # in a session that starts with these settings.
            subprocess.run(["pkill", "-f", "^/usr/libexec/xdg-desktop-portal-kde"], check=False)
            wait_for(lambda: not has_owner("org.freedesktop.impl.portal.desktop.kde"),
                     "Plasma's portal backend to stop")

    def notify_config_changed(self):
        """KConfig's change signal for kdeglobals, as System Settings sends it."""
        groups = {"General": [b"ColorScheme", b"font"], "Colors:Window": [b"BackgroundNormal"],
                  "Colors:View": [b"BackgroundNormal"], "KDE": [b"LookAndFeelPackage"]}
        bus().emit_signal(None, "/kdeglobals", "org.kde.kconfig.notify", "ConfigChanged",
                          GLib.Variant("(a{saay})", (groups,)))
        bus().flush_sync(None)

    def set_appearance_live(self, scheme, text_scale):
        """Changes kdeglobals while a window is open: only the change signal, no restart."""
        self.set_appearance(scheme, text_scale, notify=False)
        self.notify_config_changed()

    def keys(self, *chords):
        subprocess.run(["kwin-key", *chords], check=True)

    def park_pointer(self):
        subprocess.run(["kwin-key", "park"], check=True)

    def screenshot(self, path):
        self.capture("CaptureWorkspace", {}, path)

    def window_screenshot(self, path):
        self.capture("CaptureActiveWindow",
                     {"include-decoration": GLib.Variant("b", True),
                      "include-shadow": GLib.Variant("b", False)}, path)

    def capture(self, method, options, path):
        """KWin's ScreenShot2: raw pixels through a pipe, described by the reply."""
        read_end, write_end = os.pipe()
        try:
            try:
                (results,) = call("org.kde.KWin", "/org/kde/KWin/ScreenShot2",
                                  "org.kde.KWin.ScreenShot2", method,
                                  GLib.Variant("(a{sv}h)", (options, 0)), "(a{sv})",
                                  fds=[write_end])
            finally:
                os.close(write_end)
            width, height, stride = results["width"], results["height"], results["stride"]
            # Exactly the image's bytes: the message's copy of the write end may stay open a
            # while, so the end of the pipe is not a reliable end of the image.
            data = read_exactly(read_end, stride * height, TIMEOUT, "KWin's screenshot")
        finally:
            os.close(read_end)
        image_format = results["format"]
        # QImage formats: 4 RGB32, 5 ARGB32, 6 ARGB32_Premultiplied (BGRA in memory on little
        # endian); 16-18 RGBX/RGBA8888 (RGBA in memory).
        if image_format in (4, 5, 6):
            mode = "BGRA"
        elif image_format in (16, 17, 18):
            mode = "RGBA"
        else:
            raise HarnessError(f"KWin sent a screenshot in QImage format {image_format}")
        image = Image.frombuffer("RGBA", (width, height), data, "raw", mode, stride, 1)
        image.convert("RGB").save(path)

    def script(self, body: str) -> str:
        """Runs a KWin script whose last line is `return <expression>;` inside a function, and
        gives back the expression's value: the script prints it to KWin's log."""
        self.probes = getattr(self, "probes", 0) + 1
        marker = f"my-drive-probe-{self.probes}"
        script = self.out / f".{marker}.js"
        script.write_text(f'print("{marker}=" + (function () {{ {body} }})());\n')
        try:
            (script_id,) = call("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting",
                                "loadScript", GLib.Variant("(ss)", (str(script), marker)), "(i)")
            call("org.kde.KWin", f"/Scripting/Script{script_id}", "org.kde.kwin.Script", "run")
            log = self.out / "kwin_wayland.log"

            def answer():
                for line in log.read_text(errors="replace").splitlines():
                    if f"{marker}=" in line:
                        return line.split(f"{marker}=", 1)[1].strip()
                return None

            wait_for(lambda: answer() is not None, "KWin to run a script", timeout=5)
            return answer()
        finally:
            call("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "unloadScript",
                 GLib.Variant("(s)", (marker,)), "(b)")
            script.unlink(missing_ok=True)

    def focused_window(self):
        """Asks KWin through a one-line KWin script, which prints to KWin's log."""
        return self.script("return workspace.activeWindow ? "
                           "workspace.activeWindow.desktopFileName : '';")

    # The window under test, focused or not.
    OURS = (f"const w = workspace.windowList()"
            f".find(w => w.desktopFileName === '{APP_ID}');")

    def window_state(self):
        seen = self.script(
            f"{self.OURS} if (!w) return ''; const r = w.frameGeometry;"
            " return JSON.stringify({width: r.width, height: r.height, minimized: w.minimized,"
            " maximized: r.width === workspace.clientArea(KWin.MaximizeArea, w).width"
            " && r.height === workspace.clientArea(KWin.MaximizeArea, w).height,"
            " attention: w.demandsAttention, focused: workspace.activeWindow === w});")
        return json.loads(seen) if seen else None

    def minimize(self):
        self.script(f"{self.OURS} w.minimized = true; return '';")

    def resize(self, width, height):
        self.script(f"{self.OURS} const r = w.frameGeometry;"
                    f" w.frameGeometry = {{x: r.x, y: r.y, width: {width}, height: {height}}};"
                    " return '';")

    def maximize(self):
        self.script(f"{self.OURS} w.setMaximize(true, true); return '';")

    def launch(self):
        # As Plasma's launchers do: a token from KWin for the app id, in XDG_ACTIVATION_TOKEN.
        with open(self.out / "kwin-launch.log", "a") as log:
            subprocess.Popen(["kwin-launch", APP_ID, *self.launch_command],
                             stdout=log, stderr=subprocess.STDOUT)
        return True

    def launch_log(self):
        return self.out / "kwin-launch.log"

    def app_identity(self):
        return [("KWin's desktopFileName for the window", self.focused_window() or "", APP_ID)]

    def show_icon(self, shot):
        # The window switcher (Alt+Tab), held open while the screenshot is taken.
        holder = subprocess.Popen(["kwin-key", "press:alt", "tab", "wait:2500", "release:alt"])
        time.sleep(1.5)
        shot("window-switcher", window=False)
        holder.wait(10)
        time.sleep(0.5)

    def describe(self) -> dict:
        return {
            "kwin": subprocess.run(["kwin_wayland", "--version"], capture_output=True,
                                   text=True).stdout.strip(),
        }


# --- What the bus says about the app id ----------------------------------------------------

REGISTRY = "org.freedesktop.host.portal.Registry"
# dbus-monitor's header line: the message type, then key=value fields (an error has no serial).
MONITOR_HEADER = re.compile(r"^(method call|method return|error) (.*)$")
MONITOR_FIELD = re.compile(r"(\w+)=([^\s;]+)")


# The portal's answer to a second Register on a connection it already took the app id from.
ALREADY_ASSOCIATED = "Connection already associated with an application ID"


def registration_verdict(calls: list[dict]) -> tuple[bool, str]:
    """Whether one connection's Register calls gave the portal the app id: the first one
    answered with success, and any later one refused only because the first already took."""
    if not calls:
        return False, "no Register call with the app id from the window's connection"
    answers = [call["answer"] for call in calls]
    first, *later = answers
    taken = first == "ok" and all(answer and ALREADY_ASSOCIATED in answer for answer in later)
    detail = f"Register({APP_ID!r}) -> " + "; then ".join(str(answer) for answer in answers)
    return taken, detail


class BusMonitor:
    """Watches the session bus for the window's app id registration with the portal
    (org.freedesktop.host.portal.Registry.Register) and the portal's answer to it, so a check
    can see the registration succeed rather than only the absence of a warning."""

    def __init__(self, out: Path):
        self.log = out / "dbus-monitor.log"
        with open(self.log, "w") as stream:
            self.process = subprocess.Popen(
                # Every call to the portal (Register, and what came before it on a connection),
                # and every answer.
                ["dbus-monitor", "--session",
                 "type='method_call',destination='org.freedesktop.portal.Desktop'",
                 "type='method_return'", "type='error'"],
                stdout=stream, stderr=subprocess.STDOUT)
        time.sleep(0.5)

    def registrations(self) -> list[dict]:
        """Every Register call so far, oldest first: sender, app id, and the answer
        ("ok", the error's name and text, or None while unanswered)."""
        calls: list[dict] = []
        by_key: dict[tuple[str, str], dict] = {}
        lines = self.log.read_text(errors="replace").splitlines()
        for index, line in enumerate(lines):
            header = MONITOR_HEADER.match(line)
            if not header:
                continue
            kind = header.group(1)
            fields = dict(MONITOR_FIELD.findall(header.group(2)))
            sender, destination = fields.get("sender"), fields.get("destination")
            serial, reply_serial = fields.get("serial"), fields.get("reply_serial")
            if (kind == "method call" and fields.get("member") == "Register"
                    and fields.get("interface") == REGISTRY):
                app_id = next((m.group(1) for later in lines[index + 1:index + 3]
                               if (m := re.search(r'string "([^"]*)"', later))), "")
                call = {"sender": sender, "app_id": app_id, "answer": None}
                calls.append(call)
                by_key[(sender, serial)] = call
            elif kind in ("method return", "error") and reply_serial:
                call = by_key.get((destination, reply_serial))
                if call is not None:
                    if kind == "method return":
                        call["answer"] = "ok"
                    else:
                        text = lines[index + 1].strip() if index + 1 < len(lines) else ""
                        call["answer"] = f"{fields.get('error_name', 'error')}: {text}"
        return calls

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(5)


# --- The desktop entry -----------------------------------------------------------------------

def desktop_entry_group(text: str) -> dict[str, str]:
    """The keys of a desktop entry file's [Desktop Entry] group only: the keys of other groups
    (actions such as [Desktop Action new-window]) have the same names and other values."""
    values: dict[str, str] = {}
    group = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            group = line[1:-1]
            continue
        if group == "Desktop Entry" and "=" in line:
            key, value = line.split("=", 1)
            values.setdefault(key.strip(), value.strip())
    return values


# --- The window under test -------------------------------------------------------------------

@dataclass
class Window:
    """One run of the window, with its own log."""

    process: subprocess.Popen
    log: Path
    seen: int = 0
    # A second start that handed over to the open window (DESIGN §4.1): it never starts Qt.
    handed_over: bool = False

    def lines(self) -> list[str]:
        return self.log.read_text(errors="replace").splitlines()

    def phases(self) -> list[str]:
        return [m.group(1) for line in self.lines() if (m := WINDOW_LOG_PHASE.search(line))]

    def appearances(self) -> list[tuple[str, float]]:
        return [(m.group(1), float(m.group(2)))
                for line in self.lines() if (m := WINDOW_LOG_APPEARANCE.search(line))]

    def wait_phase(self, phase: str, timeout: float = TIMEOUT) -> None:
        """Waits for the window to report `phase` after everything seen so far."""

        def reached():
            if self.process.poll() is not None:
                raise CheckFailed(f"the window exited ({self.process.returncode}) "
                                  f"while waiting for {phase}")
            phases = self.phases()
            for index in range(self.seen, len(phases)):
                if phases[index] == phase:
                    self.seen = index + 1
                    return True
            return False

        wait_for(reached, f"the window to show the {phase} page", timeout)


class FakeDaemon:
    """The daemon with made-up accounts (`app/examples/fake_daemon.rs`), on the session bus in
    place of the real one: told what to do line by line, asked what the window called."""

    def __init__(self, log: Path) -> None:
        with open(log, "w") as stream:
            self.process = subprocess.Popen([FAKE_DAEMON, WINDOW], stdin=subprocess.PIPE,
                                            stdout=subprocess.PIPE, stderr=stream, text=True)
        if self.process.stdout.readline().strip() != "ready":
            raise HarnessError(f"the fake daemon did not start; see {log.name}")

    def ask(self, line: str) -> str:
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()
        return self.process.stdout.readline().strip()

    def tell(self, line: str) -> None:
        answer = self.ask(line)
        if answer != "ok":
            raise HarnessError(f"the fake daemon refused {line!r}: {answer!r}")

    def wait_view(self, page: str) -> None:
        """Waits until the window reports that it shows `page`."""
        wait_for(lambda: f", {page}," in self.ask("view"), f"the window to show {page}", timeout=10)

    def count(self, call: str) -> int:
        return self.ask("calls").count(call)

    def stop(self) -> None:
        self.process.stdin.close()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()


@dataclass
class Run:
    desktop: Desktop
    out: Path
    decoration: str | None
    qt_logging: str | None = None
    results: list[dict] = field(default_factory=list)
    shots: int = 0
    windows: int = 0
    hand_started: list[subprocess.Popen] = field(default_factory=list)
    opened: list[Window] = field(default_factory=list)
    # Windows the desktop's launcher opened (single instance), which this run has no handle to.
    launched_windows: int = 0
    monitor: BusMonitor | None = None
    # How the window is started: by the desktop entry's Exec once it is checked.
    command: list[str] = field(default_factory=lambda: [WINDOW])
    # The first running page of each scheme, with the frame Qt picked by itself.

    # --- helpers ---

    def check(self, name: str, passed: bool, detail: str = "", fatal: bool = True) -> None:
        """Records a check; a failed one stops the scenario unless the next steps do not
        depend on it (`fatal=False`)."""
        self.results.append({"check": name, "passed": passed, "detail": detail})
        print(f"{'PASS' if passed else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""),
              flush=True)
        if not passed and fatal:
            raise CheckFailed(f"{name}: {detail}")

    def not_verified(self, name: str, why: str) -> None:
        """Records what this environment cannot show, so it is never mistaken for a pass."""
        self.results.append({"check": name, "passed": None, "detail": why})
        print(f"NOT VERIFIED  {name}  ({why})", flush=True)

    def shot(self, label: str, window: bool = True) -> Image.Image:
        """Saves the focused window with its frame, and the whole screen beside it for context;
        returns the window's image. With `window=False`, the whole screen only."""
        self.shots += 1
        path = self.out / f"{self.shots:02d}-{label}.png"
        screen = self.out / f"{self.shots:02d}-{label}-screen.png"
        self.desktop.screenshot(screen)
        if window:
            self.desktop.window_screenshot(path)
        else:
            path = screen
        for saved in {path, screen}:
            wait_for(lambda saved=saved: saved.exists() and saved.stat().st_size > 0,
                     f"screenshot {saved.name}")
        time.sleep(0.2)
        return Image.open(path).convert("RGB")

    def settle(self) -> None:
        """Lets the page's fade-in (DESIGN §13, `slow`) and the frame finish."""
        time.sleep(1.0)

    def start_window(self, extra_env: dict | None = None, checked: bool = False) -> Window:
        """Starts a window; with `checked`, without the development opt-in, so its owner check
        runs."""
        self.windows += 1
        log = self.out / f"window-{self.windows:02d}.log"
        env = dict(os.environ)
        env.update({"QT_QPA_PLATFORM": "wayland", "MY_DRIVE_LOG": "info,my_drive=debug"})
        if checked:
            env.pop(DEVELOPMENT_VARIABLE, None)
        else:
            env[DEVELOPMENT_VARIABLE] = "1"
        if self.decoration:
            env["QT_WAYLAND_DECORATION"] = self.decoration
        if self.qt_logging:
            env["QT_LOGGING_RULES"] = self.qt_logging
            # Qt sends its messages to the journal, not to standard error, when it is not on a
            # terminal; the container has no journal.
            env["QT_FORCE_STDERR_LOGGING"] = "1"
        env.update(extra_env or {})
        with open(log, "w") as stream:
            process = subprocess.Popen(self.command, stdout=stream, stderr=subprocess.STDOUT,
                                       env=env)
        window = Window(process, log)
        self.opened.append(window)
        return window

    def close_window(self, window: Window) -> None:
        if window.process.poll() is None:
            window.process.terminate()
            window.process.wait(10)

    def daemon_pid(self) -> int | None:
        return owner_pid(DAEMON_NAME)

    def stop_daemon(self) -> None:
        pid = self.daemon_pid()
        if pid:
            os.kill(pid, signal.SIGTERM)
            wait_for(lambda: not has_owner(DAEMON_NAME), "the daemon to stop")

    def focus_check(self, window: Window) -> None:
        def focused():
            app = self.desktop.focused_window()
            return app is None or app == "io.github.dogusp.MyDrive"

        try:
            wait_for(focused, "the window to have keyboard focus", timeout=10)
        except CheckFailed:
            self.check("the window has keyboard focus", False,
                       f"focused: {self.desktop.focused_window()!r}")

    def registration_check(self, tag: str, window: Window) -> None:
        """The portal took the window's app id: the bus shows a Register call from the
        window's own connection answered with success."""
        def connection_calls():
            return [registration for registration in self.monitor.registrations()
                    if registration["app_id"] == APP_ID
                    and owner_pid(registration["sender"]) == window.process.pid]

        def answered():
            calls = connection_calls()
            return bool(calls) and all(c["answer"] is not None for c in calls)

        try:
            wait_for(answered, "the portal to answer the window's Register call", timeout=10)
        except CheckFailed:
            pass
        verdict, detail = registration_verdict(connection_calls())
        self.check(f"[{tag}] the portal registers the app id", verdict, detail, fatal=False)

    def registrations_summary(self) -> None:
        """Every window of the run registered its app id, and the portal took each one."""
        by_connection: dict[str, list[dict]] = {}
        for registration in self.monitor.registrations():
            if registration["app_id"] == APP_ID:
                by_connection.setdefault(registration["sender"], []).append(registration)
        verdicts = [registration_verdict(calls) for calls in by_connection.values()]
        failed = [detail for verdict, detail in verdicts if not verdict]
        repeated = sum(len(calls) > 1 for calls in by_connection.values())
        unknown = [f"{log.name}: {line[-160:]}" for log in sorted(self.out.glob("window-*.log"))
                   for line in log.read_text(errors="replace").splitlines()
                   if "App info not found" in line]
        self.check("no window's log says the portal found no app info", not unknown,
                   unknown[0] if unknown else f"{self.windows} window logs read", fatal=False)
        handed_over = sum(window.handed_over for window in self.opened)
        windows = self.windows - handed_over + self.launched_windows
        self.check("every window registered its app id with the portal",
                   len(by_connection) == windows and not failed,
                   f"{len(by_connection)} windows' connections registered of {windows}"
                   f" windows ({self.launched_windows} opened by the launcher; {handed_over}"
                   f" starts handed over to an open window); {repeated} registered twice"
                   + (f"; failed: {failed}" if failed else ""),
                   fatal=False)

    def desktop_entry_check(self) -> None:
        """The installed desktop entry starts the window under test, by its Exec line."""
        entry = Path("/usr/local/share/applications") / f"{APP_ID}.desktop"
        values = desktop_entry_group(entry.read_text())
        program = shutil.which(values.get("Exec", "").split()[0] if values.get("Exec") else "")
        same = program is not None and os.path.realpath(program) == os.path.realpath(WINDOW)
        self.check("the desktop entry's Exec starts the window under test", same,
                   f"Exec={values.get('Exec')!r} -> {program}")
        # From here on the window starts as a launcher would start it.
        self.command = values["Exec"].split()
        self.desktop.launch_command = self.command
        self.check("the desktop entry names the app id as its icon",
                   values.get("Icon") == APP_ID, repr(values.get("Icon")))

    def surface_check(self, image: Image.Image, scheme: str, label: str) -> None:
        count = count_close(image, SURFACE[scheme], 2)
        self.check(f"{label}: drawn in {scheme}", count >= MIN_SURFACE_PIXELS,
                   f"{count} pixels of the {scheme} surface colour")

    # --- scenarios ---

    def scenarios(self, scheme: str) -> None:
        tag = scheme
        self.stop_daemon()

        # The window starts the daemon through D-Bus activation, once.
        window = self.start_window()
        window.wait_phase("Running")
        pid = wait_for(self.daemon_pid, "the daemon to be activated")
        self.check(f"[{tag}] the window starts the daemon by D-Bus activation", True,
                   f"daemon pid {pid}")
        self.focus_check(window)
        self.desktop.park_pointer()
        self.settle()
        image = self.shot(f"{tag}-running")
        self.surface_check(image, scheme, f"[{tag}] running page")
        appearances = window.appearances()
        self.check(f"[{tag}] the portal reports the scheme",
                   bool(appearances) and appearances[0][0].lower() == scheme,
                   f"window log: {appearances[:1]}")
        # The desktop entry: the portal knows the app id, the compositor matches the window.
        self.registration_check(tag, window)
        for what, seen, expected in self.desktop.app_identity():
            self.check(f"[{tag}] {what}", seen == expected, repr(seen), fatal=False)
        self.desktop.show_icon(lambda label, window: self.shot(f"{tag}-{label}", window))
        self.focus_check(window)

        # Ctrl+W closes the window; the daemon keeps running.
        self.desktop.keys("ctrl+w")
        try:
            status = window.process.wait(TIMEOUT)
        except subprocess.TimeoutExpired:
            status = None
        self.check(f"[{tag}] Ctrl+W closes the window", status == 0, f"exit status {status}")
        self.check(f"[{tag}] the daemon keeps running after Ctrl+W", self.daemon_pid() == pid,
                   f"daemon pid {self.daemon_pid()}")

        # Ctrl+Q too; a window started while the daemon runs does not start another one.
        window = self.start_window()
        window.wait_phase("Running")
        self.check(f"[{tag}] a new window uses the running daemon", self.daemon_pid() == pid,
                   f"daemon pid {self.daemon_pid()}")
        self.focus_check(window)
        self.desktop.keys("ctrl+q")
        try:
            status = window.process.wait(TIMEOUT)
        except subprocess.TimeoutExpired:
            status = None
        self.check(f"[{tag}] Ctrl+Q closes the window", status == 0, f"exit status {status}")
        self.check(f"[{tag}] the daemon keeps running after Ctrl+Q", self.daemon_pid() == pid,
                   f"daemon pid {self.daemon_pid()}")

        # The daemon stops without saying so: "my-drive stopped".
        window = self.start_window()
        window.wait_phase("Running")
        self.focus_check(window)
        os.kill(pid, signal.SIGTERM)
        window.wait_phase("Stopped")
        time.sleep(1.0)
        self.check(f"[{tag}] the window does not restart the daemon by itself",
                   not has_owner(DAEMON_NAME))
        self.desktop.park_pointer()
        self.settle()
        before = self.shot(f"{tag}-stopped")
        self.surface_check(before, scheme, f"[{tag}] stopped page")

        # Tab reaches Start again and the focus ring shows.
        self.desktop.keys("tab")
        self.settle()
        after = self.shot(f"{tag}-stopped-focus-ring")
        ring = count_close(after, ACCENT[scheme], 24) - count_close(before, ACCENT[scheme], 24)
        self.check(f"[{tag}] Tab shows the focus ring on Start again", ring >= MIN_RING_PIXELS,
                   f"{ring} more accent pixels", fatal=False)

        # Space presses it: the daemon starts again.
        self.desktop.keys("space")
        window.wait_phase("Running")
        new_pid = wait_for(self.daemon_pid, "the daemon to start again")
        self.check(f"[{tag}] Space on Start again starts the daemon", new_pid != pid,
                   f"daemon pid {pid} -> {new_pid}")
        self.desktop.park_pointer()
        self.settle()
        self.shot(f"{tag}-running-after-space")

        # Enter presses it too.
        os.kill(new_pid, signal.SIGTERM)
        window.wait_phase("Stopped")
        self.desktop.keys("tab", "enter")
        window.wait_phase("Running")
        third_pid = wait_for(self.daemon_pid, "the daemon to start again")
        self.check(f"[{tag}] Enter on Start again starts the daemon", third_pid != new_pid,
                   f"daemon pid {new_pid} -> {third_pid}")

        # The page leaves by itself when the daemon is started by hand.
        os.kill(third_pid, signal.SIGTERM)
        window.wait_phase("Stopped")
        with open(self.out / f"daemon-by-hand-{tag}.log", "w") as log:
            by_hand = subprocess.Popen([DAEMON], stdout=log, stderr=subprocess.STDOUT)
        self.hand_started.append(by_hand)
        window.wait_phase("Running")
        self.check(f"[{tag}] the stopped page leaves when the daemon is started by hand",
                   self.daemon_pid() == by_hand.pid, f"daemon pid {self.daemon_pid()}")
        self.desktop.park_pointer()
        self.settle()
        self.shot(f"{tag}-running-after-start-by-hand")

        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)
        self.stop_daemon()
        by_hand.wait(TIMEOUT)
        self.not_our_service(tag, scheme)

    def accounts(self, scheme: str) -> None:
        """DESIGN §15: a first account added, its states, Settings and signing out, and the main
        errors, with the keyboard only, at the default and at the smallest window size, against
        the fake daemon."""
        state_file = Path(os.environ["HOME"]) / ".local/state/my-drive/window.toml"
        for size in ((820, 600), (640, 480)):
            state_file.unlink(missing_ok=True)
            self.stop_daemon()
            tag = f"{scheme}-{size[0]}x{size[1]}"
            fake = FakeDaemon(self.out / f"fake-daemon-{tag}.log")
            try:
                self.accounts_walk(tag, scheme, size, fake)
            finally:
                fake.stop()
                wait_for(lambda: not has_owner(DAEMON_NAME), "the fake daemon to stop")
                state_file.unlink(missing_ok=True)

    def accounts_walk(self, tag: str, scheme: str, size: tuple[int, int],
                      fake: FakeDaemon) -> None:
        window = self.start_window()
        window.wait_phase("Running")
        self.focus_check(window)
        # The compositor's virtual keyboard may exist only from the first key on, and the window
        # hears of the keyboard after that key: one that does nothing goes first.
        self.desktop.keys("shift")
        self.desktop.park_pointer()
        if size != (820, 600):
            self.desktop.resize(*size)
            time.sleep(0.5)

        def shot(name: str) -> Image.Image:
            self.settle()
            return self.shot(f"{tag}-{name}")

        def called(what: str, call: str, *keys: str) -> None:
            before = fake.count(call)
            self.desktop.keys(*keys)
            try:
                wait_for(lambda: fake.count(call) > before, call, timeout=10)
            except CheckFailed:
                pass
            self.check(f"[{tag}] {what}", fake.count(call) > before,
                       f"{'+'.join(keys)} -> {call} ×{fake.count(call) - before}")

        # Adding an account.
        fake.wait_view("Welcome")
        self.surface_check(shot("welcome"), scheme, f"[{tag}] welcome page")
        self.desktop.keys("enter")
        fake.wait_view("AddAccount")
        shot("add-account")
        called("Enter on Continue in browser starts the sign-in", "BeginSignIn(onedrive", "enter")
        shot("sign-in-waiting")
        fake.tell("sign-in keyring")
        shot("sign-in-keyring")
        called("Esc cancels the sign-in", "CancelSignIn(", "escape")
        for plan in ("admin_consent_required", "no_secret_store not_running", "offline"):
            fake.tell(f"sign-in {plan}")
            called(f"Enter tries again ({plan})", "BeginSignIn(onedrive", "enter")
            shot(f"sign-in-{plan.split()[0]}")
        fake.tell("sign-in ok")
        called("Enter tries again and signs in", "BeginSignIn(onedrive", "enter")
        fake.wait_view("Account")
        shot("account")

        # What an account's page shows and does.
        fake.tell("state 1 signed_out client_refused")
        shot("signed-out-client-refused")
        fake.tell("state 1 keyring_locked")
        self.settle()
        called("F6 reaches the page's action, Enter presses it", "UnlockKeyring(", "f6", "enter")
        shot("keyring-locked")
        fake.tell("state 1 signed_out ended")
        fake.tell("sign-in waiting")
        self.settle()
        called("Sign in starts from the page", "ReauthenticateAccount(", "enter")
        shot("sign-in-again")
        called("Esc closes the dialog and cancels", "CancelSignIn(", "escape")
        fake.tell("state 1 setup_not_finished")
        fake.tell("storage 1 full")
        self.settle()
        called("F5 checks the account", "CheckNow(", "f5")
        shot("storage-full")
        self.desktop.keys("ctrl+shift+slash")
        shot("shortcuts")
        self.desktop.keys("escape")
        # Qt holds shortcuts back while the dialog fades out.
        self.settle()

        # Settings, and signing out.
        self.desktop.keys("ctrl+comma")
        fake.wait_view("Settings")
        shot("settings-accounts")
        self.desktop.keys("right")
        shot("settings-about")
        self.desktop.keys("left")
        self.settle()
        fake.tell("sign-out no_secret_store not_running")
        # The account's name, Advanced, Sign out.
        self.desktop.keys("tab", "tab", "tab", "enter")
        shot("sign-out")
        called("Tab and Enter sign out", "SignOut(", "tab", "enter")
        shot("sign-out-failed")
        self.desktop.keys("escape")
        self.settle()
        fake.tell("sign-out ok")
        self.desktop.keys("enter")
        self.settle()
        called("signing out again works", "SignOut(", "tab", "enter")
        fake.wait_view("Welcome")
        shot("signed-out")
        self.check(f"[{tag}] the last account signed out shows the welcome page", True,
                   fake.ask("view"))

        # Accounts that cannot be loaded are never the welcome page.
        fake.tell("list-fails")
        shot("accounts-unavailable")
        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)
        secrets = [line for line in window.lines()
                   if "fakestatesecret" in line or "@example." in line]
        self.check(f"[{tag}] the log holds no sign-in address and no account address",
                   not secrets, secrets[0] if secrets else f"{len(window.lines())} lines read")

    def not_our_service(self, tag: str, scheme: str) -> None:
        """DESIGN §4.5's "Not our service" page, drawn on this desktop: a window that checks the
        daemon's owner, in a session without a systemd user manager, refuses it; **Try again**
        (Tab, Space) checks again and starts nothing."""
        with open(self.out / f"daemon-unchecked-{tag}.log", "w") as log:
            by_hand = subprocess.Popen([DAEMON], stdout=log, stderr=subprocess.STDOUT)
        self.hand_started.append(by_hand)
        wait_for(lambda: self.daemon_pid() == by_hand.pid, "the daemon started by hand")
        window = self.start_window(checked=True)
        window.wait_phase("NotOurService")
        refusals = re.findall(r"Err\(NotOurs\((.*?)\)\) \}", window.log.read_text())
        # NoSystemd; or, on a bus that gives no process fd, the check could not be made at all.
        self.check(f"[{tag}] without systemd the window refuses the daemon: 'Not our service'",
                   bool(refusals) and (refusals[-1] == "NoSystemd"
                                       or refusals[-1].startswith("CouldNotCheck(")),
                   f"refused: {refusals}")
        self.focus_check(window)
        self.desktop.park_pointer()
        self.settle()
        before = self.shot(f"{tag}-not-our-service")
        self.surface_check(before, scheme, f"[{tag}] not our service page")
        # Try again: the state machine reports retrying, then the new refusal.
        self.desktop.keys("tab", "space")
        window.wait_phase("NotOurService")
        window.wait_phase("NotOurService")
        self.check(f"[{tag}] Try again checks again and starts nothing",
                   len(re.findall(r"Err\(NotOurs\(", window.log.read_text())) == 2
                   and self.daemon_pid() == by_hand.pid,
                   f"daemon pid {self.daemon_pid()}")
        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)
        self.stop_daemon()
        by_hand.wait(TIMEOUT)

    def single_instance(self, tag: str) -> None:
        """DESIGN §4.1: one window per session. A second start, from a terminal or from the
        desktop's launcher, shows the open window (unminimised, raised, focused) and exits 0
        without a window of its own."""
        window = self.start_window()
        window.wait_phase("Running")
        self.focus_check(window)
        self.desktop.minimize()
        wait_for(lambda: (self.desktop.window_state() or {}).get("minimized"),
                 "the window to be minimised")

        def asked_count():
            return sum("another start asked to show the window" in line
                       for line in window.lines())

        def shown_count(how: str) -> int:
            return sum(f"shown for another start: {how}" in line for line in window.lines())

        def shown():
            state = self.desktop.window_state() or {}
            return not state.get("minimized", True) and state.get("focused", False)

        # From a terminal: no activation token. The window asks to be activated all the same
        # (Qt asks the compositor for a token of its own); the compositor's focus-stealing
        # prevention decides whether it comes forward or is marked as ready, as for every app
        # (DESIGN §16).
        started = time.monotonic()
        second = self.start_window()
        try:
            status = second.process.wait(TIMEOUT)
        except subprocess.TimeoutExpired:
            status = None
        took = time.monotonic() - started
        self.check(f"[{tag}] a second start exits 0 at once", status == 0 and took < 5,
                   f"exit status {status} after {took:.1f} s")
        self.check(f"[{tag}] the second start opens no window of its own",
                   not any("window started" in line for line in second.lines()),
                   second.log.name)
        second.handed_over = True
        wait_for(lambda: asked_count() == 1, "the open window to be asked to show itself")
        self.check(f"[{tag}] the open window is asked to show itself", True,
                   "its log: another start asked to show the window")
        wait_for(lambda: shown_count("no launch token, Qt asks for one") == 1,
                 "the window to ask the compositor to activate it")

        def answered():
            state = self.desktop.window_state() or {}
            return shown() or state.get("attention", False)

        try:
            wait_for(answered, "the compositor to answer the activation", timeout=5)
        except CheckFailed:
            pass
        state = self.desktop.window_state()
        self.check(f"[{tag}] a start from a terminal brings the window back or marks it ready",
                   answered(), f"compositor: {state}", fatal=False)
        if shown():
            self.desktop.park_pointer()
            self.settle()
            self.shot(f"{tag}-after-start-from-terminal")
        else:
            # Back to where the launcher's start begins.
            self.desktop.minimize()

        # From the launcher, with the compositor's activation token.
        if self.desktop.launch.__func__ is Desktop.launch:
            self.not_verified(f"[{tag}] a start from the launcher raises the open window",
                              "this harness has no launcher on this desktop that gives an "
                              "activation token")
        else:
            if not (self.desktop.window_state() or {}).get("minimized"):
                self.desktop.minimize()
            wait_for(lambda: (self.desktop.window_state() or {}).get("minimized"),
                     "the window to be minimised again")
            self.desktop.launch()
            wait_for(lambda: asked_count() == 2, "the launcher's start to reach the window")
            token = [line for line in window.lines()
                     if "another start asked to show the window" in line][-1]
            self.check(f"[{tag}] the launcher's start passes its activation token",
                       'activation_token="true"' in token, token[-120:], fatal=False)
            try:
                wait_for(lambda: shown_count("activated with its launch token") == 1,
                         "the window to activate itself with the token", timeout=5)
            except CheckFailed:
                pass
            self.check(f"[{tag}] the window activates itself with the launcher's token",
                       shown_count("activated with its launch token") == 1,
                       "window log: 'shown for another start: activated with its launch token'",
                       fatal=False)
            try:
                wait_for(shown, "the window to come back", timeout=5)
            except CheckFailed:
                pass
            self.check(f"[{tag}] a start from the launcher raises and focuses the open window",
                       shown(), f"compositor: {self.desktop.window_state()}", fatal=False)
            if shown():
                self.desktop.park_pointer()
                self.settle()
                self.shot(f"{tag}-after-start-from-launcher")
            self.check(f"[{tag}] still one window", len(self.window_pids()) == 1,
                       f"my-drive processes: {self.window_pids()}", fatal=False)
        self.focus_check(window)
        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)

        # The first start from the launcher: the window activates itself with the token.
        if self.desktop.launch.__func__ is not Desktop.launch:
            wait_for(lambda: not self.window_pids(), "every window to close")
            marker = "shown with the launch token it was started with"
            log = self.desktop.launch_log()
            before = log.read_text(errors="replace").count(marker) if log.exists() else 0
            self.desktop.launch()
            self.launched_windows += 1
            wait_for(lambda: self.desktop.window_state() is not None,
                     "the launcher's window to open")
            try:
                wait_for(lambda: log.read_text(errors="replace").count(marker) > before,
                         "the window to use its launch token", timeout=10)
            except CheckFailed:
                pass
            self.check(f"[{tag}] a window started from the launcher shows itself with its token",
                       log.read_text(errors="replace").count(marker) > before,
                       f"{log.name}: {marker!r}", fatal=False)
            try:
                wait_for(lambda: (self.desktop.window_state() or {}).get("focused"),
                         "the launcher's window to have the focus", timeout=10)
            except CheckFailed:
                pass
            self.check(f"[{tag}] a window started from the launcher has the focus",
                       bool((self.desktop.window_state() or {}).get("focused")),
                       f"compositor: {self.desktop.window_state()}", fatal=False)
            self.desktop.keys("ctrl+q")
            try:
                wait_for(lambda: not self.window_pids(), "the launcher's window to close",
                         timeout=10)
            except CheckFailed:
                # Not focused, so Ctrl+Q went elsewhere: the window must not outlive the check,
                # or every later start would hand over to it.
                for pid in self.window_pids():
                    os.kill(pid, signal.SIGTERM)
                wait_for(lambda: not self.window_pids(), "the launcher's window to stop")

    def window_pids(self) -> list[int]:
        found = subprocess.run(["pgrep", "-x", "my-drive"], capture_output=True, text=True)
        return [int(pid) for pid in found.stdout.split()]

    def remembered_size(self, tag: str) -> None:
        """DESIGN §4.1: the window opens at the size it was closed at, maximised if it was, and
        never larger than the screen."""
        state_file = Path(os.environ["HOME"]) / ".local/state/my-drive/window.toml"
        state_file.unlink(missing_ok=True)
        try:
            window = self.start_window()
            window.wait_phase("Running")
            self.focus_check(window)
            first = self.desktop.window_state()
            self.desktop.resize(1000, 700)
            wait_for(lambda: (self.desktop.window_state() or {}).get("width") == 1000,
                     "the compositor to resize the window")
            resized = self.desktop.window_state()
            time.sleep(0.5)
            self.desktop.keys("ctrl+w")
            window.process.wait(TIMEOUT)
            saved = state_file.read_text() if state_file.exists() else ""
            mode = oct(state_file.stat().st_mode & 0o777) if state_file.exists() else None
            self.check(f"[{tag}] closing the window remembers its size",
                       "maximized = false" in saved and mode == "0o600",
                       f"{saved!r}, mode {mode}")
            window = self.start_window()
            window.wait_phase("Running")
            self.focus_check(window)
            reopened = self.desktop.window_state()
            self.check(f"[{tag}] the window reopens at the size it was closed at",
                       reopened and (reopened["width"], reopened["height"])
                       == (resized["width"], resized["height"]),
                       f"first {first}, resized {resized}, reopened {reopened}")

            # Maximised: reopens maximised, and returns to the remembered size.
            self.desktop.maximize()
            wait_for(lambda: (self.desktop.window_state() or {}).get("maximized"),
                     "the window to be maximised")
            time.sleep(0.5)
            self.desktop.keys("ctrl+w")
            window.process.wait(TIMEOUT)
            saved = state_file.read_text()
            self.check(f"[{tag}] a maximised window keeps its normal size",
                       "maximized = true" in saved
                       and re.search(r"(?m)^width = (\d+)$", saved) is not None
                       and int(re.search(r"(?m)^width = (\d+)$", saved)[1]) < 1280,
                       repr(saved))
            window = self.start_window()
            window.wait_phase("Running")
            self.focus_check(window)
            wait_for(lambda: (self.desktop.window_state() or {}).get("maximized"),
                     "the window to open maximised", timeout=10)
            self.check(f"[{tag}] the window reopens maximised", True,
                       f"compositor: {self.desktop.window_state()}")
            self.desktop.park_pointer()
            self.settle()
            self.shot(f"{tag}-reopened-maximised")
            self.desktop.keys("ctrl+q")
            window.process.wait(TIMEOUT)

            # Larger than the screen: shrunk to fit.
            state_file.write_text("width = 5000\nheight = 4000\n")
            window = self.start_window()
            window.wait_phase("Running")
            self.focus_check(window)
            fitted = self.desktop.window_state()
            line = next((line for line in window.lines()
                         if "the window opens with its remembered size" in line), "")
            self.check(f"[{tag}] a remembered size larger than the screen is shrunk to fit",
                       fitted is not None and fitted["width"] <= 1280
                       and fitted["height"] <= 800,
                       f"compositor: {fitted}; window log: {line[-100:]}")
            self.desktop.keys("ctrl+q")
            window.process.wait(TIMEOUT)
            # Fitted by the window and by the compositor (GNOME's Mutter also maximises a window
            # that large as it maps it), never resized by the user: what was remembered stays
            # (the size chosen on a larger monitor is not lost, and it is not made maximised).
            saved = state_file.read_text() if state_file.exists() else ""
            self.check(f"[{tag}] a window fitted to the screen and closed keeps the remembered size",
                       "width = 5000" in saved and "height = 4000" in saved
                       and "maximized = false" in saved, repr(saved))
        finally:
            # The other scenarios open the window at its default size.
            state_file.unlink(missing_ok=True)

    def launcher_timeout(self) -> None:
        """`kwin-launch` against a compositor that takes the connection and never answers: it
        gives up after its 5 seconds, says so, and does not run the program."""
        path = Path(tempfile.mkdtemp()) / "silent"
        with socket.socket(socket.AF_UNIX) as silent:
            silent.bind(str(path))
            silent.listen(1)
            started = time.monotonic()
            try:
                result = subprocess.run(
                    ["kwin-launch", APP_ID, "echo", "the program ran"], capture_output=True,
                    text=True, timeout=20, env=dict(os.environ, WAYLAND_DISPLAY=str(path)))
                status, output = result.returncode, result.stdout + result.stderr
            except subprocess.TimeoutExpired:
                status, output = None, "still waiting after 20 s"
            took = time.monotonic() - started
        self.check("kwin-launch gives up on a compositor that never answers",
                   status == 1 and 4.5 <= took < 8 and "did not answer within" in output
                   and "the program ran" not in output,
                   f"exit status {status} after {took:.1f} s: {output.strip()}", fatal=False)

    def compositor_restart(self, tag: str) -> None:
        """DESIGN §4.1: the window binds xdg-activation for each activation and keeps no Wayland
        object between activations, so after the compositor crashes and its wrapper starts it
        again (Qt reconnects with `QT_WAYLAND_RECONNECT=1`) a start from the launcher still
        activates the open window with its token. KDE only: Plasma's wrapper restarts KWin."""
        window = self.start_window({"QT_WAYLAND_RECONNECT": "1"})
        window.wait_phase("Running")
        self.focus_check(window)
        marker = "shown for another start: activated with its launch token"

        def shown_count() -> int:
            return sum(marker in line for line in window.lines())

        before = shown_count()
        size_before = self.desktop.window_state()
        self.desktop.restart_compositor()
        try:
            wait_for(lambda: self.desktop.window_state() is not None,
                     "the window to reconnect to the new KWin", timeout=30)
        except CheckFailed:
            pass
        after = self.desktop.window_state()
        self.check(f"[{tag}] the window survives a compositor restart and reconnects",
                   window.process.poll() is None and after is not None,
                   f"compositor: {after}, exit status {window.process.poll()}")
        # While Qt has no compositor it stands in a placeholder screen with no area; the window
        # is not fitted to it.
        self.check(f"[{tag}] the window keeps its size through the restart",
                   after is not None and size_before is not None
                   and (after["width"], after["height"])
                   == (size_before["width"], size_before["height"]),
                   f"before: {size_before}, after: {after}")
        self.desktop.minimize()
        wait_for(lambda: (self.desktop.window_state() or {}).get("minimized"),
                 "the window to be minimised")
        self.desktop.launch()
        try:
            wait_for(lambda: shown_count() > before, "the window to activate itself with the "
                     "token after the restart", timeout=10)
        except CheckFailed:
            pass
        self.check(f"[{tag}] after the restart a launcher's start still activates the window "
                   "with its token", shown_count() > before, f"window log: {marker!r}")
        try:
            wait_for(lambda: (self.desktop.window_state() or {}).get("focused"),
                     "the window to come back", timeout=10)
        except CheckFailed:
            pass
        state = self.desktop.window_state() or {}
        self.check(f"[{tag}] after the restart the window is raised and focused",
                   not state.get("minimized", True) and state.get("focused", False),
                   f"compositor: {state}")
        self.close_window(window)

    def text_scale(self, scheme: str, scale: float, desktop_name: str) -> None:
        """The window reads the desktop's text scale at start and follows a change."""
        self.desktop.set_appearance(scheme, scale)
        time.sleep(1.0)
        window = self.start_window()
        window.wait_phase("Running")
        appearance = wait_for(lambda: window.appearances(), "the window to log its appearance")
        self.check(f"[{scheme}] {desktop_name} text scale {scale} reaches the window",
                   abs(appearance[0][1] - scale) < 0.01, f"window log: {appearance[0]}")
        self.desktop.park_pointer()
        self.settle()
        self.shot(f"{scheme}-running-text-scale-{scale}")
        if not self.desktop.follows_live:
            self.not_verified(f"[{scheme}] the window follows text scale and light/dark live",
                              self.desktop.follows_live_note)
        else:
            # A change while the window is open.
            self.desktop.set_appearance_live(scheme, 1.0)
            wait_for(lambda: len(window.appearances()) > 1
                     and window.appearances()[-1][1] == 1.0,
                     "the window to follow the text scale back to 1.0")
            self.check(f"[{scheme}] the window follows a text scale change live", True,
                       f"window log: {window.appearances()[-1]}")
            # And light/dark while it is open.
            other = "dark" if scheme == "light" else "light"
            self.desktop.set_appearance_live(other, 1.0)
            wait_for(lambda: window.appearances()[-1][0].lower() == other,
                     f"the window to follow the switch to {other}")
            self.desktop.park_pointer()
            self.settle()
            image = self.shot(f"{other}-running-after-live-switch")
            self.surface_check(image, other, f"[{scheme} -> {other}] live switch")
        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)
        self.desktop.set_appearance(scheme, 1.0)

    def decoration_shot(self, scheme: str, decoration: str | None) -> Image.Image:
        """A screenshot of the frame Qt draws with one decoration plugin (None: with the one Qt
        picks), taken once the window has the focus and its frame is drawn that way: only such
        frames can be compared."""
        window = self.start_window({"QT_WAYLAND_DECORATION": decoration} if decoration else None)
        window.wait_phase("Running")
        self.desktop.park_pointer()
        self.settle()
        name = f"{scheme}-frame-{decoration or 'default'}"
        probe = self.out / f"{name}-probe.png"

        def drawn_active():
            if not (self.desktop.window_state() or {}).get("focused"):
                return None
            self.desktop.window_screenshot(probe)
            image = Image.open(probe).convert("RGB")
            return image if title_contrast(image) >= ACTIVE_TITLE_CONTRAST else None

        try:
            image = wait_for(drawn_active, f"the {name} window to be active and drawn so")
        except CheckFailed as failure:
            self.shot(name, window=False)
            self.check(f"[{scheme}] the {decoration or 'default'} frame is drawn active", False,
                       str(failure))
        self.shot(name, window=False)
        probe.rename(self.out / f"{self.shots:02d}-{name}.png")
        self.desktop.keys("ctrl+q")
        window.process.wait(TIMEOUT)
        return image

    def default_decoration(self, scheme: str) -> None:
        """Which decoration plugin Qt picks by itself on GNOME: the frames are compared."""
        default = self.decoration_shot(scheme, None)
        frames = {name: self.decoration_shot(scheme, name) for name in ("adwaita", "bradient")}

        def same_frame(image: Image.Image) -> bool:
            if image.size != default.size:
                return False
            # The frame's title bar: the top 40 rows without the title in the middle, which Qt
            # centres one pixel to either side; at most 1 % of the pixels may differ.
            side = (image.width - 200) // 2
            differing = 0
            for box in ((0, 0, side, 40), (image.width - side, 0, image.width, 40)):
                difference = ImageChops.difference(image.crop(box), default.crop(box)).convert("L")
                differing += difference.point(lambda v: 255 if v > 8 else 0).histogram()[255]
            return differing <= 0.01 * 2 * side * 40

        picked = [name for name, image in frames.items() if same_frame(image)]
        self.check(f"[{scheme}] Qt picks the adwaita frame on GNOME by itself",
                   picked == ["adwaita"], f"default frame matches: {picked or 'none'}",
                   fatal=False)

    def cleanup(self) -> None:
        for window in self.opened:
            if window.process.poll() is None:
                window.process.terminate()
                try:
                    window.process.wait(10)
                except subprocess.TimeoutExpired:
                    window.process.kill()
        for process in self.hand_started:
            if process.poll() is None:
                process.terminate()
        # Windows the desktop's launcher started (single instance), which this run holds no
        # handle to.
        for pid in self.window_pids():
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        try:
            self.stop_daemon()
        except Exception:  # noqa: BLE001 - best effort at the end
            pass


def environment(out: Path) -> dict:
    """What the run ran on: the image and its base (passed by run.sh), the Qt the window used,
    and every package of the image, listed in packages.txt next to results.json."""
    packages = subprocess.run(["rpm", "-qa"], capture_output=True, text=True, check=True)
    listed = sorted(packages.stdout.splitlines())
    (out / "packages.txt").write_text("\n".join(listed) + "\n")
    qt = subprocess.run(["rpm", "-q", "qt6-qtbase"], capture_output=True, text=True, check=True)
    return {
        "image": os.environ.get("MY_DRIVE_IMAGE") or "unknown",
        "base image": os.environ.get("MY_DRIVE_BASE_IMAGE") or "unknown",
        "qt6-qtbase": qt.stdout.strip(),
        "packages": f"{len(listed)}, in packages.txt",
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--desktop", choices=["gnome", "kde"], required=True)
    parser.add_argument("--out", type=Path, default=Path("/out"))
    parser.add_argument("--schemes", default="light,dark",
                        choices=["light,dark", "dark,light", "light", "dark"], metavar="SCHEMES",
                        help="the colour schemes to run the scenarios in, in this order: "
                             "light,dark (the default), dark,light, light or dark")
    parser.add_argument("--decoration", default=None,
                        help="QT_WAYLAND_DECORATION for the window (GNOME); unset: Qt's choice")
    parser.add_argument("--qt-logging", default=None,
                        help="QT_LOGGING_RULES for the window, to see what Qt does with the keys")
    parser.add_argument("--only", default=None, choices=["accounts", "default_decoration"],
                        help="only this scenario, while working on it; a milestone needs them all")
    args = parser.parse_args()

    out = args.out / args.desktop
    out.mkdir(parents=True, exist_ok=True)
    desktop = Gnome(out) if args.desktop == "gnome" else Kde(out)
    run = Run(desktop, out, args.decoration, args.qt_logging)
    schemes = [scheme for scheme in args.schemes.split(",") if scheme]
    status = 0
    try:
        run.results.append({"check": "environment", "passed": True,
                            "detail": json.dumps({**environment(out), **desktop.describe()})})
        run.monitor = BusMonitor(out)
        desktop.start(schemes[0], 1.0)
        run.desktop_entry_check()
        for scheme in schemes:
            desktop.set_appearance(scheme, 1.0)
            time.sleep(1.0)
            scenarios = (run.scenarios, run.accounts, run.single_instance, run.remembered_size)
            for scenario in scenarios if args.only is None else (getattr(run, args.only),):
                try:
                    scenario(scheme)
                except CheckFailed as failure:
                    if not run.results or run.results[-1]["passed"] is not False:
                        # A wait ran out: a failure too, not only a line in the output.
                        run.results.append({"check": f"[{scheme}] {scenario.__name__}",
                                            "passed": False, "detail": str(failure)})
                    print(f"{scenario.__name__} in {scheme} stopped: {failure}", flush=True)
                    status = 1
                    run.cleanup()
        for scheme in schemes if args.only is None else ():
            try:
                run.text_scale(scheme, 1.5, args.desktop)
            except CheckFailed as failure:
                if not run.results or run.results[-1]["passed"] is not False:
                    run.results.append({"check": f"[{scheme}] text scale", "passed": False,
                                        "detail": str(failure)})
                print(f"text scale in {scheme} stopped: {failure}", flush=True)
                status = 1
                run.cleanup()
        if args.desktop == "kde" and args.only is None:
            run.launcher_timeout()
            try:
                run.compositor_restart(schemes[-1])
            except CheckFailed as failure:
                if not run.results or run.results[-1]["passed"] is not False:
                    run.results.append({"check": "compositor restart", "passed": False,
                                        "detail": str(failure)})
                status = 1
                run.cleanup()
        if args.desktop == "gnome" and args.only is None:
            # With --only default_decoration it ran above, as the one scenario.
            for scheme in schemes:
                desktop.set_appearance(scheme, 1.0)
                time.sleep(1.0)
                try:
                    run.default_decoration(scheme)
                except CheckFailed as failure:
                    print(f"frames in {scheme} stopped: {failure}", flush=True)
                    status = 1
                    run.cleanup()
    except CheckFailed as failure:
        # A fatal check outside a scenario (the desktop entry, or a wait while starting).
        print(f"stopped: {failure}", flush=True)
        if not run.results or run.results[-1]["passed"] is not False:
            run.results.append({"check": "start", "passed": False, "detail": str(failure)})
        status = 1
    except HarnessError as problem:
        print(f"harness error: {problem}", file=sys.stderr, flush=True)
        status = 2
    except Exception:  # noqa: BLE001 - report anything unexpected as a harness error
        traceback.print_exc()
        status = 2
    finally:
        # Each step on its own: one that fails is a harness error, and the rest still run, so
        # results.json is always written.
        def summary():
            if run.windows and run.monitor is not None:
                run.registrations_summary()

        def stop_monitor():
            if run.monitor is not None:
                run.monitor.stop()

        for step in (run.cleanup, summary, stop_monitor, desktop.stop):
            try:
                step()
            except Exception:  # noqa: BLE001 - keep going to results.json
                print(f"harness error while finishing ({getattr(step, '__name__', step)}):",
                      file=sys.stderr, flush=True)
                traceback.print_exc()
                status = 2
        if any(result["passed"] is False for result in run.results) and status == 0:
            status = 1
        (out / "results.json").write_text(json.dumps(run.results, indent=2) + "\n")
    print(f"{sum(r['passed'] is True for r in run.results)} passed, "
          f"{sum(r['passed'] is False for r in run.results)} failed, "
          f"{sum(r['passed'] is None for r in run.results)} not verified", flush=True)
    return status


if __name__ == "__main__":
    sys.exit(main())
