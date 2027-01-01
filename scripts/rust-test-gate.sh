#!/usr/bin/env bash
# ck-cerebellum Rust test gate.
#
# This script is the definition of "verified" for this repository: CI runs it
# verbatim rather than restating its phases, so the desk and the runner cannot
# drift apart. Anything that belongs in the verification contract belongs here
# rather than in the workflow.
#
# Run from the repo root after any code change. The first phase is
# `cargo fmt -p <each member> -- --check`, so an unformatted commit fails the gate.
# Serialize cargo invocations (never parallel cargo): other workers share this
# machine and concurrent workspace builds have saturated it.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# Only the separately reported desk commands may opt into live operations.
# Never inherit that choice into the ordinary workspace or conformance tests.
unset CEREBELLUM_DESK_TESTS
source "$repo_root/scripts/lib/desk-test-report.sh"
source "$repo_root/scripts/lib/test-support-gate.sh"

# Snapshot the tree before anything builds, so the final phase can attribute a
# change to the build rather than to uncommitted work the author already had.
tree_before_build="$(git status --porcelain)"

# Only one gate at a time on this checkout, enforced rather than requested.
#
# The header above used to ASK for serialized cargo invocations. A neighbouring
# project learned what a request is worth: three of its gates ran concurrently
# on one checkout and the losers blocked forever inside store opens, leaving
# test binaries alive for eight and a half hours and holding this machine at
# load 12-21 for a working day. Its per-test bound did not help, because the
# bound sat on one runner's lanes and the wedged children ran under the other.
#
# A kernel-held advisory lock serializes gates without trusting a pid that may
# have been reused. A live holder is refused rather than waited on silently.
# The lock lives in the target directory the gate builds into, because that
# target directory and its test leases are what two runs would fight over: a
# worktree, or a CARGO_TARGET_DIR of its own, may hold its own gate. It is not
# kept under the git directory, because a remote build runner mounts git
# metadata read-only (a remote job never writes the repository's .git) and the
# gate could not take its lock there; the target directory is writable on every
# host that can build.
gate_target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
mkdir -p "$gate_target_dir"
GATE_LOCK="$gate_target_dir/rust-test-gate.lock"

source "$repo_root/scripts/lib/gate-lock.sh"

parallel_phase_dir=
parallel_phase_labels=()
parallel_phase_pids=()
parallel_phase_logs=()

release_gate_lock() {
  if [ -n "${parallel_phase_dir:-}" ]; then rm -rf "$parallel_phase_dir"; fi
}

acquire_gate_lock "$GATE_LOCK"
source "$repo_root/scripts/lib/fail-closed-exit.sh"
trap 'fail_closed_exit release_gate_lock' EXIT
trap release_gate_lock INT TERM HUP QUIT
parallel_phase_dir="$gate_target_dir/rust-test-gate-phases.$$"
mkdir "$parallel_phase_dir"

# An upper bound on a single phase, so a test that waits on something which
# never arrives fails loudly instead of holding the machine until someone
# notices. Generous on purpose: the workspace suite has legitimately taken 39
# minutes on a saturated machine, and a bound that fires on a slow run teaches
# people to raise it rather than to read it.
GATE_PHASE_TIMEOUT_S="${GATE_PHASE_TIMEOUT_S:-3600}"

# Job control, so each phase becomes its own process group and the whole tree
# can be signalled. Killing only the direct child would leave cargo's test
# binaries running -- which is precisely the state this bound exists to end.
set -m

run_phase() {
  local label="$1"
  shift
  local started=$SECONDS
  echo "==> $label"

  "$@" &
  local phase_pid=$!
  local waited=0
  while kill -0 "$phase_pid" 2>/dev/null; do
    if [ "$waited" -ge "$GATE_PHASE_TIMEOUT_S" ]; then
      echo "" >&2
      echo "PHASE EXCEEDED ITS BOUND: $label" >&2
      echo "Ran for ${waited}s without finishing. A phase that does not end is" >&2
      echo "usually a test waiting on something that will never arrive, and it" >&2
      echo "holds this machine until someone notices by hand." >&2
      kill -TERM "-$phase_pid" 2>/dev/null || kill -TERM "$phase_pid" 2>/dev/null || true
      sleep 5
      kill -KILL "-$phase_pid" 2>/dev/null || kill -KILL "$phase_pid" 2>/dev/null || true
      echo "GATE FAILED: $label did not finish within ${GATE_PHASE_TIMEOUT_S}s" >&2
      exit 1
    fi
    sleep 5
    waited=$((waited + 5))
  done
  # `wait` on a finished job reports its exit status, which `set -e` cannot see
  # for a background child. Without this a failing phase would be reported ok.
  if ! wait "$phase_pid"; then
    echo "GATE FAILED: $label" >&2
    exit 1
  fi
  echo "    ok ($((SECONDS - started))s)"
}

