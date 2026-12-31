#!/usr/bin/env bash
# Proofs for format-floor-gate.sh, run by the test gate.
#
# Every case runs the gate with XDG_DATA_HOME pointed at a scratch data home,
# so the floors it reads are the scratch ones -- located by the module's own
# resolver, as they would be in production -- and never the operator's. The
# general refusing cases are built from what THIS tree reports it can read, one
# version above it, so they keep meaning "a floor this build falls short of"
# as the formats move.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GATE="$SCRIPT_DIR/format-floor-gate.sh"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
cd "$REPO_ROOT"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/format-floor-gate-test.XXXXXX")"
source "$SCRIPT_DIR/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$TMP_DIR"' EXIT

failures=0
checks=0
case_number=0

# A fresh scratch data home for one case, in $home. Not a command
# substitution: that runs in a subshell, whose counter never reaches this one,
# and every case would share (and inherit the floors of) the first home.
new_data_home() {
  case_number=$((case_number + 1))
  home="$TMP_DIR/home-$case_number"
  mkdir -p "$home/cortexkit/cerebellum/journal" "$home/cortexkit/cerebellum/browser"
}

check_floor() {
  XDG_DATA_HOME="$1" "$FORMAT_VERSIONS_BIN" | as_older_build | "$GATE" "$TMP_DIR/versions.json"
}

# Set older_format to make the report look like one from a build that reads
# only version 1 of that format.
older_format=""
older_version=1
before_ability_changes=""
old_mail_report=""
report_case=""
as_older_build() {
  python3 -c '
import json, sys
report = json.load(sys.stdin)
if sys.argv[1]:
    ceiling = int(sys.argv[2])
    assert report["supported"][sys.argv[1]] > ceiling
    report["supported"][sys.argv[1]] = ceiling
if sys.argv[3]:
    del report["supported"]["ability-changes"]
    del report["floor_paths"]["ability-changes"]
if sys.argv[4]:
    del report["supported"]["mail-restriction"]
    del report["floor_paths"]["mail-restrictions"]
paths = report["floor_paths"]
case = sys.argv[5]
if case == "wrong-journal":
    paths["journal"] = paths["journal"].replace("/journal/", "/not-journal/")
elif case == "no-journal":
    del paths["journal"]
elif case == "conflicting-mail":
    paths["mail-restrictions"] = "/wrong/cortexkit/cerebellum/mail-restrictions/format-floor.json"
elif case == "same-journal-twice":
    paths["extra-tree"] = paths["journal"]
elif case == "boolean-ceiling":
    report["supported"]["mail-restriction"] = True
elif case == "before-mail-source":
    del report["supported"]["mail-source"]
    del paths["mail-source"]
elif case == "missing-mail-source-path":
    del paths["mail-source"]
encoded = json.dumps(report)
if case == "duplicate-supported":
    encoded = encoded.replace("\"supported\": {", "\"supported\": {\"mail-restriction\": 2, ", 1)
elif case == "duplicate-journal":
    encoded = encoded.replace("\"floor_paths\": {", "\"floor_paths\": {\"journal\": \"/wrong\", ", 1)
elif case == "duplicate-report-field":
    encoded = "{\"floor_paths\": {}, " + encoded[1:]
print(encoded)
' "$older_format" "$older_version" "$before_ability_changes" "$old_mail_report" "$report_case"
}

# expect <case> <exit status> <data home> [text the output must contain]
expect() {
  local name="$1" want="$2" home="$3" needle="${4:-}" got output
  checks=$((checks + 1))
  set +e
  output="$(check_floor "$home" 2>&1)"
  got=$?
  set -e
  if [ "$got" -ne "$want" ]; then
    echo "FAIL $name: exit $got, wanted $want" >&2
    printf '%s\n' "$output" | sed 's/^/    /' >&2
    failures=$((failures + 1))
  elif [ -n "$needle" ] && ! grep -qF -- "$needle" <<<"$output"; then
    echo "FAIL $name: output does not name $needle" >&2
    printf '%s\n' "$output" | sed 's/^/    /' >&2
    failures=$((failures + 1))
  else
    echo "ok   $name"
  fi
}

