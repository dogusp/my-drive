#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Versions and sources of my-drive's packages.

The version has one source, `[workspace.package] version` in Cargo.toml. Everything that repeats it
is either rendered from it here (the .rpm and .deb versions, the source archives' names) or checked
against it (`check`): Cargo.lock, CHANGELOG.md, the AppStream releases, a release's tag.

    package.py check [--tag vX.Y.Z]   everything that has to agree does
    package.py version [--format semver|rpm|deb]
    package.py notes X.Y.Z            the version's section of CHANGELOG.md, for a release's notes
    package.py bump X.Y.Z [--date YYYY-MM-DD]
                                      writes the version everywhere it stands; for a release (no
                                      -suffix) also dates the changelog and adds the AppStream
                                      release. It commits, tags and publishes nothing.
    package.py sources --out DIR [--commit REV]
                                      the source archives, the spec, the debian folders and the
                                      Flatpak manifest, all from that commit

Two runs of `sources` on the same commit, with the same cargo and xz, give the same bytes: only
committed files go in, and every time stamp is the commit's. Only the standard library is used.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import io
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APP_ID = "io.github.dogusp.MyDrive"
MAINTAINER = "The my-drive contributors <dogusp@users.noreply.github.com>"
METAINFO = f"packaging/metainfo/{APP_ID}.metainfo.xml"
RELEASES = "https://github.com/dogusp/my-drive/releases/download"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
SEMVER = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.]+))?")
# The systems a .deb is built for: the suffix of its version and the release's code name. Each one
# is built against its own Qt, so each needs its own version (ARCHITECTURE §9).
DEB_SYSTEMS = {"debian13": "trixie", "ubuntu26.04": "resolute"}
# The Debian package holding each QML module the window imports; `check` compares them with the
# imports in app/qml and with debian/control. Fedora and openSUSE ship them all in one package.
QML_PACKAGES = {
    "QtQuick": "qml6-module-qtquick",
    "QtQuick.Effects": "qml6-module-qtquick-effects",
    "QtQuick.Layouts": "qml6-module-qtquick-layouts",
    "QtQuick.Shapes": "qml6-module-qtquick-shapes",
    "QtQuick.Templates": "qml6-module-qtquick-templates",
    "QtQuick.Window": "qml6-module-qtquick-window",
}


class PackageError(Exception):
    """Something does not agree or cannot be built; the message says what."""


def parse_version(text: str) -> tuple[str, str | None]:
    """`X.Y.Z` and the pre-release suffix, if any. Build metadata and hyphens inside the suffix
    are refused: neither has a faithful form in an .rpm or .deb version."""
    match = SEMVER.fullmatch(text)
    if not match:
        raise PackageError(f"not a version this project uses (X.Y.Z or X.Y.Z-suffix): {text!r}")
    return ".".join(match.group(1, 2, 3)), match.group(4)


def native_version(text: str) -> str:
    """The version for rpm and dpkg: `~` sorts before the release, as `-` does in SemVer."""
    release, suffix = parse_version(text)
    return f"{release}~{suffix}" if suffix else release


def workspace_version(root: Path) -> str:
    version = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    parse_version(version)
    return version


def changelog_sections(text: str) -> list[tuple[str, str | None, str]]:
    """(version or "Unreleased", date, body) of each section, newest first."""
    heading = re.compile(r"^## \[([^\]]+)\](?: - (\d{4}-\d{2}-\d{2}))?$", re.MULTILINE)
    matches = list(heading.finditer(text))
    levels = re.findall(r"^## .*$", text, re.MULTILINE)
    if len(levels) != len(matches):
        odd = [line for line in levels if not heading.fullmatch(line)]
        raise PackageError(f"CHANGELOG.md: headings not in Keep a Changelog's form: {odd}")
    sections = []
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        # The link definitions at the end of the file belong to no section.
        body = re.sub(r"^\[[^\]]+\]: \S+\n?", "", text[match.end():end], flags=re.MULTILINE)
        sections.append((match.group(1), match.group(2), body.strip()))
    return sections


def metainfo_releases(text: str) -> list[tuple[str, str]]:
    found = re.findall(r"<release\b[^>]*>", text)
    releases = []
    for tag in found:
        version = re.search(r'\bversion="([^"]+)"', tag)
        date = re.search(r'\bdate="([^"]+)"', tag)
        if not version or not date:
            raise PackageError(f"{METAINFO}: a release without version or date: {tag}")
        releases.append((version.group(1), date.group(1)))
    return releases


