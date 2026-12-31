#!/usr/bin/env bash
# Refuse a build that cannot read the durable records already on disk.
#
# Every durable reader in this module refuses a record newer than it knows,
# which is right, but on its own that is discovered only when a build meets
# such a record -- after a rollback, in production, with a browser profile
# locked until someone deletes the lock by hand. So each writer raises a floor
# before it first writes a format, in the floor file of the data tree it
# writes into (including `calls/format-floor.json`, outside the backup), and
# this gate compares those floors with what
# the build being staged can read, before the build is handed over.
#
# Usage:
#   scripts/lib/format-floor-gate.sh <versions-out> < <format-versions-report>
#
# Read the report from the `format_versions` example, which the release build
# compiles from the tree being staged. The report names the highest version of
# each format the tree reads and the paths of its floor files. The example uses
# the module's data-home resolver, so this script resolves no path of its own.
# It writes the supported versions to <versions-out>; stage.sh copies them beside
# the staged binary, so whoever places it can compare versions with target floors.
#
# A missing floor file is floor zero for every format in that tree: nothing
# that raises a floor has written there yet. A format named in a floor that
# this build does not list at all reads as version zero, so it refuses too:
# the build has no reader for records that are on disk.
#
# Exit 0: the build reads everything the floors name. Exit 1: refused, with
# each format the build falls short on named. Exit 2: the gate could not run.
set -euo pipefail

if [ "$#" -ne 1 ]; then
  sed -n '13,14p' "$0" >&2
  exit 2
fi

versions_out="$1"
report=$(cat)

python3 -I - "$versions_out" "$report" <<'PY'
import json
from pathlib import Path
import stat
import sys

versions_out, report = sys.argv[1], sys.argv[2]

# The floor file's own format this gate reads. A newer floor file is refused
# by name like any other newer record: its floors may mean something this
# gate does not know how to compare.
FLOOR_FILE_VERSION = 1
FLOOR_FILE = "format-floor.json"
MAIL_TREE = "mail-restrictions"
MAIL_FORMAT = "mail-restriction"
MAIL_PROGRESS = "mail-source"


