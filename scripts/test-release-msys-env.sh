#!/usr/bin/env bash
set -Eeuo pipefail
# Hosted Windows runners have failed this script with a bare exit status and no
# message, so name the failing line, status and command on the way out.
trap 'printf "test-release-msys-env: line %s: exit %s: %s\n" "$LINENO" "$?" "$BASH_COMMAND" >&2' ERR

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT

# Git Bash's MSYS runtime is x64 code, so on Windows on Arm it runs under
# emulation, and there it sometimes ends a Bash script early with status 0, no
# output and no EXIT trap (actions/runner-images#14052). On the hosted
# windows-11-arm runner that happened to about 1 in 150 runs of release-build.sh,
# and never on x64. The product refuses such a run: release_build reports the
# missing success marker. This smoke test repeats an invocation at most twice
# more, and only when the result is exactly that death: status 0 with no output
# at all, or status 1 with release_build's missing-marker refusal and nothing
# else. A working release script never produces either: an accepted run prints
# the reader status or the success marker, and a refusal prints its reason.
# Every other result counts at once.
silent_runtime_death() {
  [[ $1 == 0 && -z $2 ]] ||
    [[ $1 == 1 && -n ${RELEASE_UNFINISHED_ERROR:-} && $2 == "$RELEASE_UNFINISHED_ERROR" ]]
}

# Run "$@", leaving its combined output in attempt_output and its status in
# attempt_status, and repeat it only on the death described above.
release_attempt() {
  local attempt
  for attempt in 1 2 3; do
    attempt_status=0
    attempt_output=$("$@" 2>&1) || attempt_status=$?
    if (( attempt == 3 )) || ! silent_runtime_death "$attempt_status" "$attempt_output"; then
      return 0
    fi
    printf 'test-release-msys-env: runtime died silently, repeating (attempt %s of 3): %s\n' "$attempt" "$*" >&2
  done
}

direct_entry_refused() {
  [[ $attempt_status == 1 && $attempt_output == *'unexpected release environment variable: MSYSTEM'* ]]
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
  expect 'an accepted MSYSTEM is not repeated' 1 0 no accepts_msystem
  ! direct_entry_refused || { echo 'self-test FAILED: an accepted MSYSTEM passed the check' >&2; failures=$((failures + 1)); }
  expect 'repeats stop after three runs' 3 0 '' always_dies
  ! direct_entry_refused || { echo 'self-test FAILED: three silent deaths passed the check' >&2; failures=$((failures + 1)); }
  # The launcher's own refusal of a missing marker, with the real message.
  source "$here/release/clean-env.sh"
  expect 'a launcher refusal for a missing marker is repeated' 2 0 no launcher_dies_once
  expect 'a death after output is not repeated' 1 1 "no"$'\n'"$RELEASE_UNFINISHED_ERROR" launcher_dies_after_output
  if (( failures > 0 )); then
    printf 'self-test: %s checks failed\n' "$failures" >&2
    exit 1
  fi
)

# Check the real release_build from clean-env.sh against a stand-in
# release-build.sh in a scratch tree: a run that exits 0 without the success
# marker must be refused, whatever it printed, and the marker must not reach
# the caller.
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
esac
EOF
  source "$tree/scripts/release/clean-env.sh"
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
  if (( failures > 0 )); then
    printf 'launcher test: %s checks failed\n' "$failures" >&2
    exit 1
  fi
)

if [[ ${1:-} == --self-test ]]; then
  if self_test && launcher_test; then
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
cat > "$scratch/scripts/release-build.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/release/clean-env.sh
[[ $# == 1 && $1 == --preflight ]]
[[ -n ${SystemRoot:-${SYSTEMROOT:-}} && -n ${USERPROFILE:-} ]]
for name in MSYSTEM BASH_ENV CARGO_BUILD_RUSTFLAGS RUSTC_WRAPPER RUSTFLAGS CL _CL_ LINK _LINK_; do
  if [[ -v $name ]]; then
    printf 'unexpected release environment variable: %s\n' "$name" >&2
    exit 1
  fi
done
rustc --version
rustc --edition=2021 scripts/release/check-cargo-config.rs -o "$PWD/config-scanner"
"$PWD/config-scanner"
for name in VCINSTALLDIR VSTEL_MSBuildProjectFullPath VSINSTALLDIR VCToolsInstallDir VCToolsVersion \
  VSCMD_VER VSCMD_ARG_TGT_ARCH VSCMD_ARG_HOST_ARCH VSCMD_ARG_VCVARS_SPECTRE VisualStudioVersion DevEnvDir WindowsSdkDir WindowsSdkVersion \
  WindowsSDKLibVersion UniversalCRTSdkDir UCRTVersion LIB LIBPATH INCLUDE; do
  if [[ -v $name ]]; then
    printf 'unexpected native toolchain override: %s\n' "$name" >&2
    exit 1
  fi
done
echo 'MSYS release launcher: runtime variables retained, compiler, linker and shell startup overrides absent, scanner executed'
printf '%s\n' "$RELEASE_SUCCESS_MARKER"
EOF
printf 'exit 99\n' > "$scratch/bash-startup"
source "$scratch/scripts/release/clean-env.sh"
preflight_passed() {
  printf '%s\n' "$attempt_output"
  [[ $attempt_status == 0 ]] || { printf 'release_build --preflight failed with status %s\n' "$attempt_status" >&2; exit 1; }
}
BASH_ENV="$scratch/bash-startup" CARGO_BUILD_RUSTFLAGS=untrusted RUSTC_WRAPPER=untrusted RUSTFLAGS=untrusted \
  CL=untrusted _CL_=untrusted LINK=untrusted _LINK_=untrusted release_attempt release_build --preflight
preflight_passed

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
  preflight_passed
)
echo 'MSYS developer prompt: scanner linked with Git Bash coreutils link.exe first on PATH'
finished=1