# These checks have separate scratch paths. None builds into the shared Cargo
# target directory, so they can run at the same time.
start_parallel_phase() {
  local label="$1"
  shift
  local index="${#parallel_phase_pids[@]}"
  local log="$parallel_phase_dir/$index.log"
  parallel_phase_logs+=("$log")
  parallel_phase_labels+=("$label")
  echo "==> starting independent phase: $label"
  (
    set +m
    phase_started=$SECONDS
    echo "==> $label"
    if "$@"; then
      echo "    ok ($((SECONDS - phase_started))s)"
    else
      status=$?
      echo "GATE FAILED: $label" >&2
      exit "$status"
    fi
  ) >"$log" 2>&1 &
  parallel_phase_pids+=("$!")
}

wait_parallel_phases() {
  local failed=0 index waited timed_out
  for index in "${!parallel_phase_pids[@]}"; do
    waited=0
    timed_out=0
    while kill -0 "${parallel_phase_pids[$index]}" 2>/dev/null; do
      if [ "$waited" -ge "$GATE_PHASE_TIMEOUT_S" ]; then
        timed_out=1
        kill -TERM "-${parallel_phase_pids[$index]}" 2>/dev/null || \
          kill -TERM "${parallel_phase_pids[$index]}" 2>/dev/null || true
        sleep 5
        kill -KILL "-${parallel_phase_pids[$index]}" 2>/dev/null || \
          kill -KILL "${parallel_phase_pids[$index]}" 2>/dev/null || true
        break
      fi
      sleep 5
      waited=$((waited + 5))
    done
    if [ "$timed_out" -eq 1 ]; then
      wait "${parallel_phase_pids[$index]}" 2>/dev/null || true
      echo "PHASE EXCEEDED ITS BOUND: ${parallel_phase_labels[$index]}" >>"${parallel_phase_logs[$index]}"
      echo "GATE FAILED: ${parallel_phase_labels[$index]} did not finish within ${GATE_PHASE_TIMEOUT_S}s" >>"${parallel_phase_logs[$index]}"
      failed=1
    elif wait "${parallel_phase_pids[$index]}"; then
      :
    else
      failed=1
    fi
    cat "${parallel_phase_logs[$index]}"
  done
  parallel_phase_pids=()
  parallel_phase_logs=()
  parallel_phase_labels=()
  if [ "$failed" -ne 0 ]; then
    echo "GATE FAILED: one or more independent source/script phases" >&2
    exit 1
  fi
}

check_path_dependencies() {
  scripts/check-repo-path-deps.sh --self-test && scripts/check-repo-path-deps.sh
}

# Phase 0c: no test may build a plane that journals to the operator's disk.
#
# The journal path derives from HOME, which is process-global, so a test cannot
# be isolated by pointing it somewhere else without affecting every test running
# beside it. Isolation is therefore opt-in at construction -- and an opt-in that
# a test can forget is one that will be forgotten.
#
# This is not hypothetical. Wiring the journal with a durable DEFAULT sent the
# wire tests at real audit data: a gate run left three genuine records in a
# directory enrolled for fleet backup, and every test passed. Nothing in the
# suite could notice, because the suite does not look outside the repository.
#
# Test code is found structurally by scripts/lib/durable-journal-scan.py:
# every file under crates/*/tests/, and under crates/*/src/ every item behind
# a test-enabling attribute (`#[cfg(test)]` modules, including out-of-line
# ones, `#[test]` and `#[tokio::test]` functions) plus functions named for
# tests. Source is tokenized, so comments and strings never match and line
# breaks cannot hide a call. What it looks for: the durable plane
# constructors, naming `JournalPersistence::Durable` outright, and the openers
# that always take the operator's own files -- the computer audit, the launch
# journal (whose startup recovery can kill a live browser and move profile
# custody) and the profile registry of real browser profiles -- and the format
# floor chosen from the process's data home, which is the operator's floor
# file for any store under it.
#
# Its planted-offender proofs run first: a scan that reports nothing looks the
# same whether the tree is clean or the scan is blind. The scan prints how many
# files it read and refuses when that is none, for the same reason.
#
# An allowlist, if one is ever needed, lives in the scanner and carries its
# reason per entry, so an entry that stops being justified reads as wrong
# rather than as precedent.
check_tests_do_not_journal_durably() {
  scripts/lib/durable-journal-scan.test.sh >/dev/null || {
    echo "    the scanner's planted-offender proofs failed, so its verdict means nothing:" >&2
    scripts/lib/durable-journal-scan.test.sh 2>&1 | grep -v '^ok ' | sed 's/^/      /' >&2
    return 1
  }
  local status=0
  python3 scripts/lib/durable-journal-scan.py . || status=$?
  if [ "$status" -eq 1 ]; then
    echo "    the test code above builds something that journals to the operator's disk." >&2
    echo "    use Planes::with_browser_config_journaling(.., JournalPersistence::Isolated)" >&2
    echo "    (or an in-memory journal where a test opens one directly)" >&2
    echo "    or allow the file in durable-journal-scan.py with the reason it must be durable." >&2
  fi
  return "$status"
}

