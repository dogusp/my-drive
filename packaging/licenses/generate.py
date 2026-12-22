#!/usr/bin/env python3
"""Write THIRD-PARTY-LICENSES: the notices of everything built into my-drive's programs.

The file lists the Rust crates compiled into the programs we ship (every workspace member with a
binary target: today `my-drive`, `my-drived` and `my-drive-cli`) and the fonts and icons the window bundles, each
with the full text of its licence. Packages install it next to `LICENSE`, and the window's About
page shows it (DESIGN §9.5).

The crates come from cargo-about, run once per shipped program: cargo-about takes the whole
workspace or one package as the root of its graph, and the whole workspace would bring in the
normal dependencies of test-only members (`my-drive-test-bus`, `my-drive-qml-tests`), which are
never shipped. The runs are merged here and rendered as plain text.

Everything runs with `--frozen` after one `cargo fetch --locked`: the result depends only on
`Cargo.lock`, `about.toml`, the crates' own files and the pinned cargo-about version, never on a
network service, so CI regenerates the file byte for byte and fails when the committed one is out
of date.

Usage (docs/DEVELOPMENT.md, "Third-party licences"):
    python3 -I packaging/licenses/generate.py           # rewrite THIRD-PARTY-LICENSES
    python3 -I packaging/licenses/generate.py --check   # fail if it is out of date

Tests: python3 -I -m unittest discover -s packaging/licenses -p 'test_*.py'
"""

from __future__ import annotations

import argparse
import dataclasses
import difflib
import functools
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import unicodedata
from collections.abc import Callable, Iterable

# The cargo-about release the file is generated with. Another version may find licence files
# differently, so the script refuses any other; CI installs this one (`.github/workflows/ci.yml`,
# job `licenses`), and both are bumped together.
CARGO_ABOUT_VERSION = "0.9.3"

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
OUTPUT = ROOT / "THIRD-PARTY-LICENSES"
CONFIG = ROOT / "about.toml"

WIDTH = 78
RULE = "=" * WIDTH


@dataclasses.dataclass(frozen=True)
class Asset:
    """A file bundled into the window that is not a Rust crate."""

    name: str
    used_for: str
    licence: str
    source: str
    licence_file: str  # relative to the repository root


# The window compiles these into its binary (app/build.rs). Their licence files are read as they
# are; a new bundled asset is added here and to packaging/README.md.
ASSETS = (
    Asset(
        name="Inter",
        used_for="the window's typeface",
        licence="SIL Open Font License 1.1 (OFL-1.1)",
        source="https://github.com/rsms/inter",
        licence_file="app/resources/fonts/LICENSE.txt",
    ),
    Asset(
        name="Lucide",
        used_for="the window's icons",
        licence="ISC License (ISC); the icons that come from Feather: MIT License (MIT)",
        source="https://github.com/lucide-icons/lucide",
        licence_file="app/resources/icons/LICENSE",
    ),
    Asset(
        name="xdg-activation-v1 (wayland-protocols)",
        used_for="the window's Wayland activation code, generated from the protocol",
        licence="MIT License (MIT)",
        source="https://gitlab.freedesktop.org/wayland/wayland-protocols",
        licence_file="app/cpp/protocols/LICENSE",
    ),
)

HEADER = """\
Third-party licences of my-drive

my-drive is free software under the GNU General Public License, version 3 or
later (the file LICENSE). Its programs, my-drive, my-drived and my-drive-cli, are built with
the work of others: the fonts, icons, Wayland protocol and Rust crates listed
below, each under the licence whose full text follows in this file.

Qt is not part of this file. my-drive links it dynamically from the system or
the Flatpak runtime, which ship it with its own licence (LGPL-3.0).

This file is generated from Cargo.lock by packaging/licenses/generate.py;
do not edit it by hand (docs/DEVELOPMENT.md, "Third-party licences").
"""


class GenerationError(Exception):
    """A step failed; the message says which and how to fix it."""


@dataclasses.dataclass(frozen=True)
class Crate:
    name: str
    version: str
    expression: str
    repository: str
    directory: str


@dataclasses.dataclass
class Notices:
    """The merged result of every cargo-about run."""

    # crate id -> crate
    crates: dict[str, Crate]
    # (licence full name, SPDX id, normalised text) -> ids of the crates under it
    groups: dict[tuple[str, str, str], set[str]]


def normalise_text(text: str) -> str:
    """One form for every licence text: LF line ends, tabs as spaces, no trailing blanks, no
    blank edges.

    Old licence files indent with tabs; expanding them to the usual eight-column stops keeps
    their layout and leaves the file free of control characters.
    """
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    lines = [line.expandtabs(8).rstrip() for line in lines]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


