#!/usr/bin/env python3
"""Reject test-named Rust functions that are available in a normal build."""

from __future__ import annotations

import importlib.util
import sys
from collections import defaultdict
from pathlib import Path

sys.dont_write_bytecode = True
SCANNER_PATH = Path(__file__).with_name("durable-journal-scan.py")
SPEC = importlib.util.spec_from_file_location("durable_journal_scan", SCANNER_PATH)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"could not load shared Rust scanner at {SCANNER_PATH}")
SHARED = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SHARED)

# These are affirmative switches: `any(test, unix)` is not test-only, whereas
# `all(unix, any(test, feature = "test-support"))` is.
TEST_SWITCHES = SHARED.TEST_CFGS + (
    "ability_fixtures",
    "agent_data_fixtures",
    "app_commands_test_support",
    "feature=bridge-test-identities",
    "feature=desk-probe",
    "feature=module-fixtures",
    "feature=module-test-support",
    "feature=spawn-test-fixtures",
    "feature=test-observer",
    "feature=test-support",
)

def test_name(name: str) -> bool:
    return name == "for_test" or name.endswith(("_for_test", "_for_tests"))


def source_structure(root: Path, switches=TEST_SWITCHES):
    scans = {
        path.resolve(): SHARED.scan_structure(path, strict_test=True, strict_test_cfgs=switches)
        for path in sorted(root.glob("crates/*/src/**/*.rs"))
    }
    parents = defaultdict(list)
    for path, result in scans.items():
        for name, explicit, gated, enclosing in result.modules:
            child = SHARED.module_file(path, name, explicit, enclosing)
            if child is not None and child.resolve() in scans:
                parents[child.resolve()].append((path, gated))

    # A test module can have children without attributes of their own. If the
    # same file is also reachable through an ungated declaration, check it.
    whole_test_files = set()
    while True:
        inherited = {
            child for child, edges in parents.items()
            if child not in whole_test_files
            and child.name not in ("lib.rs", "main.rs")
            and child.parent.name != "bin"
            and all(gated or parent in whole_test_files for parent, gated in edges)
        }
        if not inherited:
            return scans, whole_test_files
        whole_test_files.update(inherited)


def scan(root: Path) -> int:
    root = root.resolve()
    scans, whole_test_files = source_structure(root)
    checked = 0
    offenders = []
    for path, result in scans.items():
        relative = path.relative_to(root).as_posix()
        for index, (kind, name, line) in enumerate(result.tokens[1:], 1):
            if kind != "ident" or not test_name(name) or result.tokens[index - 1][:2] != ("ident", "fn"):
                continue
            checked += 1
            if path in whole_test_files or SHARED.scan_in_regions(result, index):
                continue
            offenders.append(f"{relative}:{line}: {name} is not behind a test switch")

    for offender in offenders:
        print(offender, file=sys.stderr)
    print(f"scanned {len(scans)} Rust source files ({checked} test-named functions)")
    if not scans or not checked:
        print("no test-named functions were checked", file=sys.stderr)
        return 2
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(scan(Path(sys.argv[1]) if len(sys.argv) > 1 else Path(".")))
