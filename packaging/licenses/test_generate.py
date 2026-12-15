"""Tests of generate.py's merging and rendering, on hand-made cargo-about reports.

Run: python3 -I -m unittest discover -s packaging/licenses -p 'test_*.py'
The real run against Cargo.lock is CI's `licenses` job (`generate.py --check`).
"""

import contextlib
import io
import pathlib
import random
import tempfile
import tomllib
import unittest

import generate

MIT_A = "Copyright (c) 2020 A\r\n\r\nPermission is hereby granted...   \r\n\r\n"
MIT_B = "Copyright (c) 2021 B\n\nPermission is hereby granted...\n"
APACHE = "Apache License\nVersion 2.0\n"


def package(name, version, licence, directory="/registry"):
    return {
        "package": {
            "id": f"registry#{name}@{version}",
            "name": name,
            "version": version,
            "repository": f"https://example.org/{name}",
            "manifest_path": f"{directory}/{name}-{version}/Cargo.toml",
        },
        "license": licence,
    }


def licence(name, spdx, text, *crates):
    return {
        "name": name,
        "id": spdx,
        "text": text,
        "used_by": [{"crate": {"id": f"registry#{c}"}} for c in crates],
    }


def report(packages, licences):
    return {"overview": [], "crates": packages, "licenses": licences}


# The window's report: two crates under MIT (different texts), one under Apache-2.0.
WINDOW = report(
    [
        package("alpha", "1.0.0", "MIT OR Apache-2.0"),
        package("beta", "0.10.0", "MIT"),
        package("gamma", "2.0.0", "Apache-2.0"),
    ],
    [
        licence("MIT License", "MIT", MIT_A, "alpha@1.0.0"),
        licence("MIT License", "MIT", MIT_B, "beta@0.10.0"),
        licence("Apache License 2.0", "Apache-2.0", APACHE, "gamma@2.0.0"),
    ],
)

# The daemon's report: one crate shared with the window, one of its own, and an older beta whose
# MIT text is the window's alpha text with other line ends.
DAEMON = report(
    [
        package("alpha", "1.0.0", "MIT OR Apache-2.0"),
        package("beta", "0.9.0", "MIT"),
        package("delta", "3.1.4", "MIT"),
    ],
    [
        licence("MIT License", "MIT", MIT_A.replace("\r\n", "\n"), "alpha@1.0.0", "beta@0.9.0"),
        licence("MIT License", "MIT", MIT_B, "delta@3.1.4"),
    ],
)

ASSETS = (
    generate.Asset("Zeta", "a test", "Zero Licence (0BSD)", "https://example.org/z", "z.txt"),
    generate.Asset("Font", "the text", "OFL-1.1", "https://example.org/f", "f.txt"),
)


def render(reports, copyrights=lambda crate: []):
    return generate.render(
        generate.merge(reports),
        ASSETS,
        read_asset=lambda asset: f"Licence text of {asset.name}\n",
        copyrights=copyrights,
    )


class MergeTest(unittest.TestCase):
    def test_every_crate_of_every_program_appears_once(self):
        notices = generate.merge([WINDOW, DAEMON])
        names = sorted(f"{c.name} {c.version}" for c in notices.crates.values())
        self.assertEqual(
            names, ["alpha 1.0.0", "beta 0.10.0", "beta 0.9.0", "delta 3.1.4", "gamma 2.0.0"]
        )

    def test_texts_that_differ_only_in_line_ends_and_blanks_are_one_group(self):
        notices = generate.merge([WINDOW, DAEMON])
        mit = {k: v for k, v in notices.groups.items() if k[1] == "MIT"}
        self.assertEqual(len(mit), 2)
        by_text = {text.split("\n")[0]: users for (_, _, text), users in mit.items()}
        self.assertEqual(
            by_text["Copyright (c) 2020 A"], {"registry#alpha@1.0.0", "registry#beta@0.9.0"}
        )
        self.assertEqual(
            by_text["Copyright (c) 2021 B"], {"registry#beta@0.10.0", "registry#delta@3.1.4"}
        )

    def test_a_crate_without_a_licence_text_stops_the_run(self):
        broken = report([package("lonely", "1.0.0", "MIT")], [])
        with self.assertRaisesRegex(generate.GenerationError, "lonely 1.0.0"):
            generate.merge([broken])

    def test_a_licence_user_that_is_not_a_listed_crate_stops_the_run(self):
        broken = report([], [licence("MIT License", "MIT", MIT_A, "ghost@1.0.0")])
        with self.assertRaisesRegex(generate.GenerationError, "ghost@1.0.0"):
            generate.merge([broken])

    def test_no_reports_give_an_empty_list(self):
        notices = generate.merge([])
        self.assertEqual((notices.crates, notices.groups), ({}, {}))


