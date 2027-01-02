#!/usr/bin/env bash
set -Eeuo pipefail
# Hosted Windows runners have failed this script with a bare exit status and no
# message, so report the line and status. Don't print the command: Bash can
# include expanded environment assignments in the command text.
trap 'printf "test-release-msys-env: line %s: exit %s\n" "$LINENO" "$?" >&2' ERR

# Do not pass an inherited progress path on to any subprocess.
unset preflight_progress_file
here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT

# Git Bash's MSYS runtime is x64 code, so on Windows on Arm it runs under
# emulation, and there it sometimes ends a Bash script early with status 0, no
# output and no EXIT trap (actions/runner-images#14052), or crashes with status
# 139, again without output (2 January 2027). On the hosted
# windows-11-arm runner that happened to about 1 in 150 runs of release-build.sh,
# and never on x64. The product refuses such a run: release_build reports the
# missing success marker. This smoke test repeats an invocation at most twice
# more, and only when the result is exactly that death: status 0 or 139 with no
# output at all, or status 1 with release_build's missing-marker refusal and nothing
# else. A working release script never produces either: an accepted run prints
# the reader status or the success marker, and a refusal prints its reason.
# There the child Bash can also end with status 4 before its first line. Only a
# preflight run can show that, because its script notes its first line in the
# progress file. Every other result counts at once.
silent_runtime_death() {
  [[ ( $1 == 0 || $1 == 139 ) && -z $2 ]] ||
    [[ $1 == 1 && -n ${RELEASE_UNFINISHED_ERROR:-} && $2 == "$RELEASE_UNFINISHED_ERROR" ]]
}

# Whether the preflight's child Bash failed without output before its first line.
never_began() {
  [[ $# == 2 && $1 == release_build && $2 == --preflight ]] &&
    [[ $attempt_status != 0 && -z $attempt_output && $preflight_progress_ready == yes ]] &&
    ! grep -q '^child entry$' "$scratch/preflight-progress"
}

# Run "$@", leaving its combined output in attempt_output and its status in
# attempt_status, and repeat it only on the death described above.
release_attempt() {
  local attempt
  for attempt in 1 2 3; do
    if [[ $# == 2 && $1 == release_build && $2 == --preflight ]]; then
      # Progress from an earlier arm or retry must not be attributed to this child.
      preflight_progress_ready=no
      if : 2>/dev/null > "$scratch/preflight-progress"; then
        preflight_progress_ready=yes
      fi
    fi
    attempt_status=0
    attempt_output=$("$@" 2>&1) || attempt_status=$?
    if (( attempt == 3 )) || ! {
      silent_runtime_death "$attempt_status" "$attempt_output" || never_began "$@"
    }; then
      return 0
    fi
    printf 'test-release-msys-env: runtime died silently, repeating (attempt %s of 3): %s\n' "$attempt" "$*" >&2
  done
}

direct_entry_refused() {
  [[ $attempt_status == 1 && $attempt_output == *'unexpected release environment variable: MSYSTEM'* ]]
}

# Read progress outside the child so it is available even when no trap runs.
preflight_passed() {
  local arm=$1 event step entered=not-observed started=none completed=none
  printf '%s\n' "$attempt_output"
  [[ $attempt_status != 0 ]] || return 0
  printf 'release_build --preflight failed with status %s\n' "$attempt_status" >&2
  if [[ $preflight_progress_ready == yes ]] && {
    while IFS=' ' read -r event step; do
      case "$step" in
        entry) [[ $event != child ]] || entered=observed ;;
        cd | source-launcher | check-arguments | check-runtime-env | check-overrides | \
          rustc-version | compile-scanner | run-scanner | check-native-overrides | smoke-status | success-marker)
          case "$event" in
            start) started=$step ;;
            done) completed=$step ;;
          esac ;;
      esac
    done
  } 2>/dev/null < "$scratch/preflight-progress"; then
    printf 'release preflight: arm=%s child-entry=%s last-started=%s last-completed=%s\n' \
      "$arm" "$entered" "$started" "$completed" >&2
  else
    printf 'release preflight: arm=%s progress=unavailable\n' "$arm" >&2
  fi
  exit 1
}

