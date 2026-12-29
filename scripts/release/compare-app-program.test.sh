#!/usr/bin/env bash
# The comparison runs everywhere, on made-up programs and with a stand-in for
# codesign. Real signatures need macOS with Apple's command line tools. No program
# here is ever started.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
scratch=$(mktemp -d /tmp/ckdev-app-program.XXXXXX)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
compare=(bash "$here/compare-app-program.sh")

expect() {
  local check=$1 wanted=$2 text=$3 output status=0
  shift 3
  output=$("$@" 2>&1) || status=$?
  if [[ $status != "$wanted" || $output != *"$text"* ]]; then
    printf 'not ok: %s (got status %s, expected %s with %q)\n%s\n' "$check" "$status" "$wanted" "$text" "$output" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$check"
}

# Small files as codesign leaves them, without a signature.
python3 -I - "$scratch" <<'PY'
import struct
import sys
from pathlib import Path


def segment(name, vmsize, offset, content):
    return struct.pack("<II16sQQQQIIII", 0x19, 72, name, 0x100000000 + offset, vmsize, offset, len(content), 7, 5, 0, 0)


def program(text=b"program text", linkedit=b"symbols and strings", vmsize=0x4000, uuid=b"u" * 16, linkedits=1, more=b""):
    commands = [segment(b"__TEXT", 0x4000, 0x400, text), struct.pack("<II16s", 0x1B, 24, uuid)]
    commands += [segment(b"__LINKEDIT", vmsize, 0x400 + len(text), linkedit)] * linkedits
    commands += [more] if more else []
    header = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, len(commands), len(b"".join(commands)), 0, 0)
    return (header + b"".join(commands)).ljust(0x400, b"\0") + text + linkedit


thin = program()
files = {
    "built": thin,
    "larger": program(vmsize=0x8000),
    "text": program(text=b"changed text"),
    "command": program(uuid=b"v" * 16),
    "linkedit": program(linkedit=b"symbols and strinGs"),
    "longer": thin + b"\0",
    "no-linkedit": program(linkedits=0),
    "two-linkedits": program(linkedits=2),
    "signed": program(more=struct.pack("<IIII", 0x1D, 16, 0x500, 16)),
    "fat": struct.pack(">IIIIIII", 0xCAFEBABE, 1, 0x0100000C, 0, 0x1000, len(thin), 12).ljust(0x1000, b"\0") + thin,
    "cut": thin[:100],
}
for name, content in files.items():
    (Path(sys.argv[1]) / name).write_bytes(content)
PY
mkdir "$scratch/bin"
cat > "$scratch/bin/codesign" <<'SH'
#!/bin/sh
[ "$#" = 2 ] && [ "$1" = --remove-signature ] && [ -f "$2" ] && echo removed >> "$REMOVED"
SH
chmod +x "$scratch/bin/codesign"
export REMOVED="$scratch/removed"
made_up() { env PATH="$scratch/bin:$PATH" "${compare[@]}" "$scratch/$1" "$scratch/$2"; }

expect 'the same program passes' 0 'is the one that was built' made_up built built
[[ $(<"$REMOVED") == removed$'\n'removed ]] || { echo 'not ok: both signatures must be removed' >&2; exit 1; }
expect 'another size of __LINKEDIT in memory passes' 0 'is the one that was built' made_up built larger
for changed in text command linkedit longer; do
  expect "another program is refused ($changed)" 1 'differ from byte' made_up built "$changed"
done
expect 'a program without __LINKEDIT is refused' 1 'found 0' made_up no-linkedit no-linkedit
expect 'a program with two __LINKEDIT is refused' 1 'found 2' made_up two-linkedits two-linkedits
expect 'a program that kept a signature is refused' 1 'still has a signature' made_up signed signed
expect 'a fat file is refused' 1 'not a 64-bit Mach-O program for one architecture' made_up fat fat
expect 'a cut file is refused' 1 "don't fit into the file" made_up cut cut
expect 'a missing program is refused' 1 'not a regular file' made_up built missing
printf '#!/bin/sh\nexit 1\n' > "$scratch/bin/codesign"
expect 'a failing codesign is refused' 1 "can't remove the signature" made_up built built
rm "$scratch/bin/codesign"
if [[ $(uname -s) != Darwin ]]; then
  expect 'a missing codesign is refused' 1 "can't remove the signature" made_up built built
  echo 'skipped: the comparison of really signed programs needs macOS'
  finished=1
  exit
fi

# Sign two native programs on each Mac runner. Vary the signature size so it
# crosses page boundaries, even when the linker supplied a smaller signature.
real() {
  printf 'int main(void) { return %s; }\n' "$1" | cc -arch "$(uname -m)" -x c - -o "$scratch/$2"
}
real 0 real
real 1 other
entitlements="$root/crates/cerebellum/resources/app-commands.entitlements.plist"
contents="$scratch/Some Name.app/Contents"
mkdir -p "$contents/MacOS"
printf '%s' '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>ckdev.compare</string><key>CFBundleExecutable</key><string>program</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>' > "$contents/Info.plist"
before=$(shasum -a 256 < "$scratch/real")
for size in 9000 20000 40000; do
  for options in '' "$entitlements"; do
    for source in real other; do
      cp "$scratch/$source" "$contents/MacOS/program"
      codesign --force --options runtime --signature-size "$size" ${options:+--entitlements "$options"} --sign - "$scratch/Some Name.app" 2> /dev/null
      if [[ $source == real ]]; then
        expect "a signed program passes ($size bytes${options:+, entitlements})" 0 'is the one that was built' \
          "${compare[@]}" "$scratch/real" "$contents/MacOS/program"
      else
        expect "another signed program is refused ($size bytes${options:+, entitlements})" 1 'differ from byte' \
          "${compare[@]}" "$scratch/real" "$contents/MacOS/program"
      fi
    done
  done
done
codesign --verify --strict "$scratch/Some Name.app"
[[ $(shasum -a 256 < "$scratch/real") == "$before" ]] || { echo 'not ok: the built program was changed' >&2; exit 1; }
echo 'ok: neither program was changed'
finished=1
