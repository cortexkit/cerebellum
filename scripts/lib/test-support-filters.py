#!/usr/bin/env python3
"""Print the cerebellum lib tests that exist only with test-support.

Runs `cargo test -- --list` for the cerebellum lib with and without
`--features test-support`, and prints the set difference: one exact test
path per line, sorted. Both the bash gate (scripts/lib/test-support-gate.sh)
and the Windows CI step derive their filters from this script, so a new
feature-gated test is picked up wherever it lives: a new gated file, or a
new gated test inside an already-gated module.

Fails closed: an empty difference means the listing broke (the feature must
gate at least one test), so it exits non-zero instead of passing nothing.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
NAME = re.compile(r"^(\S+): test$")


def list_tests(with_feature):
    cmd = ["cargo", "test", "--locked", "-p", "cerebellum", "--lib"]
    if with_feature:
        cmd += ["--features", "test-support"]
    cmd += ["--", "--list"]
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if proc.returncode != 0:
        print(
            "test-support filters: listing failed: " + " ".join(cmd) + "\n" + proc.stderr,
            file=sys.stderr,
        )
        sys.exit(1)
    names = set()
    for line in proc.stdout.splitlines():
        match = NAME.match(line.strip())
        if match:
            names.add(match.group(1))
    if not names:
        print(
            "test-support filters: no tests listed by: " + " ".join(cmd),
            file=sys.stderr,
        )
        sys.exit(1)
    return names


plain = list_tests(False)
featured = list_tests(True)
only = sorted(featured - plain)
if not only:
    print(
        "test-support filters: no test exists only with the test-support "
        "feature; refusing to pass nothing",
        file=sys.stderr,
    )
    sys.exit(1)
for name in only:
    print(name)
