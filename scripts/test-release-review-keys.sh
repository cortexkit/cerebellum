#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
release_script=${1:-$here/release-build.sh}
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
mkdir "$scratch/scripts"
cp "$release_script" "$scratch/scripts/release-build.sh"
printf '#!/usr/bin/env bash\necho preflight-reached\n' > "$scratch/scripts/check-repo-path-deps.sh"
chmod +x "$scratch/scripts/check-repo-path-deps.sh"
cd "$scratch"
git init -q
git config user.name 'Release gate test'
git config user.email 'release-gate@example.invalid'
git add scripts
git commit -qm 'Fixture tree'
build_commit=$(git rev-parse HEAD)
later_commit=$(git commit-tree 'HEAD^{tree}' -p "$build_commit" -m 'Unreviewed descendant')

key=CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION
preflight() {
  env -i PATH="$PATH" "$@" bash scripts/release-build.sh --preflight
}
refuses() {
  local expected=$1 output
  shift
  if output=$(preflight "$@" 2>&1) || [[ $output != *"$expected"* || $output == *preflight-reached* ]]; then
    printf 'Expected refusal containing %q, got:\n%s\n' "$expected" "$output" >&2
    exit 1
  fi
}

[[ $(preflight) == preflight-reached ]]
[[ $(preflight "$key=linux-launch-review/v1@$build_commit") == preflight-reached ]]
refuses "$key (linux-launch-review/v1@$later_commit) does not name an ancestor" \
  "$key=linux-launch-review/v1@$later_commit"
refuses "$key (linux-launch-review/v1) must end in @<commit sha>" "$key=linux-launch-review/v1"
refuses "$key (linux-launch-review/v1@0000000000000000000000000000000000000000) names an unknown" \
  "$key=linux-launch-review/v1@0000000000000000000000000000000000000000"

touch untracked
refuses 'release builds require a clean Git worktree'
rm untracked

# Changing only the capture SHA disqualifies the key from the ancestry
# exception, which is tied to the exact historical name and value.
# The pattern and replacement live in variables: Bash 3.2 (macOS) keeps a
# backslash written inside a ${var/pattern/replacement} replacement.
old_capture='cerebellum-capture-review/v1@cb1f669"'
new_capture="cerebellum-capture-review/v1@$later_commit\""
while IFS= read -r line; do
  printf '%s\n' "${line/$old_capture/$new_capture}"
done < scripts/release-build.sh > replacement
mv replacement scripts/release-build.sh
git add scripts/release-build.sh
git commit -qm 'Change capture key'
refuses "CEREBELLUM_CAPTURE_REVIEW_REVISION (cerebellum-capture-review/v1@$later_commit) does not name an ancestor"

echo 'Release review key preflight: 7 cases passed'
finished=1