def unique_members(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON member: {key!r}")
        result[key] = value
    return result


def invalid_constant(text):
    raise ValueError(f"not a JSON value: {text}")


strict_json = dict(object_pairs_hook=unique_members, parse_constant=invalid_constant)


def positive_integer(value):
    return type(value) is int and value > 0


def floor_entries(paths):
    journal = paths.get("journal") if isinstance(paths, dict) else None
    if not isinstance(journal, str):
        raise ValueError("missing journal floor path")
    root = Path(journal).parent.parent
    if root.parts[-2:] != ("cortexkit", "cerebellum"):
        raise ValueError("the journal floor path has the wrong module directory")
    # Compare paths, not their spelling: a Mac's $TMPDIR ends in a slash, and a
    # test home below it has two in a row.
    for tree, path in paths.items():
        if (not tree or tree in (".", "..") or "/" in tree or "\0" in tree
                or not isinstance(path, str) or "\0" in path
                or not path.startswith("/") or path.startswith("//")
                or ".." in root.parts or Path(path) != root / tree / FLOOR_FILE):
            raise ValueError(f"invalid or conflicting floor path for {tree!r}")
    # Older candidates do not report the tree, but their ceilings still have
    # to cover its floor. Use the reported journal's sibling, not another home.
    return {**paths, MAIL_TREE: str(root / MAIL_TREE / FLOOR_FILE)}

try:
    report = json.loads(report, **strict_json)
    if not isinstance(report, dict) or set(report) != {"supported", "floor_paths"}:
        raise ValueError("unexpected report fields")
    supported = report["supported"]
    floor_paths = floor_entries(report["floor_paths"])
except (ValueError, KeyError, TypeError) as error:
    print(f"REFUSING: format_versions printed no usable report: {error}", file=sys.stderr)
    sys.exit(2)
if not isinstance(supported, dict) or not supported or not all(
    name and positive_integer(version)
    for name, version in supported.items()
):
    # An empty list would pass every floor, which is the failure this whole
    # gate exists to prevent, so it is refused rather than compared.
    print(f"REFUSING: format_versions printed no usable versions: {supported!r}", file=sys.stderr)
    sys.exit(2)
if (MAIL_PROGRESS in floor_paths) != (MAIL_PROGRESS in supported):
    print("REFUSING: format_versions must report both the mail-source format and its floor path",
          file=sys.stderr)
    sys.exit(2)

def mail_path_exists(path, expected_kind):
    """Check the entry itself, including dangling links, before opening anything."""
    try:
        mode = path.lstat().st_mode
        if not expected_kind(mode):
            raise ValueError("expected a regular file or directory, not a link or special entry")
        return True
    except FileNotFoundError:
        return False
    except (OSError, ValueError) as error:
        print(f"REFUSING: {path} cannot be checked: {error}", file=sys.stderr)
        sys.exit(2)


def read_floors(path, *, mail_tree=False):
    """The floors in one file; a missing file is floor zero."""
    try:
        with open(path, encoding="utf-8") as handle:
            document = json.load(handle, **strict_json)
    except FileNotFoundError:
        if mail_tree:
            print(f"REFUSING: the format floor {path} disappeared", file=sys.stderr)
            sys.exit(2)
        return {}
    except (OSError, ValueError) as error:
        print(f"REFUSING: the format floor {path} cannot be read: {error}", file=sys.stderr)
        sys.exit(2)
    version = document.get("version") if isinstance(document, dict) else None
    if not positive_integer(version):
        print(f"REFUSING: the format floor {path} has no version", file=sys.stderr)
        sys.exit(2)
    if version > FLOOR_FILE_VERSION:
        print(
            f"REFUSING TO STAGE: newer_writer: the format floor {path} is version "
            f"{version}; this gate reads up to version {FLOOR_FILE_VERSION}",
            file=sys.stderr,
        )
        sys.exit(1)
    floors = document.get("floors")
    if (version != FLOOR_FILE_VERSION or set(document) != {"version", "floors"}
            or not isinstance(floors, dict) or not all(map(positive_integer, floors.values()))):
        print(f"REFUSING: the format floor {path} is not a floor file", file=sys.stderr)
        sys.exit(2)
    return floors


def read_mail_floors(path):
    path = Path(path)
    if not mail_path_exists(path.parent, stat.S_ISDIR):
        return {}
    has_floor = mail_path_exists(path, stat.S_ISREG)
    has_limits = mail_path_exists(path.with_name("limits.json"), stat.S_ISREG)
    if not has_floor and not has_limits:
        return {}
    floors = read_floors(path, mail_tree=True) if has_floor else {}
    if MAIL_FORMAT not in floors:
        print(f"REFUSING: {path} has no effective {MAIL_FORMAT} floor", file=sys.stderr)
        sys.exit(2)
    return floors


def read_mail_progress_floors(path):
    path = Path(path)
    if not mail_path_exists(path.parent, stat.S_ISDIR) or not mail_path_exists(path, stat.S_ISREG):
        return {}
    return read_floors(path, mail_tree=True)


short = []
read = 0
for tree, path in sorted(floor_paths.items()):
    if tree == MAIL_TREE:
        floors = read_mail_floors(path)
    elif tree == MAIL_PROGRESS:
        floors = read_mail_progress_floors(path)
    else:
        floors = read_floors(path)
    read += len(floors)
    for name, floor in sorted(floors.items()):
        reads = supported.get(name, 0)
        if reads < floor:
            short.append((tree, path, name, floor, reads))

if short:
    print("REFUSING TO STAGE: this build cannot read records already on disk.", file=sys.stderr)
    for tree, path, name, floor, reads in short:
        print(
            f"  {name}: on disk at version {floor}, this build reads up to {reads}  ({path})",
            file=sys.stderr,
        )
    print(
        "Placed, it would refuse those records in production. Stage a build\n"
        "that reads them, or move the records aside deliberately first.",
        file=sys.stderr,
    )
    sys.exit(1)

with open(versions_out, "w") as handle:
    json.dump(supported, handle, sort_keys=True)
    handle.write("\n")

paths = ", ".join(f"{tree}={path}" for tree, path in sorted(floor_paths.items()))
print(f"format floors ok: {read} floor(s) in {paths}; build reads {json.dumps(supported, sort_keys=True)}")
PY