# A preflight is a reading, not a request. A test that calls one of the
# requesting APIs can put a system dialog on the desk running the gate, so the
# source guard uses the same Rust-aware test-code regions as the journal scan
# and proves it sees planted requests before scanning this workspace.
check_tests_do_not_request_macOS_permissions() {
  scripts/lib/mac-permission-request-scan.test.sh >/dev/null || {
    echo "    the permission scanner's planted-request proofs failed:" >&2
    scripts/lib/mac-permission-request-scan.test.sh 2>&1 | grep -v '^ok ' | sed 's/^/      /' >&2
    return 1
  }
  python3 scripts/lib/mac-permission-request-scan.py .
}

# A real daemon execs a test module through the privacy trampoline, so both the
# smoke launch and the configured module path must be ckdev links. Check each
# spawn or configured program independently so a helper on a neighboring line
# cannot hide a direct production-named execution.
check_test_binaries_use_ckdev_names() {
  scripts/lib/ckdev-naming-scan.test.sh >/dev/null || {
    echo "    the ckdev naming scan's planted controls failed:" >&2
    scripts/lib/ckdev-naming-scan.test.sh 2>&1 | grep -v '^ok ' | sed 's/^/      /' >&2
    return 1
  }
  python3 scripts/lib/ckdev-naming-scan.py .
}

# These preflight checks use independent inputs and scratch paths. The path
# dependency proof invokes Cargo only in those scratch repositories; no workspace
# targets are built here. Keep workspace format, lint, and test builds serialized.
not_verified=
start_parallel_phase "extension tests (nonzero test count required)" node extension/test-gate.mjs
start_parallel_phase "repository-contained path dependencies" check_path_dependencies
start_parallel_phase "source file size limit" \
  bash -c 'scripts/file-size-check.test.sh && scripts/file-size-check.sh'
start_parallel_phase "extension changes raise its revision" \
  bash -c 'scripts/extension-revision-check.test.sh && scripts/extension-revision-check.sh'
start_parallel_phase "no test journals to the operator's disk" check_tests_do_not_journal_durably
start_parallel_phase "no test requests macOS permissions" check_tests_do_not_request_macOS_permissions
start_parallel_phase "only allowlisted .cortexkit paths are tracked" \
  bash -c 'scripts/check-cortexkit-layout.test.sh >/dev/null && scripts/check-cortexkit-layout.sh'
start_parallel_phase "test and script ck-* executions use ckdev names" check_test_binaries_use_ckdev_names
start_parallel_phase "test-named functions require test switches" \
  bash -c 'python3 scripts/lib/test-helper-cfg-scan.test.py && python3 scripts/lib/test-helper-cfg-scan.py .'
start_parallel_phase "only call-scope owners install call slots" \
  bash -c 'python3 scripts/lib/call-scope-scan.test.py && python3 scripts/lib/call-scope-scan.py .'
start_parallel_phase "ability service does not depend on the dispatcher" \
  bash -c 'python3 scripts/lib/ability-boundary-scan.test.py && python3 scripts/lib/ability-boundary-scan.py .'
