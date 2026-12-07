#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
release_script=${1:-$here/release-build.sh}
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
mkdir "$scratch/scripts"
cp "$release_script" "$scratch/scripts/release-build.sh"
cat > "$scratch/scripts/check-repo-path-deps.sh" <<'EOF'
#!/usr/bin/env bash
printf 'preflight-reached (%s)\n' "${CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION-<unset>}"
EOF
chmod +x "$scratch/scripts/check-repo-path-deps.sh"
cd "$scratch"
git init -q
git config user.name 'Release gate test'
git config user.email 'release-gate@example.invalid'
git add scripts
git commit -qm 'Fixture tree'
review_commit=$(git rev-parse HEAD)
git commit --allow-empty -qm 'Build commit'
build_commit=$(git rev-parse HEAD)
later_commit=$(git commit-tree 'HEAD^{tree}' -p "$build_commit" -m 'Unreviewed descendant')

key=CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION
agent_key=CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION
takeover_key=CEREBELLUM_TAKEOVER_SESSION_APPROVAL_REVIEW_REVISION
preflight() {
  env -i PATH="$PATH" "$@" bash scripts/release-build.sh --preflight
}
accepts() {
  local expected=$1 output status=0
  shift
  output=$(preflight "$@" 2>&1) || status=$?
  if [[ $status != 0 || $output != "$expected" ]]; then
    printf 'Expected success with %q, got status %s:\n%s\n' "$expected" "$status" "$output" >&2
    exit 1
  fi
}
refuses() {
  local expected=$1 output status=0
  shift
  output=$(preflight "$@" 2>&1) || status=$?
  if [[ $status != 1 || $output != *"$expected"* || $output == *preflight-reached* ]]; then
    printf 'Expected refusal containing %q, got status %s:\n%s\n' "$expected" "$status" "$output" >&2
    exit 1
  fi
}

accepts 'preflight-reached (<unset>)'
accepts 'preflight-reached (<unset>)' "$key=linux-launch-review/v1@$build_commit"
refuses "$key (linux-launch-review/v1@$later_commit) does not name an ancestor" \
  "$key=linux-launch-review/v1@$later_commit"
refuses "$key (linux-launch-review/v1) must end in @<commit sha>" "$key=linux-launch-review/v1"
refuses "$key (linux-launch-review/v1@0000000000000000000000000000000000000000) names an unknown" \
  "$key=linux-launch-review/v1@0000000000000000000000000000000000000000"
refuses "$agent_key (windows-browser-ci) must end in @<commit sha>" "$agent_key=windows-browser-ci"
accepts "preflight-reached (windows-agent-browser-review/v1@$review_commit)" \
  "$agent_key=windows-agent-browser-review/v1@$review_commit"
refuses "$agent_key (windows-agent-browser-review/v1@$later_commit) does not name an ancestor" \
  "$agent_key=windows-agent-browser-review/v1@$later_commit"
refuses "$takeover_key (takeover-session-approval-ci) must end in @<commit sha>" \
  "$takeover_key=takeover-session-approval-ci"
accepts 'preflight-reached (<unset>)' \
  "$takeover_key=takeover-session-approval-review/v1@$review_commit"
refuses "$takeover_key (takeover-session-approval-review/v1@$later_commit) does not name an ancestor" \
  "$takeover_key=takeover-session-approval-review/v1@$later_commit"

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

echo 'Release review key preflight: 13 cases passed'
finished=1