def version_key(version: str) -> tuple:
    """Order versions as Semantic Versioning does: 0.9 before 0.10, 1.0.0-dev before 1.0.0."""
    version = version.split("+", 1)[0]  # build metadata does not order
    core, _, pre = version.partition("-")
    parts = tuple((0, int(p), "") if p.isdigit() else (1, 0, p) for p in core.split("."))
    return (parts, 0 if pre else 1, pre)


def crate_key(crate: Crate) -> tuple:
    return (crate.name, version_key(crate.version))


def merge(reports: Iterable[dict]) -> Notices:
    """Merge cargo-about's JSON reports: one entry per crate and per distinct licence text."""
    notices = Notices(crates={}, groups={})
    for report in reports:
        for entry in report["crates"]:
            package = entry["package"]
            licence = entry["license"]
            notices.crates.setdefault(
                package["id"],
                Crate(
                    name=package["name"],
                    version=package["version"],
                    expression=licence if isinstance(licence, str) else json.dumps(licence),
                    repository=package.get("repository") or "",
                    directory=str(pathlib.PurePath(package["manifest_path"]).parent),
                ),
            )
        for licence in report["licenses"]:
            key = (licence["name"], licence["id"], normalise_text(licence["text"]))
            users = notices.groups.setdefault(key, set())
            for used in licence["used_by"]:
                users.add(used["crate"]["id"])
    listed = set().union(*notices.groups.values()) if notices.groups else set()
    unknown = sorted(listed - notices.crates.keys())
    if unknown:
        raise GenerationError(
            "cargo-about listed licence users missing from its crates: " + ", ".join(unknown)
        )
    missing = sorted(
        f"{c.name} {c.version}" for i, c in notices.crates.items() if i not in listed
    )
    if missing:
        raise GenerationError(
            "cargo-about found no licence text for: " + ", ".join(missing)
        )
    return notices


_COPYRIGHT_TAG = re.compile(rb"SPDX-FileCopyrightText:[ \t]*([^\r\n]*)")
_COMMENT_TAIL = re.compile(r"\s*(\*/|-->|#\}|\"\"\"|'''|\")?\s*$")
_YEARS_HOLDER = re.compile(
    r"^(?:(?:Copyright|\(c\)|\(C\)|©)\s*)*"
    r"(?P<years>\d{4}(?:\s*[-–]\s*\d{4})?(?:\s*,\s*\d{4}(?:\s*[-–]\s*\d{4})?)*)\s*,?\s+"
    r"(?P<holder>.+)$"
)
# Files larger than this are data (generated bindings, tables), not sources with a header.
_MAX_SCANNED_BYTES = 4 * 1024 * 1024


def collapse_copyrights(tags: Iterable[str]) -> list[str]:
    """Turn REUSE copyright tags into one line per holder, with the span of its years."""
    years: dict[str, set[int]] = {}
    verbatim: set[str] = set()
    for raw in tags:
        tag = _COMMENT_TAIL.sub("", raw).strip()
        if not tag:
            continue
        match = _YEARS_HOLDER.match(tag)
        if not match:
            # A tag names a copyright holder even when it gives no year ("CXX Authors").
            if not re.match(r"(?i)(copyright|\(c\)|©)", tag):
                tag = f"Copyright {tag}"
            verbatim.add(tag)
            continue
        found = {int(y) for y in re.findall(r"\d{4}", match.group("years"))}
        years.setdefault(match.group("holder").strip(), set()).update(found)
    lines = []
    for holder in sorted(years):
        span = sorted(years[holder])
        when = str(span[0]) if span[0] == span[-1] else f"{span[0]}-{span[-1]}"
        lines.append(f"Copyright {when} {holder}")
    lines.extend(sorted(verbatim))
    return lines


def scan_copyrights(directory: str) -> list[str]:
    """The REUSE copyright tags (`SPDX-FileCopyrightText`) in a crate's files.

    Crates that follow REUSE (cxx-qt, for one) state their copyright in each file's header and
    ship no licence file, so cargo-about falls back to the licence's canonical text, which names
    nobody. These lines carry the copyright notice that text asks to keep.
    """
    tags = []
    base = pathlib.Path(directory)
    for path in sorted(base.rglob("*")):
        if not path.is_file() or path.is_symlink():
            continue
        if path.stat().st_size > _MAX_SCANNED_BYTES:
            continue
        for match in _COPYRIGHT_TAG.finditer(path.read_bytes()):
            tags.append(match.group(1).decode("utf-8", "replace"))
    return collapse_copyrights(tags)


