#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Judges the output of Flathub's linter: every finding fails, except those listed here with what
settles them. Usage: flatpak_lint.py manifest|repo FILE"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# Each one has to be settled before the first submission to Flathub (packaging/README.md).
EXPECTED = {
    "finish-args-home-filesystem-access":
        "sync folders are anywhere in home (ARCHITECTURE §9); Flathub grants this by exception, "
        "asked for with the submission",
}


def main(kind: str, path: str) -> int:
    text = Path(path).read_text()
    start = text.find("{")
    if start < 0:
        # The linter prints nothing at all when it has nothing to say, but it says which tool ran.
        print(text)
        clean = "Traceback" not in text and "error" not in text.lower()
        print(f"{kind}: " + ("no findings" if clean else "the linter did not run"))
        return 0 if clean else 1
    report = json.JSONDecoder().raw_decode(text[start:])[0]
    print(json.dumps(report, indent=1))
    findings = [*report.get("errors", []), *report.get("warnings", [])]
    unexpected = [finding for finding in findings if finding not in EXPECTED]
    for finding in findings:
        print(f"{'expected' if finding in EXPECTED else 'FAIL'}: {finding}: "
              f"{EXPECTED.get(finding, 'not a known finding')}")
    return 1 if unexpected else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
