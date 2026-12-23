#!/usr/bin/env bash
# Sourced by the gates. Extra arguments are passed to the test runners.
#
# The normal --lib run already covers everything that is not feature-gated,
# so this phase runs the privacy integration tests of Mail and Photoshop, the
# Photoshop library tests with that ability's review key, and the library tests
# that exist only under the test-support feature. The library set is derived:
# scripts/lib/test-support-filters.py lists the lib tests with and without
# the feature and prints the difference, one exact test path per line. That
# covers a gated test in an already-gated module (for example a new test in
# ability_runtime::tests outside own_browser, or inside terminal_arbiter) as
# well as a new gated file, because the comparison is on test names rather
# than on a list of files or module paths. An empty difference fails closed.
# Clippy still runs with the feature on --all-targets, unchanged.

# How many exact test names go into one cargo invocation. The difference is
# currently about fifty names; batching keeps the phase correct if it grows
# past a comfortable command line.
TEST_SUPPORT_BATCH=200

run_cerebellum_build_script_tests() {
  local root="$1" binary="$2/cerebellum-build-script-tests"
  rustc --edition=2021 --test "$root/crates/cerebellum/build.rs" -o "$binary" || return $?
  "$binary"
}

run_test_support_checks() {
  local log="$1"
  shift
  # The caller passes its test-binary options as "--" followed by options
  # (or nothing). Strip one leading "--": the cargo invocation below adds
  # its own separator before the derived names and --exact.
  if [ "${1:-}" = "--" ]; then
    shift
  fi
  local root="${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
  # Cargo does not run tests in build.rs. Keep the executable alongside the
  # phase log under the gate's target directory so the gate cleans up both.
  run_cerebellum_build_script_tests "$root" "$(dirname "$log")" || return $?
  # The capture subscriber is process-wide. Each scan runs in its own binary
  # and uses the review keys reserved for tests, not the operator's keys.
  # photoshop_privacy also checks that Mail and Photoshop each need only their
  # own key, so it runs in all four builds: with Mail's key, with Photoshop's,
  # with both and with none.
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci run_teed "$log" \
    "$root/scripts/lib/gate-cargo-test.sh" \
    --locked -p cerebellum --features test-support --test mail_privacy --test photoshop_privacy \
    -- "$@" || return $?
  # The ability commands for Mail and Photoshop have separate review keys. Run
  # the Photoshop tests with only its own key, to show that they need nothing
  # of Mail's and that Mail stays hidden.
  CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=photoshop-export-ci run_teed "$log" \
    "$root/scripts/lib/gate-cargo-test.sh" \
    --locked -p cerebellum --features test-support --lib --test photoshop_privacy \
    -- photoshop "$@" || return $?
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci \
    CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=photoshop-export-ci run_teed "$log" \
    "$root/scripts/lib/gate-cargo-test.sh" \
    --locked -p cerebellum --features test-support --test photoshop_privacy -- "$@" || return $?
  run_teed "$log" "$root/scripts/lib/gate-cargo-test.sh" \
    --locked -p cerebellum --features test-support --test photoshop_privacy -- "$@" || return $?
  # With the Mail fixtures enabled the standalone signing test must still build
  # without importing the library's private Mail modules into its own crate.
  if [ "$(uname -s)" = Darwin ]; then
    CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci cargo clippy --locked \
      -p cerebellum --features test-support --test ability_helper_signing -- -D warnings || return 1
  fi
  local list_file
  list_file="$(mktemp "${TMPDIR:-/tmp}/test-support-filters.XXXXXX")" || return 1
  if ! python3 "$root/scripts/lib/test-support-filters.py" >"$list_file"; then
    rm -f "$list_file"
    return 1
  fi
  local names=()
  while IFS= read -r line; do
    if [ -n "$line" ]; then
      names+=("$line")
    fi
  done <"$list_file"
  rm -f "$list_file"
  if [ "${#names[@]}" -eq 0 ]; then
    echo "test-support gate: the derived test list is empty; refusing to pass nothing" >&2
    return 1
  fi
  cargo clippy --locked -p cerebellum --all-targets --features test-support -- -D warnings || return 1
  local total="${#names[@]}" batch="$TEST_SUPPORT_BATCH" start=0 status
  while [ "$start" -lt "$total" ]; do
    local chunk=("${names[@]:$start:$batch}")
    "$root/scripts/lib/gate-cargo-test.sh" \
      --locked -p cerebellum --features test-support --lib -- "${chunk[@]}" --exact "$@" 2>&1 | tee -a "$log"
    status="${PIPESTATUS[0]}"
    if [ "$status" -ne 0 ]; then
      return "$status"
    fi
    start=$((start + batch))
  done
}