start_parallel_phase "scripts/module-wiring-gate.sh" ./scripts/module-wiring-gate.sh
start_parallel_phase "scripts/watch-ci.test.sh" scripts/watch-ci.test.sh
start_parallel_phase "scripts/install-extension.test.sh" scripts/install-extension.test.sh
start_parallel_phase "ability reader rehearsal checks" bash scripts/desk-build-abilities.sh --self-test
start_parallel_phase "Linux release glibc floor" bash scripts/release/check-glibc.test.sh
start_parallel_phase "Windows release CRT imports" python3 scripts/release/check-windows-crt.test.py
start_parallel_phase "release manifest format ceilings" bash scripts/release/verify-assets.test.sh
start_parallel_phase "peer signing tool choice" bash scripts/release/peer-signing.test.sh
start_parallel_phase "release key list fetch" bash scripts/release/fetch-key-list.test.sh
start_parallel_phase "release programs unchanged before signing" bash scripts/release/program-hashes.test.sh
start_parallel_phase "macOS apps in release ZIPs" bash scripts/release/check-macos-app.test.sh
start_parallel_phase "notarizing again when Apple cannot be reached" bash scripts/release/macos-sign-notarize.test.sh
start_parallel_phase "programs in macOS apps are the built ones" bash scripts/release/compare-app-program.test.sh
start_parallel_phase "release workflow steps pinned to full commits" \
  bash -c 'python3 scripts/release/check-workflow-pins.test.py && python3 scripts/release/check-workflow-pins.py'
start_parallel_phase "Windows test list names existing tests" \
  bash -c 'python3 scripts/lib/windows-cases-scan.test.py && python3 scripts/lib/windows-cases-scan.py .'
start_parallel_phase "false tests stop scripts under macOS's bash 3.2 too" \
  bash -c 'python3 scripts/lib/bare-test-scan.test.py && python3 scripts/lib/bare-test-scan.py .'
start_parallel_phase "nounset scripts fail closed on EXIT" \
  bash -c 'bash scripts/lib/fail-closed-exit.test.sh && python3 scripts/lib/fail-closed-exit-scan.py .'
wait_parallel_phases

# This check needs the actual reader ceilings. Report the build as its own
# phase so a cold compilation cannot look like a stalled source scan.
if [ -n "${FORMAT_VERSIONS_BIN:-}" ]; then
  format_phase="check format floors with the supplied format_versions binary"
else
  format_phase="build the format_versions example and check format floors"
fi
run_phase "$format_phase" scripts/lib/format-floor-gate.test.sh

# Mach-O linking and ad-hoc signing require macOS. Keep this phase separate
# from the parallel scans because it also reads the workspace's Cargo tree.
if [ "$(uname -s)" = Darwin ]; then
  run_phase "macOS release helper image checks" bash scripts/release/check-helper-image.test.sh
fi

# This mode includes the format-floor check above, but not the full workspace
# checks below.
if [ "${RUST_TEST_GATE_SCANS_ONLY:-0}" = 1 ]; then
  echo "SCANS PASSED: source, script and format-floor checks passed; workspace checks not run"
  finished=1
  exit 0
fi

# Phase 1: format workspace members. Keep the scope explicit so only this
# repository's source is checked, and refuse an empty member list.
check_members_formatted() {
  local members
  members="$(cargo metadata --locked --format-version 1 --no-deps \
    | python3 -c 'import json,sys; print(" ".join("-p " + p["name"] for p in json.load(sys.stdin)["packages"]))')"
  if [ -z "$members" ]; then
    echo "    cargo metadata listed no workspace members; refusing to check nothing" >&2
    return 1
  fi
  # shellcheck disable=SC2086
  cargo fmt $members -- --check
}
run_phase "workspace members are formatted" \
  check_members_formatted

# Phase 3: clippy with warnings as errors, across all targets.
run_phase "cargo clippy --locked --workspace --all-targets --quiet -- -D warnings" \
  cargo clippy --locked --workspace --all-targets --quiet -- -D warnings

