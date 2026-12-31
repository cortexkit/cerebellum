#!/usr/bin/env bash
# Records what today's service and today's extension say to each other for one
# use of every action. README.md says when to do that and what to do with it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
output="${1:?usage: record.sh <recording to write>}"
shared="$(mktemp -d "${TMPDIR:-/tmp}/contract-recording.XXXXXX")"
trap 'touch "$shared/done"; wait; rm -rf "$shared"' EXIT
# Build first, so that a compile error stops here.
cargo test --locked -p cerebellum --test browsers --no-run
node extension/tests/contracts/record.mjs "$shared" "$output" &
recorder=$!
case=person::recorded_contracts::record_todays_contract
CEREBELLUM_RECORD_CONTRACT="$shared" cargo test --locked -p cerebellum --test browsers "$case" -- \
  --ignored --exact --color never | tee "$shared/test.log"
grep -Fxq "test $case ... ok" "$shared/test.log"
wait "$recorder"