def member_names(root: Path) -> set[str]:
    members = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["members"]
    names = set()
    for member in members:
        package = tomllib.loads((root / member / "Cargo.toml").read_text())["package"]
        if package.get("version") != {"workspace": True}:
            raise PackageError(f"{member}/Cargo.toml: must say version.workspace = true")
        names.add(package["name"])
    return names


def linked_licences(notices: str) -> set[str]:
    """The licences of what is built into the programs, from THIRD-PARTY-LICENSES' contents."""
    contents = notices.split("\nContents\n", 1)[1]
    crates = contents.split("\nRust crates (", 1)[1].split("\n\n", 1)[0].splitlines()[1:]
    found = {"OFL-1.1", "ISC", "MIT"}  # The fonts, the icons and the Wayland protocol.
    for line in crates:
        chosen = re.search(r"\(here under (.*)\)$", line)
        expression = chosen.group(1) if chosen else re.split(r"\s{2,}", line.strip())[-1]
        found.update(part.strip("() ") for part in expression.split(" AND "))
    return found


def check(root: Path, tag: str | None = None) -> list[str]:
    """Every disagreement found, as messages."""
    problems: list[str] = []
    version = workspace_version(root)
    release, suffix = parse_version(version)

    lock = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    names = member_names(root)
    locked = {p["name"]: p["version"] for p in lock if p["name"] in names and "source" not in p}
    for name in sorted(names):
        if locked.get(name) != version:
            problems.append(f"Cargo.lock: {name} is {locked.get(name)}, Cargo.toml says {version}")
    for package in lock:
        if package.get("source", CRATES_IO) != CRATES_IO:
            problems.append(f"Cargo.lock: {package['name']} does not come from crates.io")

    sections = changelog_sections((root / "CHANGELOG.md").read_text())
    released = [(name, date) for name, date, _ in sections if name != "Unreleased"]
    if not sections or sections[0][0] != "Unreleased":
        problems.append('CHANGELOG.md: the first section must be "Unreleased"')
    problems += [f"CHANGELOG.md: {name} has no date" for name, date in released if date is None]
    if suffix is None and (not released or released[0][0] != release):
        problems.append(f"CHANGELOG.md: the newest release is not {release}")
    if suffix is not None and release in [name for name, _ in released]:
        problems.append(f"Cargo.toml says {version}, but CHANGELOG.md has {release} released")
    listed = metainfo_releases((root / METAINFO).read_text())
    if listed != released:
        problems.append(f"{METAINFO}: its releases {listed} are not CHANGELOG.md's {released}")

    if tag is not None:
        if suffix is not None:
            problems.append(f"{version} is a development version: it cannot be released")
        if tag != f"v{version}":
            problems.append(f"the tag is {tag}, Cargo.toml says {version}")

    # The tray asks for its icons by these names; Flatpak exports only names that start with the id.
    wanted = set(re.findall(r'"([^"]+-symbolic)"',
                            (root / "crates/desktop/src/tray/mod.rs").read_text()))
    shipped = {icon.stem for icon in (root / "crates/desktop/icons").glob("*.svg")}
    if not wanted or wanted != shipped or any(not n.startswith(f"{APP_ID}-tray-") for n in wanted):
        problems.append(f"crates/desktop/icons holds {sorted(shipped)}, the tray asks for "
                        f"{sorted(wanted)}")

    imports = set()
    for file in (root / "app/qml").rglob("*.qml"):
        imports.update(re.findall(r"^import (Qt[\w.]*)", file.read_text(), re.MULTILINE))
    control = (root / "packaging/debian/control").read_text()
    for module in sorted(imports):
        package = QML_PACKAGES.get(module)
        if package is None:
            problems.append(f"packaging/package.py: QML_PACKAGES does not know {module}")
        elif not re.search(rf"^ {re.escape(package)},$", control, re.MULTILINE):
            problems.append(f"packaging/debian/control: {package} is missing (import {module})")

    spec = (root / "packaging/rpm/my-drive.spec").read_text()
    stated = re.search(r"^License:\s*(.+)$", spec, re.MULTILINE)
    stated_set = set(stated.group(1).split(" AND ")) if stated else set()
    expected = linked_licences((root / "THIRD-PARTY-LICENSES").read_text()) | {"GPL-3.0-or-later"}
    if stated_set != expected:
        problems.append("packaging/rpm/my-drive.spec: License must name exactly "
                        + " AND ".join(sorted(expected)))
    return problems


def notes(root: Path, version: str) -> str:
    for name, _, body in changelog_sections((root / "CHANGELOG.md").read_text()):
        if name == version:
            if not body:
                raise PackageError(f"CHANGELOG.md: the section of {version} is empty")
            return body
    raise PackageError(f"CHANGELOG.md has no section for {version}")