# Build once, but invoke the binary separately for each case. The report's
# floor paths depend on XDG_DATA_HOME, which each case points at a fresh home.
if [ -z "${FORMAT_VERSIONS_BIN:-}" ]; then
  target_dir="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
  case "$target_dir" in
    /*) ;;
    *) target_dir="$REPO_ROOT/$target_dir" ;;
  esac
  target_prefix="${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}"
  cargo build --quiet --locked --target-dir "$target_dir" -p cerebellum --example format_versions
  FORMAT_VERSIONS_BIN="$target_dir/${target_prefix}debug/examples/format_versions"
fi
if [ ! -x "$FORMAT_VERSIONS_BIN" ]; then
  echo "REFUSING: format_versions binary is not executable: $FORMAT_VERSIONS_BIN" >&2
  exit 2
fi

# Missing floor files are floor zero. The run also shows the floors were
# located under the scratch data home by the module's resolver, and yields
# what the tree reads, which every later case is built from.
new_data_home
expect "missing floor files pass, located under the data home given" 0 "$home" \
  "journal=$home/cortexkit/cerebellum/journal/format-floor.json"
if ! python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d and all(v > 0 for v in d.values())' \
  "$TMP_DIR/versions.json"; then
  echo "FAIL the gate wrote no usable supported versions for the staging card" >&2
  exit 1
fi
cp "$TMP_DIR/versions.json" "$TMP_DIR/supported.json"

# floor <file> <python expression over `supported`, giving the floors map>
floor() {
  python3 - "$TMP_DIR/supported.json" "$1" "$2" <<'PY'
import json, sys
supported = json.load(open(sys.argv[1]))
first = sorted(supported)[0]
floors = eval(sys.argv[3])
json.dump({"version": 1, "floors": floors}, open(sys.argv[2], "w"))
PY
}
first="$(python3 -c 'import json,sys; print(sorted(json.load(open(sys.argv[1])))[0])' "$TMP_DIR/supported.json")"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" 'dict(supported)'
floor "$home/cortexkit/cerebellum/browser/format-floor.json" 'dict(supported)'
expect "floors equal to what the build reads pass" 0 "$home"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" \
  '{"browser-journal-entry": 9, "computer-journal-entry": 4}'
expect "a floor left by browser and desktop action journals passes" 0 "$home"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" 'dict(supported)'
expect "one floor file present and the other missing passes" 0 "$home"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" 'dict(supported)'
floor "$home/cortexkit/cerebellum/browser/format-floor.json" '{first: supported[first] + 1}'
expect "a browser floor one version above the build refuses, naming the format and file" 1 "$home" \
  "  $first: on disk at version"
if check_floor "$home" 2>&1 | grep -F ': on disk at version' |
  grep -vqF "  $first: on disk at version $(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d[sys.argv[2]] + 1)' "$TMP_DIR/supported.json" "$first"), this build reads up to"; then
  echo "FAIL the refusal named a format that is not short" >&2
  failures=$((failures + 1))
fi
expect "the refusal names the floor file it came from" 1 "$home" \
  "($home/cortexkit/cerebellum/browser/format-floor.json)"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{first: supported[first] + 1}'
expect "a journal floor one version above the build refuses" 1 "$home" "  $first: on disk at version"

for tree in calls journal; do
  new_data_home
  path="$home/cortexkit/cerebellum/$tree/format-floor.json"
  mkdir -p "$(dirname "$path")"
  floor "$path" '{"call-records": 7}'
  expect "the current reader accepts call-records 7 from $tree" 0 "$home"
  older_format=call-records
  older_version=6
  expect "call-records reader 6 refuses reader floor 7 in $tree" 1 "$home" \
    "call-records: on disk at version 7, this build reads up to 6  ($path)"
  older_format=""
  older_version=1
done

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"ability-grants": 1}'
older_format=ability-grants
expect "an ability-grants version 1 reader passes before the floor is raised" 0 "$home"
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"ability-grants": 2}'
expect "an ability-grants version 1 reader is refused once the floor is raised" 1 "$home" \
  "ability-grants: on disk at version 2, this build reads up to 1"
older_format=""
expect "the current ability-grants reader passes with a version 2 floor" 0 "$home"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"ability-grants": 1}'
mkdir "$home/cortexkit/cerebellum/ability-changes"
floor "$home/cortexkit/cerebellum/ability-changes/format-floor.json" '{"ability-changes": 1}'
expect "this build reads the organizer changes floor in its own tree" 0 "$home" \
  "ability-changes=$home/cortexkit/cerebellum/ability-changes/format-floor.json"
before_ability_changes=1
expect "a build predating organizer changes ignores the new tree and stages" 0 "$home"
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"ability-grants": 1, "ability-changes": 1}'
expect "putting the organizer floor in the journal would block that build" 1 "$home" \
  "ability-changes: on disk at version 1, this build reads up to 0"
before_ability_changes=""

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"open-app-launch-history": 1}'
expect "the launch-history reader is listed at its first format version" 0 "$home"

new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"open-app-launch-history": 2}'
expect "a newer launch-history floor refuses staging by name" 1 "$home" \
  "open-app-launch-history: on disk at version 2, this build reads up to 1"

# Version 2 of the grant store marks a Browse approval, which a build that
# reads only version 1 would take as permission to type.
new_data_home
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"agent-grants": 2}'
expect "this build reads a grant store at version 2" 0 "$home"
older_format=agent-grants
expect "a build that reads only version 1 grants is refused once the floor is 2" 1 "$home" \
  "agent-grants: on disk at version 2, this build reads up to 1"
floor "$home/cortexkit/cerebellum/journal/format-floor.json" '{"agent-grants": 1}'
expect "the same build still stages while the grant floor is 1" 0 "$home"
older_format=""

new_data_home
printf '{"version": 1, "floors": {"a-format-no-build-reads": 1}}' \
  >"$home/cortexkit/cerebellum/journal/format-floor.json"
expect "a floor naming a format the build does not read refuses" 1 "$home" \
  "a-format-no-build-reads: on disk at version 1, this build reads up to 0"

new_data_home
printf '{"version": 2, "floors": {}, "added_later": true}' \
  >"$home/cortexkit/cerebellum/browser/format-floor.json"
expect "a newer floor file is refused by name" 1 "$home" "newer_writer"

new_data_home
printf 'not json' >"$home/cortexkit/cerebellum/journal/format-floor.json"
expect "an unreadable floor file stops the gate" 2 "$home" "cannot be read"

# A candidate predating the Mail tree omits both its reported path and its
# reader. The staging script still finds its floor, without borrowing this
# checkout's ceiling or looking anywhere outside the reported home.
new_data_home
old_mail_report=1
expect "old report accepts a home with no Mail floor or limits" 0 "$home"
mail_tree="$home/cortexkit/cerebellum/mail-restrictions"
mkdir "$mail_tree"
echo '{"version":1,"floors":{"mail-restriction":1}}' > "$mail_tree/format-floor.json"
expect "old report refuses the unreported Mail floor" 1 "$home" \
  "mail-restriction: on disk at version 1, this build reads up to 0"
old_mail_report=""
expect "current report covers the version 1 Mail floor" 0 "$home" \
  '"mail-restriction": 1'
echo '{"version":1,"floors":{"mail-restriction":2}}' > "$mail_tree/format-floor.json"
expect "current report refuses a newer Mail floor" 1 "$home" \
  "mail-restriction: on disk at version 2, this build reads up to 1"

new_data_home
mail_tree="$home/cortexkit/cerebellum/mail-restrictions"
mkdir "$mail_tree"
for old_mail_report in "" 1; do
  for floors in '{}' '{"ability-grants":1}' '{"mail-restriction":0}' \
    '{"mail-restriction":-1}' '{"mail-restriction":true}' '{"mail-restriction":1.0}'; do
    printf '{"version":1,"floors":%s}\n' "$floors" > "$mail_tree/format-floor.json"
    expect "ineffective Mail floor $floors refused (old report: ${old_mail_report:-no})" 2 "$home" \
      'mail-restrictions/format-floor.json'
  done
  rm "$mail_tree/format-floor.json"
  touch "$mail_tree/limits.json"
  expect "limits without their floor refused (old report: ${old_mail_report:-no})" 2 "$home" \
    'no effective mail-restriction floor'
  rm "$mail_tree/limits.json"
done
old_mail_report=""

new_data_home
progress_tree="$home/cortexkit/cerebellum/mail-source"
mkdir "$progress_tree"
echo '{"version":1,"floors":{"mail-source":1}}' > "$progress_tree/format-floor.json"
expect 'current candidate reads the Mail progress floor' 0 "$home" '"mail-source": 1'
echo '{"version":1,"floors":{"mail-source":2}}' > "$progress_tree/format-floor.json"
expect 'current candidate refuses a newer Mail progress floor' 1 "$home" \
  'mail-source: on disk at version 2, this build reads up to 1'
report_case=before-mail-source
expect 'candidate that predates Mail progress leaves its tree alone' 0 "$home"
report_case=missing-mail-source-path
expect 'candidate that knows Mail progress must report its floor path' 2 "$home" \
  'must report both the mail-source format and its floor path'
report_case=""

new_data_home
for report_case in wrong-journal no-journal conflicting-mail same-journal-twice boolean-ceiling \
  duplicate-supported duplicate-journal duplicate-report-field; do
  expect "malformed candidate report: $report_case" 2 "$home" 'format_versions printed no usable'
done
report_case=""
for malformed in '{"version":2,"version":1,"floors":{}}' \
  '{"version":1,"floors":{"ability-grants":2,"ability-grants":1}}' \
  '{"version":true,"floors":{}}' '{"version":1,"floors":{"ability-grants":true}}'; do
  printf '%s\n' "$malformed" > "$home/cortexkit/cerebellum/journal/format-floor.json"
  expect "malformed floor: $malformed" 2 "$home" 'the format floor'
done

new_data_home
mail_tree="$home/cortexkit/cerebellum/mail-restrictions"
outside="$TMP_DIR/link-target"
mkdir "$outside"
echo '{"version":1,"floors":{"mail-restriction":1}}' > "$outside/format-floor.json"
touch "$outside/limits.json"
old_mail_report=1
for target in "$outside" "$outside/missing"; do
  ln -s "$target" "$mail_tree"
  expect "old report refuses a linked Mail tree ($target)" 2 "$home" 'not a link or special entry'
  rm "$mail_tree"
done
mkdir "$mail_tree"
for entry in format-floor.json limits.json; do
  for target in "$outside/$entry" "$outside/missing"; do
    ln -s "$target" "$mail_tree/$entry"
    expect "old report refuses a linked Mail $entry ($target)" 2 "$home" 'not a link or special entry'
    rm "$mail_tree/$entry"
  done
done
old_mail_report=""
cp "$outside/format-floor.json" "$mail_tree/format-floor.json"
ln -s "$home" "$TMP_DIR/linked-data-home"
expect "data home reached through a link works" 0 "$TMP_DIR/linked-data-home" \
  '"mail-restriction": 1'

echo "$checks checks, $failures failed"
[ "$failures" -eq 0 ]
finished=1
