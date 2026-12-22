# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of packaging/package.py.

Run: python3 -I -m unittest discover -s packaging/tests -p 'test_*.py'
"""

import importlib.util
import json
import shutil
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("package", ROOT / "packaging/package.py")
package = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package)


class Versions(unittest.TestCase):
    def test_native_form_sorts_before_the_release(self):
        self.assertEqual(package.native_version("0.1.0-dev"), "0.1.0~dev")
        self.assertEqual(package.native_version("1.2.3-rc.1"), "1.2.3~rc.1")
        self.assertEqual(package.native_version("1.2.3"), "1.2.3")

    def test_refuses_what_has_no_native_form(self):
        for text in ("1.2", "v1.2.3", "1.2.3+build", "1.2.3-rc-1", "01.2.3", "1.2.3-", "1.2.3\n"):
            with self.subTest(text), self.assertRaises(package.PackageError):
                package.parse_version(text)


class Changelog(unittest.TestCase):
    TEXT = ("# Changelog\n\n## [Unreleased]\n\nnew\n\n## [0.2.0] - 2027-02-01\n\n- two\n\n"
            "## [0.1.0] - 2027-01-01\n\n- one\n\n[0.1.0]: https://example.org\n")

    def test_sections(self):
        self.assertEqual(package.changelog_sections(self.TEXT), [
            ("Unreleased", None, "new"), ("0.2.0", "2027-02-01", "- two"),
            ("0.1.0", "2027-01-01", "- one")])

    def test_refuses_an_odd_heading(self):
        with self.assertRaises(package.PackageError):
            package.changelog_sections("## [Unreleased]\n\n## 0.1.0\n")


class CargoSources(unittest.TestCase):
    LOCK = ('version = 4\n[[package]]\nname = "ours"\nversion = "0.1.0"\n'
            '[[package]]\nname = "cc"\nversion = "1.0.0"\n'
            'source = "{}"\nchecksum = "ab"\n')

    def test_a_crate_is_an_archive_and_its_checksum_file(self):
        archive, checksum = package.cargo_sources(self.LOCK.format(package.CRATES_IO))
        self.assertEqual(archive["url"], "https://static.crates.io/crates/cc/cc-1.0.0.crate")
        self.assertEqual((archive["sha256"], archive["dest"]), ("ab", "vendor/cc-1.0.0"))
        self.assertEqual(json.loads(checksum["contents"]), {"package": "ab", "files": {}})

    def test_refuses_another_registry(self):
        with self.assertRaises(package.PackageError):
            package.cargo_sources(self.LOCK.format("git+https://example.org/cc"))


class Archives(unittest.TestCase):
    def test_same_files_same_bytes(self):
        with tempfile.TemporaryDirectory() as scratch:
            made = []
            for number in (1, 2):
                folder = Path(scratch) / f"tree{number}"
                folder.mkdir()
                names = ["a", "b", "c"] if number == 1 else ["c", "b", "a"]
                for name in names:
                    (folder / name).write_text(name)
                (folder / "a").chmod(0o700 if number == 1 else 0o755)
                path = Path(scratch) / f"{number}.tar.xz"
                package.write_archive(folder, "top", path, 1_000_000)
                made.append(path.read_bytes())
            self.assertEqual(made[0], made[1])
            with tarfile.open(Path(scratch) / "1.tar.xz") as tar:
                self.assertEqual(tar.getnames(), ["top", "top/a", "top/b", "top/c"])


class Repository(unittest.TestCase):
    """The checks and `bump`, on a copy of the files they read."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        members = package.tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["members"]
        for name in ["Cargo.toml", "Cargo.lock", "CHANGELOG.md", "THIRD-PARTY-LICENSES",
                     package.METAINFO, "packaging/debian/control",
                     "packaging/rpm/my-drive.spec", *[f"{m}/Cargo.toml" for m in members]]:
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, self.root / name)
        for folder in ("crates/desktop/icons", "crates/desktop/src/tray"):
            shutil.copytree(ROOT / folder, self.root / folder)
        shutil.copytree(ROOT / "app/qml", self.root / "app/qml", dirs_exist_ok=True)

    def edit(self, name, old, new):
        path = self.root / name
        text = path.read_text()
        self.assertIn(old, text)
        path.write_text(text.replace(old, new, 1))

    def test_the_repository_agrees(self):
        self.assertEqual(package.check(self.root), [])

    def test_a_release_and_the_next_development_version(self):
        package.bump(self.root, "7.0.0", "2027-01-15")
        self.assertEqual(package.check(self.root, "v7.0.0"), [])
        self.assertTrue(package.notes(self.root, "7.0.0"))
        package.bump(self.root, "7.1.0-dev", "2027-01-15")
        self.assertEqual(package.check(self.root), [])
        self.edit("CHANGELOG.md", "## [Unreleased]\n", "## [Unreleased]\n\n- more\n")
        package.bump(self.root, "7.1.0", "2027-02-15")
        self.assertEqual(package.check(self.root, "v7.1.0"), [])
        self.assertEqual(package.metainfo_releases((self.root / package.METAINFO).read_text()),
                         [("7.1.0", "2027-02-15"), ("7.0.0", "2027-01-15")])

    def test_nothing_to_release_is_refused(self):
        package.bump(self.root, "7.0.0", "2027-01-15")
        with self.assertRaises(package.PackageError):
            package.bump(self.root, "7.0.1", "2027-01-16")

    def test_a_development_version_has_no_tag(self):
        package.bump(self.root, "7.0.0-dev", "2027-01-15")
        self.assertTrue(package.check(self.root, "v7.0.0-dev"))

    def test_each_disagreement_is_found(self):
        version = package.workspace_version(self.root)
        cases = {
            "Cargo.lock": (f'name = "my-drived"\nversion = "{version}"',
                           'name = "my-drived"\nversion = "9.9.9"'),
            "CHANGELOG.md": ("## [Unreleased]", "## [9.9.9] - 2027-01-01"),
            package.METAINFO: ("<releases/>", '<releases><release version="9.9.9" '
                                              'date="2027-01-01"/></releases>'),
            "crates/desktop/src/tray/mod.rs": ("-tray-idle-symbolic", "-tray-asleep-symbolic"),
            "packaging/debian/control": (" qml6-module-qtquick-shapes,\n", ""),
            "packaging/rpm/my-drive.spec": (" AND Zlib", ""),
        }
        for name, (old, new) in cases.items():
            with self.subTest(name):
                original = (self.root / name).read_text()
                self.edit(name, old, new)
                self.assertEqual(len(package.check(self.root)),
                                 2 if name == "CHANGELOG.md" else 1)
                (self.root / name).write_text(original)


if __name__ == "__main__":
    unittest.main()