# Default-ignorable code points that are not in category Cf (Unicode's
# Default_Ignorable_Code_Point, DerivedCoreProperties.txt): they draw as nothing, so they can hide
# text or make two names look alike. Python's unicodedata has no such property, so they are named
# here; the unassigned ones are caught as category Cn.
_INVISIBLE_NOT_CF = (
    (0x034F, 0x034F),  # combining grapheme joiner
    (0x115F, 0x1160),  # Hangul choseong and jungseong fillers
    (0x17B4, 0x17B5),  # Khmer inherent vowels
    (0x180B, 0x180F),  # Mongolian free variation selectors (U+180E is Cf)
    (0x3164, 0x3164),  # Hangul filler
    (0xFE00, 0xFE0F),  # variation selectors
    (0xFFA0, 0xFFA0),  # halfwidth Hangul filler
    (0xE0100, 0xE01EF),  # variation selectors supplement
)


def _quoted(text: str) -> str:
    """`text` in single quotes for an error message, every unsafe character written as \\uXXXX.

    repr() is not enough: it leaves the characters Python counts as printable, such as fillers
    and variation selectors, as they are.
    """
    shown = "".join(
        f"\\u{{{ord(char):04X}}}" if unsafe_character(char) or char in "'\\" else char
        for char in text
    )
    return f"'{shown}'"


def unsafe_character(text: str) -> str | None:
    """The first character that must not reach the file, as U+XXXX with its name, or None.

    The file is read in terminals, pagers and the window's About page. Control characters (C0
    but the line feed, DEL, C1) can move a terminal's cursor or rewrite what was shown, format
    characters (Unicode category Cf, the bidirectional overrides and isolates among them) can
    make text display in another order than it is stored, and U+2028/U+2029 break lines where
    nothing shows a line end, and the other default-ignorable characters (fillers, variation
    selectors) draw as nothing. Unassigned, private-use and surrogate code points are refused too.
    None of them belongs in a licence notice.
    """
    for char in text:
        code = ord(char)
        if (
            (code < 0x20 and char != "\n")
            or 0x7F <= code <= 0x9F
            or char in "\u2028\u2029"
            or unicodedata.category(char) in ("Cf", "Cn", "Co", "Cs", "Me")
            or any(low <= code <= high for low, high in _INVISIBLE_NOT_CF)
        ):
            name = unicodedata.name(char, "control character")
            return f"U+{code:04X} ({name})"
    return None


def _checked(text: str, origin: str) -> str:
    found = unsafe_character(text)
    if found:
        raise GenerationError(
            f"{origin} would put {found} into THIRD-PARTY-LICENSES; such characters can hide or "
            "reorder what readers see, so the file is not written"
        )
    return text


def _section(title: str) -> list[str]:
    return ["", "", RULE, title, RULE, ""]


def render(
    notices: Notices,
    assets: Iterable[Asset],
    read_asset: Callable[[Asset], str],
    copyrights: Callable[[Crate], list[str]],
) -> str:
    """The whole file. Its order depends on nothing but the content.

    Every piece is checked as it is added (`unsafe_character`), so an error names the crate or
    the asset it came from.
    """
    assets = sorted(assets, key=lambda a: a.name.lower())
    crates = notices.crates
    under: dict[str, set[str]] = {}
    for (_, licence_id, _), users in notices.groups.items():
        for crate_id in users:
            under.setdefault(crate_id, set()).add(licence_id)

    def label(crate: Crate) -> str:
        return f"the crate {_quoted(crate.name)} {_quoted(crate.version)}"

    out = _checked(HEADER, "the header").rstrip("\n").split("\n")

    out += _section("Contents")
    out.append("Fonts and icons")
    for asset in assets:
        out.append(_checked(f"  {asset.name}: {asset.licence}", f"the asset {_quoted(asset.name)}"))
    out.append("")
    ordered = sorted(crates.items(), key=lambda kv: crate_key(kv[1]))
    out.append(f"Rust crates ({len(ordered)})")
    labels = {i: f"{c.name} {c.version}" for i, c in ordered}
    width = max((len(text) for text in labels.values()), default=0)
    for crate_id, crate in ordered:
        chosen = " AND ".join(sorted(under[crate_id]))
        line = f"  {labels[crate_id]:<{width}}  {crate.expression}"
        if chosen != crate.expression:
            line += f" (here under {chosen})"
        out.append(_checked(line, label(crate)))

    for asset in assets:
        origin = f"the asset {_quoted(asset.name)}"
        out += _section(_checked(f"{asset.name}: {asset.licence}", origin))
        out.append(_checked(f"Used for {asset.used_for}. Source: {asset.source}", origin))
        out.append("")
        out.append(_checked(normalise_text(read_asset(asset)), f"the licence file of {origin}"))

    def group_key(item):
        (name, licence_id, text), users = item
        first = min(crate_key(crates[u]) for u in users)
        return (licence_id, first, text)

    for (name, licence_id, text), users in sorted(notices.groups.items(), key=group_key):
        listed = sorted(users, key=lambda u: crate_key(crates[u]))
        names = ", ".join(f"{_quoted(crates[u].name)} {_quoted(crates[u].version)}" for u in listed)
        out += _section(_checked(f"{name} ({licence_id})", f"the licence name used by {names}"))
        out.append("Used by:")
        for crate_id in listed:
            crate = crates[crate_id]
            line = f"  {crate.name} {crate.version}"
            if crate.repository:
                line += f"  {crate.repository}"
            out.append(_checked(line, label(crate)))
            for copyright_line in copyrights(crate):
                out.append(
                    _checked(f"    {copyright_line}", f"a copyright tag of {label(crate)}")
                )
        out.append("")
        out.append(_checked(text, f"the licence text used by {names}"))

    return "\n".join(out) + "\n"


