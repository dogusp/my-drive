#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Run shellcheck on every `run:` script of the GitHub Actions workflows.

actionlint already runs shellcheck, but only on steps whose shell it recognises (`bash`, `sh`).
Our build jobs run their steps through a default shell that drops root first
(`setpriv --reuid=ci ... bash ... {0}`), and actionlint skips every one of those. This script
checks them all: for each step with `run:` it works out the effective shell (the step's
`shell:`, else the job's `defaults.run.shell`, else the workflow's, else GitHub's default
`bash`), writes the script to a temporary file, and runs `shellcheck --shell=<bash|sh>` on it.
Findings are reported against the workflow file and line, also as GitHub annotations.

A shell that is neither bash nor sh (python, pwsh, ...) is an error rather than a silent skip, so
a new kind of step has to be taught here before it can bypass the check.

Usage: shellcheck_workflows.py [--shellcheck PATH] [WORKFLOW ...]
(default: every .yml and .yaml file in .github/workflows of the current directory).
Exit status: 0 when every script is clean, 1 on findings or errors.

Needs PyYAML (python3-pyyaml on Fedora) and shellcheck.
"""

from __future__ import annotations

import argparse
import json
import re
import shlex
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

import yaml

# GitHub's default on Linux when neither the step nor any `defaults` names a shell.
DEFAULT_SHELL = "bash"

# `${{ ... }}` is replaced before the script runs. Like actionlint, put a same-length run of
# underscores in its place, so shellcheck sees a plain word and columns stay where they were.
EXPRESSION = re.compile(r"\$\{\{.*?\}\}", re.DOTALL)


class WorkflowError(Exception):
    """A workflow this script cannot check as it stands."""


@dataclass
class Script:
    """One `run:` script and where it comes from."""

    workflow: Path
    job: str
    step: str
    index: int
    shell: str
    dialect: str
    text: str
    # 1-based line in the workflow of the script's first line.
    first_line: int
    # Columns between the start of a workflow line and the script's first character on it.
    indent: int


def _mapping(node: yaml.Node) -> dict[str, yaml.Node]:
    if not isinstance(node, yaml.MappingNode):
        return {}
    return {
        key.value: value
        for key, value in node.value
        if isinstance(key, yaml.ScalarNode)
    }


def _scalar(node: yaml.Node | None) -> str | None:
    if isinstance(node, yaml.ScalarNode):
        return node.value
    return None


def _default_shell(node: yaml.Node | None) -> str | None:
    run = _mapping(_mapping(node).get("run")) if node is not None else {}
    return _scalar(run.get("shell"))


def dialect_of(shell: str) -> str | None:
    """The shellcheck dialect a `shell:` value runs, or None when it is not a POSIX shell.

    `bash`, `sh` and custom commands such as `setpriv ... bash --noprofile --norc -eo pipefail
    {0}` are recognised by the first word that names bash or sh.
    """
    try:
        words = shlex.split(shell)
    except ValueError as error:
        raise WorkflowError(f"cannot parse shell {shell!r}: {error}") from error
    for word in words:
        name = word.rsplit("/", 1)[-1]
        if name in ("bash", "sh"):
            return name
    return None


def _position(node: yaml.ScalarNode, lines: list[str]) -> tuple[int, int]:
    """The 1-based workflow line of the script's first line, and the script's indent there.

    Exact for literal block scalars (`run: |`, what every step here uses): they start on the line
    after the indicator, and YAML strips the indent of their first line from every line. For a
    one-line plain or quoted scalar the line is exact and the column is the scalar's own (plus one
    for a quote). Folded and multi-line flow scalars join lines, so positions in them after the
    first line are approximate.
    """
    if node.style in ("|", ">"):
        line = node.start_mark.line + 2
        text = lines[line - 1] if line - 1 < len(lines) else ""
        return line, len(text) - len(text.lstrip(" "))
    quote = 1 if node.style in ("'", '"') else 0
    return node.start_mark.line + 1, node.start_mark.column + quote


def scripts(workflow: Path) -> list[Script]:
    """Every `run:` script of one workflow file, with its effective shell."""
    source = workflow.read_text(encoding="utf-8")
    lines = source.splitlines()
    root = yaml.compose(source)
    top = _mapping(root)
    workflow_shell = _default_shell(top.get("defaults"))
    found = []
    for job_id, job_node in _mapping(top.get("jobs")).items():
        job = _mapping(job_node)
        job_shell = _default_shell(job.get("defaults"))
        steps = job.get("steps")
        if not isinstance(steps, yaml.SequenceNode):
            continue
        for index, step_node in enumerate(steps.value):
            step = _mapping(step_node)
            run = step.get("run")
            if run is None:
                continue
            if not isinstance(run, yaml.ScalarNode):
                raise WorkflowError(f"{workflow}: job {job_id}, step {index}: run is not text")
            shell = (
                _scalar(step.get("shell")) or job_shell or workflow_shell or DEFAULT_SHELL
            )
            dialect = dialect_of(shell)
            name = _scalar(step.get("name")) or f"step {index}"
            if dialect is None:
                raise WorkflowError(
                    f"{workflow}:{run.start_mark.line + 1}: job {job_id}, step {name!r}: "
                    f"shell {shell!r} is not bash or sh; teach {Path(__file__).name} how to "
                    "check it"
                )
            first_line, indent = _position(run, lines)
            found.append(
                Script(
                    workflow=workflow,
                    job=job_id,
                    step=name,
                    index=index,
                    shell=shell,
                    dialect=dialect,
                    text=EXPRESSION.sub(lambda m: "_" * len(m.group(0)), run.value),
                    first_line=first_line,
                    indent=indent,
                )
            )
    return found


def check(script: Script, shellcheck: str, workdir: Path) -> list[str]:
    """Shellcheck one script; returns the findings, formatted for the log, empty when clean."""
    path = workdir / f"{script.workflow.stem}-{script.job}-{script.index:02d}.sh"
    path.write_text(script.text, encoding="utf-8")
    result = subprocess.run(
        [shellcheck, f"--shell={script.dialect}", "--format=json1", str(path)],
        capture_output=True,
        text=True,
        check=False,
    )
    # 0: clean, 1: findings. Anything else is shellcheck failing to run.
    if result.returncode not in (0, 1):
        raise WorkflowError(
            f"shellcheck failed on job {script.job}, step {script.step!r}: "
            f"{result.stderr.strip() or result.returncode}"
        )
    comments = json.loads(result.stdout or '{"comments": []}')["comments"]
    findings = []
    for comment in comments:
        line = script.first_line + comment["line"] - 1
        # shellcheck counts columns from 1 within the script.
        column = script.indent + comment["column"]
        where = f"{script.workflow}:{line}:{column}"
        what = f"SC{comment['code']} ({comment['level']}): {comment['message']}"
        findings.append(
            f"{where}: {what} [job {script.job}, step {script.step!r}]\n"
            f"::error file={script.workflow},line={line},col={column}::{what}"
        )
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--shellcheck", default="shellcheck", help="the shellcheck binary")
    parser.add_argument("workflows", nargs="*", type=Path)
    args = parser.parse_args(argv)
    workflows = args.workflows or sorted(
        p for p in Path(".github/workflows").glob("*") if p.suffix in (".yml", ".yaml")
    )
    if not workflows:
        print("no workflow files found", file=sys.stderr)
        return 1
    failed = False
    checked = 0
    with tempfile.TemporaryDirectory() as tmp:
        for workflow in workflows:
            try:
                for script in scripts(workflow):
                    findings = check(script, args.shellcheck, Path(tmp))
                    checked += 1
                    for finding in findings:
                        print(finding)
                    failed = failed or bool(findings)
            except (WorkflowError, OSError, yaml.YAMLError) as error:
                print(f"::error::{error}")
                failed = True
    print(f"{checked} scripts checked in {len(workflows)} workflow file(s)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
