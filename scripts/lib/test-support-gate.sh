#!/usr/bin/env bash
# Sourced by the gates. Extra arguments are passed to the library test runner.
#
# The normal --lib run already covers everything that is not feature-gated,
# so this phase runs only the tests that exist under the test-support feature.
# Clippy still runs with the feature on --all-targets, unchanged.
#
# TEST_SUPPORT_FILTERS holds the cargo test substrings for the gated test
# modules. They run as filters in one invocation, so their union is the phase.
# TEST_SUPPORT_GATED_FILES holds every file in crates/cerebellum/src that
# contains a cfg(... feature = "test-support" ...) gate, including the
# production helpers that only exist to serve those tests (terminal_arbiter,
# grant_enforcement, planes, management, ...). Their coverage comes from the
# filtered tests. check_test_support_coverage refuses a gated file that is not
# listed here, so a new gated test module can never be skipped silently: the
# failure names the file to add here and the module path to add to filters.

TEST_SUPPORT_FILTERS=(
  "ability::tests::use_tool::packaged"
  "ability_runtime::bridge::tests"
  "ability_runtime::reply::packaged::tests"
  "ability_runtime::request::tests"
  "ability_runtime::tests::own_browser"
  "ability_use::tests::packaged"
  "computer_capability::ability_reach::tests"
)

TEST_SUPPORT_GATED_FILES=(
  "crates/cerebellum/src/ability/tests/use_tool/packaged.rs"
  "crates/cerebellum/src/ability_runtime/inner.rs"
  "crates/cerebellum/src/ability_runtime/mod.rs"
  "crates/cerebellum/src/ability_runtime/reply.rs"
  "crates/cerebellum/src/ability_runtime/tests.rs"
  "crates/cerebellum/src/ability_use.rs"
  "crates/cerebellum/src/ability_use/tests.rs"
  "crates/cerebellum/src/computer_capability/ability_reach.rs"
  "crates/cerebellum/src/grant_enforcement.rs"
  "crates/cerebellum/src/management.rs"
  "crates/cerebellum/src/management_dispatch/ability_access.rs"
  "crates/cerebellum/src/planes.rs"
  "crates/cerebellum/src/terminal_arbiter.rs"
)

check_test_support_coverage() {
  local root="${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
  local src_dir="$root/crates/cerebellum/src"
  local file allowed missing=()
  while IFS= read -r file; do
    allowed=0
    for gated in "${TEST_SUPPORT_GATED_FILES[@]}"; do
      if [ "$file" = "$root/$gated" ]; then
        allowed=1
        break
      fi
    done
    if [ "$allowed" -eq 0 ]; then
      missing+=("$file")
    fi
  done < <(grep -rl 'feature *= *"test-support"' "$src_dir" --include='*.rs' | sort)
  if [ "${#missing[@]}" -gt 0 ]; then
    echo "test-support gate: untracked feature-gated file(s) found:" >&2
    for file in "${missing[@]}"; do
      echo "  ${file#$root/}" >&2
    done
    echo "Add each file to TEST_SUPPORT_GATED_FILES in scripts/lib/test-support-gate.sh" >&2
    echo "and add its test module path to TEST_SUPPORT_FILTERS there." >&2
    return 1
  fi
}

run_test_support_checks() {
  local log="$1"
  shift
  check_test_support_coverage || return 1
  cargo clippy --locked -p cerebellum --all-targets --features test-support -- -D warnings &&
    run_teed "$log" "$repo_root/scripts/lib/gate-cargo-test.sh" \
      --locked -p cerebellum --features test-support --lib "${TEST_SUPPORT_FILTERS[@]}" "$@"
}