# Check the repeat rule against stand-ins for the release script. Each stand-in
# counts its calls in a file, because each call runs in a command substitution.
self_test() (
  calls="$scratch/self-test-calls"
  repeats="$scratch/self-test-repeats"
  refusal='error: unexpected release environment variable: MSYSTEM'
  # Count this call; succeed only on the first one.
  first_call() { printf x >> "$calls"; [[ $(< "$calls") == x ]]; }
  dies_once() { first_call && return 0; echo "$refusal" >&2; return 1; }
  always_dies() { first_call || :; }
  accepts_msystem() { first_call || :; echo no; }
  launcher_dies_once() { first_call && { echo "$RELEASE_UNFINISHED_ERROR" >&2; return 1; }; echo no; }
  launcher_dies_after_output() { first_call || :; echo no; echo "$RELEASE_UNFINISHED_ERROR" >&2; return 1; }
  crashes_once() { first_call && return 139; echo "$refusal" >&2; return 1; }
  crashes_after_output() { first_call || :; echo no; return 139; }
  exits_four() { first_call || :; return 4; }
  failures=0
  # expect NAME CALLS STATUS OUTPUT COMMAND...
  expect() {
    local name=$1 want_calls=$2 want_status=$3 want_output=$4 made logged
    shift 4
    : > "$calls"
    release_attempt "$@" 2> "$repeats"
    made=$(< "$calls")
    logged=$(grep -c 'runtime died silently, repeating' "$repeats" || :)
    if [[ ${#made} == "$want_calls" && $logged == $((want_calls - 1)) &&
          $attempt_status == "$want_status" && $attempt_output == "$want_output" ]]; then
      printf 'self-test ok: %s\n' "$name"
    else
      printf 'self-test FAILED: %s: %s calls, %s repeats logged, status %s, output %q\n' \
        "$name" "${#made}" "$logged" "$attempt_status" "$attempt_output" >&2
      failures=$((failures + 1))
    fi
  }
  expect 'a silent death is repeated, and the refusal then counts' 2 1 "$refusal" dies_once
  direct_entry_refused || { echo 'self-test FAILED: the refusal after a repeat was not accepted' >&2; failures=$((failures + 1)); }
  expect 'a crash without output is repeated' 2 1 "$refusal" crashes_once
  expect 'a crash after output is not repeated' 1 139 no crashes_after_output
  expect 'an accepted MSYSTEM is not repeated' 1 0 no accepts_msystem
  ! direct_entry_refused || { echo 'self-test FAILED: an accepted MSYSTEM passed the check' >&2; failures=$((failures + 1)); }
  expect 'repeats stop after three runs' 3 0 '' always_dies
  ! direct_entry_refused || { echo 'self-test FAILED: three silent deaths passed the check' >&2; failures=$((failures + 1)); }
  # The launcher's own refusal of a missing marker, with the real message.
  source "$here/release/clean-env.sh"
  expect 'a launcher refusal for a missing marker is repeated' 2 0 no launcher_dies_once
  expect 'a death after output is not repeated' 1 1 "no"$'\n'"$RELEASE_UNFINISHED_ERROR" launcher_dies_after_output
  # A variable visible to release_attempt must not select a progress path.
  local preflight_progress_file="$scratch/caller-progress-sentinel"
  printf abc > "$preflight_progress_file" || exit 1
  expect 'a blank status 4 is not repeated' 1 4 '' exits_four
  if [[ $(< "$preflight_progress_file") == abc ]]; then
    printf 'self-test ok: an unrelated progress path is untouched\n'
  else
    printf 'self-test FAILED: an unrelated progress path changed\n' >&2
    failures=$((failures + 1))
  fi
  if (( failures > 0 )); then
    printf 'self-test: %s checks failed\n' "$failures" >&2
    exit 1
  fi
)

# Check the real release_build from clean-env.sh against a stand-in
# release-build.sh in a scratch tree. Success requires one complete marker as
# the last line and working writes. The marker must not reach the caller.
launcher_test() (
  tree="$scratch/launcher"
  mkdir -p "$tree/scripts/release"
  cp "$here/release/clean-env.sh" "$tree/scripts/release/"
  cat > "$tree/scripts/release-build.sh" <<'EOF'
source "$(dirname "${BASH_SOURCE[0]}")/release/clean-env.sh"
case $1 in
  silent) exit 0 ;;
  unfinished) echo partial; exit 0 ;;
  finished) echo no; printf '%s\n' "$RELEASE_SUCCESS_MARKER" ;;
  failed) echo 'stand-in failure' >&2; exit 3 ;;
  failed-after-output) echo partial; exit 3 ;;
  output-after-marker) printf '%s\n' "$RELEASE_SUCCESS_MARKER"; echo last ;;
  partial-after-marker) printf '%s\n%s' "$RELEASE_SUCCESS_MARKER" last ;;
  duplicate-markers) printf '%s\n' "$RELEASE_SUCCESS_MARKER" "$RELEASE_SUCCESS_MARKER" ;;
  unterminated-marker) printf '%s' "$RELEASE_SUCCESS_MARKER" ;;
