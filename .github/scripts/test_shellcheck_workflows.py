# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of shellcheck_workflows.py.

The tests that run shellcheck use the binary named by $SHELLCHECK, else `shellcheck` on the path,
and fail (never skip) without it. Run from the repository root:

    python3 -I -m unittest discover -s .github/scripts -p 'test_*.py' -v
"""

from __future__ import annotations

import contextlib
import io
import os
import shutil
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import shellcheck_workflows as sw  # noqa: E402

SETPRIV = (
    "setpriv --reuid=ci --regid=ci --init-groups env HOME=/home/ci USER=ci LOGNAME=ci "
    "bash --noprofile --norc -eo pipefail {0}"
)

WORKFLOW = textwrap.dedent(
    f"""\
    name: test
    on: push
    defaults:
      run:
        shell: sh
    jobs:
      privileged:
        runs-on: ubuntu-24.04
        defaults:
          run:
            shell: {SETPRIV}
        steps:
          - uses: actions/checkout@0000000000000000000000000000000000000000
          - name: As the user
            run: |
              echo "first"
              echo "$HOME"
          - name: As root
            shell: bash
            run: echo "${{{{ github.ref }}}}"
      plain:
        runs-on: ubuntu-24.04
        steps:
          - name: Workflow default
            run: echo plain
    """
)


def shellcheck_binary() -> str:
    binary = os.environ.get("SHELLCHECK") or shutil.which("shellcheck")
    if not binary:
        raise AssertionError("shellcheck not found: set SHELLCHECK or put it on the path")
    return binary


class Workspace:
    def __init__(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def workflow(self, text: str, name: str = "ci.yml") -> Path:
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        return path

    def close(self) -> None:
        self._tmp.cleanup()


def run_main(*args: str) -> tuple[int, str]:
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = sw.main(["--shellcheck", shellcheck_binary(), *args])
    return status, out.getvalue()


class DialectTest(unittest.TestCase):
    def test_plain_shells(self) -> None:
        self.assertEqual(sw.dialect_of("bash"), "bash")
        self.assertEqual(sw.dialect_of("sh"), "sh")
        self.assertEqual(sw.dialect_of("bash --noprofile --norc -eo pipefail {0}"), "bash")

    def test_wrapped_shell(self) -> None:
        self.assertEqual(sw.dialect_of(SETPRIV), "bash")
        self.assertEqual(sw.dialect_of("/usr/bin/env /bin/sh -e {0}"), "sh")

    def test_other_shells(self) -> None:
        self.assertIsNone(sw.dialect_of("python {0}"))
        self.assertIsNone(sw.dialect_of("pwsh"))
        # A word that merely contains "bash" is not bash.
        self.assertIsNone(sw.dialect_of("bashful {0}"))

    def test_unparsable_shell(self) -> None:
        with self.assertRaises(sw.WorkflowError):
            sw.dialect_of('bash "{0}')


class ScriptsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.ws = Workspace()

    def tearDown(self) -> None:
        self.ws.close()

    def test_effective_shell_and_lines(self) -> None:
        path = self.ws.workflow(WORKFLOW)
        found = {s.step: s for s in sw.scripts(path)}
        self.assertEqual(set(found), {"As the user", "As root", "Workflow default"})

        user = found["As the user"]
        self.assertEqual(user.shell, SETPRIV)
        self.assertEqual(user.dialect, "bash")
        lines = path.read_text(encoding="utf-8").splitlines()
        self.assertEqual(lines[user.first_line - 1].strip(), 'echo "first"')
        self.assertEqual(user.indent, lines[user.first_line - 1].index("echo"))

        root = found["As root"]
        self.assertEqual(root.shell, "bash")
        self.assertEqual(lines[root.first_line - 1].strip(), 'run: echo "${{ github.ref }}"')
        self.assertEqual(root.indent, lines[root.first_line - 1].index("echo"))
        # The expression is blanked to the same length, so columns are unchanged.
        self.assertEqual(root.text, 'echo "' + "_" * len("${{ github.ref }}") + '"')

        self.assertEqual(found["Workflow default"].dialect, "sh")

    def test_github_default_is_bash(self) -> None:
        path = self.ws.workflow(
            "on: push\njobs:\n  j:\n    runs-on: x\n    steps:\n      - run: echo hi\n"
        )
        (script,) = sw.scripts(path)
        self.assertEqual(script.shell, "bash")
        self.assertEqual(script.first_line, 6)
        self.assertEqual(script.indent, len("      - run: "))

    def test_quoted_one_line_script_column(self) -> None:
        path = self.ws.workflow(
            "on: push\njobs:\n  j:\n    runs-on: x\n    steps:\n      - run: 'echo hi'\n"
        )
        (script,) = sw.scripts(path)
        self.assertEqual(script.indent, len("      - run: '"))

    def test_unknown_shell_is_an_error(self) -> None:
        path = self.ws.workflow(
            "on: push\njobs:\n  j:\n    runs-on: x\n    steps:\n"
            "      - shell: python {0}\n        run: print(1)\n"
        )
        with self.assertRaisesRegex(sw.WorkflowError, "not bash or sh"):
            sw.scripts(path)


class MainTest(unittest.TestCase):
    def setUp(self) -> None:
        self.ws = Workspace()

    def tearDown(self) -> None:
        self.ws.close()

    def test_clean_workflow_passes(self) -> None:
        status, out = run_main(str(self.ws.workflow(WORKFLOW)))
        self.assertEqual(status, 0, out)
        self.assertIn("3 scripts checked", out)

    def test_unquoted_variable_in_a_setpriv_step_fails(self) -> None:
        # The case actionlint misses: a finding in a step run by the setpriv default shell.
        text = WORKFLOW.replace('echo "$HOME"', "echo $HOME")
        path = self.ws.workflow(text)
        status, out = run_main(str(path))
        self.assertEqual(status, 1, out)
        line = text.splitlines().index("          echo $HOME") + 1
        # 1-based column of `$HOME` in the workflow file.
        column = len("          echo ") + 1
        self.assertIn(f"{path}:{line}:{column}: SC2086", out)
        self.assertIn(f"::error file={path},line={line},col={column}::SC2086", out)
        self.assertIn("step 'As the user'", out)

    def test_finding_in_a_sh_step_uses_the_sh_dialect(self) -> None:
        # `[[` is bash; in a step the workflow default runs with sh it is a finding.
        text = WORKFLOW.replace("run: echo plain", 'run: "[[ -n x ]] && echo plain"')
        status, out = run_main(str(self.ws.workflow(text)))
        self.assertEqual(status, 1, out)
        self.assertIn("SC3010", out)

    def test_unknown_shell_fails(self) -> None:
        path = self.ws.workflow(
            "on: push\njobs:\n  j:\n    runs-on: x\n    steps:\n"
            "      - shell: pwsh\n        run: Write-Output 1\n"
        )
        status, out = run_main(str(path))
        self.assertEqual(status, 1, out)
        self.assertIn("not bash or sh", out)

    def test_missing_shellcheck_fails(self) -> None:
        path = self.ws.workflow(WORKFLOW)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = sw.main(["--shellcheck", str(self.ws.root / "no-such-shellcheck"), str(path)])
        self.assertEqual(status, 1, out.getvalue())


if __name__ == "__main__":
    unittest.main()
