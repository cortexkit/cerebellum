#!/usr/bin/env bash
# Only four kinds of path under .cortexkit/ may be tracked: release notes,
# rules, the worker guide, and top-level `<module>.jsonc` project settings
# files, which the daemon reads. Skills live in `.agents/skills/` (the Agent
# Skills standard location), never under .cortexkit/. Everything else there is private (internal
# documents, scripts, agent state) and must never reach a commit.
#
# This lists every tracked path rather than asking git for tracked-and-ignored
# files: a stray `!` line in any .gitignore un-ignores a private file, and a
# tracked file that is no longer ignored would pass that narrower check. A
# failing `git ls-files` must fail the check, not read as an empty list.
#
# Usage: check-cortexkit-layout.sh [repository]   (default: current directory)
set -euo pipefail

repo="${1:-.}"
if ! all="$(git -C "$repo" ls-files -- .cortexkit)"; then
  echo "BLIND: git ls-files failed in $repo" >&2
  exit 2
fi
bad="$(printf '%s\n' "$all" | grep -vE '^\.cortexkit/(release-notes/|rules/|WORKER\.md$|[a-z0-9-]+\.jsonc$)' | grep -v '^$' || true)"
if [ -n "$bad" ]; then
  printf 'tracked outside the .cortexkit allowlist:\n%s\n' "$bad" >&2
  exit 1
fi
# An ignore rule must not hide skills. `--no-index` asks the ignore rules
# directly; without it git reports an already-tracked path as not ignored.
rc=0
git -C "$repo" check-ignore -q --no-index .agents/skills/probe/SKILL.md || rc=$?
case "$rc" in
  0) echo 'an ignore rule hides .agents/skills/' >&2; exit 1 ;;
  1) ;;
  *) echo "BLIND: git check-ignore failed in $repo" >&2; exit 2 ;;
esac