# The same lint against the platform CI actually runs on. A macOS-only gate
# cannot see code that stops compiling when the macOS seam disappears, and this
# repository has now been red on Linux twice while every local run was green --
# both times found by someone else reading our CI rather than by us.
#
# Skipped rather than failed when the target is absent, because a developer
# without it installed should not be blocked; CI has it, and CI is where the
# verdict binds.
#
# Two dependencies in our tree compile C -- ring and libsqlite3-sys, both via
# subc-core -- so this needs a C compiler that emits Linux objects, not just the
# Rust target. zig ships one, and using it means no separate toolchain to
# install or keep in step. An operator who already has a real cross-gcc
# configured keeps it: these are only set when unset.
# Directory probe, not exit status -- see the Windows loop below for why.
#
# A MISSING CROSS COMPILER IS NAMED HERE, NOT DISCOVERED INSIDE A BUILD SCRIPT.
# Without one, cargo runs anyway and libsqlite3-sys's build script dies looking
# for `x86_64-linux-gnu-gcc`, twenty lines into its own environment dump: a red
# gate whose subject is a third-party crate when the actual fault is this
# host's toolchain. So the absence gets the same treatment as an absent target
# (skipped, named, with the remedy), because CI builds Linux natively and is
# where this verdict binds either way.
# Every phase this host could not run, collected for the verdict line. A skip
# printed only mid-log is invisible to anyone who reads the last line, which is
# the line this script tells them to read.

# On macOS, CI's native Linux job supplies the Linux lint result. On Linux, the
# host clippy phase above already checks Linux, so a second cross-build is
# unnecessary unless an operator explicitly requests it.
host_os="$(uname -s)"
if [ "${CEREBELLUM_GATE_LINUX_LINT:-}" != 1 ] && [ "$host_os" = Linux ]; then
  # The host clippy phase above already linted Linux natively; nothing is
  # left unverified, so the verdict names nothing.
  printf '==> SKIPPED: linux cross lint (the host clippy phase is the Linux lint here)\n'
elif [ "${CEREBELLUM_GATE_LINUX_LINT:-}" != 1 ] && [ "$host_os" = Darwin ]; then
  printf '==> SKIPPED: linux lint (delegated to CI)\n'
  not_verified="$not_verified; linux lint (delegated to CI)"
else
  linux_cc_ready=
  if [ -n "${CC_x86_64_unknown_linux_gnu:-}" ]; then
    linux_cc_ready=1
  elif command -v zig >/dev/null 2>&1; then
    CC_x86_64_unknown_linux_gnu="$repo_root/scripts/zig-cross-cc.sh"
    AR_x86_64_unknown_linux_gnu="$repo_root/scripts/zig-cross-ar.sh"
    export CC_x86_64_unknown_linux_gnu AR_x86_64_unknown_linux_gnu
    linux_cc_ready=1
  fi
  if [ ! -d "$(rustc --print target-libdir --target x86_64-unknown-linux-gnu 2>/dev/null)" ]; then
    printf '==> SKIPPED: the linux target is not installed, so cross-platform lint did not run\n'
    printf '    install it with: rustup target add x86_64-unknown-linux-gnu\n'
    not_verified="$not_verified; linux lint (target not installed)"
  elif [ -z "$linux_cc_ready" ]; then
    printf '==> SKIPPED: no C compiler for x86_64-unknown-linux-gnu, so cross-platform lint did not run\n'
    printf '    ring and libsqlite3-sys compile C; install zig, or set CC_x86_64_unknown_linux_gnu\n'
    not_verified="$not_verified; linux lint (no C cross-compiler)"
  else
    run_phase "cargo clippy --locked --workspace --all-targets --target x86_64-unknown-linux-gnu -- -D warnings" \
      cargo clippy --locked --workspace --all-targets --target x86_64-unknown-linux-gnu --quiet -- -D warnings
  fi
fi

# Windows: LIBRARY targets only, deliberately.
#
# The workspace gained Windows support before the Windows plane exists, so
# nothing here exercises it -- this phase exists to stop it rotting. Portability
# claimed and unenforced survives about as long as the next unix-only import.
#
# Not --all-targets: a dev-dependency compiles C and needs a Windows toolchain
# this host does not have, so the test targets cannot be cross-checked from
# macOS at all. Asking for them would make this phase fail for a reason that has
# nothing to do with our code, and a phase that always fails teaches you to
# ignore it. The VM covers what this cannot.
# Both Windows architectures, and aarch64 is not the exotic one. Every Windows
# machine reachable from an Apple Silicon host is ARM64, so that is the target
# any measurement will actually run on -- checking only x86_64 verified the
# hypothetical build and left the real one unchecked, which is how I came to
# build the wrong architecture for a VM I was about to test against.
# The probe is the DIRECTORY, not the command's exit status. `rustc --print
# target-libdir` computes a path from the triple and exits 0 for any triple
# rustc recognises, installed or not -- so testing its exit status made the
# skip branch unreachable, and on a host without the Windows targets (CI) the
# phase ran and failed the whole gate, 25 runs in a row, for a toolchain
# reason that says nothing about the code. Reported by iceteaSA in #18.
# A runner can execute both Windows targets, so keep the local lanes as the
# default but allow both to be delegated together when requested.
if [ "${CEREBELLUM_GATE_WINDOWS_LINT:-}" = remote ]; then
  for windows_target in x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm; do
    printf '==> SKIPPED: run remotely instead: cargo clippy --locked --workspace --target %s -- -D warnings\n' "$windows_target"
  done
  not_verified="$not_verified; windows lint x86_64+aarch64 (run remotely)"
