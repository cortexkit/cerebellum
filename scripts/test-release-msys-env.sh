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
[[ -z ${RUSTC_WRAPPER+x} && -z ${BASH_ENV+x} ]]
rustc --edition=2021 scripts/release/check-cargo-config.rs -o "$PWD/config-scanner"
"$PWD/config-scanner"
echo 'MSYS release launcher: runtime variables retained, compiler and shell startup overrides absent, scanner executed'
EOF
printf 'exit 99\n' > "$scratch/bash-startup"
source "$scratch/scripts/release/clean-env.sh"
BASH_ENV="$scratch/bash-startup" RUSTC_WRAPPER=untrusted release_build --preflight
finished=1