def replace_once(path: Path, pattern: str, new: str) -> None:
    text, count = re.subn(pattern, lambda _: new, path.read_text(), flags=re.MULTILINE)
    if count != 1:
        raise PackageError(f"{path}: expected one match of {pattern!r}, found {count}")
    path.write_text(text)


def bump(root: Path, version: str, date: str) -> None:
    """Writes `version` into Cargo.toml and Cargo.lock; for a release, dates the changelog's
    Unreleased section and lists the release in the AppStream metainfo."""
    release, suffix = parse_version(version)
    old = workspace_version(root)
    names = member_names(root)
    changelog = root / "CHANGELOG.md"
    sections = changelog_sections(changelog.read_text())
    if suffix is None:
        datetime.date.fromisoformat(date)
        if release in [name for name, _, _ in sections]:
            raise PackageError(f"CHANGELOG.md already has {release}")
        if not sections or sections[0][0] != "Unreleased" or not sections[0][2]:
            raise PackageError("CHANGELOG.md: nothing under Unreleased to release")
    replace_once(root / "Cargo.toml", rf'^version = "{re.escape(old)}"$', f'version = "{version}"')
    lock = root / "Cargo.lock"
    text = lock.read_text()
    for name in names:
        text = text.replace(f'name = "{name}"\nversion = "{old}"\n',
                            f'name = "{name}"\nversion = "{version}"\n')
    lock.write_text(text)
    if suffix is None:
        replace_once(changelog, r"^## \[Unreleased\]$",
                     f"## [Unreleased]\n\n## [{release}] - {date}")
        entry = f'    <release version="{release}" date="{date}"/>\n'
        metainfo = root / METAINFO
        if "  <releases/>\n" in metainfo.read_text():
            replace_once(metainfo, r"^  <releases/>\n", f"  <releases>\n{entry}  </releases>\n")
        else:
            replace_once(metainfo, r"^  <releases>\n", f"  <releases>\n{entry}")


def cargo_sources(lock_text: str) -> list[dict]:
    """flatpak-builder sources that rebuild `cargo vendor`'s folder from Cargo.lock: each crate's
    published archive with its checksum, and the file cargo checks a vendored crate with."""
    sources: list[dict] = []
    for package in tomllib.loads(lock_text)["package"]:
        if "source" not in package:
            continue
        name, version = package["name"], package["version"]
        if package["source"] != CRATES_IO:
            raise PackageError(f"{name} {version} does not come from crates.io")
        folder = f"vendor/{name}-{version}"
        sources.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": package["checksum"],
            "dest": folder,
        })
        sources.append({
            "type": "inline",
            "contents": json.dumps({"package": package["checksum"], "files": {}}),
            "dest": folder,
            "dest-filename": ".cargo-checksum.json",
        })
    return sources


def git(root: Path, *args: str) -> bytes:
    return subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True).stdout