class RenderTest(unittest.TestCase):
    def test_the_output_does_not_depend_on_the_order_of_its_input(self):
        expected = render([WINDOW, DAEMON])
        rng = random.Random(7)
        for _ in range(20):
            shuffled = []
            for original in (DAEMON, WINDOW):
                copy = {
                    "overview": [],
                    "crates": rng.sample(original["crates"], len(original["crates"])),
                    "licenses": [
                        dict(entry, used_by=rng.sample(entry["used_by"], len(entry["used_by"])))
                        for entry in rng.sample(original["licenses"], len(original["licenses"]))
                    ],
                }
                shuffled.append(copy)
            self.assertEqual(render(rng.sample(shuffled, 2)), expected)

    def test_the_users_of_a_licence_are_listed_in_order(self):
        names = [f"crate{n:02d}" for n in range(40)]
        many = report(
            [package(name, "1.0.0", "MIT") for name in reversed(names)],
            [licence("MIT License", "MIT", MIT_A, *(f"{n}@1.0.0" for n in names))],
        )
        text = render([many])
        users = text.split("Used by:\n", 1)[1].split("\n\n", 1)[0].split("\n")
        self.assertEqual(users, [f"  {n} 1.0.0  https://example.org/{n}" for n in names])

    def test_versions_sort_by_number_not_by_text(self):
        text = render([WINDOW, DAEMON])
        self.assertLess(text.index("beta 0.9.0"), text.index("beta 0.10.0"))

    def test_the_contents_name_the_licence_a_choice_is_listed_under(self):
        text = render([WINDOW, DAEMON])
        self.assertRegex(text, r"\n  alpha 1\.0\.0 +MIT OR Apache-2\.0 \(here under MIT\)\n")
        self.assertRegex(text, r"\n  gamma 2\.0\.0 +Apache-2\.0\n")
        self.assertIn("Rust crates (5)", text)

    def test_assets_come_first_sorted_with_their_texts(self):
        text = render([WINDOW, DAEMON])
        self.assertLess(text.index("Licence text of Font"), text.index("Licence text of Zeta"))
        self.assertLess(text.index("Licence text of Zeta"), text.index("Apache License\n"))

    def test_every_licence_text_is_written_once_and_normalised(self):
        text = render([WINDOW, DAEMON])
        self.assertEqual(text.count("Copyright (c) 2020 A"), 1)
        self.assertEqual(text.count("Copyright (c) 2021 B"), 1)
        self.assertEqual(text.count("Apache License\nVersion 2.0"), 1)
        self.assertNotIn("\r", text)
        self.assertFalse(any(line != line.rstrip() for line in text.split("\n")))
        self.assertTrue(text.endswith("\n") and not text.endswith("\n\n"))

    def test_copyright_lines_follow_their_crate(self):
        def copyrights(crate):
            return ["Copyright 2024 Gamma Ltd"] if crate.name == "gamma" else []

        text = render([WINDOW, DAEMON], copyrights)
        self.assertIn(
            "  gamma 2.0.0  https://example.org/gamma\n    Copyright 2024 Gamma Ltd\n", text
        )

    def test_no_local_path_is_written(self):
        self.assertNotIn("/registry", render([WINDOW, DAEMON]))


