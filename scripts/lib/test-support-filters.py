#!/usr/bin/env python3
"""Print the library tests that exist only with cerebellum's test-support.

Runs `cargo test -- --list` for the libraries of cerebellum and
cerebellum-permissions with and without that switch, and prints the set
difference: one line "<package> <feature> <exact test path>" each, sorted.
cerebellum-permissions has the switch as `module-test-support`; its own
`test-support` only asks for fixtures and compiles no test. The bash gate
(scripts/lib/test-support-gate.sh) and the Windows CI step both derive their
filters from this script, so a new feature-gated test is picked up wherever it
lives: a new gated file, or a new gated test inside an already-gated module.

Fails closed: every listing must name a test, and so must the whole difference
(the switch gates at least one test), so a broken listing exits non-zero instead
of passing nothing. One library alone may have no gated test.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
NAME = re.compile(r"^(\S+): test$")
LIBRARIES = (("cerebellum", "test-support"), ("cerebellum-permissions", "module-test-support"))


def list_tests(package, feature):
    cmd = ["cargo", "test", "--locked", "-p", package, "--lib"]
    if feature:
        cmd += ["--features", feature]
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


only = []
for package, feature in LIBRARIES:
    plain = list_tests(package, None)
    featured = list_tests(package, feature)
    only += [f"{package} {feature} {name}" for name in sorted(featured - plain)]
if not only:
    print(
        "test-support filters: no test exists only with the test-support "
        "feature; refusing to pass nothing",
        file=sys.stderr,
    )
    sys.exit(1)
for line in only:
    print(line)