esac
EOF
  source "$tree/scripts/release/clean-env.sh"
  # Bash 3.2 can run the inherited ERR trap for expected child failures.
  # Keep the harness's diagnostic out of the launcher's captured output.
  trap - ERR
  failures=0
  # expect NAME STATUS OUTPUT MODE
  expect() {
    local status=0 output
    output=$(release_build "$4" 2>&1) || status=$?
    if [[ $status == "$2" && $output == "$3" ]]; then
      printf 'launcher test ok: %s\n' "$1"
    else
      printf 'launcher test FAILED: %s: status %s, output %q\n' "$1" "$status" "$output" >&2
      failures=$((failures + 1))
    fi
  }
  expect 'a silent exit 0 is refused' 1 "$RELEASE_UNFINISHED_ERROR" silent
  expect 'output without the marker is refused' 1 "partial"$'\n'"$RELEASE_UNFINISHED_ERROR" unfinished
  expect 'a finished run succeeds with the marker removed' 0 no finished
  expect 'a failing status passes through' 3 'stand-in failure' failed
  expect 'a marker followed by output is refused' 1 "last"$'\n'"$RELEASE_UNFINISHED_ERROR" output-after-marker
  expect 'a marker followed by a partial line is refused' 1 "last"$'\n'"$RELEASE_UNFINISHED_ERROR" partial-after-marker
  expect 'duplicate markers are refused' 1 "$RELEASE_UNFINISHED_ERROR" duplicate-markers
  expect 'an unterminated marker is refused' 1 "$RELEASE_UNFINISHED_ERROR" unterminated-marker

  # A read-only descriptor accepts duplication onto stdout but rejects writes.
  : > "$tree/output-sink" || exit 1
  broken_output() { release_build "$1" 3< "$tree/output-sink" >&3; }
  # Force the marker write to fail even though the marker path exists.
  blocked_marker_dir="$tree/blocked-marker"
  mkdir -p "$blocked_marker_dir/finished" || exit 1
  broken_marker() (
    mktemp() { printf '%s\n' "$blocked_marker_dir"; }
    release_build finished
  )
  # expect_write_failure NAME STATUS STDOUT STDERR_FRAGMENT COMMAND...
  expect_write_failure() {
    local name=$1 want_status=$2 want_output=$3 want_error=$4 status=0 output errors
    shift 4
    output=$("$@" 2> "$tree/write-errors") || status=$?
    errors=$(< "$tree/write-errors")
    if [[ $status == "$want_status" && $output == "$want_output" && $errors == *"$want_error"* ]]; then
      printf 'launcher test ok: %s\n' "$name"
    else
      printf 'launcher test FAILED: %s: status %s, stdout %q, stderr %q\n' "$name" "$status" "$output" "$errors" >&2
      failures=$((failures + 1))
    fi
  }
  expect_write_failure 'a failed output write is refused even with the marker' 1 '' 'printf:' broken_output finished
  expect_write_failure 'child failure takes priority over a failed output write' 3 '' 'printf:' broken_output failed-after-output
  expect_write_failure 'a failed marker write is refused even when the path exists' 1 no "$blocked_marker_dir/finished" broken_marker
  if (( failures > 0 )); then
    printf 'launcher test: %s checks failed\n' "$failures" >&2
    exit 1
  fi
)