class CopyrightTest(unittest.TestCase):
    def test_years_of_one_holder_become_one_span(self):
        lines = generate.collapse_copyrights(
            [
                "2023 Example AB, a company <info@example.org>",
                "2021 Example AB, a company <info@example.org> */",
                "2025 Example AB, a company <info@example.org> -->",
                "Copyright (c) 2019-2020, 2022 Other Org",
            ]
        )
        self.assertEqual(
            lines,
            [
                "Copyright 2021-2025 Example AB, a company <info@example.org>",
                "Copyright 2019-2022 Other Org",
            ],
        )

    def test_a_tag_without_a_year_is_kept_as_a_holder(self):
        self.assertEqual(
            generate.collapse_copyrights(["CXX Authors", "© The Authors", ""]),
            ["Copyright CXX Authors", "© The Authors"],
        )

    def test_a_single_year_stays_single(self):
        self.assertEqual(
            generate.collapse_copyrights(["2022 Solo"]), ["Copyright 2022 Solo"]
        )

    def test_scanning_reads_the_tags_of_every_file_below_the_crate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "lib.rs").write_text(
                "// SPDX-FileCopyrightText: 2021 Holder <h@example.org>\n"
                "// SPDX-License-Identifier: MIT OR Apache-2.0\n"
            )
            (root / "include").mkdir()
            (root / "include" / "a.h").write_bytes(
                b"/* SPDX-FileCopyrightText: 2024 Holder <h@example.org> */\r\n\xff\xfe"
            )
            (root / "README.md").write_text("nothing here\n")
            self.assertEqual(
                generate.scan_copyrights(tmp),
                ["Copyright 2021-2024 Holder <h@example.org>"],
            )


class UnsafeCharacterTest(unittest.TestCase):
    # One or more examples of every class the file must never contain.
    UNSAFE = {
        "C0 escape": "\x1b",
        "C0 tab": "\t",
        "C0 carriage return": "\r",
        "C0 null": "\x00",
        "DEL": "\x7f",
        "C1 next line": "\x85",
        "C1 control sequence introducer": "\x9b",
        "Cf right-to-left override": "\u202e",
        "Cf first strong isolate": "\u2068",
        "Cf zero width space": "\u200b",
        "Cf byte order mark": "\ufeff",
        "Cf soft hyphen": "\u00ad",
        "line separator": "\u2028",
        "paragraph separator": "\u2029",
        "combining grapheme joiner": "\u034f",
        "Hangul filler": "\u3164",
        "Hangul choseong filler": "\u115f",
        "halfwidth Hangul filler": "\uffa0",
        "variation selector": "\ufe0f",
        "variation selector supplement": "\U000e0100",
        "unassigned": "\u0378",
        "private use": "\ue000",
        "enclosing circle": "\u20dd",
    }

    def test_every_class_is_found(self):
        for what, char in self.UNSAFE.items():
            with self.subTest(what):
                found = generate.unsafe_character(f"Copyright 2024 A{char}B\n")
                self.assertIsNotNone(found)
                self.assertTrue(found.startswith(f"U+{ord(char):04X} "), found)

    def test_tabs_in_a_licence_text_become_spaces(self):
        text = generate.normalise_text("Copyright\t(c) 1990\n\tThe Regents\t\n")
        self.assertEqual(text, "Copyright       (c) 1990\n        The Regents")
        self.assertIsNone(generate.unsafe_character(text))

    def test_line_feeds_and_ordinary_text_pass(self):
        self.assertIsNone(
            generate.unsafe_character("Klarälvdalens © 2021–2026 <info@example.org>\n\n")
        )

    def test_the_committed_file_passes(self):
        text = (generate.ROOT / "THIRD-PARTY-LICENSES").read_text(encoding="utf-8")
        self.assertIsNone(generate.unsafe_character(text))


