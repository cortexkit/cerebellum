#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
mkdir -p "$scratch/trusted" "$scratch/candidate"
cp "$here/verify-assets.sh" "$scratch/trusted/"
pin="$scratch/trusted/readable-formats.json"
cd "$scratch/candidate"
printf '%s\n' '{"fixture-other":9}' > readable-formats.json
printf '%s\n' 'raise RuntimeError("imported a module from the candidate directory")' > json.py
printf '%s\n' '{"fixture-reader":2}' > "$pin"

assert_manifest() {
  local script=$1 expected=$2 output
  output=$(bash "$script" --release-manifest fixture-revision 1.2.3 4.5.6)
  python3 -I - "$expected" "$output" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as source:
    formats = json.load(source)
manifest = json.loads(sys.argv[2])
expected = {
    "requires_core": "4.5.6",
    "formats": formats,
    "binaries": {
        "ck-cerebellum": {"reports": "fixture-revision"},
        "ck-cerebellum-native-host": {"reports": "1.2.3"},
    },
}
if (not isinstance(formats, dict) or not formats
        or json.dumps(manifest, sort_keys=True) != json.dumps(expected, sort_keys=True)):
    sys.exit(f"Missing or incorrect formats or release manifest fields:\n{sys.argv[2]}")
print(json.dumps({"fields": sorted(manifest), "format_count": len(formats)}))
PY
}

assert_manifest "$scratch/trusted/verify-assets.sh" "$pin"
assert_manifest "$here/verify-assets.sh" "$here/readable-formats.json"

refuses() {
  local expected=$1 status=0
  shift
  bash "$scratch/trusted/verify-assets.sh" --release-manifest "$@" \
    > "$scratch/stdout" 2> "$scratch/stderr" || status=$?
  if [[ $status != 1 || -s "$scratch/stdout" || $(<"$scratch/stderr") != *"$expected"* ]]; then
    printf 'Expected refusal containing %q, got status %d:\n%s\n%s\n' \
      "$expected" "$status" "$(<"$scratch/stdout")" "$(<"$scratch/stderr")" >&2
    exit 1
  fi
}

refuses 'missing source revision'
refuses 'missing host version' fixture-revision
refuses 'missing core floor' fixture-revision 1.2.3
for floor in 4.5 04.5.6 v4.5.6 4.5.6-rc.1; do
  refuses 'REQUIRES_CORE must be the confirmed MAJOR.MINOR.PATCH core floor.' fixture-revision 1.2.3 "$floor"
done
echo 'ok: original manifest argument checks'

args=(fixture-revision 1.2.3 4.5.6)
rm "$pin"
refuses 'release formats pin' "${args[@]}"
for invalid in '' '{}' '[]' '{' '{"valid":1} {"also-valid":2}' '{"same":1,"same":2}' \
  '{"Uppercase":1}' '{"-leading":1}' '{"trailing\n":1}' '{"valid":0}' \
  '{"valid":2147483648}' '{"valid":1.0}' '{"valid":true}' '{"valid":"1"}'; do
  printf '%s' "$invalid" > "$pin"
  refuses 'release formats pin' "${args[@]}"
done
echo 'ok: missing, empty, malformed, multiple, duplicate, or invalid format data refused'

cd "$scratch"
notices=THIRD-PARTY-NOTICES.md
matrix=$(bash "$here/verify-assets.sh" --matrix)
open='{"windows":"fixture-review"}'
python3 -I - "$matrix" "$open" "$notices" <<'PY'
import json
import sys
from zipfile import ZipFile

matrix, open_platforms, notices = sys.argv[1:]
for entry in json.loads(matrix)["include"]:
    platform, os = entry["platform"], entry["os"]
    if os == "darwin":
        continue
    binaries = ["ck-cerebellum"]
    if os in json.loads(open_platforms):
        binaries.append("ck-cerebellum-native-host")
    for binary in binaries:
        name = binary + (".exe" if os == "windows" else "")
        with ZipFile(f"{binary}-{platform}.zip", "w") as archive:
            archive.writestr(name, name)
            archive.writestr(notices, "fixture notices")
