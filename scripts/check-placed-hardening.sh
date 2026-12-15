#!/usr/bin/env bash
# Refuse a ck-cerebellum binary that is not signed with hardened runtime, or
# that carries any entitlements.
#
# Usage: scripts/check-placed-hardening.sh [--entitlements <plist>] <path to binary>
#
# With --entitlements, the signed entitlements must equal that plist exactly,
# keys and values; the PIM helper is signed with the plist in its crate.
# Without it, the signature must carry no entitlements at all.
#
# WHY. Without hardened runtime, or with get-task-allow, any other program
# running as the same user can attach a debugger to the module and read its
# memory -- including the launch secret it holds. This was measured: `lldb -p`
# attached without a prompt to an unhardened module and was refused on a
# hardened copy of the same bytes. The module needs no entitlements under
# hardened runtime, so a hardened signature with an empty entitlement set is
# the only acceptable result. Refusing only get-task-allow is not enough:
# disable-library-validation or allow-dyld-environment-variables would let
# another program load its own code into the hardened process.
#
# WHO RUNS IT. scripts/stage.sh runs it on the file it has just signed, and
# the placement gate runs it on the PLACED file, because placement is a plain
# copy made by the daemon owner and the placed bytes are the ones that execute.
# It only reads the signature; it never signs anything.
#
# Every architecture slice is checked on its own. `codesign -dv` without
# `--arch` describes only the slice this host would run, so a universal binary
# with one unhardened slice passes that reading and runs unhardened on the
# other kind of Mac.
#
# Exit status: 0 hardened, 1 not hardened (each problem named on stderr),
# 2 the check could not run (bad arguments, or no codesign on this host).
set -euo pipefail

expected_entitlements=
if [ "$#" -eq 3 ] && [ "$1" = --entitlements ] && [ -n "$2" ]; then
  expected_entitlements="$2"
  shift 2
fi
if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo "usage: $0 [--entitlements <xml-plist>] <path to binary>" >&2
  exit 2
fi
binary="$1"
if [ -n "$expected_entitlements" ] && [ ! -f "$expected_entitlements" ]; then
  echo "CANNOT CHECK HARDENING: $expected_entitlements is not a file." >&2
  exit 2
fi

if ! command -v codesign >/dev/null 2>&1 || ! command -v lipo >/dev/null 2>&1 || ! command -v python3 >/dev/null 2>&1; then
  echo "CANNOT CHECK HARDENING: codesign, lipo and python3 are required." >&2
  exit 2
fi

if [ ! -f "$binary" ]; then
  echo "NOT HARDENED: $binary does not exist or is not a regular file." >&2
  exit 1
fi

if ! archs="$(lipo -archs "$binary" 2>/dev/null)" || [ -z "$archs" ]; then
  echo "NOT HARDENED: $binary is not a Mach-O binary, so it carries no code signature." >&2
  exit 1
fi

problems=0
for arch in $archs; do
  where="$binary [$arch]"

  if ! info="$(codesign -dv --arch "$arch" "$binary" 2>&1)"; then
    echo "NOT HARDENED: $where is not signed: $(printf '%s\n' "$info" | sed -n 1p)" >&2
    problems=$((problems + 1))
    continue
  fi

  # The flag list comes from the CodeDirectory line, e.g.
  #   CodeDirectory v=20500 size=270 flags=0x10002(adhoc,runtime) hashes=...
  # and is matched as a whole comma-separated word. Matching "runtime"
  # anywhere in the output would also match the `Executable=` line of a file
  # whose path happens to contain the word, and pass an unhardened binary.
  # No early-closing reader (head, grep -q) sits in these pipelines: under
  # pipefail the writer's SIGPIPE would turn a match into a failure.
  flags="$(printf '%s\n' "$info" |
    sed -n 's/^CodeDirectory .*flags=0x[0-9a-fA-F]*(\([^)]*\)).*/\1/p')"
  if [ -z "$flags" ]; then
    # Named as a parse failure rather than as a missing flag, so a change in
    # codesign's output format reads as this script's problem and not as a
    # signing problem.
    echo "NOT HARDENED: $where: could not read the CodeDirectory flags from codesign -dv:" >&2
    printf '%s\n' "$info" | sed -n '1,5s/^/    /p' >&2
    problems=$((problems + 1))
  else
    case ",$flags," in
      *,runtime,*) ;;
      *)
        echo "NOT HARDENED: $where is signed without hardened runtime (flags: $flags); sign with --options runtime." >&2
        problems=$((problems + 1))
        ;;
    esac
  fi

  # codesign emits nothing when the signature has no entitlements, which
  # reads as an empty dictionary. Otherwise require a valid plist dictionary
  # equal to the expected one; even an extra key set to false is refused.
  if ! entitlements="$(codesign -d --entitlements - --xml --arch "$arch" "$binary" 2>/dev/null)"; then
    echo "NOT HARDENED: $where: could not read the entitlements with codesign -d --entitlements -." >&2
    problems=$((problems + 1))
  elif ! keys="$(printf '%s' "$entitlements" | python3 -c '
from io import BytesIO
import plistlib, sys
import xml.etree.ElementTree as ET

def load_entitlements(data):
    # ElementTree expands namespace-qualified tags, while plistlib does not.
    # Refuse namespaces before using bare tag names to find duplicate keys.
    document = ET.iterparse(BytesIO(data), events=("start-ns",))
    for _ in document:
        sys.exit("namespaces are not allowed in entitlement plists")
    # Check each XML dictionary before plistlib can collapse repeated keys.
    for dictionary in document.root.iter("dict"):
        seen = set()
        for element in dictionary.findall("key"):
            key = "".join(element.itertext())
            if key in seen:
                sys.exit(f"duplicate entitlement key: {key}")
            seen.add(key)
    return plistlib.loads(data, fmt=plistlib.FMT_XML)

# Python considers True, 1 and 1.0 equal. Plists give them distinct types,
# and that distinction must survive comparison inside arrays and dictionaries.
def same_plist_value(actual, expected):
    if type(actual) is not type(expected):
        return False
    if isinstance(actual, dict):
        return actual.keys() == expected.keys() and all(
            same_plist_value(actual[key], expected[key]) for key in actual
        )
    if isinstance(actual, list):
        return len(actual) == len(expected) and all(
            same_plist_value(a, e) for a, e in zip(actual, expected)
        )
    return actual == expected

data = sys.stdin.buffer.read()
entitlements = load_entitlements(data) if data.strip() else {}
if not isinstance(entitlements, dict):
    sys.exit("a value that is not an entitlement dictionary")
expected = {}
if sys.argv[1]:
    with open(sys.argv[1], "rb") as reviewed:
        expected = load_entitlements(reviewed.read())
print(", ".join(sorted(entitlements)) or "no entitlements")
if not same_plist_value(entitlements, expected):
    sys.exit(1)
' "$expected_entitlements" 2>&1)"; then
    if [ -n "$expected_entitlements" ]; then
      echo "NOT HARDENED: $where carries $keys; expected exactly the entitlements in $expected_entitlements." >&2
    else
      echo "NOT HARDENED: $where carries $keys; expected an empty entitlement dictionary." >&2
    fi
    problems=$((problems + 1))
  fi
done

if [ "$problems" -ne 0 ]; then
  exit 1
fi

if [ -n "$expected_entitlements" ]; then
  granted="entitlements exactly as in $expected_entitlements"
else
  granted="no entitlements"
fi
echo "hardened: $binary (slices: $(printf '%s' "$archs" | tr '\n' ' '); runtime flag set, $granted)"
