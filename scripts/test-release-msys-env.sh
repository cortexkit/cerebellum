#!/usr/bin/env bash
set -euo pipefail

[[ $OSTYPE == msys* || $OSTYPE == cygwin* ]] || { echo 'run with Windows Git Bash' >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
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
for name in BASH_ENV CARGO_BUILD_RUSTFLAGS RUSTC_WRAPPER RUSTFLAGS CL _CL_ LINK _LINK_; do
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
    bash -c 'set -x; type -a link.exe; uname -a; echo "PROCESSOR_ARCHITECTURE=$PROCESSOR_ARCHITECTURE"' >&2 || true
    set +e
    ( set -x; release_build --preflight ) 2>&1
    status=$?
    set -e
    printf 'DIAG developer-prompt preflight exit status: %s\n' "$status" >&2
    exit "$status"
)
echo 'MSYS developer prompt: scanner linked with Git Bash coreutils link.exe first on PATH'
finished=1
