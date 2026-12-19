#!/usr/bin/env bash
set -Eeuo pipefail
# Hosted Windows runners have failed this script with a bare exit status and no
# message, so name the failing line, status and command on the way out.
trap 'printf "test-release-msys-env: line %s: exit %s: %s\n" "$LINENO" "$?" "$BASH_COMMAND" >&2' ERR

[[ $OSTYPE == msys* || $OSTYPE == cygwin* ]] || { echo 'run with Windows Git Bash' >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
# Exercise the real child environment check before substituting the linker
# fixture below. Windows shells can export new names even after env -i.
(
  source "$here/release/clean-env.sh"
  readers=$(release_build --readers-bound)
  [[ $readers == yes || $readers == no ]] || { echo 'Missing release reader status' >&2; exit 1; }
)
status=0
output=$(env -i PATH="$PATH" HOME="$HOME" MSYSTEM=UCRT64 \
  bash --noprofile --norc "$here/release-build.sh" --readers-bound 2>&1) || status=$?
if [[ $status != 1 || $output != *'unexpected release environment variable: MSYSTEM'* ]]; then
  # This check has failed intermittently on hosted Windows Arm, so show what
  # the release script actually returned.
  printf 'Direct entry must still reject an inherited MSYSTEM (status %s):\n%s\n' "${status:-0}" "$output" >&2
  exit 1
fi
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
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
EOF
printf 'exit 99\n' > "$scratch/bash-startup"
source "$scratch/scripts/release/clean-env.sh"
BASH_ENV="$scratch/bash-startup" CARGO_BUILD_RUSTFLAGS=untrusted RUSTC_WRAPPER=untrusted RUSTFLAGS=untrusted \
  CL=untrusted _CL_=untrusted LINK=untrusted _LINK_=untrusted release_build --preflight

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
    release_build --preflight
)
echo 'MSYS developer prompt: scanner linked with Git Bash coreutils link.exe first on PATH'
finished=1
