#!/usr/bin/env bash
# Sourced by the gates. Extra arguments are passed to the library test runner.
run_test_support_checks() {
  local log="$1"
  shift
  cargo clippy --locked -p cerebellum --all-targets --features test-support -- -D warnings &&
    run_teed "$log" "$repo_root/scripts/lib/gate-cargo-test.sh" \
      --locked -p cerebellum --features test-support --lib "$@"
}