def write_archive(folder: Path, prefix: str, path: Path, epoch: int) -> None:
    """`folder` as `prefix` in a .tar.xz whose bytes depend only on the files."""

    def plain(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = epoch
        info.mode = 0o755 if info.isdir() or info.mode & 0o100 else 0o644
        return info

    # xz's threaded output depends on the block size, not on the number of threads.
    with open(path, "wb") as out:
        xz = subprocess.Popen(["xz", "-6", "--threads=4", "--block-size=24MiB", "--stdout"],
                              stdin=subprocess.PIPE, stdout=out)
        assert xz.stdin is not None
        with xz.stdin, tarfile.open(fileobj=xz.stdin, mode="w|", format=tarfile.GNU_FORMAT) as tar:
            # tarfile adds a folder's entries sorted by name.
            tar.add(folder, prefix, filter=plain)
    if xz.wait() != 0:
        raise PackageError(f"xz failed writing {path}")


def render(text: str, values: dict[str, str], name: str) -> str:
    for key, value in values.items():
        text = text.replace(f"@{key}@", value)
    left = re.findall(r"@[A-Z_]+@", text)
    if left:
        raise PackageError(f"{name}: unknown placeholders {sorted(set(left))}")
    return text


def sources(root: Path, target: Path, revision: str) -> None:
    commit = git(root, "rev-parse", "--verify", f"{revision}^{{commit}}").decode().strip()
    epoch = int(git(root, "show", "--no-patch", "--format=%ct", commit))
    when = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc)
    if target.exists():
        raise PackageError(f"{target} exists already")
    target.parent.mkdir(parents=True, exist_ok=True)
    # Next to the target: the crates need some 400 MB, more than many a /tmp has; and the target
    # appears only when it is complete.
    with tempfile.TemporaryDirectory(prefix=".sources-", dir=target.parent) as scratch:
        out = Path(scratch) / "out"
        out.mkdir()
        tree = Path(scratch) / "tree"
        with tarfile.open(fileobj=io.BytesIO(git(root, "archive", commit))) as tar:
            tar.extractall(tree, filter="data")
        problems = check(tree)
        if problems:
            raise PackageError("\n".join(problems))
        version = workspace_version(tree)
        source = f"my-drive-{version}.tar.xz"
        vendor = f"my-drive-{version}-vendor.tar.xz"
        write_archive(tree, f"my-drive-{version}", out / source, epoch)
        subprocess.run(["cargo", "vendor", "--locked", "--versioned-dirs", "--quiet",
                        str(Path(scratch) / "vendor")],
                       cwd=tree, check=True, stdout=subprocess.DEVNULL)
        write_archive(Path(scratch) / "vendor", "vendor", out / vendor, epoch)

        values = {
            "VERSION": version,
            "NATIVE_VERSION": native_version(version),
            "MAINTAINER": MAINTAINER,
            "RPM_DATE": when.strftime("%a %b %d %Y"),
            "DEB_DATE": when.strftime("%a, %d %b %Y %H:%M:%S +0000"),
            "SOURCE_ARCHIVE": source,
            "SOURCE_SHA256": hashlib.sha256((out / source).read_bytes()).hexdigest(),
        }
        packaging = tree / "packaging"
        (out / "my-drive.spec").write_text(
            render((packaging / "rpm/my-drive.spec").read_text(), values, "my-drive.spec"))
        for system, codename in DEB_SYSTEMS.items():
            folder = out / f"debian-{system}"
            shutil.copytree(packaging / "debian", folder)
            text = (folder / "changelog").read_text()
            (folder / "changelog").write_text(render(
                text, {**values, "SYSTEM": system, "CODENAME": codename}, "debian/changelog"))
        flatpak = out / "flatpak"
        flatpak.mkdir()
        manifest = f"{APP_ID}.yml"
        text = render((packaging / "flatpak" / manifest).read_text(), values, manifest)
        (flatpak / manifest).write_text(text)
        if parse_version(version)[1] is None:
            # What goes to Flathub: the same manifest, reading the archive from the release.
            local, url = f"path: {source}\n", f"url: {RELEASES}/v{version}/{source}\n"
            if text.count(local) != 1:
                raise PackageError(f"{manifest}: expected one {local.strip()!r}")
            (flatpak / "flathub").mkdir()
            (flatpak / "flathub" / manifest).write_text(text.replace(local, url))
        (flatpak / "cargo-sources.json").write_text(
            json.dumps(cargo_sources((tree / "Cargo.lock").read_text()), indent=1) + "\n")
        shutil.copy(out / source, flatpak / source)
        (out / "SOURCE_DATE_EPOCH").write_text(f"{epoch}\n")
        (out / "VERSION").write_text(f"{version}\n")
        out.rename(target)
    print(f"sources of my-drive {version} from {commit[:12]} in {target}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Versions and sources of my-drive's packages.")
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("check")
    command.add_argument("--tag")
    command = commands.add_parser("version")
    command.add_argument("--format", choices=("semver", "rpm", "deb"), default="semver")
    command = commands.add_parser("notes")
    command.add_argument("version")
    command = commands.add_parser("bump")
    command.add_argument("version")
    command.add_argument("--date", default=datetime.date.today().isoformat())
    command = commands.add_parser("sources")
    command.add_argument("--out", type=Path, required=True)
    command.add_argument("--commit", default="HEAD")
    options = parser.parse_args(argv)
    try:
        if options.command == "check":
            problems = check(ROOT, options.tag)
            for problem in problems:
                print(problem, file=sys.stderr)
            if problems:
                return 1
            print(f"my-drive {workspace_version(ROOT)}: everything agrees")
        elif options.command == "version":
            version = workspace_version(ROOT)
            print(version if options.format == "semver" else native_version(version))
        elif options.command == "notes":
            print(notes(ROOT, options.version))
        elif options.command == "bump":
            bump(ROOT, options.version, options.date)
        else:
            sources(ROOT, options.out.absolute(), options.commit)
    except (PackageError, ValueError) as error:
        print(f"package.py: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        detail = (error.stderr or b"").decode(errors="replace").strip()
        print(f"package.py: {error}\n{detail}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
