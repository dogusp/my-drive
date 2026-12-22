#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Checks the daemon's packaged user unit and D-Bus activation file under systemd and dbus-broker.

Runs as root inside the systemd test container (systemd.Containerfile, PID 1 is systemd), started
by run.sh. It starts the user manager of `tester`, whose session bus is dbus-broker, installs
packaging/systemd/my-drived.service as a package installs it (root-owned, in
/usr/local/lib/systemd/user, with the mounted binary) and
packaging/dbus/io.github.dogusp.MyDrive.Daemon.service for that user, and checks, with
`busctl --user`, `systemctl --user` and the window run offscreen:

1. the unit loads on this systemd with every sandbox option, and the journal has no complaint
   about it;
2. D-Bus activation starts the unit (not a bare process) and Version answers; under the unit's
   sandbox the core answers ListAccounts from its private state folder, reaches the Secret
   Service (GNOME Keyring, started by the bus) for CheckSecretStore, and refuses BeginSignIn
   from busctl, which it told from the window through /proc; the window activates it the same
   way, its owner check passes, and it shows the running page;
3. a daemon that exits 1 at start: the window shows "my-drive stopped" with "It couldn't be
   started: …", not "isn't installed";
4. no activation file: "It isn't installed for this session…";
5. docs/DEVELOPMENT.md's activation file for a build tree (no unit, no SystemdService=):
   dbus-broker runs it in a transient unit of its own, which the window's owner check refuses
   ("Not our service"), unless a development build is told to skip the check;