PY

verifier="$scratch/verifier"
key_list="$scratch/key-list.json"
printf '%s\n' 'fixture keys' > "$key_list"
cat > "$verifier" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
  trust-root) echo production ;;
  assert-unsigned) [[ $# == 2 && $(<"$2") == ck-cerebellum ]] ;;
  verify)
    [[ $# == 6 && $2 == --key-list && $(<"$3") == 'fixture keys' && $(<"$4") == "${4##*/}" ]] || exit 1
    [[ ${4##*/}:$5 == ck-cerebellum.exe:cerebellum || ${4##*/}:$5 == ck-cerebellum-native-host.exe:host ]] || exit 1
    [[ $6 == x86_64-pc-windows-msvc || $6 == aarch64-pc-windows-msvc ]]
    ;;
  *) exit 1 ;;
esac
SH
chmod +x "$verifier"
bash "$here/verify-assets.sh" --verify-trailers "$PWD" "$open" "$verifier" "$key_list"
echo 'ok: release trailer verifier accepts exactly the binary and root notices'

for variant in missing nested duplicate extra; do
  python3 -I - "$variant" "$notices" <<'PY'
import sys
import warnings
from zipfile import ZipFile

variant, notices = sys.argv[1:]
warnings.filterwarnings("ignore", message="Duplicate name:")
with ZipFile("ck-cerebellum-linux-x64.zip", "w") as archive:
    archive.writestr("ck-cerebellum", "ck-cerebellum")
    if variant != "missing":
        archive.writestr(f"docs/{notices}" if variant == "nested" else notices, "fixture notices")
    if variant in {"duplicate", "extra"}:
        archive.writestr(notices if variant == "duplicate" else "README.txt", "unexpected")
PY
  if bash "$here/verify-assets.sh" --verify-trailers "$PWD" "$open" "$verifier" "$key_list" 2> "$scratch/stderr" ||
      [[ $(<"$scratch/stderr") != *"expected exactly ck-cerebellum and $notices"* ]]; then
    printf 'Expected refusal for %s notices: %s\n' "$variant" "$(<"$scratch/stderr")" >&2
    exit 1
  fi
done
echo 'ok: release trailer verifier rejects missing, nested, duplicate, or extra members'

# The steps of release.yml that draft and publish run here with a `gh` that only
# answers from files and records what it was asked to do.
publish="$scratch/publish"
mkdir -p "$publish/bin" "$publish/cerebellum/scripts/release" \
  "$publish/cerebellum/docs/module" "$publish/manifest" "$publish/assets"
python3 -I - "$here/../../.github/workflows/release.yml" "$publish" <<'PY'
import re
import sys
import textwrap
from pathlib import Path

workflow, out = Path(sys.argv[1]).read_text(encoding="utf-8"), Path(sys.argv[2])
job = workflow.partition("\n  publish:\n")[2]
# A job whose condition names no status function also needs every job further up
# to have run, and signing-preflight is skipped in a release without bridge keys.
condition = re.search(r"(?m)^    if: (.*)$", job)[1]
needs = re.search(r"(?m)^    needs: \[(.*)\]$", job)[1].split(", ")
required = ["!cancelled()", "github.event_name == 'push'", "needs.preflight.outputs.open_platforms == '{}'"]
required += [f"needs.{need}.result == 'success'" for need in needs]
if sorted(condition.removeprefix("${{ ").removesuffix(" }}").split(" && ")) != sorted(required):
    sys.exit(f"The publish job must test its own needs, not every job above them: {condition}")
steps = re.split(r"(?m)^      - ", job)
for file, name in (
    ("draft.sh", "Verify packaged assets, then upload as a draft"),
    ("publish.sh", "Verify the bytes stored on the draft, then publish"),
):
    [step] = [step for step in steps if step.startswith(f"name: {name}\n")]
    settings, _, script = step.partition("        run: |\n")
    if "          RELEASE_COMMIT: ${{ needs.verify.outputs.commit }}\n" not in settings:
        sys.exit(f"The step {name!r} doesn't get the tested commit")
    (out / file).write_text(textwrap.dedent(script), encoding="utf-8")
PY
printf '%s\n' '{}' > "$publish/manifest/release-manifest.json"
printf '%s\n' 'fixture' > "$publish/assets/fixture.zip"
# Only the question where the tag points goes to the real script: the assets are
# fixtures, and the checks of real ones are tested above.
cat > "$publish/cerebellum/scripts/release/verify-assets.sh" <<'SH'
if [[ $1 == --tag-revision ]]; then exec bash "$REAL_CHECKER" "$@"; fi
SH
cat > "$publish/bin/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  'api repos/owner/fixture/git/ref/tags/v1.2.3') cat tag-ref.json ;;
  'api repos/owner/fixture/git/tags/'*) cat tag-object.json ;;
  'release view') echo true ;;
  'release download') mkdir draft-assets && cp assets/* draft-assets/ ;;
  'release create' | 'release edit') printf '%s\n' "$2" >> released ;;
  *) echo "Unexpected call: gh $*" >&2; exit 1 ;;
esac
SH
chmod +x "$publish/bin/gh"
tested=$(printf '%040d' 1)
moved=$(printf '%040d' 2)

point_tag_at() {
  printf '{"ref":"refs/tags/v1.2.3","object":{"type":"%s","sha":"%s"}}\n' "$1" "$2" > "$publish/tag-ref.json"
}

# Runs one step as GitHub runs a step with `shell: bash`, and prints its status
# and what it did to the release.
run_step() {
  local status=0
  rm -rf "$publish/released" "$publish/draft-assets"
  (cd "$publish" && env PATH="$publish/bin:$PATH" REAL_CHECKER="$here/verify-assets.sh" \
    GITHUB_REPOSITORY=owner/fixture GITHUB_REF_NAME=v1.2.3 RELEASE_COMMIT="$tested" \
    TITLE=fixture TEXT_FILE=text.md bash --noprofile --norc -eo pipefail "$1") \
    > "$scratch/stdout" 2> "$scratch/stderr" || status=$?
  printf '%s:%s\n' "$status" "$(cat "$publish/released" 2>/dev/null || true)"
}

expect_step() {
  local observed
  observed=$(run_step "$1")
  if [[ "$observed" != "$2" ]]; then
    printf '%s with %s: expected %s, got %s\n%s\n' "$1" "$3" "$2" "$observed" "$(<"$scratch/stderr")" >&2
    exit 1
  fi
}

for step in draft.sh:create publish.sh:edit; do
  point_tag_at commit "$tested"
  expect_step "${step%%:*}" "0:${step#*:}" 'the tag on the tested commit'
  point_tag_at commit "$moved"
  expect_step "${step%%:*}" 1: 'a moved tag'
  # An annotated tag points to an object that names the commit.
  point_tag_at tag "$(printf '%040d' 3)"
  printf '{"object":{"type":"commit","sha":"%s"}}\n' "$tested" > "$publish/tag-object.json"
  expect_step "${step%%:*}" "0:${step#*:}" 'an annotated tag on the tested commit'
  printf '{"object":{"type":"commit","sha":"%s"}}\n' "$moved" > "$publish/tag-object.json"
  expect_step "${step%%:*}" 1: 'a moved annotated tag'
  rm "$publish/tag-ref.json"
  expect_step "${step%%:*}" 1: 'a tag that is gone'
done
echo 'ok: the direct release drafts and publishes only while the tag points to the tested commit'
finished=1
