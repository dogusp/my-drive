#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Checks the installed Flatpak, as the user it is installed for, in the container of
flatpak.Containerfile (containers/build-flatpak.sh runs it): the permissions are exactly
ARCHITECTURE §9's, the exported files are right, both programs run in the sandbox, and the
session bus starts the daemon in its sandbox.

One check states a gap: the window does not accept the daemon yet, because the handshake that
proves it inside a sandbox is not built (ARCHITECTURE §4, `Hello` and `Prove`). It fails when the
window starts accepting it, so that this file and the documents are changed with it.

Usage: flatpak_checks.py VERSION. Exit status: 0 every check passed, 1 a check failed.
"""

from __future__ import annotations

import configparser
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

APP_ID = "io.github.dogusp.MyDrive"
EXPORTS = Path.home() / ".local/share/flatpak/exports/share"
PERMISSIONS = {
    ("Context", "shared"): {"network", "ipc"},
    ("Context", "sockets"): {"wayland", "fallback-x11"},
    ("Context", "devices"): {"dri"},
    ("Context", "filesystems"): {"home"},
    ("Session Bus Policy", "org.freedesktop.secrets"): {"talk"},
    ("Session Bus Policy", "org.kde.StatusNotifierWatcher"): {"talk"},
    ("System Bus Policy", "org.freedesktop.login1"): {"talk"},
}
FAILED: list[str] = []


def check(name: str, passed: bool, detail: str = "") -> None:
    print(f"{'PASS' if passed else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""),
          flush=True)
    if not passed:
        FAILED.append(name)


def run(*command: str) -> subprocess.CompletedProcess:
    return subprocess.run(command, capture_output=True, text=True, timeout=120)


def permissions() -> dict[tuple[str, str], set[str]]:
    parser = configparser.ConfigParser(delimiters=("=",))
    parser.optionxform = str  # type: ignore[assignment,method-assign]
    parser.read_string(run("flatpak", "info", "--user", "--show-permissions", APP_ID).stdout)
    # The KDE runtime's own default, in every app built on it.
    return {(section, key): {item for item in value.split(";") if item}
            for section in parser.sections() for key, value in parser[section].items()
            if (section, key) != ("Context", "features")}


def window_log(seconds: float) -> str:
    with tempfile.TemporaryFile("w+") as log:
        window = subprocess.Popen(
            ["flatpak", "run", "--user", "--env=QT_QPA_PLATFORM=offscreen",
             "--env=MY_DRIVE_LOG=info,my_drive=debug", APP_ID],
            stdout=log, stderr=subprocess.STDOUT)
        time.sleep(seconds)
        running = window.poll() is None
        run("flatpak", "kill", APP_ID)
        window.wait(20)
        log.seek(0)
        text = log.read()
    check("the window runs in the sandbox", running, "" if running else text[-2000:])
    return text


def main(version: str) -> int:
    if os.environ.get("MY_DRIVE_FLATPAK_BUS") != "1":
        # A session bus that knows the exported services, as the login of a Flatpak user has.
        # Flatpak's own tools need the system's data folders behind it.
        data = f"{EXPORTS}:/usr/local/share:/usr/share"
        return subprocess.run(
            ["dbus-run-session", "--", sys.executable, "-I", __file__, version],
            env={**os.environ, "XDG_DATA_DIRS": data, "MY_DRIVE_FLATPAK_BUS": "1"}).returncode

    given = permissions()
    check("the permissions are ARCHITECTURE §9's, no more and no fewer", given == PERMISSIONS,
          "" if given == PERMISSIONS else str(given))
    service = (EXPORTS / f"dbus-1/services/{APP_ID}.Daemon.service")
    text = service.read_text() if service.exists() else ""
    check("the activation file is exported and starts the sandbox",
          f"--command=/app/bin/my-drived {APP_ID}" in text and "SystemdService" not in text,
          text.replace("\n", " "))
    for name in (f"applications/{APP_ID}.desktop",
                 f"icons/hicolor/scalable/apps/{APP_ID}.svg",
                 *[f"icons/hicolor/symbolic/apps/{APP_ID}{state}-symbolic.svg" for state in (
                     "", "-tray-attention", "-tray-idle", "-tray-paused", "-tray-syncing")]):
        check(f"exported: {name}", (EXPORTS / name).exists())
    answer = run("flatpak", "run", "--user", "--command=my-drived", APP_ID, "--version")
    check("the daemon runs in the sandbox", version in answer.stdout.split(),
          (answer.stdout + answer.stderr).strip())
    bus = f"{APP_ID}.Daemon"
    answer = run("dbus-send", "--session", "--print-reply", f"--dest={bus}",
                 f"/{bus.replace('.', '/')}", "org.freedesktop.DBus.Properties.Get",
                 f"string:{bus}1", "string:Version")
    check("the session bus starts the daemon in its sandbox, which answers its version",
          f'"{version}"' in answer.stdout, (answer.stdout + answer.stderr).strip())

    log = window_log(15)
    refused = re.findall(r"NotOurs\((\w+)", log)
    accepted = re.search(r'passed the check.*verification="(\w+)"', log)
    check("KNOWN GAP: the window does not accept the daemon in a sandbox yet (ARCHITECTURE §4)",
          bool(refused) and accepted is None,
          f"refused: {sorted(set(refused))}, accepted: {accepted and accepted.group(1)}")
    if FAILED:
        print(log)
    print(f"{len(FAILED)} failed" if FAILED else "every check passed")
    return 1 if FAILED else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