else
  for windows_target in x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm; do
    if [ -d "$(rustc --print target-libdir --target "$windows_target" 2>/dev/null)" ]; then
      run_phase "cargo clippy --locked --workspace --target $windows_target -- -D warnings" \
        cargo clippy --locked --workspace --target "$windows_target" --quiet -- -D warnings
    else
      printf 'NOT VERIFIED: %s not installed\n' "$windows_target"
      not_verified="$not_verified; $windows_target build (target not installed)"
      printf '    install it with: rustup target add %s\n' "$windows_target"
    fi
  done
fi

# Phase 4: compile + all tests (lib, bins, integration).
#
# The desk suites (harness-less tests that open AppKit windows on the main
# thread) are skipped here by name and run on their own below. A desk suite
# that cannot check what it promises, for example because the screen is
# locked, prints "test NAME ... SKIPPED...: reason" and exits 2, so a run
# without a display never reads as a pass. Only for those suites does the gate
# set CEREBELLUM_DESK_TEST_SKIP_OK=1, which turns that exit into 0. The same
# commands set CEREBELLUM_DESK_TESTS=1 to enable live operations explicitly.
# The gate reads the reason back from the output and names it before the
# verdict, so a skip never turns the gate red and is never silent either.
preview_hide_test=a_preview_is_a_click_through_panel_and_hiding_takes_it_off_the_screen
source_rect_test=a_source_rect_returns_the_region_rather_than_the_whole_window
workspace_log="$parallel_phase_dir/workspace-tests.log"
run_phase "cargo test --locked --workspace --quiet -- --skip $preview_hide_test --skip $source_rect_test" \
  run_teed "$workspace_log" "$repo_root/scripts/lib/gate-cargo-test.sh" \
  --locked --workspace --quiet -- --skip "$preview_hide_test" --skip "$source_rect_test"
desk_skips=()
while IFS= read -r skip_line; do
  desk_skips+=("workspace $skip_line")
  not_verified="$not_verified; workspace $skip_line"
done < <(desk_skip_lines < "$workspace_log")

for desk_target in preview_hide source_rect_pattern; do
  desk_log="$parallel_phase_dir/desk-$desk_target.log"
  run_phase "CEREBELLUM_DESK_TESTS=1 CEREBELLUM_DESK_TEST_SKIP_OK=1 cargo test --locked -p cerebellum-macos --test $desk_target" \
    run_teed "$desk_log" env CEREBELLUM_DESK_TESTS=1 CEREBELLUM_DESK_TEST_SKIP_OK=1 \
    "$repo_root/scripts/lib/gate-cargo-test.sh" --locked -p cerebellum-macos --test "$desk_target"
  if [ "$(uname -s)" != Darwin ]; then
    # Off macOS the target builds to an empty program that prints nothing.
    desk_reason="AppKit exists only on macOS, so no desk panel was shown"
  else
    desk_reason="$(desk_skip_reason < "$desk_log")"
  fi
  if [ -n "$desk_reason" ]; then
    desk_skips+=("$desk_target skipped ($desk_reason)")
    not_verified="$not_verified; $desk_target skipped ($desk_reason)"
  fi
done

# The workspace phase does not enable the test-support feature.
test_support_log="$parallel_phase_dir/test-support.log"
run_phase "cerebellum test-support: all-target Clippy and tests" \
  run_test_support_checks "$test_support_log"
while IFS= read -r skip_line; do
  not_verified="$not_verified; test-support tests $skip_line"
done < <(desk_skip_lines < "$test_support_log")

