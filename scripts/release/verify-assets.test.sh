#!/usr/bin/env bash
set -euo pipefail
# The release build refuses every CEREBELLUM_ variable that it doesn't read. These two are
# often set where all tests of the repository run: they are for tests that need a screen.
unset CEREBELLUM_DESK_TESTS CEREBELLUM_DESK_TEST_SKIP_OK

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
    "restore": {
        "how": "copy",
        "replaces": "entries",
        "entries": {
            "cerebellum/agent-data-cuts": "this_computer",
            "cerebellum/audit-journal": "this_computer",
        },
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

# A new entry of the backup has to say whether it may come back on another
# computer. Only what is named here does.
bash "$here/verify-assets.sh" --release-manifest fixture-revision 1.2.3 4.5.6 > "$scratch/release-manifest.json"
python3 -I - "$here/../../engram-catalog.json" "$scratch/release-manifest.json" <<'PY'
import json
import sys

catalog, manifest = (json.load(open(path, encoding="utf-8")) for path in sys.argv[1:])
if manifest["formats"].get("mail-restriction") != 1:
    sys.exit("Mail restriction reader must be advertised at version 1")
if manifest["formats"].get("mail-source") != 1:
    sys.exit("Mail source reader must be advertised at version 1")
mail_progress = [entry for entry in catalog["entries"] if entry["path"] == "mail-source"]
if [entry["class"] for entry in mail_progress] != ["excluded"]:
    sys.exit("Mail notice progress must stay out of backups")
backed_up = {entry["entry_id"] for entry in catalog["entries"] if entry["class"] == "portable"}
same_computer = {name for name, where in manifest["restore"]["entries"].items() if where == "this_computer"}
if same_computer != set(manifest["restore"]["entries"]) or not same_computer <= backed_up:
    sys.exit("The restore entries must be backed-up entries that say this_computer")
if backed_up - same_computer != {"cerebellum/private-content-marks"}:
    sys.exit(f"These entries would come back on another computer: {sorted(backed_up - same_computer)}")
recent_calls = [entry for entry in catalog["entries"] if entry["path"] == "calls"]
if [(entry["entry_id"], entry["class"], entry["mechanism"]) for entry in recent_calls] != [
    ("cerebellum/recent-calls", "device-local", "filetree"),
] or "cerebellum/recent-calls" in manifest["restore"]["entries"]:
    sys.exit("Recent calls must stay on the device and out of the restore inventory")
print("ok: recent calls are device-local and not in restore.entries")
PY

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
jq -e '([.include[].platform] | sort) == ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "windows-arm64", "windows-x64"] and
  ([.include[] | select(.os == "darwin") | [.platform, .target, .runner]] | sort) ==
  [["darwin-arm64", "aarch64-apple-darwin", "macos-latest"], ["darwin-x64", "x86_64-apple-darwin", "macos-15-intel"]]' <<< "$matrix" >/dev/null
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

# A release has the list of causes beside the module page, with the bytes of the
# repository, which a test of the program compares with `ck-cerebellum --causes`.
release="$scratch/release"
list="$here/../../docs/module/causes-cerebellum.json"
mkdir "$release"
source "$here/clean-env.sh"
readers=$(release_build --readers-bound)
for platform in $(jq -r '.include[].platform' <<< "$matrix"); do
  names=(ck-cerebellum)
  if [[ $platform == darwin-* ]]; then names+=(ck-cerebellum-native-host ck-cerebellum-extension); fi
  if [[ $platform == darwin-* && $readers == yes ]]; then names+=(ck-cerebellum-pim ck-cerebellum-fda); fi
  for name in "${names[@]}"; do
    printf '%s\n' "$name" > "$release/$name-$platform.zip"
    (cd "$release" && shasum -a 256 "$name-$platform.zip" > "$name-$platform.zip.sha256")
  done
done
cp "$scratch/release-manifest.json" "$release/"
bash "$here/verify-assets.sh" --module-page "$release" "$here/../../docs/module/cerebellum.md"
inventory() {
  bash "$here/verify-assets.sh" "$release" "$scratch/release-manifest.json" > "$scratch/stdout" 2> "$scratch/stderr"
}
refuses_inventory() {
  if inventory || [[ $(<"$scratch/stderr") != *"$1"* ]]; then
    printf 'Expected refusal containing %q, got:\n%s\n' "$1" "$(<"$scratch/stderr")" >&2
    exit 1
  fi
}
refuses_inventory 'causes-cerebellum.json and their sidecars'
bash "$here/verify-assets.sh" --causes-list "$release" "$list"
cmp "$list" "$release/causes-cerebellum.json"
inventory || { cat "$scratch/stderr" >&2; exit 1; }
grep -qx 'Verified: causes-cerebellum.json' "$scratch/stdout"
printf '\n' >> "$release/causes-cerebellum.json"
refuses_inventory 'Missing or incorrect checksum: causes-cerebellum.json.sha256'
for wrong in '' '{}' '{"schema":"cortexkit.causes/v1","owner":"cerebellum","causes":[]}' \
  '{"schema":"cortexkit.causes/v1","owner":"plexus","causes":[{}]}'; do
  printf '%s' "$wrong" > "$scratch/list.json"
  if bash "$here/verify-assets.sh" --causes-list "$release" "$scratch/list.json" 2> "$scratch/stderr"; then
    printf 'Expected refusal of this list of causes: %s\n' "$wrong" >&2
    exit 1
  fi
done
echo 'ok: a release has the list of causes with its checksum'

# The steps of release.yml that draft and publish run here with a `gh` that only
# answers from files and records what it was asked to do.
publish="$scratch/publish"
mkdir -p "$publish/bin" "$publish/cerebellum/scripts/release" \
  "$publish/cerebellum/docs/module" "$publish/manifest" "$publish/assets"
python3 -I - "$here/../../.github/workflows/release.yml" "$publish" "$matrix" <<'PY'
import json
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
[check] = [step for step in re.split(r"(?m)^      - ", workflow) if step.startswith("name: Verify archived files and write checksums\n")]
(out / "check.sh").write_text(textwrap.dedent(check.partition("        run: |\n")[2]), encoding="utf-8")
# An output that the job doesn't pass on would stop the release only after the tag.
outputs = re.search(r"(?m)^    outputs: &build-outputs\n((?:      .*\n)+)", workflow)[1]
platforms = [entry["platform"] for entry in json.loads(sys.argv[3])["include"]]
if outputs != "".join(f"      {name}: ${{{{ steps.checked.outputs.{name} }}}}\n" for name in platforms):
    sys.exit(f"The build job must pass on the hashes of each platform:\n{outputs}")
if workflow.count("    outputs: *build-outputs\n") != 1 or '--checked-zips candidate/assets "$CHECKED_ZIPS" "$CHECKED_SIGNED_ZIPS"\n' not in workflow:
    sys.exit("The candidate must be compared with the hashes of both build jobs")
for file, name in (
    ("draft.sh", "Verify packaged assets, then upload as a draft"),
    ("publish.sh", "Verify the bytes stored on the draft, then publish"),
):
    if name.startswith("Verify packaged") and "CHECKED_ZIPS: ${{ toJSON(needs.build.outputs) }}\n" not in job:
        sys.exit("The publish job doesn't get the hashes of the checked ZIPs")
    [step] = [step for step in steps if step.startswith(f"name: {name}\n")]
    settings, _, script = step.partition("        run: |\n")
    if "          RELEASE_COMMIT: ${{ needs.verify.outputs.commit }}\n" not in settings:
        sys.exit(f"The step {name!r} doesn't get the tested commit")
    (out / file).write_text(textwrap.dedent(script), encoding="utf-8")
PY
printf '%s\n' '{}' > "$publish/manifest/release-manifest.json"
printf '%s\n' 'fixture' > "$publish/assets/fixture-linux-x64.zip"
fixture_hash=$(shasum -a 256 < "$publish/assets/fixture-linux-x64.zip")
checked_zips=$(jq -n --arg line "${fixture_hash%% *}  fixture-linux-x64.zip" '{"linux-x64": ($line + "\n"), "linux-arm64": ""}')
# Only the questions where the tag points and whether the ZIPs were checked go to the
# real script: the assets are fixtures, and the checks of real ones are tested above.
cat > "$publish/cerebellum/scripts/release/verify-assets.sh" <<'SH'
if [[ $1 == --tag-revision || $1 == --checked-zips ]]; then exec bash "$REAL_CHECKER" "$@"; fi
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
    TITLE=fixture TEXT_FILE=text.md CHECKED_ZIPS="$checked_zips" bash --noprofile --norc -eo pipefail "$1") \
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