6. the owner check against the real systemd, its user manager vouched for by the system's
   (ARCHITECTURE §4): a daemon started by hand that takes the name first, a transient
   `my-drived.service` (`systemd-run`), a process the user moved into the running unit's cgroup
   (not its main process), a drop-in and a copy of the unit in the user's own folder are refused,
   and nothing is started in their place; when the refused owner goes and the unit takes the
   name, the window checks again and runs; a development build (the `dev-unchecked-daemon`
   feature) with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1` accepts the daemon started by hand;
7. exit statuses 2, 3 and 4 are not restarted (RestartPreventExitStatus=): 4 by a real
   account file of a newer format, which the daemon leaves as it was; SIGKILL is
   (Restart=on-failure).

Exit status: 0 every check passed, 1 a check failed, 2 the harness itself could not run.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
import traceback
from pathlib import Path

USER = "tester"
UID = 1000
HOME = Path(f"/home/{USER}")
RUNTIME = Path(f"/run/user/{UID}")
DAEMON = "/opt/my-drive/bin/my-drived"
CLI = "/opt/my-drive/bin/my-drive-cli"
WINDOW = "/opt/my-drive/bin/my-drive"
UNIT = "my-drived.service"
NAME = "io.github.dogusp.MyDrive.Daemon"
OBJECT = "/io/github/dogusp/MyDrive/Daemon"
INTERFACE = "io.github.dogusp.MyDrive.Daemon1"
# Where a package from /usr/local installs the unit: root-owned, a folder the owner check trusts.
UNIT_DIR = Path("/usr/local/lib/systemd/user")
# The administrator's drop-ins, trusted too: the failure scenarios change the unit here.
DROP_IN = Path(f"/etc/systemd/user/{UNIT}.d")
# The user's own unit folder, which outranks both and which the owner check never trusts.
USER_UNIT_DIR = HOME / ".config/systemd/user"
USER_DROP_IN = USER_UNIT_DIR / f"{UNIT}.d"
DEVELOPMENT_VARIABLE = "MY_DRIVE_DEV_UNCHECKED_DAEMON"
WINDOW_LOG_PHASE = re.compile(r'daemon status changed.*phase="?([A-Za-z]+)')
SERVICES = HOME / ".local/share/dbus-1/services"
SERVICE_FILE = SERVICES / f"{NAME}.service"
TIMEOUT = 30.0

OUT = Path("/out/systemd")
RESULTS: list[dict] = []


class CheckFailed(Exception):
    """A check failed; the scenario stops."""


def refuse_outside_container() -> None:
    """Exits with status 2 unless this runs in the systemd test container started by run.sh.

    As root on a real machine it would start and stop units of user 1000, kill that user's
    my-drived and write into their home. Podman writes /run/.containerenv into every
    container; run.sh passes MY_DRIVE_DESKTOP_TESTS=1."""
    if not Path("/run/.containerenv").exists() or os.environ.get("MY_DRIVE_DESKTOP_TESTS") != "1":
        print("systemd_checks.py: refusing to run outside the systemd test container started by "
              "run.sh (needs /run/.containerenv and MY_DRIVE_DESKTOP_TESTS=1)", file=sys.stderr)
        sys.exit(2)


def write_out(name: str, text: str) -> None:
    """Writes a file of the output folder, owned by the test user: through keep-id that is the
    user who started run.sh, who can then read and remove it like the window logs."""
    path = OUT / name
    path.write_text(text)
    os.chown(path, UID, UID)


def check(name: str, passed: bool, detail: str = "", fatal: bool = True) -> None:
    RESULTS.append({"check": name, "passed": passed, "detail": detail})
    print(f"{'PASS' if passed else 'FAIL'}  {name}" + (f"  ({detail})" if detail else ""),
          flush=True)
    if not passed and fatal:
        raise CheckFailed(f"{name}: {detail}")


def wait_for(predicate, what: str, timeout: float = TIMEOUT, interval: float = 0.2):
    deadline = time.monotonic() + timeout
    while True:
        value = predicate()
        if value:
            return value
        if time.monotonic() > deadline:
            raise CheckFailed(f"timed out after {timeout:.0f} s waiting for {what}")
        time.sleep(interval)


def user_env() -> dict:
    return {
        "HOME": str(HOME), "USER": USER, "LOGNAME": USER, "PATH": "/usr/local/bin:/usr/bin",
        "LANG": "C.UTF-8", "XDG_RUNTIME_DIR": str(RUNTIME),
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUNTIME}/bus",
    }


def as_user(*command: str, check_status: bool = False, timeout: float = TIMEOUT,
            env: dict | None = None) -> subprocess.CompletedProcess:
    """Runs a command as the test user, in their session."""
    full_env = user_env()
    full_env.update(env or {})
    return subprocess.run(
        ["setpriv", f"--reuid={UID}", f"--regid={UID}", "--init-groups", "--",
         "env", "-i", *[f"{key}={value}" for key, value in full_env.items()], *command],
        capture_output=True, text=True, check=check_status, timeout=timeout,
    )


def systemctl(*args: str) -> subprocess.CompletedProcess:
    return as_user("systemctl", "--user", *args)


def show(*properties: str) -> dict[str, str]:
    result = systemctl("show", UNIT, *[f"--property={p}" for p in properties])
    return dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)


def name_owner_pid() -> int | None:
    result = as_user("busctl", "--user", "--no-pager", "call", "org.freedesktop.DBus",
                     "/org/freedesktop/DBus", "org.freedesktop.DBus",
                     "GetConnectionUnixProcessID", "s", NAME)
    if result.returncode != 0:
        return None
    match = re.match(r"u (\d+)", result.stdout.strip())
    return int(match.group(1)) if match else None


def proc_status(pid: int) -> dict[str, str]:
    """The fields of /proc/PID/status."""
    fields = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, value = line.partition(":")
        fields[key] = value.strip()
    return fields


def reload_user_manager_and_bus() -> None:
    systemctl("daemon-reload")
    as_user("busctl", "--user", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus", "ReloadConfig")
    time.sleep(0.5)


def reset() -> None:
    """Stops the daemon, forgets failures and restarts, and removes test overrides: the
    administrator's drop-ins, and the user's own unit and drop-ins."""
    for folder in (DROP_IN, USER_DROP_IN):
        for override in folder.glob("*.conf") if folder.exists() else []:
            override.unlink()
    (USER_UNIT_DIR / UNIT).unlink(missing_ok=True)
    systemctl("stop", UNIT)
    systemctl("reset-failed", UNIT)
    subprocess.run(["pkill", "-u", str(UID), "-f", f"^{DAEMON}"], check=False)
    reload_user_manager_and_bus()
    wait_for(lambda: name_owner_pid() is None, "the daemon's name to be free")


def install(path: Path, text: str) -> None:
    """Writes a file as the test user would: in their home, owned by them."""
    for parent in reversed(path.parents):
        if str(parent).startswith(str(HOME)) and not parent.exists():
            parent.mkdir()
            os.chown(parent, UID, UID)
    path.write_text(text)
    os.chown(path, UID, UID)


def install_as_root(path: Path, text: str) -> None:
    """Writes a file as a package or the administrator would: root-owned, 0644, in folders
    root owns (0755)."""
    for parent in reversed(path.parents):
        if not parent.exists():
            parent.mkdir(mode=0o755)
            os.chown(parent, 0, 0)
    path.write_text(text)
    os.chown(path, 0, 0)
    path.chmod(0o644)


def drop_in(name: str, text: str) -> None:
    """An administrator's drop-in, in /etc: one the owner check trusts."""
    install_as_root(DROP_IN / name, text)
    reload_user_manager_and_bus()


def start_by_hand(env: dict | None = None) -> subprocess.Popen:
    """my-drived started by the test user outside any unit, as from a terminal."""
    full_env = user_env()
    full_env.update(env or {})
    return subprocess.Popen(
        ["setpriv", f"--reuid={UID}", f"--regid={UID}", "--init-groups", "--", "env", "-i",
         *[f"{k}={v}" for k, v in full_env.items()], DAEMON],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def stop_process(process: subprocess.Popen) -> None:
    process.terminate()
    try:
        process.wait(10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(10)


class Window:
    """The window, offscreen, with its log."""

    count = 0
    # Every window started and not yet closed, so a failed scenario closes them all.
    open_windows: list[Window] = []

    def __init__(self, extra_env: dict | None = None) -> None:
        Window.count += 1
        self.log = OUT / f"window-{Window.count:02d}.log"
        self.seen = 0
        env = user_env()
        env.update({"QT_QPA_PLATFORM": "offscreen", "MY_DRIVE_LOG": "info,my_drive=debug"})
        env.update(extra_env or {})
        with open(self.log, "w") as stream:
            os.chown(self.log, UID, UID)
            self.process = subprocess.Popen(
                ["setpriv", f"--reuid={UID}", f"--regid={UID}", "--init-groups", "--",
                 "env", "-i", *[f"{k}={v}" for k, v in env.items()], WINDOW],
                stdout=stream, stderr=subprocess.STDOUT)
        Window.open_windows.append(self)

    def text(self) -> str:
        return self.log.read_text(errors="replace")

    def phases(self) -> list[str]:
        return [m.group(1) for line in self.text().splitlines()
                if (m := WINDOW_LOG_PHASE.search(line))]

    def phase(self, phase: str) -> None:
        """Waits for the window to report `phase` after every phase seen so far."""

        def reached():
            if self.process.poll() is not None:
                raise CheckFailed(f"the window exited ({self.process.returncode}) while "
                                  f"waiting for {phase}")
            phases = self.phases()
            for index in range(self.seen, len(phases)):
                if phases[index] == phase:
                    self.seen = index + 1
                    return True
            return False

        wait_for(reached, f"the window to show the {phase} page")

    def refusals(self) -> list[str]:
        """The reasons of the failed owner checks, as the window's state machine got them: the
        `Distrust` of each `VersionRead` input (`input="VersionRead { …, result:
        Err(NotOurs(<reason>)) }"`, the quotes inside escaped by the log)."""
        return re.findall(r"Err\(NotOurs\((.*?)\)\) \}", self.text())

    def passed_checks(self) -> list[str]:
        """How each owner that passed the check was verified (`verification="SystemdUnit"`)."""
        return re.findall(r'passed the check.*verification="(\w+)"', self.text())

    def close(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(10)
        if self in Window.open_windows:
            Window.open_windows.remove(self)

    @classmethod
    def close_all(cls) -> None:
        for window in list(cls.open_windows):
            window.close()


# --- scenarios -------------------------------------------------------------------------------

def start_session() -> None:
    subprocess.run(["systemctl", "start", f"user@{UID}.service"], check=True, timeout=60)
    wait_for(lambda: (RUNTIME / "bus").exists(), "the user's session bus socket", timeout=60)
    unit = Path("/opt/my-drive/share/my-drived.service").read_text()
    install_as_root(UNIT_DIR / UNIT,
                    re.sub(r"(?m)^ExecStart=.*$", f"ExecStart={DAEMON}", unit))
    activation = Path(f"/opt/my-drive/share/{NAME}.service").read_text()
    install(SERVICE_FILE, re.sub(r"(?m)^Exec=.*$", f"Exec={DAEMON}", activation))
    reload_user_manager_and_bus()
    # The session bus is socket-activated: the unit behind dbus.service says which bus it is
    # (the socket's peer is the user manager, which only created it).
    bus = systemctl("show", "dbus.service", "--property=Id", "--value").stdout.strip()
    packages = sorted(subprocess.run(["rpm", "-qa"], capture_output=True, text=True,
                                     check=True).stdout.splitlines())
    write_out("packages.txt", "\n".join(packages) + "\n")
    RESULTS.append({"check": "environment", "passed": True, "detail": json.dumps({
        "image": os.environ.get("MY_DRIVE_IMAGE") or "unknown",
        "base image": os.environ.get("MY_DRIVE_BASE_IMAGE") or "unknown",
        "qt6-qtbase": subprocess.run(["rpm", "-q", "qt6-qtbase"], capture_output=True,
                                     text=True, check=True).stdout.strip(),
        "packages": f"{len(packages)}, in packages.txt",
        "systemd": subprocess.run(["systemctl", "--version"], capture_output=True,
                                  text=True).stdout.splitlines()[0],
        "bus": bus,
    })})


def unit_loads() -> None:
    props = show("LoadState", "LoadError", "FragmentPath", "NoNewPrivileges", "SystemCallFilter",
                 "SystemCallErrorNumber", "SystemCallArchitectures", "RestrictAddressFamilies",
                 "RestrictNamespaces", "MemoryDenyWriteExecute", "LockPersonality",
                 "RestrictRealtime", "RestrictSUIDSGID", "LimitCORE", "Restart",
                 "RestartPreventExitStatus", "Slice", "Type", "BusName")
    write_out("systemctl-show.txt",
              "\n".join(f"{key}={value}" for key, value in sorted(props.items())) + "\n")
    check("the unit loads", props.get("LoadState") == "loaded",
          f"LoadState={props.get('LoadState')} LoadError={props.get('LoadError')}")
    check("the unit is the root-owned one in /usr/local/lib/systemd/user",
          props.get("FragmentPath") == str(UNIT_DIR / UNIT), props.get("FragmentPath", ""))
    expected = {
        "NoNewPrivileges": "yes",
        "SystemCallArchitectures": "native", "RestrictNamespaces": "yes",
        "MemoryDenyWriteExecute": "yes", "LockPersonality": "yes", "RestrictRealtime": "yes",
        "RestrictSUIDSGID": "yes", "LimitCORE": "0", "Restart": "on-failure",
        "Slice": "background.slice", "Type": "dbus", "BusName": NAME,
    }
    wrong = {key: props.get(key) for key, value in expected.items() if props.get(key) != value}
    # systemctl prints the error number, not its name.
    if props.get("SystemCallErrorNumber") not in ("EPERM", "1"):
        wrong["SystemCallErrorNumber"] = props.get("SystemCallErrorNumber")
    check("every sandbox option is in effect", not wrong, f"differs: {wrong}" if wrong else
          "NoNewPrivileges, SystemCallFilter, RestrictNamespaces, MemoryDenyWriteExecute, …",
          fatal=False)
    families = set(props.get("RestrictAddressFamilies", "").split())
    check("only the four socket families", families == {"AF_UNIX", "AF_INET", "AF_INET6",
                                                        "AF_NETLINK"},
          props.get("RestrictAddressFamilies", ""), fatal=False)
    check("a system call filter is set", len(props.get("SystemCallFilter", "")) > 100,
          f"{len(props.get('SystemCallFilter', '').split())} calls listed", fatal=False)
    statuses = set(props.get("RestartPreventExitStatus", "").split())
    check("exit statuses 2, 3 and 4 prevent a restart", statuses == {"2", "3", "4"},
          props.get("RestartPreventExitStatus", ""), fatal=False)
    journal = subprocess.run(["journalctl", "--no-pager", "-o", "cat", f"_UID={UID}"],
                             capture_output=True, text=True).stdout
    journal += subprocess.run(["journalctl", "--no-pager", "-o", "cat", "_PID=1"],
                              capture_output=True, text=True).stdout
    complaints = [line for line in journal.splitlines()
                  if "my-drived" in line and re.search(
                      r"(?i)unknown|ignoring|failed to parse|invalid|not supported|deprecated",
                      line)]
    check("the journal has no complaint about the unit", not complaints,
          "; ".join(complaints[:5]) or "none", fatal=False)
    verify = as_user("systemd-analyze", "--user", "verify", str(UNIT_DIR / UNIT))
    check("systemd-analyze verify accepts the unit", verify.returncode == 0
          and not verify.stderr.strip(), (verify.stderr or verify.stdout).strip() or "clean")


def activation() -> None:
    reset()
    check("before: the unit is not running", systemctl("is-active", UNIT).stdout.strip()
          in ("inactive", "failed"))
    answer = as_user("busctl", "--user", "--no-pager", "get-property", NAME, OBJECT, INTERFACE,
                     "Version")
    check("busctl --user activation: Version answers", answer.returncode == 0
          and answer.stdout.startswith('s "'), (answer.stdout or answer.stderr).strip())
    props = show("ActiveState", "MainPID")
    pid = name_owner_pid()
    check("activation started the unit, which owns the name",
          props.get("ActiveState") == "active" and str(pid) == props.get("MainPID"),
          f"ActiveState={props.get('ActiveState')} MainPID={props.get('MainPID')} "
          f"owner={pid}")
    # Compared with the user manager that started it: podman gives every process of the
    # container a seccomp filter of its own, so only the unit's filters on top of those, and a
    # no_new_privs the manager does not have, show the unit's sandbox at work.
    daemon = proc_status(pid)
    manager_pid = int(subprocess.run(
        ["systemctl", "show", f"user@{UID}.service", "--property=MainPID", "--value"],
        capture_output=True, text=True, check=True).stdout.strip())
    manager = proc_status(manager_pid)
    sandboxed = (daemon.get("NoNewPrivs") == "1" and manager.get("NoNewPrivs") == "0"
                 and daemon.get("Seccomp") == "2"
                 and int(daemon.get("Seccomp_filters", "0"))
                 > int(manager.get("Seccomp_filters", "0")))
    check("the running daemon is sandboxed (no_new_privs, seccomp filters of the unit)",
          sandboxed,
          " ".join(f"{key}={daemon.get(key)}" for key in ("NoNewPrivs", "Seccomp",
                                                           "Seccomp_filters"))
          + "; user manager: "
          + " ".join(f"{key}={manager.get(key)}" for key in ("NoNewPrivs", "Seccomp",
                                                              "Seccomp_filters")))

    # The core under the sandbox (ARCHITECTURE §4, §8): what it answers anyone, the Secret
    # Service it reaches, and a call only the window and the CLI may make, refused for busctl.
    accounts = as_user("busctl", "--user", "--no-pager", "call", NAME, OBJECT, INTERFACE,
                       "ListAccounts")
    check("the sandboxed core answers ListAccounts (no accounts yet)",
          accounts.returncode == 0 and accounts.stdout.strip() == "aa{sv} 0",
          (accounts.stdout or accounts.stderr).strip())
    state = HOME / ".local/state/my-drive"
    mode = oct(state.stat().st_mode & 0o777) if state.is_dir() else "missing"
    check("its state folder is private", mode == "0o700", f"{state}: {mode}")
    store = as_user("busctl", "--user", "--no-pager", "--timeout=30", "call", NAME, OBJECT,
                    INTERFACE, "CheckSecretStore")
    reached = re.search(r'"state" s "([a-z_]+)"', store.stdout)
    check("the sandboxed core reaches the Secret Service (CheckSecretStore)",
          store.returncode == 0 and reached is not None and reached.group(1) != "missing",
          (store.stdout or store.stderr).strip())
    begin = as_user("busctl", "--user", "--no-pager", "call", NAME, OBJECT, INTERFACE,
                    "BeginSignIn", "ss", "onedrive", "")
    check("BeginSignIn from busctl is refused: only the window and the CLI may sign in",
          begin.returncode != 0 and "only from the my-drive window" in begin.stderr,
          (begin.stderr or begin.stdout).strip())

    reset()
    window = Window()
    window.phase("Running")
    props = show("ActiveState", "MainPID")
    check("the window starts the daemon through the unit",
          props.get("ActiveState") == "active" and str(name_owner_pid()) == props.get("MainPID"),
          f"ActiveState={props.get('ActiveState')} MainPID={props.get('MainPID')}")
    check("the window's owner check passes on the packaged unit",
          window.passed_checks() == ["SystemdUnit"] and not window.refusals(),
          f"passed: {window.passed_checks()}, refused: {window.refusals()}")
    window.close()
    check("closing the window leaves the unit running",
          systemctl("is-active", UNIT).stdout.strip() == "active")


def folder_tree() -> None:
    """The core's database under the unit's sandbox, and the command line against the real unit."""
    reset()
    account = "0123456789abcdef0123456789abcdef"
    accounts = HOME / ".local/state/my-drive/accounts.json"
    saved = accounts.read_bytes() if accounts.exists() else None
    signed_out = {
        "version": 3,
        "accounts": [{
            "id": account, "provider": "onedrive", "name": "Personal",
            "identity": {"kind": "personal", "user_id": "0a1b2c3d4e5f6a7b",
                         "drive_id": "0a1b2c3d4e5f6a7b", "drive_type": "personal",
                         "email": "person@example.com"},
            "client_id": "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8",
            "signed_out": {"reason": "ended"},
        }],
        "pending_key_deletions": [],
    }
    try:
        install(accounts, json.dumps(signed_out))
        accounts.chmod(0o600)
        listed = as_user(CLI, "accounts")
        check("the command line starts the unit, accepts it and lists the account",
              listed.returncode == 0 and "Personal" in listed.stdout
              and "signed out" in listed.stdout and not listed.stderr,
              f"exit {listed.returncode}: {(listed.stdout + listed.stderr).strip()}")

        def made() -> bool:
            record = json.loads(accounts.read_text())["accounts"][0]
            return "database_id" in record
        wait_for(made, "the core to make the account's database")
        databases = [str(p) for p in accounts.parent.rglob(f"{account}.sqlite3")]
        check("the sandboxed core makes the account's database", len(databases) == 1,
              ", ".join(databases))
        status = as_user("busctl", "--user", "--no-pager", "call", NAME, OBJECT, INTERFACE,
                         "FolderTreeStatus", "s", account)
        check("the folder tree has no trouble with its database (signed out only)",
              status.returncode == 0 and '"needs_sign_in"' in status.stdout,
              (status.stdout or status.stderr).strip())
        folders = as_user(CLI, "folders")
        check("folders of a drive never read: exit 5, with the reason",
              folders.returncode == 5 and "signed out" in folders.stderr,
              f"exit {folders.returncode}: {(folders.stdout + folders.stderr).strip()}")
        refused = as_user("busctl", "--user", "--no-pager", "call", NAME, OBJECT, INTERFACE,
                          "ListRemoteFolders", "ssssu", account, "", "", "", "10")
        check("folder names are refused to busctl",
              refused.returncode != 0 and "only from the my-drive window" in refused.stderr,
              (refused.stderr or refused.stdout).strip())
    finally:
        reset()
        if saved is None:
            accounts.unlink(missing_ok=True)
        else:
            accounts.write_bytes(saved)


def start_fails() -> None:
    reset()
    wrapper = Path("/tmp/my-drived-exits-1")
    wrapper.write_text("#!/bin/sh\n# Fails at start, as a broken installation would.\nexit 1\n")
    wrapper.chmod(0o755)
    drop_in("exit-1.conf", f"[Service]\nExecStart=\nExecStart={wrapper}\n")
    window = Window()
    window.phase("Stopped")
    text = window.text()
    activated = re.findall(r'input="(Activated \{.*\})"$', text, re.M)
    detail = activated[0] if activated else "no Activated input in the window's log"
    check("a daemon that exits 1: the window shows 'my-drive stopped', 'It couldn't be "
          "started: …'", "StartFailed(" in detail, detail)
    window.close()


def not_installed() -> None:
    reset()
    SERVICE_FILE.rename(SERVICE_FILE.with_suffix(".off"))
    try:
        reload_user_manager_and_bus()
        window = Window()
        window.phase("Stopped")
        activated = re.findall(r'input="(Activated \{.*\})"$', window.text(), re.M)
        detail = activated[0] if activated else "no Activated input in the window's log"
        check("no activation file: 'It isn't installed for this session…'",
              "NotInstalled" in detail, detail)
        window.close()
    finally:
        SERVICE_FILE.with_suffix(".off").rename(SERVICE_FILE)
        reload_user_manager_and_bus()


def development_file() -> None:
    """docs/DEVELOPMENT.md's activation file for a build tree: Name= and Exec= only, no unit.
    dbus-broker then runs Exec= itself, in a transient unit of its own, which the owner check
    refuses; a development build told to skip the check reaches it."""
    reset()
    unit = UNIT_DIR / UNIT
    unit.rename(unit.with_suffix(".off"))
    saved = SERVICE_FILE.read_text()
    install(SERVICE_FILE, f"[D-BUS Service]\nName={NAME}\nExec={DAEMON}\n")
    try:
        reload_user_manager_and_bus()
        window = Window()
        window.phase("NotOurService")
        pid = name_owner_pid()
        cgroup = Path(f"/proc/{pid}/cgroup").read_text().strip() if pid else ""
        check("DEVELOPMENT.md's activation file (no unit): the bus starts the daemon, the "
              "window refuses it: 'Not our service'",
              pid is not None and window.refusals()[-1:] == ["NotOurUnit"]
              and not window.passed_checks(),
              f"owner {pid}, cgroup {cgroup}, refused: {window.refusals()}")
        window.close()

        window = Window({DEVELOPMENT_VARIABLE: "1"})
        if "ignored: only development builds" in wait_for(
                lambda: window.text() if "daemon status changed" in window.text() else "",
                "the window to report its first status"):
            RESULTS.append({"check": "DEVELOPMENT.md's activation file with "
                                     f"{DEVELOPMENT_VARIABLE}=1: the window reaches the daemon",
                            "passed": None,
                            "detail": "the window under test was built without the "
                                      "dev-unchecked-daemon feature or debug assertions, and "
                                      "ignores the variable"})
        else:
            window.phase("Running")
            check(f"DEVELOPMENT.md's activation file with {DEVELOPMENT_VARIABLE}=1 (a "
                  "development build): the window reaches the daemon",
                  window.passed_checks() == ["UncheckedForDevelopment"],
                  f"passed: {window.passed_checks()}")
        window.close()
        subprocess.run(["kill", str(pid)], check=False)
        wait_for(lambda: name_owner_pid() is None, "the daemon to stop")
    finally:
        install(SERVICE_FILE, saved)
        unit.with_suffix(".off").rename(unit)
        reload_user_manager_and_bus()


def refused(window: Window, reason: str, what: str, path: Path | None = None) -> None:
    """The window shows "Not our service" for `reason` (the state machine's `Distrust`, as its
    log writes it; with `path` in it when given) and nothing in its log says an owner passed the
    check."""
    window.phase("NotOurService")
    refusals = window.refusals()
    last = refusals[-1] if refusals else ""
    check(f"{what}: 'Not our service'",
          last.startswith(reason) and (path is None or f'\\"{path}\\"' in last)
          and not window.passed_checks(),
          f"refused: {refusals}, passed: {window.passed_checks()}")


def owner_check() -> None:
    """ARCHITECTURE §4, "Trusting the name's owner", against this systemd and dbus-broker."""
    # A daemon started by hand takes the name first: refused, and the window starts nothing in
    # its place.
    reset()
    by_hand = start_by_hand()
    try:
        wait_for(lambda: name_owner_pid() == by_hand.pid, "the daemon started by hand")
        window = Window()
        refused(window, "NotOurUnit", "a daemon started by hand owns the name")
        check("nothing is started in its place", name_owner_pid() == by_hand.pid
              and systemctl("is-active", UNIT).stdout.strip() in ("inactive", "failed"),
              f"owner {name_owner_pid()}, unit {systemctl('is-active', UNIT).stdout.strip()}")

        # It goes, and the unit takes the name: the window checks the new owner and runs.
        stop_process(by_hand)
        window.phase("Stopped")
        systemctl("start", UNIT)
        window.phase("Connecting")
        window.phase("Running")
        check("when the unit takes the name, the window checks again and runs",
              window.passed_checks() == ["SystemdUnit"]
              and str(name_owner_pid()) == show("MainPID").get("MainPID"),
              f"passed: {window.passed_checks()}")
        window.close()
    finally:
        stop_process(by_hand)

    # A transient my-drived.service, as `systemd-run --user --unit=my-drived` makes it. Its name
    # is right; its unit file is systemd's own, written for the occasion.
    reset()
    unit = UNIT_DIR / UNIT
    unit.rename(unit.with_suffix(".off"))
    try:
        reload_user_manager_and_bus()
        run = as_user("systemd-run", "--user", f"--unit={UNIT}", "--property=Type=dbus",
                      f"--property=BusName={NAME}", DAEMON)
        check("systemd-run starts a transient my-drived.service", run.returncode == 0,
              (run.stderr or run.stdout).strip())
        transient = show("Transient", "MainPID")
        wait_for(lambda: str(name_owner_pid()) == transient.get("MainPID"),
                 "the transient unit to own the name")
        window = Window()
        refused(window, "NotOurUnit", f"a transient {UNIT} (Transient={transient.get('Transient')})")
        window.close()
        systemctl("stop", UNIT)
    finally:
        unit.with_suffix(".off").rename(unit)
        reload_user_manager_and_bus()

    # A program of the user's that moved itself into the running unit's cgroup (`cgroup.procs`,
    # which the user may write inside the manager's delegated tree): systemd names
    # my-drived.service for it, active, from trusted files, but it is not the unit's main process.
    # The unit runs `sleep` here (an administrator's drop-in), so the name is free for it.
    reset()
    squatter = "my-drive-squatter.service"
    drop_in("not-the-daemon.conf",
            "[Service]\nType=simple\nExecStart=\nExecStart=/usr/bin/sleep infinity\n")
    try:
        systemctl("start", UNIT)
        wait_for(lambda: systemctl("is-active", UNIT).stdout.strip() == "active",
                 "the unit to run sleep")
        props = show("MainPID", "ControlGroup")
        run = as_user("systemd-run", "--user", f"--unit={squatter}", DAEMON)
        check("a transient unit of the user's starts my-drived", run.returncode == 0,
              (run.stderr or run.stdout).strip())
        pid = wait_for(name_owner_pid, "the squatter to own the name")
        moved = as_user("sh", "-c", f"echo {pid} > /sys/fs/cgroup{props['ControlGroup']}"
                                    "/cgroup.procs")
        cgroup = Path(f"/proc/{pid}/cgroup").read_text().strip()
        check("the user moves it into the unit's cgroup",
              moved.returncode == 0 and cgroup.endswith(f"/{UNIT}"),
              f"{(moved.stderr or '').strip()} cgroup {cgroup}")
        window = Window()
        refused(window, "NotMainProcess", f"a process moved into {UNIT}'s cgroup, not its main "
                f"process (MainPID {props.get('MainPID')}, owner {pid})")
        window.close()
    finally:
        systemctl("stop", squatter)
        reset()

    # A drop-in of the user's own: the unit runs from the packaged file, changed by a file anyone
    # with the user's rights can write.
    reset()
    user_drop_in = USER_DROP_IN / "override.conf"
    install(user_drop_in, "[Service]\nEnvironment=MY_DRIVE_TEST_OVERRIDE=1\n")
    reload_user_manager_and_bus()
    window = Window()
    refused(window, "UntrustedFile(", "a drop-in in ~/.config/systemd/user", user_drop_in)
    window.close()

    # A copy of the unit in the user's own folder, which outranks the packaged one.
    reset()
    user_unit = USER_UNIT_DIR / UNIT
    install(user_unit, (UNIT_DIR / UNIT).read_text())
    reload_user_manager_and_bus()
    check("the user's copy is the unit systemd loads",
          show("FragmentPath").get("FragmentPath") == str(user_unit),
          show("FragmentPath").get("FragmentPath", ""))
    window = Window()
    refused(window, "UntrustedFile(", "a copy of the unit in ~/.config", user_unit)
    window.close()

    # A development build told to skip the check accepts a daemon started by hand.
    reset()
    by_hand = start_by_hand()
    try:
        wait_for(lambda: name_owner_pid() == by_hand.pid, "the daemon started by hand")
        window = Window({DEVELOPMENT_VARIABLE: "1"})
        first = wait_for(lambda: window.text() if "daemon status changed" in window.text()
                         else "", "the window to report its first status")
        if "ignored: only development builds" in first:
            refused(window, "NotOurUnit", f"a build without the development feature ignores "
                    f"{DEVELOPMENT_VARIABLE}=1")
        else:
            window.phase("Running")
            check(f"{DEVELOPMENT_VARIABLE}=1 (a development build): the daemon started by hand "
                  "is used, and the window's log says it was not checked",
                  window.passed_checks() == ["UncheckedForDevelopment"]
                  and "the owner of the daemon's name is not checked" in window.text(),
                  f"passed: {window.passed_checks()}")
        window.close()
    finally:
        stop_process(by_hand)
    reset()


def restarts() -> None:
    # SIGKILL: Restart=on-failure starts it again after RestartSec (5 s).
    reset()
    systemctl("start", UNIT)
    first = int(show("MainPID")["MainPID"])
    systemctl("kill", "--signal=SIGKILL", UNIT)

    def restarted():
        if systemctl("is-active", UNIT).stdout.strip() != "active":
            return None
        pid = int(show("MainPID").get("MainPID", "0"))
        return pid if pid not in (0, first) else None

    second = wait_for(restarted, "the unit to restart after SIGKILL", timeout=20)
    props = show("NRestarts")
    check("SIGKILL: the unit is restarted", second != first,
          f"MainPID {first} -> {second}, NRestarts={props.get('NRestarts')}")

    # Exit 3: another my-drived owns the name already (started by hand, outside the unit).
    reset()
    by_hand = start_by_hand()
    try:
        wait_for(lambda: name_owner_pid() == by_hand.pid, "the daemon started by hand")
        systemctl("start", UNIT)
        time.sleep(8)  # longer than RestartSec
        props = show("ActiveState", "Result", "ExecMainStatus", "NRestarts")
        check("exit 3 (already running): not restarted",
              props.get("ExecMainStatus") == "3" and props.get("NRestarts") == "0"
              and props.get("ActiveState") in ("failed", "inactive"),
              " ".join(f"{k}={v}" for k, v in props.items()))
    finally:
        stop_process(by_hand)

    # Exit 2: a wrong command line.
    reset()
    drop_in("exit-2.conf", f"[Service]\nExecStart=\nExecStart={DAEMON} --no-such-option\n")
    systemctl("start", UNIT)
    time.sleep(8)
    props = show("ActiveState", "Result", "ExecMainStatus", "NRestarts")
    check("exit 2 (wrong command line): not restarted",
          props.get("ExecMainStatus") == "2" and props.get("NRestarts") == "0"
          and props.get("ActiveState") in ("failed", "inactive"),
          " ".join(f"{k}={v}" for k, v in props.items()))

    # Exit 4: an account file written by a newer my-drive; it is never overwritten.
    reset()
    accounts = HOME / ".local/state/my-drive/accounts.json"
    saved = accounts.read_bytes() if accounts.exists() else None
    newer = '{"version": 999, "accounts": [], "pending_key_deletions": []}\n'
    try:
        install(accounts, newer)
        accounts.chmod(0o600)
        systemctl("start", UNIT)
        time.sleep(8)
        props = show("ActiveState", "Result", "ExecMainStatus", "NRestarts")
        check("exit 4 (newer account file): not restarted, the file left as it was",
              props.get("ExecMainStatus") == "4" and props.get("NRestarts") == "0"
              and props.get("ActiveState") in ("failed", "inactive")
              and accounts.read_text() == newer,
              " ".join(f"{k}={v}" for k, v in props.items()))
    finally:
        if saved is None:
            accounts.unlink(missing_ok=True)
        else:
            accounts.write_bytes(saved)
    reset()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.parse_args()  # takes no options: anything else is a wrong command line (exit 2)
    refuse_outside_container()
    OUT.mkdir(parents=True, exist_ok=True)
    os.chown(OUT, UID, UID)
    status = 0
    try:
        start_session()
        for scenario in (unit_loads, activation, folder_tree, start_fails, not_installed, development_file,
                         owner_check, restarts):
            try:
                scenario()
            except CheckFailed as failure:
                print(f"{scenario.__name__} stopped: {failure}", flush=True)
                if not RESULTS or RESULTS[-1]["passed"]:
                    RESULTS.append({"check": scenario.__name__, "passed": False,
                                    "detail": str(failure)})
                status = 1
            finally:
                Window.close_all()
    except Exception:  # noqa: BLE001 - anything unexpected is a harness error
        traceback.print_exc()
        status = 2
    finally:
        # Each step on its own: one that fails is a harness error, and results.json is still
        # written.
        try:
            Window.close_all()
        except Exception:  # noqa: BLE001 - keep going to results.json
            traceback.print_exc()
            status = 2
        try:
            journal = subprocess.run(["journalctl", "--no-pager", "-o", "short-iso",
                                      f"_UID={UID}"], capture_output=True, text=True,
                                     timeout=TIMEOUT).stdout
            write_out("journal-user.txt", journal)
        except Exception:  # noqa: BLE001 - keep going to results.json
            traceback.print_exc()
            status = 2
        write_out("results.json", json.dumps(RESULTS, indent=2) + "\n")
    print(f"{sum(r['passed'] is True for r in RESULTS)} passed, "
          f"{sum(r['passed'] is False for r in RESULTS)} failed, "
          f"{sum(r['passed'] is None for r in RESULTS)} not verified", flush=True)
    if status == 0 and any(r["passed"] is False for r in RESULTS):
        status = 1
    return status


if __name__ == "__main__":
    sys.exit(main())
