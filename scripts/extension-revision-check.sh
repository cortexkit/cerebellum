#!/usr/bin/env bash
# Refuse a change to the files Chrome runs that keeps the extension's revision.
#
# The person's Chrome keeps running its old copy until someone reloads it, and
# only the revision tells cerebellum that the copy is old. A fix shipped without
# a raise is therefore missing there without a sign.
#
# scripts/extension-revision-digests.txt records, for each revision, a digest of
# the names and contents of those files. Comparing with it needs no base commit
# or history, which a shallow checkout and a build server don't have.
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$repo_root/scripts/lib/fail-closed-exit.sh"
trap 'fail_closed_exit :' EXIT
cd "$repo_root"

python3 - <<'PY'
from hashlib import sha256
from pathlib import Path
import re
import subprocess
import sys

record = "scripts/extension-revision-digests.txt"


def runs_in_chrome(path):
    name = path.removeprefix("extension/")
    return not (name.startswith("tests/") or name == "test-gate.mjs" or name.endswith(".md"))


try:
    # Include files not added to git yet, so a new one counts before its commit.
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "extension"],
        check=True, stdout=subprocess.PIPE,
    ).stdout.decode("utf-8").split("\0")
    # Git separates names with "/" everywhere. Sorting their bytes, not using the
    # locale or the file system's order, gives one digest on every platform.
    files = sorted(
        {path for path in listed if path and runs_in_chrome(path) and Path(path).is_file()},
        key=lambda path: path.encode("utf-8"),
    )
    for required in ("extension/manifest.json", "extension/revision.mjs"):
        if required not in files:
            raise ValueError(f"{required} is missing, so there is no extension to check")
    digest = sha256()
    for path in files:
        digest.update(path.encode("utf-8") + b"\0" + sha256(Path(path).read_bytes()).digest())
    digest = digest.hexdigest()

    source = Path("extension/revision.mjs").read_text(encoding="utf-8")
    found = re.findall(r"^export const EXTENSION_REVISION = ([1-9][0-9]*);$", source, re.MULTILINE)
    if len(found) != 1:
        raise ValueError("could not read EXTENSION_REVISION from extension/revision.mjs")
    revision = int(found[0])

    recorded = {}
    for line in Path(record).read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        entry = re.fullmatch(r"([1-9][0-9]*) ([0-9a-f]{64})", line)
        if not entry or int(entry[1]) <= max(recorded, default=0):
            raise ValueError(f"{record}: invalid line or revisions out of order: {line!r}")
        recorded[int(entry[1])] = entry[2]
except (OSError, UnicodeError, ValueError, subprocess.CalledProcessError) as error:
    print(f"extension revision check: {error}", file=sys.stderr)
    sys.exit(1)

newest = max(recorded, default=0)
line = f"{revision} {digest}"
if revision < newest:
    print(f"FAIL: the extension's revision is {revision}, but {record} already has {newest}. Revisions only go up.", file=sys.stderr)
    sys.exit(1)
if revision > newest:
    print(f"FAIL: revision {revision} has no digest yet. Add this line at the end of {record}:\n{line}", file=sys.stderr)
    sys.exit(1)
if recorded[revision] != digest:
    print(f"""FAIL: the files Chrome runs changed, but the extension's revision is still {revision}.
Has revision {revision} been released, or installed in anyone's Chrome?
- Yes: that copy would be accepted without this change. Raise EXTENSION_REVISION to {revision + 1} in
  extension/revision.mjs and crates/cerebellum-chrome/src/user_browser/revision.rs, and raise the
  minimum revision of the actions that need the change. Then run this check again. It prints the
  line to add to {record}. Keep the line for {revision}.
- No, revision {revision} is still being built: replace its line in {record} with:
{line}""", file=sys.stderr)
    sys.exit(1)
print(f"extension revision check: revision {revision} matches its {len(files)} files")
PY
finished=1
