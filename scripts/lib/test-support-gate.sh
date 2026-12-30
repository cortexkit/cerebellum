#!/usr/bin/env bash
# Sourced by the gates. Extra arguments are passed to the test runners.
#
# The normal --lib run already covers everything that is not feature-gated,
# so this phase runs the privacy integration tests of Mail and Photoshop, the
# Photoshop library tests with that ability's review key, and the library tests
# that exist only under the test-support feature. The library set is derived:
# scripts/lib/test-support-filters.py lists the lib tests of cerebellum and
# cerebellum-permissions with and without the feature and prints the difference:
# the package, its name for the feature, and one exact test path per line. That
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
  local info="$2/libcortexkit_windows_program_info.rlib"
  rustc --edition=2021 --crate-type=rlib --crate-name=cortexkit_windows_program_info \
    "$root/scripts/lib/windows-program-info-stand-in.rs" -o "$info" || return $?
  # Cargo sets the version for a build script; plain rustc doesn't.
  CARGO_PKG_VERSION=0.0.0 rustc --edition=2021 --test "$root/crates/cerebellum/build.rs" \
    --extern "cortexkit_windows_program_info=$info" -o "$binary" || return $?
  "$binary"
}

# The permission rules as a program has them: cerebellum-permissions built alone, as
# an ordinary dependency of its integration tests, so without `cfg(test)` and without
# the fixtures that cerebellum's tests ask for.
run_permission_rules_as_a_dependency() {
  local log="$1" output status=0
  shift
  output="$(dirname "$log")/permission-rules-as-a-dependency.log"
  "$root/scripts/lib/gate-cargo-test.sh" --locked -p cerebellum-permissions --test it -- \
    plain_dependency:: "$@" 2>&1 | tee "$output"
  status="${PIPESTATUS[0]}"
  cat "$output" >>"$log"
  [ "$status" -eq 0 ] || return "$status"
  # A filter that matches nothing passes too.
  if ! grep -q '^test plain_dependency::.* \.\.\. .*ok' "$output"; then
    echo "test-support gate: no test of the permission rules as a dependency ran" >&2
    return 1
  fi
  # The same source is refused without the fixtures, for this one missing method, and
  # accepted with them. So the build above had the rules of this platform.
  local control=(cargo rustc --color never --locked -p cerebellum-permissions --test it)
  if "${control[@]}" -- --cfg process_approval_control >"$output" 2>&1; then
    echo "test-support gate: the permission rules bind approvals to one process on this platform" >&2
    return 1
  fi
  if [ "$(grep -c '^error\[' "$output" || true)" -ne 1 ] ||
     ! grep -q '^error\[E0599\]: no method named `process_approval` found' "$output"; then
    cat "$output"
    echo "test-support gate: the control failed for another reason than the missing method" >&2
    return 1
  fi
  if ! "${control[@]}" --features test-support -- --cfg process_approval_control >"$output" 2>&1; then
    cat "$output"
    echo "test-support gate: the control doesn't compile with the fixtures" >&2
    return 1
  fi
}

# The tests of one library that exist only with its feature, in batches.
run_gated_library_tests() {
  local package="$1" feature="$2" log="$3" list_file="$4"
  shift 4
  local names=() listed_package listed_feature name
  while read -r listed_package listed_feature name; do
    if [ "$listed_package $listed_feature" = "$package $feature" ] && [ -n "$name" ]; then
      names+=("$name")
    fi
  done <"$list_file"
  local total="${#names[@]}" batch="$TEST_SUPPORT_BATCH" start=0 status
  echo "test-support gate: $total tests of $package exist only with $feature"
  while [ "$start" -lt "$total" ]; do
    local chunk=("${names[@]:$start:$batch}")
    "$root/scripts/lib/gate-cargo-test.sh" \
      --locked -p "$package" --features "$feature" --lib -- "${chunk[@]}" --exact "$@" 2>&1 | tee -a "$log"
    status="${PIPESTATUS[0]}"
    if [ "$status" -ne 0 ]; then
      return "$status"
    fi
    start=$((start + batch))
  done
  gated_tests=$((gated_tests + total))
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
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci \
    CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION=mail-address-ci run_teed "$log" \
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
  run_permission_rules_as_a_dependency "$log" "$@" || return $?
  local list_file
  list_file="$(mktemp "${TMPDIR:-/tmp}/test-support-filters.XXXXXX")" || return 1
  if ! python3 "$root/scripts/lib/test-support-filters.py" >"$list_file"; then
    rm -f "$list_file"
    return 1
  fi
  local listed gated_tests=0 status=0
  listed="$(grep -c . "$list_file" || true)"
  if [ "$listed" -eq 0 ]; then
    rm -f "$list_file"
    echo "test-support gate: the derived test list is empty; refusing to pass nothing" >&2
    return 1
  fi
  {
    cargo clippy --locked -p cerebellum --all-targets --features test-support -- -D warnings &&
      cargo clippy --locked -p cerebellum-permissions --all-targets --features module-test-support -- -D warnings &&
      run_gated_library_tests cerebellum test-support "$log" "$list_file" "$@" &&
      run_gated_library_tests cerebellum-permissions module-test-support "$log" "$list_file" "$@"
  } || status=$?
  rm -f "$list_file"
  [ "$status" -eq 0 ] || return "$status"
  if [ "$gated_tests" -ne "$listed" ]; then
    echo "test-support gate: ran $gated_tests of the $listed derived tests; a listed library has no run" >&2
    return 1
  fi
}
