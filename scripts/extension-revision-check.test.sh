#!/usr/bin/env bash
# Exercise the extension revision check in an isolated repository.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$root/target/scratch"
scratch="$(mktemp -d "$root/target/scratch/extension-revision-test.XXXXXX")"
source "$root/scripts/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT

fixture="$scratch/repo"
record="$fixture/scripts/extension-revision-digests.txt"
mkdir -p "$fixture/scripts/lib" "$fixture/extension/tests"
cp "$root/scripts/extension-revision-check.sh" "$fixture/scripts/"
cp "$root/scripts/lib/fail-closed-exit.sh" "$fixture/scripts/lib/"
git -C "$fixture" init -q
revision() { echo "export const EXTENSION_REVISION = $1;" > "$fixture/extension/revision.mjs"; }
revision 7
echo '{}' > "$fixture/extension/manifest.json"
echo 'agent' > "$fixture/extension/agent.mjs"
echo 'test' > "$fixture/extension/tests/agent.test.mjs"
echo 'guide' > "$fixture/extension/PROTOCOL.md"
echo '# digests' > "$record"
git -C "$fixture" add extension

checks=0
output=
expect() {
  local name="$1" want="$2" needle="$3" status
  checks=$((checks + 1))
  if output="$(bash "$fixture/scripts/extension-revision-check.sh" 2>&1)"; then status=0; else status=$?; fi
  if [ "$status" -ne "$want" ] || [[ "$output" != *"$needle"* ]]; then
    printf 'FAIL %s: exit %s, expected %s and %s\n%s\n' "$name" "$status" "$want" "$needle" "$output" >&2
    exit 1
  fi
  echo "ok   $name"
}
# The last line of a failure is the line to record.
add_line() { printf '%s\n' "${output##*$'\n'}" >> "$record"; }
replace_line() { printf '# digests\n%s\n' "${output##*$'\n'}" > "$record"; }

expect 'a revision without a digest fails' 1 'Add this line at the end'
# Computed apart from the script: the names in byte order, each with the
# SHA-256 of its contents.
expected="$(cd "$fixture" && python3 -c '
from hashlib import sha256
whole = b""
for name in ("agent.mjs", "manifest.json", "revision.mjs"):
    whole += f"extension/{name}".encode() + b"\0" + sha256(open(f"extension/{name}", "rb").read()).digest()
print("7", sha256(whole).hexdigest())')"
expect 'the digest covers names and contents in byte order' 1 "$expected"
add_line
expect 'the recorded digest passes' 0 'revision 7 matches its 3 files'

echo 'changed' > "$fixture/extension/tests/agent.test.mjs"
echo 'changed' > "$fixture/extension/PROTOCOL.md"
echo 'changed' > "$fixture/extension/test-gate.mjs"
expect 'tests and documents may change' 0 'matches its 3 files'

echo 'fixed' > "$fixture/extension/agent.mjs"
expect 'a changed file without a raise fails' 1 'Raise EXTENSION_REVISION to 8'
expect 'the failure also covers an unreleased revision' 1 'still being built: replace its line'
echo 'agent' > "$fixture/extension/agent.mjs"
expect 'the original contents pass again' 0 'matches its 3 files'

mv "$fixture/extension/agent.mjs" "$fixture/extension/renamed.mjs"
expect 'a renamed file fails' 1 'Raise EXTENSION_REVISION to 8'
cp "$fixture/extension/renamed.mjs" "$fixture/extension/agent.mjs"
expect 'a new file that is not in git yet fails' 1 'Raise EXTENSION_REVISION to 8'
replace_line
expect 'rewriting the line of an unreleased revision passes' 0 'revision 7 matches its 4 files'

revision 8
expect 'a raise asks for its own line' 1 'revision 8 has no digest yet'
add_line
expect 'a raise with its line passes' 0 'revision 8 matches its 4 files'
revision 7
expect 'a lowered revision fails' 1 'Revisions only go up'
echo 'nonsense' >> "$record"
expect 'an invalid line fails' 1 'invalid line'
rm "$fixture/extension/manifest.json"
expect 'a missing extension fails' 1 'extension/manifest.json is missing'
echo "extension-revision-check: all $checks cases passed"
finished=1