# The build job's last check runs here with the one ZIP that holds no program, and
# the publishing step gets what it wrote. After that, no other ZIP may be drafted.
point_tag_at commit "$tested"
build="$scratch/build"
platform=linux-x64
zip_name="ck-cerebellum-extension-$platform.zip"
mkdir -p "$build/assets" "$build/ck-cerebellum-extension"
printf 'fixture\n' > "$build/ck-cerebellum-extension/manifest.json"
python3 -I -m zipfile -c "$build/assets/$zip_name" "$build/ck-cerebellum-extension/manifest.json"
(cd "$build" && env RUNNER_OS=Linux RUNNER_TEMP="$build" PLATFORM="$platform" PEER_MODE=release PEER_TRAILER=none \
  PROGRAM_HASHES='' GITHUB_OUTPUT="$build/output" bash --noprofile --norc -eo pipefail "$publish/check.sh")
checked_zips=$(python3 -I - "$build/output" <<'PY'
import json
import re
import sys

[(name, value)] = re.findall(r"(?ms)^([^<\n]+)<<EOF\n(.*?)^EOF$", open(sys.argv[1], encoding="utf-8").read())
print(json.dumps({name: value}))
PY
)
rm "$publish/assets/"*
cp "$build/assets/"* "$publish/assets/"
expect_step draft.sh 0:create 'the checked ZIP'
# As the attack would do it: the new ZIP brings a .sha256 that matches.
printf 'changed\n' >> "$publish/assets/$zip_name"
(cd "$publish/assets" && shasum -a 256 "$zip_name" > "$zip_name.sha256")
expect_step draft.sh 1: 'a ZIP that changed after its check'
cp "$build/assets/"* "$publish/assets/"
printf 'extra\n' > "$publish/assets/extra-$platform.zip"
expect_step draft.sh 1: 'a ZIP that nobody checked'
rm "$publish/assets/extra-$platform.zip" "$publish/assets/$zip_name"
expect_step draft.sh 1: 'a checked ZIP that is missing'
cp "$build/assets/"* "$publish/assets/"
expect_step draft.sh 0:create 'the checked ZIP again'
good=$checked_zips
for checked_zips in '' '{}' null '{"linux-x64":""}' \
  "$(jq -c '{"darwin-arm64": .["linux-x64"]}' <<< "$good")" \
  "$(jq -c '.["linux-x64"] += .["linux-x64"]' <<< "$good")"; do
  expect_step draft.sh 1: "the hashes [$checked_zips]"
done
# A candidate gets the outputs of two jobs, of which one may have been skipped.
bash "$here/verify-assets.sh" --checked-zips "$publish/assets" '{}' "$good"
echo 'ok: only the ZIPs that the build job checked are drafted'
finished=1