def _run(command: list[str]) -> str:
    try:
        done = subprocess.run(command, check=True, stdout=subprocess.PIPE, encoding="utf-8")
    except FileNotFoundError as error:
        raise GenerationError(f"{command[0]} is not installed: {error}") from error
    except subprocess.CalledProcessError as error:
        raise GenerationError(
            f"`{' '.join(command)}` failed with status {error.returncode}"
        ) from error
    return done.stdout


def find_cargo_about(given: str | None) -> str:
    path = given or os.environ.get("CARGO_ABOUT") or shutil.which("cargo-about")
    if not path:
        raise GenerationError(
            f"cargo-about {CARGO_ABOUT_VERSION} was not found: put it on PATH, set CARGO_ABOUT "
            "or pass --cargo-about (docs/DEVELOPMENT.md, \"Third-party licences\")"
        )
    version = _run([path, "--version"]).split()
    if version[-1:] != [CARGO_ABOUT_VERSION]:
        raise GenerationError(
            f"{path} is {' '.join(version)}; this file is generated with cargo-about "
            f"{CARGO_ABOUT_VERSION}"
        )
    return path


def shipped_manifests() -> list[str]:
    """The manifests of the workspace members that build a program."""
    metadata = json.loads(
        _run(
            [
                "cargo", "metadata", "--frozen", "--no-deps", "--format-version", "1",
                "--manifest-path", str(ROOT / "Cargo.toml"),
            ]
        )
    )
    members = set(metadata["workspace_members"])
    manifests = sorted(
        package["manifest_path"]
        for package in metadata["packages"]
        if package["id"] in members
        and any("bin" in target["kind"] for target in package["targets"])
    )
    if not manifests:
        raise GenerationError("no workspace member builds a program")
    return manifests


def generate(cargo_about: str) -> str:
    # A crate listed under several licence texts is scanned once.
    cached_scan = functools.lru_cache(maxsize=None)(scan_copyrights)
    _run(["cargo", "fetch", "--locked", "--manifest-path", str(ROOT / "Cargo.toml")])
    reports = []
    for manifest in shipped_manifests():
        print(f"generate.py: crates built into {manifest}", file=sys.stderr)
        reports.append(
            json.loads(
                _run(
                    [
                        cargo_about, "generate", "--frozen", "--fail",
                        "--config", str(CONFIG), "--format", "json",
                        "--manifest-path", manifest,
                    ]
                )
            )
        )
    return render(
        merge(reports),
        ASSETS,
        read_asset=lambda asset: (ROOT / asset.licence_file).read_text(encoding="utf-8"),
        copyrights=lambda crate: cached_scan(crate.directory),
    )


def check(expected: str, path: pathlib.Path) -> int:
    """0 when the file matches, 1 with a diff and the fix when it does not."""
    try:
        current = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        current = ""
    if current == expected:
        print(f"{path.name} is up to date.", file=sys.stderr)
        return 0
    diff = list(
        difflib.unified_diff(
            current.splitlines(keepends=True),
            expected.splitlines(keepends=True),
            f"{path.name} (committed)",
            f"{path.name} (from Cargo.lock)",
        )
    )
    sys.stderr.writelines(diff[:400])
    if len(diff) > 400:
        print(f"\n... {len(diff) - 400} more lines of difference", file=sys.stderr)
    print(
        f"\n{path.name} is out of date. Regenerate it with "
        "`python3 -I packaging/licenses/generate.py` and commit it with the change "
        "(docs/DEVELOPMENT.md, \"Third-party licences\").",
        file=sys.stderr,
    )
    return 1


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument(
        "--check", action="store_true", help="fail if THIRD-PARTY-LICENSES is out of date"
    )
    parser.add_argument("--cargo-about", help="path of the cargo-about binary")
    args = parser.parse_args(argv)
    try:
        text = generate(find_cargo_about(args.cargo_about))
    except GenerationError as error:
        print(f"generate.py: {error}", file=sys.stderr)
        return 2
    if args.check:
        return check(text, OUTPUT)
    OUTPUT.write_text(text, encoding="utf-8")
    print(f"Wrote {OUTPUT.relative_to(ROOT)}.", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
