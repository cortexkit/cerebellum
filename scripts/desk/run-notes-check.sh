#!/bin/bash
# Attended check on a disposable Mac. Enable the On My Mac account, leave it
# empty, and quit Notes first. Do not sign in to a cloud Notes account.
#
#   mkdir -m 700 /tmp/cereb-desk  # only if it does not exist
#   export XDG_DATA_HOME=$(mktemp -d /tmp/cereb-desk/notes.XXXXXXXX)
#   CK_DESK_PROBE_APPROVED=1 bash scripts/desk/run-notes-check.sh
#
# The check and its UI companion need Accessibility. Approve the check's
# Automation request for Notes. Use a developer signing identity if one is
# available (CK_NOTES_CHECK_SIGN_IDENTITY). Run at an unlocked desktop with
# Finder running. Leave the machine alone after the preparation step.
# Use --build-only and then --run with the same XDG_DATA_HOME to grant access
# before the first run. The signed executables are in XDG_DATA_HOME/bin.
# Build output and the results table go to /tmp/cereb-desk/run-notes-*.log.

set -euo pipefail
umask 077

refuse() { printf '%s\n' "$*" >&2; exit 2; }
private_dir() { [[ -d $1 && ! -L $1 && $(/usr/bin/stat -f '%Lp:%u' "$1") == "700:$UID" ]]; }

[[ $# -le 1 && $(uname -s) == Darwin ]] || refuse 'Run on an empty macOS test Mac: bash scripts/desk/run-notes-check.sh [--build-only|--run]'
mode=${1:-all}
[[ $mode == all || $mode == --build-only || $mode == --run ]] || refuse 'Use --build-only, --run, or no option.'
[[ ${CK_DESK_PROBE_APPROVED:-} == 1 ]] || refuse 'Set CK_DESK_PROBE_APPROVED=1 only on an empty test Mac.'
root=/tmp/cereb-desk
scratch=${XDG_DATA_HOME:-}
if ! private_dir "$root" || ! private_dir "$scratch"; then
  refuse 'Set XDG_DATA_HOME to a fresh owner-only directory under /tmp/cereb-desk.'
fi
scratch=$(cd -- "$scratch" && pwd -P)
real_root=$(cd -- "$root" && pwd -P)
[[ $(dirname -- "$scratch") == "$real_root" ]] || refuse 'XDG_DATA_HOME must be a direct child of /tmp/cereb-desk.'
if [[ $mode == --run ]]; then
  private_dir "$scratch/bin" || refuse 'Build the check in this scratch directory first.'
else
  mkdir -- "$scratch/bin" || refuse 'Use a fresh scratch directory to build the check.'
fi
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
# shellcheck source=../lib/fail-closed-exit.sh
source "$repo/scripts/lib/fail-closed-exit.sh"
lock=$root/notes-check.lock
mkdir -- "$lock" || refuse 'Another check may be running. Do not remove its lock while it owns Notes.'
trap 'fail_closed_exit rmdir -- "$lock"' EXIT
log=$(mktemp "$root/run-notes-XXXXXXXX")
mv -- "$log" "$log.log"
log=$log.log
printf 'Notes check log: %s\n' "$log"
exec >"$log" 2>&1

cd -- "$repo"
target=${CARGO_TARGET_DIR:-$repo/target}
bin=$scratch/bin
sw_vers -productVersion
if [[ $mode != --run ]]; then
  # Enable the Notes change operations to check real requests and replies.
  export CEREBELLUM_NOTES_REVIEW_REVISION=desk-check-only/notes-check
  export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=desk-check-only/ci
  export CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION=organizer-changes-ci
  cargo build --locked --target-dir "$target" -p cerebellum --features desk-probe --example notes_desk_check
  cargo build --locked --target-dir "$target" -p cerebellum-macos --features desk-probe --example disclaim_launch
  cp -- "$target/debug/examples/notes_desk_check" "$target/debug/examples/disclaim_launch" "$bin/"
  xcrun swiftc -o "$bin/notes-ui" crates/cerebellum/examples/notes_desk_check/notes-ui.swift
  identity=${CK_NOTES_CHECK_SIGN_IDENTITY:--}
  codesign --force --sign "$identity" --options runtime --identifier ckdev-cerebellum-notes-check \
    --entitlements crates/cerebellum/resources/app-commands.entitlements.plist "$bin/notes_desk_check"
  codesign --force --sign "$identity" --identifier ckdev-cerebellum-notes-ui "$bin/notes-ui"
fi
if [[ $mode == --build-only ]]; then
  finished=1
  exit 0
fi

# A normal interruption asks the driver to stop at the next safe point. Do
# not kill it while it owns notes that still need cleanup.
trap ': > "$scratch/stop"' INT TERM HUP
(
  trap '' INT TERM HUP
  exec "$bin/disclaim_launch" "$bin/notes_desk_check"
) </dev/null &
driver=$!
while :; do
  status=0
  wait "$driver" || status=$?
  if ! kill -0 "$driver" 2>/dev/null; then
    if ((status == 0)); then finished=1; fi
    exit "$status"
  fi
done
