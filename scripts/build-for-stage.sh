#!/usr/bin/env bash
# Compile everything that stage.sh would compile, on another Mac, so that the
# computer that signs and stages needs no compiler. In a clean checkout of the
# commit:
#   scripts/build-for-stage.sh <empty directory>
# Copy the directory over, and in a checkout of the same commit there:
#   scripts/stage.sh --prebuilt <directory>
# stage.sh checks the programs themselves (commit, clean tree, debug symbols)
# exactly as it checks its own build. To name the agent that may drive the
# desktop app's review copy, set CEREBELLUM_REVIEW_COPY_DRIVER here.
set -euo pipefail

cd "$(dirname "$0")/.."
source scripts/release/clean-env.sh

out="${1:-}"
if [ "$#" -ne 1 ] || [[ "$out" != /* ]] || [ ! -d "$out" ] || [ -n "$(ls -A "$out")" ]; then
  echo "usage: $0 <absolute path of an empty directory>" >&2
  exit 2
fi
worktree_status="$(checkout_git status --porcelain --untracked-files=all --ignore-submodules=none)"
if [ -n "$worktree_status" ]; then
  echo "REFUSING TO BUILD: the tree has uncommitted changes." >&2
  exit 1
fi

driver="${CEREBELLUM_REVIEW_COPY_DRIVER:-}"
driver_args=()
[ -z "$driver" ] || driver_args=(--review-copy-driver "$driver")
mkdir -- "$out/release" "$out/tools"
release_build --output-dir "$out/release" ${driver_args[@]+"${driver_args[@]}"}

# The two tools that stage.sh runs against the staged programs. They carry no
# review keys, so they are built apart from the release's own output.
unset CEREBELLUM_REVIEW_COPY_DRIVER
tools=(format_versions ability_helper_hello)
target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
for tool in "${tools[@]}"; do
  cargo build --quiet --locked --target-dir "$target_dir" -p cerebellum --example "$tool"
  cp -- "$target_dir/debug/examples/$tool" "$out/tools/"
done

printf '%s\n' "$driver" > "$out/review-copy-driver"
# Last, so that a directory from a build that ended early has no commit.
checkout_git rev-parse HEAD > "$out/commit"
echo "==> built $(cat "$out/commit") for stage.sh in $out"
