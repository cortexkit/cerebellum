"""Run the ignored tests whose only fixture is a fresh X11 desktop."""

import collections
import json
import os
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "scripts/lib/x11-ignored-fixture.sh"
LIBRARIES = ("cerebellum-computer", "cerebellum-linux")
DESKTOP = "desktop"
EXAMPLE = "linux_desk_check"
MINIMUM = {
    "plain": 40,
    "noreset": 9,
    "no-record": 1,
    "two-screens": 1,
    "two-displays": 2,
    "window-manager": 1,
}
MARKER = re.compile(r'^[ \t]*#\[\s*ignore\s*=\s*"ci:\s*x11\b([^"\n]*)"\s*\]', re.M)
FUNCTION = re.compile(r"\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn\s+(\w+)\b")
LISTED_TEST = re.compile(r"([\w:]+): test")


def reasons():
    by_target = collections.defaultdict(dict)
    for path in sorted((ROOT / "crates").rglob("*.rs")):
        source = path.read_text(encoding="utf-8")
        for marker in MARKER.finditer(source):
            suffix = marker[1].strip()
            if suffix and (suffix == "plain" or suffix not in MINIMUM):
                raise SystemExit(f"{path}: unknown ci: x11 fixture {suffix!r}")
            kind = suffix or "plain"
            function = FUNCTION.match(source, marker.end())
            if not function:
                raise SystemExit(f"{path}: ci: x11 must annotate a test function")
            package, area, *rest = path.relative_to(ROOT / "crates").parts
            if package in LIBRARIES and area == "src":
                target = package.replace("-", "_")
            elif package == "cerebellum" and area == "tests" and rest[:1] == [DESKTOP]:
                target = DESKTOP
            elif package == "cerebellum" and area == "examples" and rest == [f"{EXAMPLE}.rs"]:
                target = EXAMPLE
            else:
                raise SystemExit(f"{path}: no ci: x11 test binary for this source")
            name = function[1]
            if name in by_target[target]:
                raise SystemExit(f"{path}: ambiguous ci: x11 test name {name}")
            by_target[target][name] = kind
    return by_target


def run(*args, **kwargs):
    return subprocess.run(args, cwd=ROOT, check=True, text=True, **kwargs)


def binaries():
    library_args = [arg for package in LIBRARIES for arg in ("-p", package)]
    x11_support = ["--features", "cerebellum-linux/x11-test-support"]
    for selection in (
        [*library_args, "--lib", *x11_support],
        ["-p", "cerebellum", "--test", DESKTOP, *x11_support],
        ["-p", "cerebellum", "--example", EXAMPLE, "--features", "desk-probe"],
    ):
        build = run("cargo", "test", "--locked", *selection, "--no-run",
                    "--message-format=json-render-diagnostics", stdout=subprocess.PIPE)
        for line in build.stdout.splitlines():
            artifact = json.loads(line)
            if (artifact["reason"] == "compiler-artifact" and artifact.get("executable")
                    and artifact["profile"]["test"]):
                yield artifact["target"]["name"], artifact["executable"]


def cases():
    pending = reasons()
    found = []
    for target, binary in binaries():
        expected = pending.pop(target, None)
        if expected is None:
            raise SystemExit(f"Unexpected or duplicate X11 test binary: {target}")
        listed = collections.defaultdict(list)
        listing = run(binary, "--ignored", "--list", stdout=subprocess.PIPE).stdout
        for line in listing.splitlines():
            match = LISTED_TEST.fullmatch(line)
            if match:
                listed[match[1].rsplit("::", 1)[-1]].append(match[1])
        for leaf, kind in expected.items():
            names = listed[leaf]
            if len(names) != 1:
                raise SystemExit(f"{target}: expected one ignored {leaf}, listed {names}")
            found.append((kind, binary, names[0]))
    if pending:
        raise SystemExit(f"Missing X11 test binaries: {', '.join(pending)}")
    counts = collections.Counter(kind for kind, _, _ in found)
    for kind, minimum in MINIMUM.items():
        if counts[kind] < minimum:
            raise SystemExit(f"ci: x11 {kind}: listed {counts[kind]}, expected at least {minimum}")
    return found


def main():
    if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("Isolated X11 tests require a disposable GitHub-hosted runner")
    completed = collections.Counter()
    failed = False
    for kind, binary, case in cases():
        print(f"X11 {kind}: {case}", flush=True)
        try:
            result = run("timeout", "--kill-after=5s", "40s", "bash", str(FIXTURE),
                         kind, binary, case, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        except subprocess.CalledProcessError as error:
            print(f"{case}: exited {error.returncode}\n{error.stdout}", flush=True)
            failed = True
            continue
        if (f"test {case} ... ok" not in result.stdout.splitlines()
                or not re.search(r"^test result: ok\. 1 passed;", result.stdout, re.M)):
            print(f"{case}: did not pass exactly one test\n{result.stdout}", flush=True)
            failed = True
            continue
        completed[kind] += 1
    for kind, minimum in MINIMUM.items():
        print(f"X11 {kind}: {completed[kind]} passed (minimum {minimum})")
    if failed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