write_preflight_stand_in() {
  cat > "$scratch/scripts/release-build.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
# Keep the probes out of the launcher's output and clean environment. A write
# that fails must not change the stand-in's status or print a scratch path.
progress_file="${BASH_SOURCE[0]%/*}/../preflight-progress"
probe() { printf '%s %s\n' "$1" "$2" 2>/dev/null >> "$progress_file" || :; }
probe child entry
probe start cd
cd "$(dirname "$0")/.."
progress_file=preflight-progress
probe done cd
probe start source-launcher
source scripts/release/clean-env.sh
probe done source-launcher
probe start check-arguments
[[ $# == 1 && $1 == --preflight ]] || exit 1
probe done check-arguments
probe start check-runtime-env
[[ -n ${SystemRoot:-${SYSTEMROOT:-}} && -n ${USERPROFILE:-} ]] || exit 1
probe done check-runtime-env
probe start check-overrides
for name in MSYSTEM BASH_ENV CARGO_BUILD_RUSTFLAGS RUSTC_WRAPPER RUSTFLAGS CL _CL_ LINK _LINK_; do
  if [[ -v $name ]]; then
    printf 'unexpected release environment variable: %s\n' "$name" >&2
    exit 1
  fi
done
probe done check-overrides
probe start rustc-version
rustc --version
probe done rustc-version
probe start compile-scanner
rustc --edition=2021 scripts/release/check-cargo-config.rs -o "$PWD/config-scanner"
probe done compile-scanner
probe start run-scanner
"$PWD/config-scanner"
probe done run-scanner
probe start check-native-overrides
for name in VCINSTALLDIR VSTEL_MSBuildProjectFullPath VSINSTALLDIR VCToolsInstallDir VCToolsVersion \
  VSCMD_VER VSCMD_ARG_TGT_ARCH VSCMD_ARG_HOST_ARCH VSCMD_ARG_VCVARS_SPECTRE VisualStudioVersion DevEnvDir WindowsSdkDir WindowsSdkVersion \
  WindowsSDKLibVersion UniversalCRTSdkDir UCRTVersion LIB LIBPATH INCLUDE; do
  if [[ -v $name ]]; then
    printf 'unexpected native toolchain override: %s\n' "$name" >&2
    exit 1
  fi
done
probe done check-native-overrides
probe start smoke-status
echo 'MSYS release launcher: runtime variables retained, compiler, linker and shell startup overrides absent, scanner executed'
probe done smoke-status
probe start success-marker
printf '%s\n' "$RELEASE_SUCCESS_MARKER"
EOF
}

preflight_diagnostics_test() (
  mkdir -p "$scratch/scripts/release" "$scratch/bin" &&
    cp "$here/release/clean-env.sh" "$scratch/scripts/release/" &&
    write_preflight_stand_in || exit 1
  source "$scratch/scripts/release/clean-env.sh" || exit 1
  # Use the launcher's Windows argument and environment handling on Linux.
  OSTYPE=msys
  export PATH="$scratch/bin:$PATH"
  cat > "$scratch/bin/rustc" <<'EOF' || exit 1
#!/bin/sh
[ "$#" = 1 ] && [ "$1" = --version ] || exit 99
exit 4
EOF
  chmod +x "$scratch/bin/rustc" || exit 1

  expect_status4() {
    local arm=$1 want=$2 repeats=$3 output status=0 attempt
    local logged=
    for ((attempt = 1; attempt <= repeats; attempt++)); do
      logged+="test-release-msys-env: runtime died silently, repeating (attempt $attempt of 3): release_build --preflight"$'\n'
    done
    output=$(
      exec 2>&1
      SystemRoot=private-system-root USERPROFILE=private-user-profile release_attempt release_build --preflight
      preflight_passed "$arm"
    ) || status=$?
    if [[ $status == 1 && $output == "$logged"$'\nrelease_build --preflight failed with status 4\n'"$want" ]]; then
      printf 'preflight diagnostics test ok: %s\n' "$arm"
    else
      printf 'preflight diagnostics test FAILED: %s: status %s, output %q\n' "$arm" "$status" "$output" >&2
      return 1
    fi
  }

  expect_status4 shell-overrides \
    'release preflight: arm=shell-overrides child-entry=observed last-started=rustc-version last-completed=check-overrides' 0 || exit 1
  # Exit before the stand-in can write a probe. That is repeated, and the third
  # failure counts. Reuse the progress file to check that the caller does not
  # report the first arm's checkpoints again.
  printf '#!/bin/sh\nexit 4\n' > "$scratch/bin/bash" && chmod +x "$scratch/bin/bash" || exit 1
  expect_status4 developer-prompt \
    'release preflight: arm=developer-prompt child-entry=not-observed last-started=none last-completed=none' 2
)

if [[ ${1:-} == --self-test ]]; then
  if self_test && launcher_test && preflight_diagnostics_test; then
    finished=1
    exit 0
  fi
  exit 1
fi
[[ $OSTYPE == msys* || $OSTYPE == cygwin* ]] || { echo 'run with Windows Git Bash, or pass --self-test' >&2; exit 1; }
# Exercise the real child environment check before substituting the linker
# fixture below. Windows shells can export new names even after env -i.
(
  source "$here/release/clean-env.sh"
  release_attempt release_build --readers-bound
  if [[ $attempt_status != 0 || ( $attempt_output != yes && $attempt_output != no ) ]]; then
    printf 'Missing release reader status (status %s):\n%s\n' "$attempt_status" "$attempt_output" >&2
    exit 1
  fi
)
release_attempt env -i PATH="$PATH" HOME="$HOME" MSYSTEM=UCRT64 \
  bash --noprofile --norc "$here/release-build.sh" --readers-bound
if ! direct_entry_refused; then
  printf 'Direct entry must still reject an inherited MSYSTEM (status %s):\n%s\n' "$attempt_status" "$attempt_output" >&2
  exit 1
fi
mkdir -p "$scratch/scripts/release"
cp "$here/release/clean-env.sh" "$scratch/scripts/release/"
# Keep the actual scanner and check its executable can run from a private
# directory within the clean Windows environment.
mkdir "$scratch/crates"
cp "$here/../crates/release-cargo-config.rs" "$scratch/crates/"
cp "$here/release/check-cargo-config.rs" "$scratch/scripts/release/"
write_preflight_stand_in
printf 'exit 99\n' > "$scratch/bash-startup"
source "$scratch/scripts/release/clean-env.sh"
BASH_ENV="$scratch/bash-startup" CARGO_BUILD_RUSTFLAGS=untrusted RUSTC_WRAPPER=untrusted RUSTFLAGS=untrusted \
  CL=untrusted _CL_=untrusted LINK=untrusted _LINK_=untrusted release_attempt release_build --preflight
preflight_passed shell-overrides

# With a matching developer-prompt architecture, rustc can take the first
# link.exe on PATH instead of resolving Microsoft's linker by installation.
host=$(rustc -vV)
case "$host" in
  *'host: x86_64-pc-windows-msvc'*) arch=x64 ;;
  *'host: aarch64-pc-windows-msvc'*) arch=arm64 ;;
  *) printf 'unexpected Rust host: %s\n' "$host" >&2; exit 1 ;;
esac
(
  export PATH="/usr/bin:$PATH"
  [[ $(type -P link.exe) == /usr/bin/link.exe ]] || { echo 'expected Git Bash coreutils link.exe first' >&2; exit 1; }
  VCINSTALLDIR=untrusted VSTEL_MSBuildProjectFullPath=untrusted VSINSTALLDIR=untrusted \
    VCToolsInstallDir=untrusted VCToolsVersion=untrusted VSCMD_VER=17.0 VSCMD_ARG_TGT_ARCH="$arch" \
    VSCMD_ARG_HOST_ARCH="$arch" VSCMD_ARG_VCVARS_SPECTRE=spectre VisualStudioVersion=17.0 DevEnvDir=untrusted \
    WindowsSdkDir=untrusted WindowsSdkVersion=untrusted WindowsSDKLibVersion=untrusted \
    UniversalCRTSdkDir=untrusted UCRTVersion=untrusted LIB=untrusted LIBPATH=untrusted INCLUDE=untrusted \
    release_attempt release_build --preflight
  preflight_passed developer-prompt
)
echo 'MSYS developer prompt: scanner linked with Git Bash coreutils link.exe first on PATH'
finished=1