# Phase 5: the identity-resolution observer seam is feature-gated so production
# builds emit no observer code. A plain `cargo test` therefore skips the
# conformance test that exercises it, so run that feature explicitly — otherwise
# the seam could rot unnoticed.
run_phase "cargo test --locked -p cerebellum --features test-observer --test conformance -- --exact feature_gated_identity_observer_records_resolved_facts" \
  scripts/lib/observer-conformance-gate.sh feature_gated_identity_observer_records_resolved_facts

# The format-floor tests verify that staging rejects newer journal/browser data;
# the CI-watcher tests verify that failed GitHub reads and failed runs never look
# green. The train-lock and signed-binary checks remain after Cargo so an
# environment failure in those tools cannot prevent the workspace suite running.
run_phase "scripts/train-push-lock.test.sh" \
  scripts/train-push-lock.test.sh
# Its signing answers run on any host; its signature proofs need macOS.
run_phase "scripts/test-app-commands-signing.sh" \
  scripts/test-app-commands-signing.sh
if [ "$(uname -s)" = Darwin ]; then
  run_phase "scripts/check-placed-hardening.test.sh" \
    scripts/check-placed-hardening.test.sh
else
  printf '==> SKIPPED: the hardening check needs macOS codesign, so it did not run\n'
  not_verified="$not_verified; hardening check (macOS only)"
fi


# Phase 6: a generated file must be committed in the form its generator emits.
# An entry that is semantically right but textually different -- a hand-written
# Cargo.lock line with the wrong indent, say -- is rewritten by the next build,
# so the tree goes dirty again however often it is restored. Every test still
# passes, because the only observable is repository state rather than behaviour,
# and worker dispatch refuses to launch against a dirty parent checkout.
#
# This compares against a snapshot taken before the first build rather than
# requiring a clean tree, because the normal caller is an author or worker with
# uncommitted work in progress. Only a file the BUILD itself changed is a
# finding.
check_build_rewrote_nothing() {
  local after rewritten
  after="$(git status --porcelain)"
  rewritten="$(comm -13 <(printf '%s\n' "$tree_before_build" | sort) \
                        <(printf '%s\n' "$after" | sort))"
  if [ -n "$rewritten" ]; then
    echo "    building rewrote these tracked files:" >&2
    echo "$rewritten" >&2
    echo "    they are committed in a form their generator does not emit;" >&2
    echo "    regenerate and commit the result rather than editing by hand." >&2
    return 1
  fi
}

# Named for what is being checked, not for the healthy outcome: the runner
# prints "GATE FAILED: <label>", and a label stating the healthy outcome reads
# as its own negation on the failing path ("GATE FAILED: the build rewrote no
# generated file" was read as a pass twice).
run_phase "generated files untouched by the build" \
  check_build_rewrote_nothing

# A single line naming the outcome, so a caller reading a filtered view of this
# output can find it by looking for one fixed word rather than by anticipating
# every way a phase can fail.
#
# The exit status is the real contract and this changes nothing about it. It
# exists because the output is routinely read through a filter, and a filter
# that greps for the failures its author expected reports the ones they did not
# as success: `cargo fmt` announces a problem with a diff and no error word at
# all. A phase that fails never reaches this line, so its ABSENCE is as
# meaningful as its presence.
# "All phases green" is only true when every phase RAN. A skipped phase is not a
# green one, and the one-line verdict is where a reader decides whether they are
# done, so it names what this host did not check rather than rounding it away.
# The "GATE PASSED" prefix is unchanged: callers match on it.
if [ "${#desk_skips[@]}" -gt 0 ]; then
  for item in "${desk_skips[@]}"; do
    echo "NOT VERIFIED: $item"
  done
fi
if [ -z "$not_verified" ]; then
  echo "GATE PASSED: all phases green"
else
  echo "GATE PASSED: every phase that ran is green; NOT VERIFIED on this host: ${not_verified#; }"
fi

# WHAT THIS GATE DID NOT DO, printed on success because that is when it is
# forgotten. It runs TESTS on this host only, and lints the Linux target without
# executing anything there. So a test behind #[cfg(target_os = "linux")] is
# compiled here at best and never run, and its result is unknown to every green
# run of this script.
#
# That is not hypothetical: main stayed red on Linux CI for seven commits while
# this line printed each time. Two fixtures assumed /bin/sh was bash, which is
# true on Fedora and Arch and false on Debian and Ubuntu, and no local run could
# have seen either one.
echo "        (host tests + cross-lint only; Linux-gated tests run in CI, not here)"
finished=1
