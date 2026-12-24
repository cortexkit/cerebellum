#!/usr/bin/env python3
"""Refuse release workflows that run code which can change without a commit here.

A workflow that builds, signs or publishes release programs must name every
outside step by a full commit, with its version as a comment. Whoever controls a
tag or a branch could otherwise run new code before the programs are signed. The
Rust version must be the one that scripts/release-build.sh accepts.

Actions that a pinned step uses inside itself are out of reach of this scan. The
release compares the programs with their recorded hashes before it signs and
before it packs them.
"""

import re
import sys
from pathlib import Path

# A workflow that matches one of these builds, signs or publishes the programs.
RELEASE_WORK = re.compile(
    r"\brelease_build\b|\bgh release\b|\bpeer-signing\.sh\b|\bmacos-sign-notarize\.sh\b"
    r"|\bfetch-key-list\.sh\b|\bmacos-module-app\b|\bcodesign\b|\bsecrets\.\w*(?:SIGNING|CERTIFICATE)"
)
STEP = re.compile(r"""^\s*(?:-\s+)?["']?uses["']?\s*:""")
# A second key on the same line, as in "{name: x, uses: y}".
INLINE_STEP = re.compile(r"""[{,]\s*["']?uses["']?\s*:""")
PINNED = re.compile(r"^\s*(?:-\s+)?uses: [\w.-]+/[\w.-]+(?:/[\w./-]+)?@[0-9a-f]{40} # \S.*$")
RUST_STEP = re.compile(r"^\s*(?:-\s+)?uses: dtolnay/rust-toolchain@")
TOOLCHAIN = re.compile(r"""^\s+toolchain: ['"]?(\d+\.\d+\.\d+)(?:-\$\{\{ matrix\.target \}\})?['"]?$""")
REVIEWED_RUST = re.compile(r"^readonly REVIEWED_RUST_VERSION=(\d+\.\d+\.\d+)$", re.MULTILINE)


def check(text: str, rust: str) -> tuple[int, list[str]]:
    """The number of outside steps in a workflow, and what is wrong with them."""
    steps, problems = 0, []
    lines = text.splitlines()
    for number, line in enumerate(lines, 1):
        if line.lstrip().startswith("#") or not (STEP.match(line) or INLINE_STEP.search(line)):
            continue
        steps += 1
        if not PINNED.match(line):
            problems.append(
                f"{number}: name this step by a full commit, with its version as a comment: "
                f"{line.strip()}"
            )
        if RUST_STEP.match(line):
            # The step's inputs follow it: "with:", then "toolchain: ...".
            given = TOOLCHAIN.match("".join(lines[number + 1 : number + 2]))
            if given is None or given[1] != rust:
                problems.append(f"{number}: this step must install Rust {rust} exactly")
    return steps, problems


def main(root: Path) -> int:
    reviewed = REVIEWED_RUST.search((root / "scripts/release-build.sh").read_text("utf-8"))
    if reviewed is None:
        print("error: scripts/release-build.sh names no reviewed Rust version", file=sys.stderr)
        return 1
    folder = root / ".github/workflows"
    workflows = sorted([*folder.glob("*.yml"), *folder.glob("*.yaml")])
    checked, steps, failed = [], 0, False
    for path in workflows:
        text = path.read_text("utf-8")
        if not (path.name.startswith("release") or RELEASE_WORK.search(text)):
            continue
        found, problems = check(text, reviewed[1])
        checked.append(path.name)
        steps += found
        for problem in problems:
            failed = True
            print(f"{path.relative_to(root)}:{problem}", file=sys.stderr)
    # An empty scan would look the same as a clean one.
    if not checked or not steps:
        print("error: found no release workflow with outside steps to check", file=sys.stderr)
        return 1
    if failed:
        return 1
    print(f"release workflow pins: {steps} outside steps in {', '.join(checked)}")
    return 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()))
