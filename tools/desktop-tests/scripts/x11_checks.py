#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Checks the my-drive window's X11 path under Xvfb and Openbox (DESIGN §4.1).

Runs as the test user inside the X11 test container (x11.Containerfile), started by run.sh through
entrypoint.sh on a fresh session bus. It starts Xvfb on :1 (1280×800) and Openbox, then runs the
window (`QT_QPA_PLATFORM=xcb`) and checks, over the X protocol:

1. a start with `DESKTOP_STARTUP_ID` (a launcher's startup id, with an X server time): the window
   carries the id as `_NET_STARTUP_ID` (Qt puts it on the window's client leader, the window
   named by `WM_CLIENT_LEADER`, until the window is mapped, then removes it), and the startup
   sequence is ended with the standard `remove: ID=…` message, in 20-byte
   `_NET_STARTUP_INFO_BEGIN`/`_NET_STARTUP_INFO` client messages on the root window; the id is
   taken out of the environment before Qt starts, so this shows the window's own path
   (`setstartupid`) works;
2. single instance: with the window minimised, a second start with its own startup id exits 0
   within 5 seconds, the window is shown again (`WM_STATE` normal), and the second start's
   sequence is ended with its own `remove` message; the window is then active, or, where the
   window manager's focus rules say no, marked as demanding attention (both are recorded); a
   third start without an id exits 0 too, and a start whose id carries a time far in the future
   does not lend the window that time (its `_NET_WM_USER_TIME` stays the X server's);
3. size memory: a size the window manager gives the window (as when the user drags its edge) is
   written to `window.toml` when the window closes, and the next start opens at it; a window
   maximised and closed opens maximised, keeps the normal size, and returns to it when
   un-maximised. On X11 Qt can report the maximised size before the state, the order the
   window's tracker has to see through;
4. the owner check: the same program holding the name from another user namespace, as from a
   container, is sent nothing, and the start opens its own window;
5. the account screens (DESIGN §15) with key events sent through XTEST, against the daemon with
   made-up accounts: a failed and a good sign-in, Settings, and signing out.

Exit status: 0 every check passed, 1 a check failed, 2 the harness itself could not run.
"""

from __future__ import annotations

import argparse
import json
import os
import select
import signal
import subprocess
import sys
import threading
import time
import traceback
from pathlib import Path

from Xlib import X, XK, Xatom, display, error, protocol
from Xlib.ext import xtest

DISPLAY = ":1"
SCREEN = (1280, 800)
WINDOW = "/opt/my-drive/bin/my-drive"
FAKE_DAEMON = "/opt/my-drive/bin/fake_daemon"
# A debug build accepts a daemon systemd does not vouch for with this set to 1.
DEVELOPMENT_VARIABLE = "MY_DRIVE_DEV_UNCHECKED_DAEMON"
OUT = Path("/out/x11")
STATE = Path.home() / ".local/state"
TIMEOUT = 30.0
RESULTS: list[dict] = []

# ICCCM WM_STATE values.
NORMAL_STATE = 1
ICONIC_STATE = 3


class CheckFailed(Exception):
    """A check failed; the scenario stops."""


def refuse_outside_container() -> None:
    """Exits with status 2 unless this runs in the X11 test container started by run.sh."""
    if not Path("/run/.containerenv").exists() or os.environ.get("MY_DRIVE_DESKTOP_TESTS") != "1":
        print("x11_checks.py: refusing to run outside the X11 test container started by run.sh "
              "(needs /run/.containerenv and MY_DRIVE_DESKTOP_TESTS=1)", file=sys.stderr)
        sys.exit(2)


def check(name: str, passed: bool | None, detail: str = "", fatal: bool = True) -> None:
    RESULTS.append({"check": name, "passed": passed, "detail": detail})
    verdict = {True: "PASS", False: "FAIL", None: "NOT VERIFIED"}[passed]
    print(f"{verdict}  {name}" + (f"  ({detail})" if detail else ""), flush=True)
    if passed is False and fatal:
        raise CheckFailed(f"{name}: {detail}")


def wait_for(predicate, what: str, timeout: float = TIMEOUT, interval: float = 0.1):
    deadline = time.monotonic() + timeout
    while True:
        value = predicate()
        if value:
            return value
        if time.monotonic() > deadline:
            raise CheckFailed(f"timed out after {timeout:.0f} s waiting for {what}")
        time.sleep(interval)


# --- the X server and the window manager ----------------------------------------------------------

class Session:
    """Xvfb and Openbox, and a connection to ask the X server with."""

    def __init__(self) -> None:
        self.processes: list[subprocess.Popen] = []

    def start(self) -> None:
        log = open(OUT / "xvfb.log", "w")  # noqa: SIM115 - lives as long as the server
        self.processes.append(subprocess.Popen(
            ["Xvfb", DISPLAY, "-screen", "0", f"{SCREEN[0]}x{SCREEN[1]}x24", "-nolisten", "tcp",
             "-noreset"], stdout=log, stderr=subprocess.STDOUT))
        socket = Path(f"/tmp/.X11-unix/X{DISPLAY[1:]}")
        wait_for(socket.exists, "Xvfb's socket")
        self.x = display.Display(DISPLAY)
        self.root = self.x.screen().root
        log = open(OUT / "openbox.log", "w")  # noqa: SIM115 - lives as long as the manager
        self.processes.append(subprocess.Popen(["openbox", "--sm-disable"], stdout=log,
                                               stderr=subprocess.STDOUT))
        wait_for(lambda: self.property(self.root, "_NET_SUPPORTING_WM_CHECK"),
                 "Openbox to manage the screen")
        check("Xvfb and Openbox run", True,
              f"{SCREEN[0]}×{SCREEN[1]}, {self.x.get_display_name()}")

    def stop(self) -> None:
        for process in reversed(self.processes):
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()

    def atom(self, name: str) -> int:
        return self.x.intern_atom(name)

    def property(self, window, name: str):
        """The value of a property, or None."""
        try:
            value = window.get_full_property(self.atom(name), X.AnyPropertyType)
        except error.BadWindow:
            return None
        return None if value is None else value.value

    def server_time(self) -> int:
        """The X server's current time, from a property change on a window of our own."""
        window = self.root.create_window(0, 0, 1, 1, 0, X.CopyFromParent,
                                         event_mask=X.PropertyChangeMask)
        window.change_property(self.atom("MY_DRIVE_TIME"), Xatom.STRING, 8, b"t")
        self.x.flush()
        try:
            while True:
                event = self.x.next_event()
                # Destroying the window of an earlier call sent a "deleted" event for the same
                # property, with an older time and, as ids are reused, perhaps the same window.
                if (event.type == X.PropertyNotify and event.window == window
                        and event.state == X.PropertyNewValue):
                    return event.time
        finally:
            window.destroy()
            self.x.flush()

    def client_message(self, window, name: str, data: list[int]) -> None:
        """Sends an EWMH or ICCCM request about `window` to the root window."""
        event = protocol.event.ClientMessage(
            window=window, client_type=self.atom(name), data=(32, (data + [0] * 5)[:5]))
        self.root.send_event(event, event_mask=X.SubstructureRedirectMask
                             | X.SubstructureNotifyMask)
        self.x.flush()

    def windows_of(self, pid: int) -> list:
        """The managed windows of process `pid` (Openbox's _NET_CLIENT_LIST, _NET_WM_PID)."""
        found = []
        for window_id in self.property(self.root, "_NET_CLIENT_LIST") or []:
            window = self.x.create_resource_object("window", window_id)
            pids = self.property(window, "_NET_WM_PID")
            if pids is not None and pid in list(pids):
                found.append(window)
        return found

    def wm_state(self, window) -> int | None:
        value = self.property(window, "WM_STATE")
        return None if not value else int(value[0])

    def net_wm_state(self, window) -> set[str]:
        atoms = self.property(window, "_NET_WM_STATE") or []
        return {self.x.get_atom_name(atom) for atom in atoms}

    def user_time(self, window) -> int | None:
        """The time of the last user action the window tells the window manager."""
        value = self.property(window, "_NET_WM_USER_TIME")
        if not value:
            other = self.property(window, "_NET_WM_USER_TIME_WINDOW")
            if other:
                value = self.property(
                    self.x.create_resource_object("window", int(other[0])), "_NET_WM_USER_TIME")
        return None if not value else int(value[0])

    def size(self, window) -> tuple[int, int]:
        geometry = window.get_geometry()
        return geometry.width, geometry.height

    def active(self) -> int | None:
        value = self.property(self.root, "_NET_ACTIVE_WINDOW")
        return None if not value else int(value[0])

    def screenshot(self, window, name: str) -> None:
        """The window's content as a binary PPM in the output folder, once it has drawn
        something (a freshly mapped window is one colour until Qt Quick's first frame)."""
        width, height = self.size(window)

        def grab() -> bytes | None:
            image = window.get_image(0, 0, width, height, X.ZPixmap, 0xFFFFFFFF)
            data = image.data if isinstance(image.data, bytes) else bytes(image.data)
            return data if len(set(data[offset:offset + 3] for offset in
                                   range(0, len(data), 4 * 97))) > 1 else None

        data = wait_for(grab, f"the window to draw ({name})", timeout=10, interval=0.25)
        pixels = bytearray()
        for offset in range(0, width * height * 4, 4):
            blue, green, red = data[offset], data[offset + 1], data[offset + 2]
            pixels += bytes((red, green, blue))
        (OUT / name).write_bytes(f"P6 {width} {height} 255\n".encode() + bytes(pixels))


class StartupMessages:
    """Every startup-notification message sent to the root window, in its own connection and
    thread: client messages of type _NET_STARTUP_INFO_BEGIN and _NET_STARTUP_INFO, 20 bytes each,
    joined per sending window until the terminating NUL. Also every `_NET_STARTUP_ID` a new
    top-level window carries: each window the X server creates under the root is watched from
    its CreateNotify on, and read at once, so a value set before the watch began is seen too."""

    def __init__(self) -> None:
        self.x = display.Display(DISPLAY)
        root = self.x.screen().root
        root.change_attributes(event_mask=X.PropertyChangeMask | X.SubstructureNotifyMask)
        self.begin = self.x.intern_atom("_NET_STARTUP_INFO_BEGIN")
        self.more = self.x.intern_atom("_NET_STARTUP_INFO")
        self.startup_id = self.x.intern_atom("_NET_STARTUP_ID")
        self.x.flush()
        self.messages: list[str] = []
        # (window id, _NET_STARTUP_ID) for every value seen on a window.
        self.ids: list[tuple[int, str]] = []
        self.pieces: list[tuple[int, int]] = []
        self.partial: dict[int, bytes] = {}
        self.lock = threading.Lock()
        self.stopping = False
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self) -> None:
        while not self.stopping:
            readable, _, _ = select.select([self.x.fileno()], [], [], 0.2)
            if not readable and not self.x.pending_events():
                continue
            while self.x.pending_events():
                event = self.x.next_event()
                if event.type == X.CreateNotify:
                    try:
                        event.window.change_attributes(event_mask=X.PropertyChangeMask)
                        self.read_id(event.window)
                    except error.BadWindow:
                        pass
                    continue
                if event.type == X.PropertyNotify and event.atom == self.startup_id:
                    self.read_id(event.window)
                    continue
                if event.type != X.ClientMessage or event.client_type not in (self.begin,
                                                                               self.more):
                    continue
                form, data = event.data
                data = bytes(data)
                with self.lock:
                    self.pieces.append((form, len(data)))
                    if event.client_type == self.begin:
                        self.partial[event.window] = b""
                    text = self.partial.get(event.window, b"") + data
                    if b"\0" in text:
                        self.messages.append(text.split(b"\0", 1)[0].decode("utf-8", "replace"))
                        self.partial.pop(event.window, None)
                    else:
                        self.partial[event.window] = text

    def read_id(self, window) -> None:
        try:
            value = window.get_full_property(self.startup_id, X.AnyPropertyType)
        except error.BadWindow:
            return
        if value is not None:
            with self.lock:
                self.ids.append((window.id, bytes(value.value).decode("utf-8", "replace")))

    def windows_with_id(self, startup_id: str) -> set[int]:
        with self.lock:
            return {window for window, value in self.ids if value == startup_id}

    def find(self, text: str) -> str | None:
        with self.lock:
            return next((message for message in self.messages if text in message), None)

    def stop(self) -> None:
        self.stopping = True
        self.thread.join(timeout=2)


# --- the window ---------------------------------------------------------------------------------

class Window:
    """A my-drive process, its log in the output folder."""

    count = 0
    every: list[Window] = []

    def __init__(self, startup_id: str | None = None, prefix: list[str] | None = None) -> None:
        Window.count += 1
        self.log_path = OUT / f"window-{Window.count}.log"
        environment = {key: value for key, value in os.environ.items()
                       if key not in ("DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN",
                                      "WAYLAND_DISPLAY")}
        environment.update({
            "QT_QPA_PLATFORM": "xcb",
            "MY_DRIVE_LOG": "info,my_drive=debug",
            "XDG_STATE_HOME": str(STATE),
        })
        if startup_id is not None:
            environment["DESKTOP_STARTUP_ID"] = startup_id
        self.log = open(self.log_path, "w")  # noqa: SIM115 - closed in wait/stop
        self.started = time.monotonic()
        self.process = subprocess.Popen([*(prefix or []), WINDOW], env=environment, stdout=self.log,
                                        stderr=subprocess.STDOUT)
        Window.every.append(self)

    @classmethod
    def stop_all(cls) -> None:
        """Ends every window still running (after a scenario stopped half-way), so the next
        scenario starts with none and the X server is never stopped under a window."""
        for window in cls.every:
            window.stop()
        cls.every.clear()

    def text(self) -> str:
        return self.log_path.read_text(errors="replace")

    def said(self, text: str) -> bool:
        return text in self.text()

    def line(self, text: str) -> str:
        return next(line for line in self.text().splitlines() if text in line)

    def wait(self, timeout: float = TIMEOUT) -> int:
        try:
            return self.process.wait(timeout=timeout)
        finally:
            self.log.flush()

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        if not self.log.closed:
            self.log.close()


def started(session: Session, startup_id: str | None = None) -> tuple[Window, object]:
    """Starts a window that is to hold the name, and its managed X window once it is shown."""
    window = Window(startup_id)
    wait_for(lambda: window.said("window started") or window.process.poll() is not None,
             "the window to start")
    if window.process.poll() is not None:
        raise CheckFailed(f"the window exited with {window.process.returncode}: "
                          f"{window.text()[-2000:]}")
    managed = wait_for(lambda: session.windows_of(window.process.pid), "the window to be mapped")
    # What happens before the first frame is the window system's doing, not the user's, and is
    # not remembered (DESIGN §4.1): the checks act as a user, so after it.
    wait_for(lambda: window.said("the window's first frame is shown"), "the first frame")
    return window, managed[0]


def closed(session: Session, window: Window, managed) -> None:
    """Closes the window as the frame's close button does, and waits for the process to end."""
    session.client_message(managed, "_NET_CLOSE_WINDOW", [X.CurrentTime, 2])
    status = window.wait()
    check("the window closes through the window manager and exits 0", status == 0,
          f"exit status {status}")


def remembered() -> str:
    path = STATE / "my-drive" / "window.toml"
    return path.read_text() if path.exists() else ""


# --- the checks -----------------------------------------------------------------------------------

def startup_and_single_instance(session: Session, messages: StartupMessages) -> None:
    launched = session.server_time()
    first_id = f"my-drive-x11-first_TIME{launched}"
    window, managed = started(session, first_id)
    user_time = session.user_time(managed)
    check("the window's user time is its own launch's",
          user_time is not None and launched <= user_time <= session.server_time(),
          f"_NET_WM_USER_TIME {user_time}, launched at {launched}")
    leader = session.property(managed, "WM_CLIENT_LEADER")
    carriers = {managed.id} | ({int(leader[0])} if leader else set())
    seen_on = messages.windows_with_id(first_id)
    check("the window carries its launch id as _NET_STARTUP_ID", bool(seen_on & carriers),
          f"seen on {sorted(hex(w) for w in seen_on)}, window {hex(managed.id)}, client leader "
          f"{hex(int(leader[0])) if leader else None}")
    removed = wait_for(lambda: messages.find(first_id), "the first start's remove message",
                       timeout=10)
    check("the launcher's startup sequence is ended with a remove message",
          removed in (f"remove: ID={first_id}", f'remove: ID="{first_id}"'), removed)
    session.screenshot(managed, "window-first.ppm")

    # Minimised, as the user would.
    session.client_message(managed, "WM_CHANGE_STATE", [ICONIC_STATE])
    wait_for(lambda: session.wm_state(managed) == ICONIC_STATE, "the window to be minimised")
    check("the window is minimised (WM_STATE iconic)", True)

    second_id = f"my-drive-x11-second_TIME{session.server_time()}"
    second = Window(second_id)
    status = second.wait(timeout=10)
    took = time.monotonic() - second.started
    check("a second start exits 0 within 5 seconds", status == 0 and took < 5,
          f"status {status}, {took:.2f} s")
    check("the second start handed over and showed nothing",
          second.said("the window that is already open was asked to show itself")
          and not second.said("window started"))
    second.stop()
    wait_for(lambda: window.said("another start asked to show the window"),
             "the window to hear the second start")
    asked = window.line("another start asked to show the window")
    check("the window received the second start's startup id", 'startup_id="true"' in asked,
          asked)
    wait_for(lambda: session.wm_state(managed) == NORMAL_STATE, "the window to be shown again")
    check("the window is shown again (WM_STATE normal)", True)
    removed = wait_for(lambda: messages.find(second_id), "the second start's remove message",
                       timeout=10)
    check("the second start's sequence is ended by the open window",
          removed == f'remove: ID="{second_id}"', removed)
    with messages.lock:
        pieces = set(messages.pieces)
    check("startup messages are sent in 20-byte pieces of format 8", pieces == {(8, 20)},
          str(sorted(pieces)))
    shown = wait_for(lambda: window.said("shown for another start"), "the window's own line")
    check("the window says how it was shown", "raised and activated on X11" in window.line(
        "shown for another start"), window.line("shown for another start"))
    time.sleep(0.5)
    active = session.active() == managed.id
    attention = "_NET_WM_STATE_DEMANDS_ATTENTION" in session.net_wm_state(managed)
    check("the window is active, or marked as demanding attention by the window manager",
          active or attention,
          "active" if active else "demands attention (the window manager's focus rules)")
    del shown

    third = Window()
    status = third.wait(timeout=10)
    check("a start without a launch id exits 0 too", status == 0, f"status {status}")
    third.stop()

    # A start whose id claims a time far in the future: it comes from another program, so the
    # window never uses it, or any start could take the focus whenever it likes.
    session.client_message(managed, "WM_CHANGE_STATE", [ICONIC_STATE])
    wait_for(lambda: session.wm_state(managed) == ICONIC_STATE,
             "the window to be minimised again")
    before = session.user_time(managed)
    future = session.server_time() + 100_000_000
    future_id = f"my-drive-x11-future_TIME{future}"
    fourth = Window(future_id)
    status = fourth.wait(timeout=10)
    fourth.stop()
    wait_for(lambda: messages.find(future_id), "the fourth start's remove message", timeout=10)
    wait_for(lambda: session.wm_state(managed) == NORMAL_STATE,
             "the window to be shown for the fourth start")
    time.sleep(0.5)
    after, now = session.user_time(managed), session.server_time()
    check("a later start's own time is never used to take the focus",
          status == 0 and after is not None and after <= now,
          f"_NET_WM_USER_TIME {before} before and {after} after, the start's {future}, "
          f"the X server's {now}")
    closed(session, window, managed)
    window.stop()


def owner_in_a_container(session: Session) -> None:
    """The same program holding the name from another user namespace, as from a container, is not
    handed over to: the start sends it nothing and opens its own window."""
    inside = Window(prefix=["unshare", "--user", "--map-current-user"])
    wait_for(lambda: inside.said("the window holds its application id")
             or inside.process.poll() is not None, "the window in a user namespace to hold the name")
    check("a window in another user namespace holds the application id",
          inside.process.poll() is None, inside.text()[-300:] if inside.process.poll() is not None
          else "started with unshare --user")
    wait_for(lambda: inside.said("window started"), "the window in a user namespace to start")
    window, managed = started(session, "my-drive-x11-secret_TIME1")
    refused = window.said("is not my-drive's window; nothing is sent to it")
    line = window.line("nothing is sent to it") if refused else window.text()[-500:]
    check("a start refuses it, says why and opens its own window",
          refused and "user namespace" in line, line)
    check("nothing was sent to it", not inside.said("another start asked to show the window"))
    closed(session, window, managed)
    window.stop()
    inside.stop()


def size_memory(session: Session) -> None:
    window, managed = started(session)
    opened = session.size(managed)
    check("the window opens at the default size", opened == (820, 600), f"{opened}")
    # As when the user drags the frame's edge: the window manager resizes the window.
    flags = (1 << 10) | (1 << 11) | (2 << 12)
    session.client_message(managed, "_NET_MOVERESIZE_WINDOW", [flags, 0, 0, 900, 640])
    wait_for(lambda: session.size(managed) == (900, 640), "the window to be resized")
    check("the window manager resized the window", True, "900×640")
    closed(session, window, managed)
    window.stop()
    text = remembered()
    check("the size given is remembered",
          "width = 900" in text and "height = 640" in text and "maximized = false" in text,
          text.strip().replace("\n", "; "))

    window, managed = started(session)
    check("the next start opens at the remembered size", session.size(managed) == (900, 640),
          f"{session.size(managed)}")
    session.client_message(managed, "_NET_WM_STATE",
                           [1, session.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
                            session.atom("_NET_WM_STATE_MAXIMIZED_HORZ"), 2])
    wait_for(lambda: {"_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_MAXIMIZED_HORZ"}
             <= session.net_wm_state(managed), "the window to be maximised")
    # The state comes before the window manager's new size.
    wait_for(lambda: session.size(managed)[0] > 900 and session.size(managed)[1] > 640,
             "the window to take the maximised size")
    check("the window is maximised", True, f"{session.size(managed)}")
    closed(session, window, managed)
    window.stop()
    text = remembered()
    check("a maximised window is remembered as maximised with its normal size",
          "width = 900" in text and "height = 640" in text and "maximized = true" in text,
          text.strip().replace("\n", "; "))

    window, managed = started(session)
    wait_for(lambda: {"_NET_WM_STATE_MAXIMIZED_VERT", "_NET_WM_STATE_MAXIMIZED_HORZ"}
             <= session.net_wm_state(managed), "the window to open maximised")
    check("the next start opens maximised", True, f"{session.size(managed)}")
    session.screenshot(managed, "window-maximised.ppm")
    session.client_message(managed, "_NET_WM_STATE",
                           [0, session.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
                            session.atom("_NET_WM_STATE_MAXIMIZED_HORZ"), 2])
    wait_for(lambda: session.size(managed) == (900, 640), "the window to return to 900×640")
    check("un-maximised, it returns to the remembered size", True, "900×640")
    closed(session, window, managed)
    window.stop()
    text = remembered()
    check("closed un-maximised, the normal size stays",
          "width = 900" in text and "height = 640" in text and "maximized = false" in text,
          text.strip().replace("\n", "; "))


def press(session: Session, *chords: str) -> None:
    """Types chords ("tab", "ctrl+comma") through XTEST, as a keyboard would."""
    names = {"tab": XK.XK_Tab, "enter": XK.XK_Return, "escape": XK.XK_Escape,
             "ctrl": XK.XK_Control_L, "comma": XK.XK_comma, "f6": XK.XK_F6}
    for chord in chords:
        codes = [session.x.keysym_to_keycode(names[name]) for name in chord.split("+")]
        for code in codes:
            xtest.fake_input(session.x, X.KeyPress, code)
        for code in reversed(codes):
            xtest.fake_input(session.x, X.KeyRelease, code)
        session.x.sync()
        time.sleep(0.2)


def accounts(session: Session) -> None:
    """DESIGN §15 on X11, with the keyboard only and the fake daemon: an account added, an error,
    signed out."""
    # The real daemon, started by the windows before, holds the name.
    subprocess.run(["pkill", "-x", "my-drived"], check=False)
    # Without the zombies: nobody in this container waits for a process whose parent has left.
    wait_for(lambda: subprocess.run(["pgrep", "-x", "-r", "D,R,S,T", "my-drived"], check=False,
                                    stdout=subprocess.DEVNULL).returncode != 0,
             "the real daemon to stop")
    os.environ[DEVELOPMENT_VARIABLE] = "1"
    fake = subprocess.Popen([FAKE_DAEMON, WINDOW], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True)

    def ask(line: str) -> str:
        fake.stdin.write(line + "\n")
        fake.stdin.flush()
        return fake.stdout.readline().strip()

    def view(page: str) -> None:
        wait_for(lambda: f", {page}," in ask("view"), f"the window to show {page}", timeout=10)

    def called(what: str, call: str, *chords: str) -> None:
        before = ask("calls").count(call)
        press(session, *chords)
        try:
            wait_for(lambda: ask("calls").count(call) > before, call, timeout=10)
        except CheckFailed:
            pass
        check(what, ask("calls").count(call) > before, call)

    (STATE / "my-drive" / "window.toml").unlink(missing_ok=True)
    try:
        check("the fake daemon runs", fake.stdout.readline().strip() == "ready")
        window, managed = started(session)
        view("Welcome")
        wait_for(lambda: session.active() == managed.id, "the window to be active")
        time.sleep(1)
        session.screenshot(managed, "accounts-welcome.ppm")
        press(session, "enter")
        view("AddAccount")
        time.sleep(0.5)
        ask("sign-in offline")
        called("Enter starts a sign-in", "BeginSignIn(onedrive", "enter")
        time.sleep(1)
        session.screenshot(managed, "accounts-sign-in-offline.ppm")
        ask("sign-in ok")
        called("Enter tries again", "BeginSignIn(onedrive", "enter")
        view("Account")
        time.sleep(1)
        session.screenshot(managed, "accounts-account.ppm")
        press(session, "ctrl+comma")
        view("Settings")
        time.sleep(0.5)
        press(session, "tab", "tab", "tab", "enter")
        time.sleep(1)
        session.screenshot(managed, "accounts-sign-out.ppm")
        called("Tab and Enter sign out", "SignOut(", "tab", "enter")
        view("Welcome")
        check("the last account signed out shows the welcome page", True, ask("view"))
        closed(session, window, managed)
        window.stop()
    finally:
        del os.environ[DEVELOPMENT_VARIABLE]
        fake.stdin.close()
        try:
            fake.wait(timeout=10)
        except subprocess.TimeoutExpired:
            fake.kill()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.parse_args()  # takes no options: anything else is a wrong command line (exit 2)
    refuse_outside_container()
    OUT.mkdir(parents=True, exist_ok=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(2))
    session = Session()
    status = 0
    messages = None
    try:
        session.start()
        check("environment", True, json.dumps({
            "image": os.environ.get("MY_DRIVE_IMAGE") or "unknown",
            "base image": os.environ.get("MY_DRIVE_BASE_IMAGE") or "unknown",
            "qt6-qtbase": subprocess.run(["rpm", "-q", "qt6-qtbase"], capture_output=True,
                                         text=True, check=True).stdout.strip(),
            "openbox": subprocess.run(["rpm", "-q", "openbox"], capture_output=True,
                                      text=True, check=True).stdout.strip(),
            "xvfb": subprocess.run(["rpm", "-q", "xorg-x11-server-Xvfb"], capture_output=True,
                                   text=True, check=True).stdout.strip(),
        }))
        messages = StartupMessages()
        for scenario in (lambda: startup_and_single_instance(session, messages),
                         lambda: size_memory(session),
                         lambda: owner_in_a_container(session),
                         lambda: accounts(session)):
            try:
                scenario()
            except CheckFailed as failure:
                if RESULTS[-1]["passed"] is not False:
                    # A wait ran out: a failure too, not only a line in the output.
                    check("scenario", False, str(failure), fatal=False)
                print(f"scenario stopped: {failure}", flush=True)
            finally:
                Window.stop_all()
    except Exception:  # noqa: BLE001 - a harness failure, reported as such
        traceback.print_exc()
        status = 2
    finally:
        Window.stop_all()
        if messages is not None:
            messages.stop()
            with messages.lock:
                (OUT / "startup-messages.txt").write_text(
                    "\n".join(messages.messages) + "\n\n_NET_STARTUP_ID seen:\n"
                    + "".join(f"{hex(window)} {value}\n" for window, value in messages.ids))
        session.stop()
        (OUT / "results.json").write_text(json.dumps(RESULTS, indent=2) + "\n")
    print(f"{sum(r['passed'] is True for r in RESULTS)} passed, "
          f"{sum(r['passed'] is False for r in RESULTS)} failed, "
          f"{sum(r['passed'] is None for r in RESULTS)} not verified", flush=True)
    if status == 0 and any(r["passed"] is False for r in RESULTS):
        status = 1
    return status


if __name__ == "__main__":
    sys.exit(main())