class RenderRefusesUnsafeTextTest(unittest.TestCase):
    def assert_refused(self, reports, needle, copyrights=None, read_asset=None, skip=()):
        for what, char in UnsafeCharacterTest.UNSAFE.items():
            if char in skip:
                continue
            with self.subTest(what):
                with self.assertRaises(generate.GenerationError) as caught:
                    generate.render(
                        generate.merge(reports(char)),
                        ASSETS,
                        read_asset=read_asset(char) if read_asset else lambda a: "Text\n",
                        copyrights=(lambda c: copyrights(c, char)) if copyrights else lambda c: [],
                    )
                message = str(caught.exception)
                self.assertIn(needle, message)
                self.assertIn(f"U+{ord(char):04X}", message)
                # The message escapes what it quotes, so it is safe to print.
                self.assertIsNone(generate.unsafe_character(message), message)

    def test_in_a_licence_text_the_error_names_its_crates(self):
        # The character sits inside a line: at a line's end, normalisation strips the ones that
        # are white space, which is harmless. A lone CR is a line end in a licence text, and is
        # normalised (test below), so it is not refused there; a tab becomes spaces.
        self.assert_refused(
            lambda char: [
                report(
                    [package("alpha", "1.0.0", "MIT"), package("beta", "2.0.0", "MIT")],
                    [
                        licence(
                            "MIT License",
                            "MIT",
                            f"Copyright 2020 A{char}B\nPermission is granted.",
                            "alpha@1.0.0",
                            "beta@2.0.0",
                        )
                    ],
                )
            ],
            "the licence text used by 'alpha' '1.0.0', 'beta' '2.0.0'",
            skip=("\r", "\t"),
        )

    def test_carriage_returns_in_licence_texts_become_line_feeds(self):
        text = render(
            [
                report(
                    [package("alpha", "1.0.0", "MIT")],
                    [licence("MIT License", "MIT", "Old\rMac\r\nDOS\n", "alpha@1.0.0")],
                )
            ]
        )
        self.assertIn("\nOld\nMac\nDOS\n", text)
        self.assertIsNone(generate.unsafe_character(text))

    def test_in_a_crate_name_the_error_names_the_crate(self):
        self.assert_refused(
            lambda char: [
                report(
                    [package(f"evil{char}", "1.0.0", "MIT")],
                    [licence("MIT License", "MIT", MIT_A, f"evil{char}@1.0.0")],
                )
            ],
            "the crate 'evil",
        )

    def test_in_a_repository_the_error_names_the_crate(self):
        def reports(char):
            entry = package("alpha", "1.0.0", "MIT")
            entry["package"]["repository"] = f"https://example.org/{char}"
            return [report([entry], [licence("MIT License", "MIT", MIT_A, "alpha@1.0.0")])]

        self.assert_refused(reports, "the crate 'alpha' '1.0.0'")

    def test_in_a_licence_expression_the_error_names_the_crate(self):
        self.assert_refused(
            lambda char: [
                report(
                    [package("alpha", "1.0.0", f"MIT{char}")],
                    [licence("MIT License", "MIT", MIT_A, "alpha@1.0.0")],
                )
            ],
            "the crate 'alpha' '1.0.0'",
        )

    def test_in_a_copyright_tag_the_error_names_the_crate(self):
        self.assert_refused(
            lambda char: [WINDOW],
            "a copyright tag of the crate 'gamma' '2.0.0'",
            copyrights=lambda crate, char: [f"Copyright 2024 G{char}H"]
            if crate.name == "gamma"
            else [],
        )

    def test_in_a_bundled_licence_file_the_error_names_the_asset(self):
        self.assert_refused(
            lambda char: [WINDOW],
            "the licence file of the asset 'Font'",
            read_asset=lambda char: lambda asset: f"Licence{char}text\n"
            if asset.name == "Font"
            else "Fine\n",
            # A licence file's CR is a line end and its tab becomes spaces (normalise_text).
            skip=("\r", "\t"),
        )


class PolicyTest(unittest.TestCase):
    def test_about_toml_accepts_exactly_what_deny_toml_allows(self):
        with open(generate.ROOT / "deny.toml", "rb") as deny_file:
            allowed = tomllib.load(deny_file)["licenses"]["allow"]
        with open(generate.CONFIG, "rb") as about_file:
            accepted = tomllib.load(about_file)["accepted"]
        self.assertEqual(len(accepted), len(set(accepted)), "a licence is listed twice")
        self.assertEqual(sorted(accepted), sorted(allowed))


class VersionKeyTest(unittest.TestCase):
    def test_numeric_order_with_pre_releases_before_their_release(self):
        versions = ["0.10.0", "0.9.3", "1.0.0", "0.9.10", "1.0.0-dev"]
        self.assertEqual(
            sorted(versions, key=generate.version_key),
            ["0.9.3", "0.9.10", "0.10.0", "1.0.0-dev", "1.0.0"],
        )


class CheckTest(unittest.TestCase):
    def test_a_matching_file_passes_and_a_stale_one_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "THIRD-PARTY-LICENSES"
            path.write_text("same\n", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(generate.check("same\n", path), 0)
                self.assertEqual(generate.check("other\n", path), 1)
                path.unlink()
                self.assertEqual(generate.check("same\n", path), 1)


if __name__ == "__main__":
    unittest.main()
