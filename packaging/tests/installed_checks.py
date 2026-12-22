#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Installs the built packages as a user would, and checks what they do on a booted system.

Runs as root in the container of test-rpm.Containerfile or test-deb.Containerfile (systemd is
PID 1), started by packaging/run.sh, with the packages in /packages and their next revision in
/packages/upgrade. In order:

1. my-drive-daemon alone installs without Qt; nothing is enabled, for any user;
2. my-drive installs with every library and QML module it needs; the package manager finds every
   installed file unchanged;
3. a call on the session bus starts the daemon through the installed unit, which answers its
   version; the window, run offscreen, accepts it as the real service (its owner check against
   systemd) and logs no missing QML module;
4. the unit, enabled by the user, stays enabled through an upgrade, which restarts the running
   daemon from the new file and leaves the user's files as they were;
5. removal stops the daemon, removes every file of the packages, and leaves the user's files.

Exit status: 0 every check passed, 1 a check failed, 2 the harness could not run.
"""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

UID = 1001  # Ubuntu's image has a user 1000 of its own.
HOME = Path("/home/tester")
RUNTIME = Path(f"/run/user/{UID}")
UNIT = "my-drived.service"
NAMES = ("my-drive-daemon", "my-drive", "my-drive-cli")
UNIT_FILE = f"/usr/lib/systemd/user/{UNIT}"
NAME = "io.github.dogusp.MyDrive.Daemon"
OBJECT = "/io/github/dogusp/MyDrive/Daemon"
PACKAGES = Path("/packages")
STATE = HOME / ".local/state/my-drive"
RPM = shutil.which("dpkg") is None
FAILED: list[str] = []


def check(name: str, passed: bool, detail: str = "") -> None:
    print(f"{'PASS' if passed else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""),
          flush=True)
    if not passed:
        FAILED.append(name)


def run(*command: str, check_status: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(command, capture_output=True, text=True)
    if check_status and result.returncode != 0:
        print(result.stdout + result.stderr)
        raise RuntimeError(f"{' '.join(command)}: exit status {result.returncode}")
    return result


def user_command(*command: str, **env: str) -> list[str]:
    values = {
        "HOME": str(HOME), "USER": "tester", "LOGNAME": "tester", "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8", "XDG_RUNTIME_DIR": str(RUNTIME),
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUNTIME}/bus", **env,
    }
    return ["setpriv", f"--reuid={UID}", f"--regid={UID}", "--init-groups", "--", "env", "-i",
            *[f"{key}={value}" for key, value in values.items()], *command]


def as_user(*command: str) -> subprocess.CompletedProcess:
    return run(*user_command(*command), check_status=False)


def wait_for(predicate, seconds: float = 30.0) -> bool:
    deadline = time.monotonic() + seconds
    while not predicate():
        if time.monotonic() > deadline:
            return False
        time.sleep(0.2)
    return True


# --- the package manager ---------------------------------------------------------------------

def file_of(folder: Path, name: str) -> str:
    """The one package file of `name` in `folder`."""
    pattern = f"{name}-[0-9]*.rpm" if RPM else f"{name}_*.deb"
    found = [str(p) for p in folder.glob(pattern) if not p.name.endswith(".src.rpm")]
    if len(found) != 1:
        raise RuntimeError(f"{folder}: expected one {pattern}, found {found}")
    return found[0]


def install(*files: str) -> None:
    if shutil.which("dnf"):
        run("dnf", "install", "--assumeyes", "--setopt=install_weak_deps=False",
            "--setopt=localpkg_gpgcheck=False", *files)
    elif shutil.which("zypper"):
        run("zypper", "--non-interactive", "--no-gpg-checks", "install", "--no-recommends",
            "--allow-unsigned-rpm", *files)
    else:
        run("apt-get", "update")
        run("apt-get", "install", "--yes", "--no-install-recommends", *files)


def remove() -> None:
    if shutil.which("dnf"):
        run("dnf", "remove", "--assumeyes", *NAMES)
    elif shutil.which("zypper"):
        run("zypper", "--non-interactive", "remove", *NAMES)
    else:
        run("apt-get", "purge", "--yes", *NAMES)


def installed() -> list[str]:
    command = ("rpm", "-qa", "--queryformat", "%{NAME} %{VERSION}-%{RELEASE}\\n") if RPM else (
        "dpkg-query", "--show", "--showformat", "${Package} ${Version}\\n")
    return sorted(run(*command).stdout.splitlines())


def package_files(name: str) -> list[str]:
    return run(*(("rpm", "-ql", name) if RPM else ("dpkg", "-L", name))).stdout.splitlines()


def unchanged(name: str) -> str:
    """What the package manager says about files that differ from the package's; empty is good.
    Documentation is left out: container images do not install it."""
    if RPM:
        lines = run("rpm", "--verify", "--nodocs", name, check_status=False).stdout.splitlines()
    else:
        lines = run("dpkg", "--verify", name, check_status=False).stdout.splitlines()
        lines = [line for line in lines if "/usr/share/doc/" not in line
                 and "/usr/share/man/" not in line]
    return "; ".join(lines)


# --- the daemon ------------------------------------------------------------------------------

def show(*names: str) -> dict[str, str]:
    lines = as_user("systemctl", "--user", "show", UNIT,
                    *[f"--property={name}" for name in names]).stdout.splitlines()
    return dict(line.split("=", 1) for line in lines if "=" in line)


def version_on_bus() -> subprocess.CompletedProcess:
    return as_user("busctl", "--user", "--no-pager", "get-property", NAME, OBJECT,
                   f"{NAME}1", "Version")


def daemon_program() -> tuple[str, str]:
    """The main process of the unit and the file it runs (" (deleted)" after a replacement)."""
    pid = show("MainPID").get("MainPID", "0")
    if pid == "0":
        return pid, ""
    try:
        return pid, os.readlink(f"/proc/{pid}/exe")
    except OSError as error:
        return pid, str(error)


def running_daemons() -> list[str]:
    return run("pgrep", "-x", "my-drived", check_status=False).stdout.split()


def digests(folder: Path) -> dict[str, str]:
    return {str(p.relative_to(folder)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(folder.rglob("*")) if p.is_file() and not p.is_symlink()}


def window_accepts_the_daemon() -> None:
    log = Path("/tmp/window.log")
    with open(log, "w") as stream:
        window = subprocess.Popen(
            user_command("/usr/bin/my-drive", QT_QPA_PLATFORM="offscreen",
                         MY_DRIVE_LOG="info,my_drive=debug"),
            stdout=stream, stderr=subprocess.STDOUT)
    try:
        passed = re.compile(r'passed the check.*verification="SystemdUnit"')
        wait_for(lambda: passed.search(log.read_text(errors="replace")) is not None
                 or window.poll() is not None)
        time.sleep(2)  # Time for the page behind it to load, and to complain if it cannot.
        text = log.read_text(errors="replace")
        check("the window accepts the daemon as the real service",
              passed.search(text) is not None and "NotOurs(" not in text)
        broken = [line for line in text.splitlines() if re.search(
            r"is not installed|module .* not found|Cannot load library|unavailable$", line)]
        check("the window runs and misses no QML module", window.poll() is None and not broken,
              "; ".join(broken) or f"exit status {window.poll()}")
    finally:
        window.terminate()
        window.wait(20)
        if FAILED:
            print(log.read_text(errors="replace"))


def main() -> int:
    if not Path("/run/.containerenv").exists() or os.environ.get("MY_DRIVE_PACKAGE_TESTS") != "1":
        print("installed_checks.py: refusing to run outside its container (packaging/run.sh)",
              file=sys.stderr)
        return 2
    version = os.environ["MY_DRIVE_VERSION"]

    before = installed()
    install(file_of(PACKAGES, "my-drive-daemon"), file_of(PACKAGES, "my-drive-cli"))
    qt = [line for line in installed() if re.search(r"qt[56]", line, re.IGNORECASE)]
    check("the daemon's and the command line's packages bring no Qt", not qt, ", ".join(qt))
    install(file_of(PACKAGES, "my-drive"))
    for name in NAMES:
        differing = unchanged(name)
        check(f"{name}: its files are as packaged", not differing, differing)
    enabled = run("systemctl", "--global", "is-enabled", UNIT, check_status=False).stdout.strip()
    check("installing enables the unit for nobody", enabled == "disabled", enabled)

    # A user manager that logind keeps, as for a user who is logged in.
    run("loginctl", "enable-linger", "tester")
    if not wait_for((RUNTIME / "bus").exists, 60):
        raise RuntimeError("the user's session bus did not start")
    check("no daemon runs before anything asks for it", not running_daemons())
    answer = version_on_bus()
    check("a call on the bus starts the daemon, which answers its version",
          answer.returncode == 0 and answer.stdout.strip() == f's "{version}"',
          (answer.stdout or answer.stderr).strip())
    unit = show("ActiveState", "FragmentPath", "DropInPaths")
    # Fedora ships a drop-in for every user service (service.d); one for ours would be a change.
    drop_ins = unit.get("DropInPaths", "").split()
    check("it runs as the installed unit",
          unit.get("ActiveState") == "active" and unit.get("FragmentPath") == UNIT_FILE
          and all(path.startswith("/usr/lib/systemd/user/service.d/") for path in drop_ins),
          str(unit))
    pid, program = daemon_program()
    check("it is the installed program", program == "/usr/bin/my-drived", program)
    window_accepts_the_daemon()
    listed = as_user("/usr/bin/my-drive-cli", "accounts")
    check("the command line accepts the daemon and lists the accounts (none)",
          listed.returncode == 0 and "No accounts yet" in listed.stderr,
          f"exit status {listed.returncode}: {(listed.stdout + listed.stderr).strip()}")

    enable = as_user("systemctl", "--user", "enable", UNIT)
    check("the user can turn on start at login", enable.returncode == 0, enable.stderr.strip())
    check("the daemon keeps its state in the user's folder", STATE.is_dir(), str(STATE))
    # A stand-in for what a user has there: the packages may never touch this folder.
    (STATE / "packaging-test").write_text("kept\n")
    state = digests(STATE)

    install(*[file_of(PACKAGES / "upgrade", name) for name in NAMES])
    check("the upgrade is installed", any(
        re.match(r"my-drive-daemon .*-2", line) for line in installed()))
    restarted = wait_for(lambda: daemon_program()[0] not in ("0", pid)
                         and daemon_program()[1] == "/usr/bin/my-drived")
    check("the upgrade restarts the running daemon from the new file", restarted,
          f"before {pid}, now {daemon_program()}")
    enabled = as_user("systemctl", "--user", "is-enabled", UNIT).stdout.strip()
    check("start at login survives the upgrade", enabled == "enabled", enabled)
    answer = version_on_bus()
    check("the daemon answers after the upgrade", answer.returncode == 0,
          (answer.stdout or answer.stderr).strip())
    check("the upgrade leaves the user's files as they were", digests(STATE) == state,
          str(sorted(digests(STATE))))

    listed = {path for name in NAMES for path in package_files(name)
              if not Path(path).is_dir() or "my-drive" in path}
    remove()
    check("removal stops the running daemon", wait_for(lambda: not running_daemons(), 15),
          " ".join(running_daemons()))
    left = sorted(path for path in listed if Path(path).exists() or Path(path).is_symlink())
    strays = run("find", "/usr", "/etc", "/var", "-xdev", "(", "-iname", "*my-drive*", "-o",
                 "-iname", "*MyDrive*", ")", "-not", "-path", "/var/cache/*", "-not", "-path",
                 "/var/log/*").stdout.splitlines()
    check("removal removes every file of the packages", not left and not strays,
          ", ".join(left + strays))
    check("removal leaves the user's files", digests(STATE) == state)
    gone = version_on_bus()
    check("after removal nothing answers on the bus", gone.returncode != 0, gone.stderr.strip())
    failed = as_user("systemctl", "--user", "--failed", "--no-legend", "--plain").stdout
    check("no failed unit is left behind", "my-drive" not in failed, failed.strip())
    # By name: an installation may bring newer versions of what was there.
    removed = sorted({line.split()[0] for line in before}
                     - {line.split()[0] for line in installed()})
    check("nothing that was there before is gone", not removed, ", ".join(removed))
    print(f"{len(FAILED)} failed" if FAILED else "every check passed")
    return 1 if FAILED else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (RuntimeError, OSError) as error:
        print(f"installed_checks.py: {error}", file=sys.stderr)
        sys.exit(2)
