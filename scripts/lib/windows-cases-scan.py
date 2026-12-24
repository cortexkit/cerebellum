#!/usr/bin/env python3
"""Every test named in .github/windows-executed-cases.txt still exists.

The Windows jobs read that list only after all their tests have run, so a renamed
test would fail them an hour later, on a computer that few changes are tried on.
The scan looks for the function's name only. Whether the test really ran is what
the Windows jobs check.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

LIST = ".github/windows-executed-cases.txt"
FUNCTION = re.compile(r"\bfn\s+([A-Za-z0-9_]+)")


def missing(root: Path) -> list[str]:
    functions: set[str] = set()
    for source in (root / "crates").rglob("*.rs"):
        functions.update(FUNCTION.findall(source.read_text(encoding="utf-8")))
    problems = []
    cases = 0
    for number, line in enumerate((root / LIST).read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        cases += 1
        words = line.split()
        if len(words) != 2:
            problems.append(f"{LIST}:{number}: expected a phase and a test name: {line}")
        elif words[1].rsplit("::", 1)[-1] not in functions:
            problems.append(f"{LIST}:{number}: no such test in crates/: {words[1]}")
    if cases == 0:
        problems.append(f"{LIST}: names no test")
    return problems


if __name__ == "__main__":
    found = missing(Path(sys.argv[1] if len(sys.argv) > 1 else "."))
    print("\n".join(found), end="\n" if found else "", file=sys.stderr)
    sys.exit(1 if found else 0)
