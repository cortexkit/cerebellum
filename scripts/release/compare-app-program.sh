#!/usr/bin/env bash
# Check that the program inside a macOS app is the one that the build produced,
# apart from its signature. Signing replaces the signature that the linker made,
# so the two files are never the same, and a valid signature doesn't say what was
# signed.
#
# Usage: compare-app-program.sh BUILT APP_PROGRAM
#
# Neither file is changed: the signatures are removed from copies. What codesign
# leaves behind then differs in one field at most, the size in memory of the
# segment __LINKEDIT, which held the signature. It stays as large as the larger
# signature needed. That field is set to zero in both copies, and every other byte
# must be the same.
set -euo pipefail

fail() {
  printf 'REFUSING PROGRAM: %s\n' "$*" >&2
  exit 1
}

if [[ $# != 2 || -z $1 || -z $2 ]]; then
  echo "usage: $0 BUILT APP_PROGRAM" >&2
  exit 2
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
for program in "$1" "$2"; do
  [[ -f $program && ! -L $program ]] || fail "not a regular file: $program"
done

copies=$(mktemp -d)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$copies"' EXIT
cp -- "$1" "$copies/built"
cp -- "$2" "$copies/in-app"
for copy in built in-app; do
  codesign --remove-signature "$copies/$copy" >&2 || fail "codesign can't remove the signature of the program ($copy)"
done

# -I: import nothing from the working directory or PYTHONPATH.
python3 -I - "$copies/built" "$copies/in-app" <<'PY' || fail "$2 isn't the program that was built"
import struct
import sys

LC_SEGMENT_64, LC_CODE_SIGNATURE = 0x19, 0x1D


def without_linkedit_vmsize(path):
    with open(path, "rb") as file:
        image = bytearray(file.read())
    # A 64-bit little-endian program for one architecture.
    if len(image) < 32 or image[:4] != b"\xcf\xfa\xed\xfe":
        sys.exit(f"{path}: not a 64-bit Mach-O program for one architecture")
    count, size = struct.unpack_from("<II", image, 16)
    offset, end, fields = 32, 32 + size, []
    if end > len(image):
        sys.exit(f"{path}: the load commands don't fit into the file")
    for _ in range(count):
        if offset + 8 > end:
            sys.exit(f"{path}: the load commands don't fit into their size")
        command, length = struct.unpack_from("<II", image, offset)
        if length < 8 or offset + length > end:
            sys.exit(f"{path}: a load command has a wrong size")
        if command == LC_CODE_SIGNATURE:
            sys.exit(f"{path}: still has a signature")
        if command == LC_SEGMENT_64:
            if length < 72:
                sys.exit(f"{path}: a segment has a wrong size")
            if image[offset + 8 : offset + 24].rstrip(b"\0") == b"__LINKEDIT":
                fields.append(offset + 32)
        offset += length
    if offset != end:
        sys.exit(f"{path}: the load commands don't fill their size")
    if len(fields) != 1:
        sys.exit(f"{path}: expected one segment __LINKEDIT, found {len(fields)}")
    image[fields[0] : fields[0] + 8] = bytes(8)
    return image


built, in_app = map(without_linkedit_vmsize, sys.argv[1:])
if built != in_app:
    where = next((i for i, (a, b) in enumerate(zip(built, in_app)) if a != b), min(len(built), len(in_app)))
    sys.exit(f"without signatures the programs have {len(built)} and {len(in_app)} bytes and differ from byte {where} on")
PY
printf 'the program is the one that was built: %s\n' "$2"
finished=1
