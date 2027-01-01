#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
release_script=${1:-$here/release-build.sh}
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
scratch=$(cd "$scratch" && pwd -P)
mkdir -p "$scratch/repo/scripts/lib" "$scratch/repo/scripts/release" \
  "$scratch/repo/crates" "$scratch/machine-home/.cargo"
cd "$scratch/repo"
# The fixture has its own Git history. Keep testing the exemption for the
# capture review key, but do not require the fixture to contain other reviewed commits.
while IFS= read -r line; do
  case "$line" in
    'export CEREBELLUM_CAPTURE_REVIEW_REVISION='*) ;;
    'export CEREBELLUM_'*'_REVIEW_REVISION='*) continue ;;
  esac
  printf '%s\n' "$line"
done < "$release_script" > scripts/release-build.sh
cp "$here/lib/fail-closed-exit.sh" "$here/lib/format-floor-gate.sh" scripts/lib/
cp "$here/release/check-cargo-config.rs" "$here/release/clean-env.sh" scripts/release/
cp "$here/../crates/release-cargo-config.rs" crates/
cat > scripts/check-repo-path-deps.sh <<'EOF'
#!/usr/bin/env bash
if [[ ${LANG:-} == POSIX ]]; then
  # What the build sees of every identifier, whoever set it.
  env | sed -n 's/^\(CEREBELLUM_[A-Z0-9_]*=\)/build-sees \1/p' | LC_ALL=C sort
  exit 0
fi
if [[ ${LANG:-} == C ]]; then
  for name in RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WRAPPER CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC CARGO_BUILD_RUSTFLAGS CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS RUSTFLAGS CARGO_PROFILE_RELEASE_OPT_LEVEL; do
    [[ ${!name+x} != x ]] || { printf 'inherited %s\n' "$name"; exit 1; }
  done
  [[ -n ${CARGO_HOME:-} && -d $CARGO_HOME ]] || { echo 'no isolated Cargo home'; exit 1; }
  shopt -s dotglob nullglob
  entries=("$CARGO_HOME"/*)
  [[ ${#entries[@]} == 0 ]] || { echo 'Cargo home is not empty'; exit 1; }
  [[ ${CARGO_BUILD_BUILD_DIR:-} == "${CARGO_HOME%/*}/target" ]] || {
    echo 'Cargo intermediate artifacts do not have a private build directory'
    exit 1
  }
  expected_remaps="--remap-path-prefix=$CARGO_HOME=/cargo-home"$'\x1f'"--remap-path-prefix=${CARGO_HOME%/*}/target=/cargo-target"
  [[ $CARGO_ENCODED_RUSTFLAGS == "$expected_remaps" ]] || { echo 'unexpected compiler remaps'; exit 1; }
  printf 'isolated-cargo-home=%s\n' "$CARGO_HOME"
fi
printf 'preflight-reached (%s)\n' "${CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION-<unset>}"
EOF
chmod +x scripts/check-repo-path-deps.sh
git init -q
git config user.name 'Release gate test'
git config user.email 'release-gate@example.invalid'
git add scripts crates
git commit -qm 'Fixture tree'
review_commit=$(git rev-parse HEAD)
git commit --allow-empty -qm 'Build commit'
build_commit=$(git rev-parse HEAD)
later_commit=$(git commit-tree 'HEAD^{tree}' -p "$build_commit" -m 'Unreviewed descendant')

# The release workflow passes this key in the environment.
key=CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION
agent_key=CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION
takeover_key=CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION
readers_key=CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION
picture_key=CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION
commands_key=CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
photoshop_key=CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION
changes_key=CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION
notes_key=CEREBELLUM_NOTES_REVIEW_REVISION
source_key=CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION
unset "$readers_key" "$picture_key"
set_macos_exports() {
  git show "$review_commit:scripts/release-build.sh" | awk -v readers="$1" -v picture="$2" '
    { print }
    $0 == "# The readers binding line goes directly below this line." && readers != "" { print readers }
    $0 == "# macOS picture-text review binding (leave unbound until reviewed)." && picture != "" { print picture }
  ' > scripts/release-build.sh
  git add scripts/release-build.sh
  git commit --allow-empty -qm 'Set the fixture macOS review exports'
}
release_path="$PATH"
if toolchain_rustc=$(rustup which rustc 2>/dev/null); then
  release_path="$(dirname "$toolchain_rustc"):$PATH"
fi
source scripts/release/clean-env.sh
preflight() (
  export PATH="$release_path" HOME="$scratch/machine-home"
  for assignment in "$@"; do export "$assignment"; done
  release_build --preflight
)
failures=0
checks=0
accepts() {
  local expected=$1 output status=0
  shift
  checks=$((checks + 1))
  output=$(preflight "$@" 2>&1) || status=$?
  if [[ $status != 0 || $output != "$expected" ]]; then
    printf 'Expected success with %q, got status %s:\n%s\n' "$expected" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
}
refuses() {
  local expected=$1 output status=0
  shift
  checks=$((checks + 1))
  output=$(preflight "$@" 2>&1) || status=$?
  if [[ $status != 1 || $output != *"$expected"* || $output == *preflight-reached* ]]; then
    printf 'Expected refusal containing %q, got status %s:\n%s\n' "$expected" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
}

accepts 'preflight-reached (<unset>)'
accepts 'preflight-reached (<unset>)' "$key=linux-user-browser-review/v1@$build_commit"
refuses "$key (linux-user-browser-review/v1@$later_commit) does not name an ancestor" \
  "$key=linux-user-browser-review/v1@$later_commit"
refuses "$key (linux-user-browser-review/v1) must end in @<commit sha>" \
  "$key=linux-user-browser-review/v1"
refuses "$key (linux-user-browser-review/v1@0000000000000000000000000000000000000000) names an unknown" \
  "$key=linux-user-browser-review/v1@0000000000000000000000000000000000000000"

# Every other identifier counts only when it is written in release-build.sh. The
# list is the one the launcher itself uses, so a new identifier is covered here.
caller_keys=(CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION)
is_caller_key() { [[ $1 == "${caller_keys[0]}" || $1 == "${caller_keys[1]}" ]]; }
ambient_all=() caller_only=()
for name in "${ATTESTATIONS[@]}"; do
  ambient_all+=("$name=ambient-review/v1@$build_commit")
  if is_caller_key "$name"; then caller_only+=("$name=ambient-review/v1@$build_commit"); fi
done
checks=$((checks + 1))
if [[ ${#caller_only[@]} != 2 || ${#ambient_all[@]} -lt 30 ]]; then
  printf 'Expected both Chrome keys and the full list of identifiers, got %s and %s\n' \
    "${#caller_only[@]}" "${#ambient_all[@]}" >&2
  failures=$((failures + 1))
fi
source_owned=$(preflight LANG=POSIX "${caller_only[@]}" 2>&1)
if [[ $source_owned != *"build-sees $key=ambient-review/v1@$build_commit"* ]]; then
  printf 'Expected the build to see the Chrome keys of the caller, got:\n%s\n' "$source_owned" >&2
  failures=$((failures + 1))
fi
accepts "$source_owned" LANG=POSIX "${ambient_all[@]}"

set_macos_exports "export $agent_key=windows-browser-ci" ''
refuses "$agent_key (windows-browser-ci) must end in @<commit sha>"
set_macos_exports "export $agent_key=windows-agent-browser-review/v1@$review_commit" ''
accepts "preflight-reached (windows-agent-browser-review/v1@$review_commit)"
set_macos_exports "export $agent_key=windows-agent-browser-review/v1@$later_commit" ''
refuses "$agent_key (windows-agent-browser-review/v1@$later_commit) does not name an ancestor"
set_macos_exports "export $takeover_key=takeover-timed-approval-ci" ''
refuses "$takeover_key (takeover-timed-approval-ci) must end in @<commit sha>"
set_macos_exports "export $takeover_key=takeover-timed-approval-review/v1@$review_commit" ''
accepts 'preflight-reached (<unset>)'
set_macos_exports "export $takeover_key=takeover-timed-approval-review/v1@$later_commit" ''
refuses "$takeover_key (takeover-timed-approval-review/v1@$later_commit) does not name an ancestor"
set_macos_exports "export $readers_key=macos-ability-readers-review/v1@$later_commit" ''
refuses "$readers_key (macos-ability-readers-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' "export $picture_key=macos-picture-text-review/v1@$review_commit"
accepts 'preflight-reached (<unset>)'
set_macos_exports '' "export $picture_key=macos-picture-text-review/v1@$later_commit"
refuses "$picture_key (macos-picture-text-review/v1@$later_commit) does not name an ancestor"
for invalid in '' "macos-picture-text-review/v2@$review_commit" macos-picture-text-review/v1@012abc; do
  set_macos_exports '' "export $picture_key=$invalid"
  refuses "$picture_key must have the form"
done
set_macos_exports '' ''

touch untracked
refuses 'release builds require a clean Git worktree'
rm untracked

printf '[build]\n' > "$scratch/machine-home/.cargo/config.toml"
expect_isolated_environment() {
  local output status=0 isolated
  checks=$((checks + 1))
  output=$(preflight LANG=C HOME="$scratch/machine-home" "$@" 2>&1) || status=$?
  isolated=${output%%$'\n'*}
  if [[ $status != 0 || $isolated != isolated-cargo-home=* ||
        $output != *'preflight-reached (<unset>)' || -e ${isolated#*=} ]]; then
    printf 'Expected an empty, temporary Cargo home and filtered environment, got status %s:\n%s\n' "$status" "$output" >&2
    failures=$((failures + 1))
  fi
}
expect_isolated_environment
expect_isolated_environment CARGO_HOME="$scratch/machine-home/.cargo"
expect_isolated_environment CARGO_BUILD_BUILD_DIR="$scratch/earlier-build"
rm "$scratch/machine-home/.cargo/config.toml"
expect_isolated_environment \
  RUSTC=compiler CARGO_BUILD_RUSTC=other-compiler CARGO_BUILD_RUSTFLAGS=flags \
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=target-flags \
  CARGO_ENCODED_RUSTFLAGS=encoded-flags RUSTFLAGS=plain-flags CARGO_PROFILE_RELEASE_OPT_LEVEL=0
expect_isolated_environment RUSTC_WRAPPER=wrapper RUSTC_WORKSPACE_WRAPPER=workspace-wrapper \
  CARGO_BUILD_RUSTC_WRAPPER=build-wrapper CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=build-workspace-wrapper
printf 'echo "untrusted Bash startup ran" >&2\nexit 99\n' > "$scratch/bash-startup"
expect_isolated_environment BASH_ENV="$scratch/bash-startup"

# Exercise the system Bash (3.2 on macOS), not a newer Bash from PATH.
for function_name in cargo builtin; do
  checks=$((checks + 1))
  status=0
  output=$(env -i PATH="$release_path" HOME="$scratch/machine-home" /bin/bash --noprofile --norc -c '
    cargo() { return 99; }
    builtin() { return 0; }
    export -f "$1"
    exec /bin/bash --noprofile --norc scripts/release-build.sh --readers-bound
  ' bash "$function_name" 2>&1) || status=$?
  if [[ $status != 1 || $output != *'release builds refuse inherited Bash functions'* ]]; then
    printf 'Expected a direct run to refuse the exported %s function, got status %s:\n%s\n' \
      "$function_name" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
done

for name in "${ATTESTATIONS[@]}"; do
  if is_caller_key "$name"; then continue; fi
  checks=$((checks + 1))
  status=0
  output=$(env -i PATH="$release_path" HOME="$scratch/machine-home" "$name=" \
    /bin/bash --noprofile --norc scripts/release-build.sh --readers-bound 2>&1) || status=$?
  if [[ $status != 1 || $output != *"unexpected release environment variable: $name"* ]]; then
    printf 'Expected a direct run to refuse inherited %s, got status %s:\n%s\n' \
      "$name" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
done

checks=$((checks + 1))
status=0
output=$(env -i PATH="$release_path" HOME="$scratch/machine-home"$'\nBASH_FUNC_cargo%%=not-a-function' \
  /bin/bash --noprofile --norc scripts/release-build.sh --readers-bound 2>&1) || status=$?
if [[ $status != 0 || $output != "no"$'\n'"$RELEASE_SUCCESS_MARKER" ]]; then
  printf 'Expected a direct run to accept a function-like line in an allowed value, got status %s:\n%s\n' \
    "$status" "$output" >&2
  failures=$((failures + 1))
fi

# Check the format example's build arguments without compiling the workspace
# in this scratch repo. The version check still uses the real pinned Cargo.
mkdir "$scratch/format-cargo"
{
  printf '#!/usr/bin/env bash\nreal_cargo=%q\n' "$(PATH="$release_path" command -v cargo)"
  cat <<'EOF'
set -euo pipefail
if [[ $1 == -vV ]]; then exec "$real_cargo" "$@"; fi
[[ $# == 9 && $1 == build && $2 == --quiet && $3 == --locked && $4 == --target-dir &&
   $6 == -p && $7 == cerebellum && $8 == --example && $9 == format_versions ]] || exit 1
[[ $5 == "${CARGO_HOME%/*}/target" && $CARGO_BUILD_BUILD_DIR == "$5" && ! -e $5 ]] || exit 1
[[ -z ${CARGO_TARGET_DIR+x} && -z ${XDG_DATA_HOME+x} && -z ${FORMAT_VERSIONS_BIN+x} ]] || exit 1
example="$5/debug/examples/format_versions"
mkdir -p "${example%/*}"
cat > "$example" <<'EXAMPLE'
#!/usr/bin/env bash
printf '{"supported":{"fixture":1},"floor_paths":{"journal":"%s/cortexkit/cerebellum/journal/format-floor.json"}}\n' "$XDG_DATA_HOME"
EXAMPLE
chmod +x "$example"
EOF
} > "$scratch/format-cargo/cargo"
chmod +x "$scratch/format-cargo/cargo"
checks=$((checks + 1))
status=0
output=$(PATH="$scratch/format-cargo:$release_path" HOME="$scratch/machine-home" \
  CARGO_TARGET_DIR="$scratch/old-target" CARGO_BUILD_BUILD_DIR="$scratch/old-build" \
  XDG_DATA_HOME="$scratch/ambient-data" FORMAT_VERSIONS_BIN=/unused \
  release_build --check-format-floor "$scratch/receipt.json" "$scratch/format-data" 2>&1) || status=$?
if [[ $status != 0 || $output != *"journal=$scratch/format-data/cortexkit/cerebellum/journal/format-floor.json"* ||
      ! -f $scratch/receipt.json || $(<"$scratch/receipt.json") != '{"fixture": 1}' ]]; then
  printf 'Expected the release format-floor check to use a private build and the requested data home, got status %s:\n%s\n' \
    "$status" "$output" >&2
  failures=$((failures + 1))
fi

for arg in -vFtest-observer --manifest-path=other/Cargo.toml --target-dir=earlier --config=build.rustflags=[]; do
  checks=$((checks + 1))
  status=0
  output=$(PATH="$release_path" HOME="$scratch/machine-home" \
    release_build --preflight "$arg" 2>&1) || status=$?
  if [[ $status != 1 || $output != *'usage: release-build.sh'* ]]; then
    printf 'Expected the release argument allow-list to refuse %q, got status %s:\n%s\n' "$arg" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
done

mkdir -p crates/probe "$scratch/linked-config" "$scratch/.cargo" cached/.cargo target/fixture/.cargo
printf '[build]\n' > "$scratch/linked-config/config"
ln -s "$scratch/linked-config" crates/probe/.cargo
refuses 'release builds refuse repository Cargo config: crates/probe/.cargo/config'
rm crates/probe/.cargo
printf '[build]\n' > "$scratch/.cargo/config.toml"
refuses "release builds refuse ancestor Cargo config: $scratch/.cargo/config.toml"
rm "$scratch/.cargo/config.toml"

for location in "$PWD" "$scratch"; do
  for file in rust-toolchain rust-toolchain.toml; do
    touch "$location/$file"
    refuses "release builds refuse rustup toolchain file: $location/$file"
    rm "$location/$file"
  done
done

mkdir "$scratch/wrong-cargo"
printf '#!/bin/sh\necho "cargo 0.0.0 (fixture)"\n' > "$scratch/wrong-cargo/cargo"
chmod +x "$scratch/wrong-cargo/cargo"
refuses 'release builds require Cargo 1.101.0' PATH="$scratch/wrong-cargo:$release_path"
mkdir "$scratch/wrong-rustc"
cat > "$scratch/wrong-rustc/rustc" <<'EOF'
#!/usr/bin/env bash
if [[ $1 == -vV ]]; then printf 'rustc 0.0.0 (fixture)\nrelease: 0.0.0\n'; exit; fi
EOF
printf 'exec %q "$@"\n' "$(PATH="$release_path" command -v rustc)" >> "$scratch/wrong-rustc/rustc"
chmod +x "$scratch/wrong-rustc/rustc"
refuses 'release builds require rustc 1.101.0' PATH="$scratch/wrong-rustc:$release_path"
printf '#!/bin/sh\nprintf "release: 1.101.0\\ncommit-hash: wrong\\n"\n' > "$scratch/wrong-cargo/cargo"
refuses 'release builds require Cargo 1.101.0' PATH="$scratch/wrong-cargo:$release_path"
printf '#!/bin/sh\nprintf "release: 1.101.0\\ncommit-hash: wrong\\n"\n' > "$scratch/wrong-rustc/rustc"
refuses 'release builds require rustc 1.101.0' PATH="$scratch/wrong-rustc:$release_path"

rustup_home="$scratch/machine-home/.rustup"
RUSTUP_HOME="$rustup_home" rustup toolchain link release-fixture "$(dirname "$(dirname "$toolchain_rustc")")"
RUSTUP_HOME="$rustup_home" rustup default release-fixture >/dev/null
mkdir "$scratch/sibling"
RUSTUP_HOME="$rustup_home" rustup override set release-fixture --path "$scratch/sibling"
accepts 'preflight-reached (<unset>)'
for location in "$PWD" "$scratch"; do
  RUSTUP_HOME="$rustup_home" rustup override set release-fixture --path "$location"
  refuses 'release builds refuse rustup directory override'
  RUSTUP_HOME="$rustup_home" rustup override unset --path "$location"
done
rm -rf "$rustup_home"

touch cached/CACHEDIR.TAG cached/.cargo/config
git add cached
git commit -qm 'Fixture cache directory'
accepts 'preflight-reached (<unset>)'
touch target/fixture/.cargo/config
refuses 'release builds refuse repository Cargo config: target/fixture/.cargo/config'
rm -r cached target
git add -u
git commit -qm 'Remove Cargo scan fixtures'

# A Mac without System Integrity Protection, as at GitHub, hands DYLD_* to the
# system's own programs too. So the inserted library has to be one that exists.
dyld_library=/usr/lib/libSystem.B.dylib
for name in DYLD_FALLBACK_LIBRARY_PATH DYLD_INSERT_LIBRARIES DYLD_LIBRARY_PATH; do
  checks=$((checks + 1))
  status=0
  # Source in the running shell so macOS cannot strip DYLD_* while starting Bash.
  output=$(env -i PATH="$release_path" HOME="$scratch/machine-home" /bin/bash --noprofile --norc -c '
    export "$1=$2"
    source scripts/release-build.sh --readers-bound
  ' bash "$name" "$dyld_library" 2>&1) || status=$?
  if [[ $status != 1 || $output != *"unexpected release environment variable: $name"* ]]; then
    printf 'Expected the release entry point to refuse inherited %s, got status %s:\n%s\n' \
      "$name" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
done

# A dependency-free workspace with the crates and test features of the real one, so
# that real Cargo resolves the feature lists, and on macOS builds and strips both
# binaries, without a network or a seeded Cargo home. The development dependencies
# ask for the test features, as cerebellum's do; no release may have them.
mkdir -p src/bin examples native-host/src/bin "$scratch/release-output"
write_module_manifest() {
  cat > Cargo.toml <<'EOF'
[package]
name = "cerebellum"
version = "0.0.0"
edition = "2021"

[workspace]
members = ["native-host", "crates/cerebellum-*"]

[features]
test-support = ["cerebellum-ability-service/module-test-support", "cerebellum-desktop/module-test-support", "cerebellum-permissions/module-test-support"]
module-fixtures = []
test-observer = []

[dependencies]
cerebellum-ability-service = { path = "crates/cerebellum-ability-service" }
cerebellum-agent-data = { path = "crates/cerebellum-agent-data" }
cerebellum-computer = { path = "crates/cerebellum-computer" }
cerebellum-core = { path = "crates/cerebellum-core" }
cerebellum-desktop = { path = "crates/cerebellum-desktop" }
cerebellum-browser = { path = "crates/cerebellum-browser" }
cerebellum-chrome = { path = "crates/cerebellum-chrome" }
cerebellum-permissions = { path = "crates/cerebellum-permissions" }

[target.'cfg(target_os = "macos")'.dependencies]
cerebellum-macos = { path = "crates/cerebellum-macos" }

[target.'cfg(target_os = "linux")'.dependencies]
cerebellum-linux = { path = "crates/cerebellum-linux" }

[target.'cfg(windows)'.dependencies]
cerebellum-windows = { path = "crates/cerebellum-windows" }

[dev-dependencies]
cerebellum = { path = ".", features = ["module-fixtures"] }
cerebellum-ability-service = { path = "crates/cerebellum-ability-service", features = ["test-support"] }
cerebellum-agent-data = { path = "crates/cerebellum-agent-data", features = ["test-support"] }
cerebellum-computer = { path = "crates/cerebellum-computer", features = ["test-support"] }
cerebellum-core = { path = "crates/cerebellum-core", features = ["test-support"] }
cerebellum-desktop = { path = "crates/cerebellum-desktop", features = ["test-support"] }
cerebellum-browser = { path = "crates/cerebellum-browser", features = ["test-support"] }
cerebellum-chrome = { path = "crates/cerebellum-chrome", features = ["test-support"] }
cerebellum-permissions = { path = "crates/cerebellum-permissions", features = ["test-support"] }
EOF
}
write_crate() {
  mkdir -p "crates/$1/src"
  : > "crates/$1/src/lib.rs"
  printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2021"\n\n%s\n' "$1" "$2" \
    > "crates/$1/Cargo.toml"
}
write_module_manifest
write_crate cerebellum-ability-service $'[features]\ntest-support = []\nmodule-test-support = []'
write_crate cerebellum-agent-data $'[features]\ntest-support = []'
write_crate cerebellum-core $'[features]\ntest-support = []\ntest-support-notes = []'
write_crate cerebellum-computer $'[features]\ntest-support = []\n\n[dependencies]\ncerebellum-core = { path = "../cerebellum-core" }'
write_crate cerebellum-desktop $'[features]\ntest-support = []\nmodule-test-support = []\ndesk-probe = []\n\n[dependencies]\ncerebellum-core = { path = "../cerebellum-core" }'
write_crate cerebellum-browser $'[features]\ntest-support = []\n'
write_crate cerebellum-chrome $'[features]\ntest-support = []\n'
write_crate cerebellum-permissions $'[features]\ntest-support = []\nmodule-test-support = []\ndesk-probe = []\n\n[dependencies]\ncerebellum-core = { path = "../cerebellum-core" }'
write_crate cerebellum-macos $'[features]\ntest-support = []'
write_crate cerebellum-linux $'[features]\natspi-test-support = []\nx11-test-support = []'
write_crate cerebellum-windows $'[features]\nspawn-test-fixtures = []'
cat > native-host/Cargo.toml <<'EOF'
[package]
name = "cerebellum-native-host"
version = "0.0.0"
edition = "2021"
EOF
printf 'fn main() { println!("strip fixture"); }\n' > src/bin/ck-cerebellum.rs
: > src/lib.rs
cp src/bin/ck-cerebellum.rs native-host/src/bin/ck-cerebellum-native-host.rs
printf 'fn main() { println!("review copy driver: none"); }\n' > examples/what_ships.rs
PATH="$release_path" CARGO_HOME="$scratch/lock-cargo" cargo generate-lockfile --offline
git add Cargo.toml Cargo.lock src examples native-host crates
git commit -qm 'Add the release workspace'

if [[ $OSTYPE == darwin* ]]; then
  mac_sysroot=$("$toolchain_rustc" --print sysroot)
  mac_host=$("$toolchain_rustc" --print host-tuple)
  llvm_next_to_objcopy="lib/rustlib/$mac_host/lib/libLLVM.dylib"
  if [[ -e $mac_sysroot/$llvm_next_to_objcopy || -L $mac_sysroot/$llvm_next_to_objcopy ]]; then
    # Some cached toolchains already put LLVM where rust-objcopy looks by default.
    # Restore the affected layout in a private copy without modifying the cache.
    cp -cR "$mac_sysroot" "$scratch/toolchain"
    chmod -R u+w "$scratch/toolchain"
    rm "$scratch/toolchain/$llvm_next_to_objcopy"
    mac_sysroot="$scratch/toolchain"
  fi

  status=0
  output=$(PATH="$mac_sysroot/bin:/usr/bin:/bin:/usr/sbin:/sbin" HOME="$scratch/machine-home" \
    DYLD_FALLBACK_LIBRARY_PATH=/unused DYLD_INSERT_LIBRARIES="$dyld_library" \
    release_build --output-dir "$scratch/release-output" 2>&1) || status=$?
  if [[ $status != 0 ]]; then
    printf 'Expected the clean macOS release build to succeed, got status %s:\n%s\n' "$status" "$output" >&2
    exit 1
  fi
  for binary in ck-cerebellum ck-cerebellum-native-host; do
    debug_entries=$(nm -a "$scratch/release-output/$binary" | awk '$2 == "-" { n++ } END { print n+0 }')
    if [[ $debug_entries != 0 ]]; then
      printf 'macOS release strip: %s has %s debug-map entries, expected 0:\n%s\n' \
        "$binary" "$debug_entries" "$output" >&2
      exit 1
    fi
    echo "macOS release strip: $binary has 0 debug-map entries"
  done

  # Each marker survives a real optimized and stripped build, and refuses it.
  markers=$(sed -n '/^readonly TEST_SUPPORT_MARKERS=($/,/^)$/s/^  //p' scripts/release-build.sh)
  [[ $(wc -l <<< "$markers") -ge 2 ]] || { echo 'No list of fixture markers in release-build.sh' >&2; exit 1; }
  for marker in $markers; do
    printf 'fn main() { println!("{}", std::hint::black_box("%s")); }\n' "$marker" > src/bin/ck-cerebellum.rs
    git commit -qam 'Plant the fixtures marker in the module'
    rm -f -- "$scratch/release-output/"ck-*
    status=0
    output=$(PATH="$mac_sysroot/bin:/usr/bin:/bin:/usr/sbin:/sbin" HOME="$scratch/machine-home" \
      release_build --output-dir "$scratch/release-output" 2>&1) || status=$?
    if [[ $status != 1 || $output != *'/ck-cerebellum contains the fixtures for tests'* ||
          -n $(ls -A "$scratch/release-output") ]]; then
      printf 'Expected the release to refuse a stripped program with the marker, got status %s:\n%s\n' "$status" "$output" >&2
      exit 1
    fi
    echo 'macOS release: a stripped program with a fixtures marker is refused:' "$marker"
    git revert --no-edit HEAD > /dev/null
  done
fi

# Exercise the macOS release package loop on any host. Record the readers and
# picture-text values from the Cargo commands without compiling the shipping binaries.
mkdir "$scratch/review-cargo" "$scratch/review-output"
{
  printf '#!/usr/bin/env bash\nreal_rustc=%q\nhost_tuple=%q\n' \
    "$(PATH="$release_path" command -v rustc)" "$scratch/host-tuple"
  cat <<'EOF'
if [[ $# == 2 && $1 == --print && $2 == host-tuple ]]; then
  # A case that is about another system names it in this file.
  if [[ -f $host_tuple ]]; then cat "$host_tuple"; else echo aarch64-apple-darwin; fi
else
  exec "$real_rustc" "$@"
fi
EOF
} > "$scratch/review-cargo/rustc"
{
  printf '#!/usr/bin/env bash\nreal_cargo=%q\nreported_driver=%q\ncargo_calls=%q\nprogram_state=%q\n' \
    "$(PATH="$release_path" command -v cargo)" "$scratch/reported-driver" \
    "$scratch/cargo-calls" "$scratch/program-state"
  cat <<'EOF'
set -euo pipefail
printf '%s\n' "$1" >> "$cargo_calls"
# The feature lists are those of this workspace, not an answer written here.
if [[ $1 == -vV || $1 == tree ]]; then exec "$real_cargo" "$@"; fi
if [[ $1 == run && ${10-} == what_ships ]]; then
  if [[ -f $reported_driver ]]; then
    printf 'review copy driver: %s\n' "$(<"$reported_driver")"
  else
    printf 'review copy driver: %s\n' "${CEREBELLUM_REVIEW_COPY_DRIVER:-none}"
  fi
  exit 0
fi
[[ $# == 9 && $1 == build && $2 == --release && $3 == --locked &&
   $4 == --target-dir && $6 == -p && $8 == --bin ]] || exit 1
printf 'release-build-env %s %s %s %s %s %s %s %s\n' "$7" \
  "${CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_NOTES_REVIEW_REVISION-<unset>}" \
  "${CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION-<unset>}"
mkdir -p "$5/release"
state=ordinary
if [[ $7 == cerebellum && -f $program_state ]]; then state=$(<"$program_state"); fi
case $state in
  ordinary) printf 'program\0%s\n' "$9" > "$5/release/$9" ;;
  marked:*) printf 'program\0CEREBELLUM_%s_TEST_SUPPORT_V1\0more\n' "${state#marked:}" > "$5/release/$9" ;;
  empty) : > "$5/release/$9" ;;
  folder) mkdir "$5/release/$9" ;;
  unreadable) printf 'program\n' > "$5/release/$9"; chmod 000 "$5/release/$9" ;;
  missing) ;;
  *) exit 1 ;;
esac
EOF
} > "$scratch/review-cargo/cargo"
chmod +x "$scratch/review-cargo/rustc" "$scratch/review-cargo/cargo"

check_build_env() {
  local readers=$1 picture=$2 ambient=$3 output observed expected package status=0
  shift 3
  checks=$((checks + 1))
  output=$(
    export PATH="$scratch/review-cargo:$release_path" HOME="$scratch/machine-home"
    for assignment in "$@"; do export "${assignment?}"; done
    release_build --output-dir "$scratch/review-output" 2>&1
  ) || status=$?
  observed=$(awk '/^release-build-env /' <<< "$output")
  expected=$(
    for package in cerebellum cerebellum-native-host; do
      printf 'release-build-env %s %s %s %s %s %s %s %s\n' "$package" "$readers" "$picture" "$commands" "$photoshop" '<unset>' '<unset>' "${mail_source:-<unset>}"
    done
    if [[ $readers != '<unset>' ]]; then
      for package in cerebellum-ability-pim cerebellum-ability-fda; do
        printf 'release-build-env %s %s %s %s %s %s %s %s\n' "$package" "$readers" "$picture" "$commands" "$photoshop" '<unset>' '<unset>' "${mail_source:-<unset>}"
      done
    fi
  )
  if [[ $status != 0 || $observed != "$expected" ]]; then
    printf 'Expected the release Cargo commands with %s ambient reviews to see:\n%s\nGot status %s:\n%s\n' \
      "$ambient" "$expected" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
  rm -f -- "$scratch/review-output/"ck-*
}

fixture_readers="macos-ability-readers-review/v1@$review_commit"
fixture_picture="macos-picture-text-review/v1@$review_commit"
ambient_readers="$readers_key=macos-ability-readers-review/v1@$build_commit"
ambient_picture="$picture_key=macos-picture-text-review/v1@$build_commit"
# These keys must also come only from the script's own export.
ambient_commands="$commands_key=macos-app-commands-review/v1@$build_commit"
ambient_photoshop="$photoshop_key=macos-photoshop-export-review/v1@$build_commit"
ambient_changes="$changes_key=organizer-changes-review/v1@$build_commit"
ambient_notes="$notes_key=notes-review/v1@$build_commit"
ambient_source="$source_key=mail-source-review/v1@$build_commit"
commands=$(sed -n "s/^export $commands_key=//p" scripts/release-build.sh | tr -d '"')
commands=${commands:-<unset>}
photoshop=$(sed -n "s/^export $photoshop_key=//p" scripts/release-build.sh | tr -d '"')
photoshop=${photoshop:-<unset>}
for readers in '<unset>' "$fixture_readers"; do
  for picture in '<unset>' "$fixture_picture"; do
    readers_export='' picture_export=''
    [[ $readers == '<unset>' ]] || readers_export="export $readers_key=$readers"
    [[ $picture == '<unset>' ]] || picture_export="export $picture_key=$picture"
    set_macos_exports "$readers_export" "$picture_export"
    check_build_env "$readers" "$picture" absent
    check_build_env "$readers" "$picture" empty "$readers_key=" "$picture_key="
    check_build_env "$readers" "$picture" readers-only "$ambient_readers"
    check_build_env "$readers" "$picture" picture-only "$ambient_picture"
    check_build_env "$readers" "$picture" combined "$ambient_readers" "$ambient_picture" "$ambient_commands" "$ambient_photoshop" "$ambient_changes" "$ambient_notes" "$ambient_source"
  done
done
set_macos_exports '' ''

# A source export enters the ancestry guard; an ambient value cannot bind it.
bind_at() {
  awk -v anchor="$1" -v binding="$2" '
    { print }
    $0 == anchor { print binding }
  ' scripts/release-build.sh > replacement
  mv replacement scripts/release-build.sh
  git add scripts/release-build.sh
  git commit -qm 'Bind a review in the fixture'
}
source_anchor='# The Mail source binding line goes directly below this line.'
for malformed_source in mail-source-ci "notes-review/v1@$review_commit"; do
  bind_at "$source_anchor" "export $source_key=$malformed_source"
  refuses "$source_key must have the form mail-source-review/v1@"
  set_macos_exports '' ''
done
bind_at "$source_anchor" "export $source_key=mail-source-review/v1@$later_commit"
refuses "$source_key (mail-source-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' ''
mail_source="mail-source-review/v1@$review_commit"
bind_at "$source_anchor" "export $source_key=$mail_source"
accepts 'preflight-reached (<unset>)'
check_build_env '<unset>' '<unset>' 'Mail source' "$ambient_source"
checks=$((checks + 1))
if [[ $(release_build --mail-events-bound) != yes || $(release_build --app-commands-bound) != yes ]]; then
  printf 'Expected the Mail source key to require signing for Apple Events\n' >&2
  failures=$((failures + 1))
fi
mail_source=''
set_macos_exports '' ''

photoshop_anchor='# The Photoshop export binding line goes directly below this line.'
bind_at "$photoshop_anchor" "export $photoshop_key=macos-photoshop-export-review/v1@$later_commit"
refuses "$photoshop_key (macos-photoshop-export-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' ''
bind_at "$photoshop_anchor" "export $photoshop_key=photoshop-export-ci"
refuses "$photoshop_key (photoshop-export-ci) must end in @<commit sha>"
set_macos_exports '' ''
bind_at "$photoshop_anchor" "export $photoshop_key=macos-photoshop-export-review/v1@$review_commit"
accepts 'preflight-reached (<unset>)'
set_macos_exports '' ''

# A build with only the Photoshop key needs the entitlement but no Mail key.
photoshop="macos-photoshop-export-review/v1@$review_commit"
bind_at "$photoshop_anchor" "export $photoshop_key=$photoshop"
check_build_env '<unset>' '<unset>' Photoshop "$ambient_commands" "$ambient_photoshop"
checks=$((checks + 1))
if [[ $(release_build --app-commands-bound) != yes || $(release_build --mail-events-bound) != no ]]; then
  printf 'Expected the Photoshop key alone to require signing for Apple Events without enabling Mail\n' >&2
  failures=$((failures + 1))
fi
photoshop='<unset>'
set_macos_exports '' ''

# The Mail key lets the build send events to Mail and tells the signers to add
# the entitlement. Neither an ambient value nor a missing one counts.
set_mail_exports() {
  git show "$review_commit:scripts/release-build.sh" | awk -v commands="$1" '
    { print }
    $0 == "# The app commands binding line goes directly below this line." && commands != "" { print commands }
  ' > scripts/release-build.sh
  git add scripts/release-build.sh
  git commit --allow-empty -qm 'Set the fixture Mail review exports'
}
fixture_commands="macos-app-commands-review/v1@$review_commit"
for commands in '<unset>' "$fixture_commands"; do
  commands_export='' wanted=no
  [[ $commands == '<unset>' ]] || { commands_export="export $commands_key=$commands"; wanted=yes; }
  set_mail_exports "$commands_export"
  accepts 'preflight-reached (<unset>)'
  check_build_env '<unset>' '<unset>' Mail "$ambient_commands"
  checks=$((checks + 1))
  status=0
  output=$(PATH="$release_path" HOME="$scratch/machine-home" release_build --mail-events-bound 2>&1) || status=$?
  if [[ $status != 0 || $output != "$wanted" ]]; then
    printf 'Expected --mail-events-bound to say %s with the key %s, got status %s:\n%s\n' \
      "$wanted" "$commands" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
done
commands='<unset>'
set_mail_exports "export $commands_key=macos-app-commands-review/v1@$later_commit"
refuses "$commands_key (macos-app-commands-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' ''
bind_at '# Organizer changes review binding (leave unbound until reviewed).' \
  "export $changes_key=organizer-changes-review/v1@$later_commit"
refuses "$changes_key (organizer-changes-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' ''
bind_at '# The Notes binding line goes directly below this line.' \
  "export $notes_key=notes-review/v1@$later_commit"
refuses "$notes_key (notes-review/v1@$later_commit) does not name an ancestor"
set_macos_exports '' ''

# Only the argument stage.sh passes names the agent that may drive the desktop
# app's review copy. The variable alone never reaches the compiler, and a build
# whose library reports another agent than the one asked for is refused.
check_driver() {
  local expected_status=$1 expected=$2 output status=0
  shift 2
  checks=$((checks + 1))
  output=$(PATH="$scratch/review-cargo:$release_path" HOME="$scratch/machine-home" \
    CEREBELLUM_REVIEW_COPY_DRIVER=agent_5ca1ab1e \
    release_build --output-dir "$scratch/review-output" "$@" 2>&1) || status=$?
  if [[ $status != "$expected_status" || $output != *"$expected"* ]]; then
    printf 'Expected status %s and %q from a release build with arguments [%s], got status %s:\n%s\n' \
      "$expected_status" "$expected" "$*" "$status" "$output" >&2
    failures=$((failures + 1))
  fi
  rm -f -- "$scratch/review-output/"ck-*
}
check_driver 0 'review copy driver: none'
check_driver 0 'review copy driver: agent_00000001' --review-copy-driver agent_00000001
check_driver 1 'usage: release-build.sh' --review-copy-driver ''
printf 'agent_00000002\n' > "$scratch/reported-driver"
check_driver 1 'the build does not report "review copy driver: none"'
check_driver 1 'the build does not report "review copy driver: agent_00000001"' \
  --review-copy-driver agent_00000001
rm "$scratch/reported-driver"
checks=$((checks + 1))
workflows=$here/../.github/workflows
if [[ ! -f $workflows/release.yml ]] ||
   grep -rnE -e '--review-copy-driver|CEREBELLUM_REVIEW_COPY_DRIVER' "$workflows"; then
  echo 'Expected release.yml, and no workflow that names an agent for the review copy' >&2
  failures=$((failures + 1))
fi

# Neither check of a release for test code relies on the other: the first two groups
# below have clean programs or a clean feature list.
expect_release() {
  local label=$1 wanted=$2 expected=$3 calls=$4 output status=0 seen
  checks=$((checks + 1))
  : > "$scratch/cargo-calls"
  output=$(
    export PATH="$scratch/review-cargo:$release_path" HOME="$scratch/machine-home"
    if [[ -n ${release_assignment-} ]]; then export "${release_assignment?}"; fi
    release_build "${release_arguments[@]}" 2>&1
  ) || status=$?
  # What ran, without repeats: a refused feature list or key leaves no build.
  seen=$(uniq "$scratch/cargo-calls" | tr '\n' ' ')
  if [[ $status != "$wanted" || $output != *"$expected"* || $seen != "${calls:+$calls }" ]] ||
     { [[ $wanted != 0 ]] && [[ -n $(ls -A "$scratch/review-output") ]]; }; then
    printf 'Expected %s to end with status %s, %q and the Cargo calls [%s], got status %s, [%s]:\n%s\n' \
      "$label" "$wanted" "$expected" "$calls" "$status" "$seen" "$output" >&2
    failures=$((failures + 1))
  fi
  rm -rf -- "$scratch/review-output/"*
}
release_arguments=(--output-dir "$scratch/review-output")
expect_release 'an ordinary program' 0 'release binaries' '-vV tree build run'
for state in marked:PERMISSIONS marked:DESKTOP marked:AGENT_DATA missing empty folder unreadable; do
  # Root reads a file without any permission, so there this case proves nothing.
  if [[ $state == unreadable && $(id -u) == 0 ]]; then
    echo 'NOT VERIFIED: an unreadable program (these tests run as root)'
    continue
  fi
  printf '%s\n' "$state" > "$scratch/program-state"
  case $state in
    marked:*) expected='/ck-cerebellum contains the fixtures for tests, so it must not ship.' ;;
    *) expected="/ck-cerebellum is missing or can't be read" ;;
  esac
  expect_release "a program that is $state" 1 "$expected" '-vV tree build run'
done
rm "$scratch/program-state"

# Plant one feature at a time in what the program is built from. The development
# dependencies above have all of them the whole time.
plant() {
  sed -i.bak "$1" Cargo.toml
  rm Cargo.toml.bak
  PATH="$release_path" CARGO_HOME="$scratch/lock-cargo" cargo generate-lockfile --offline
  git commit -qam 'Plant a dependency change'
}
unplant() {
  write_module_manifest
  PATH="$release_path" CARGO_HOME="$scratch/lock-cargo" cargo generate-lockfile --offline
  git commit -qam 'Remove the planted change'
}
normal_dependency='/^\[dependencies\]/,/^\[dev-dependencies\]/'
for planted in 'cerebellum-permissions test-support' 'cerebellum-permissions module-test-support' \
  'cerebellum-permissions desk-probe' 'cerebellum-core test-support' 'cerebellum-computer test-support' \
  'cerebellum-desktop test-support' 'cerebellum-desktop module-test-support' 'cerebellum-desktop desk-probe' \
  'cerebellum-browser test-support' 'cerebellum-chrome test-support' \
  'cerebellum-ability-service test-support' 'cerebellum-ability-service module-test-support' \
  'cerebellum-agent-data test-support'; do
  read -r package feature <<< "$planted"
  plant "${normal_dependency}s|\"crates/$package\"|&, features = [\"$feature\"]|"
  expected="$package has the feature $feature, which must not ship"
  release_arguments=(--check-features)
  expect_release "$planted in the feature check" 1 "$expected" '-vV tree'
  release_arguments=(--output-dir "$scratch/review-output")
  expect_release "$planted in a release" 1 "$expected" '-vV tree'
  unplant
done
release_arguments=(--check-features)
# Cargo lists the features for any system, so these run on every one.
for planted in 'aarch64-apple-darwin cerebellum-macos test-support' \
  'x86_64-unknown-linux-gnu cerebellum-linux atspi-test-support' \
  'aarch64-unknown-linux-gnu cerebellum-linux x11-test-support' \
  'x86_64-pc-windows-msvc cerebellum-windows spawn-test-fixtures'; do
  read -r tuple package feature <<< "$planted"
  printf '%s\n' "$tuple" > "$scratch/host-tuple"
  expect_release "the feature check of a clean workspace on $tuple" 0 'no test feature is on in the release' '-vV tree'
  plant "${normal_dependency}s|\"crates/$package\"|&, features = [\"$feature\"]|"
  expect_release "$feature of $package on $tuple" 1 "$package has the feature $feature, which must not ship" '-vV tree'
  unplant
done
rm "$scratch/host-tuple"
plant 's|^test-support = .*|default = ["test-support"]\ntest-support = []|'
expect_release "cerebellum's own test-support" 1 'cerebellum has the feature test-support, which must not ship' '-vV tree'
unplant
plant 's|^module-fixtures = .*|default = ["module-fixtures"]\nmodule-fixtures = []|'
expect_release "cerebellum's own module-fixtures" 1 'cerebellum has the feature module-fixtures, which must not ship' '-vV tree'
unplant
plant 's|^test-observer = .*|default = ["test-observer"]\ntest-observer = []|'
expect_release "cerebellum's own test-observer" 1 'cerebellum has the feature test-observer, which must not ship' '-vV tree'
unplant
plant 's|^\[dev-dependencies\]|[build-dependencies]\ncerebellum-core = { path = "crates/cerebellum-core", features = ["test-support"] }\n\n&|'
expect_release 'a test feature for a build script alone' 1 'cerebellum-core has the feature test-support, which must not ship' '-vV tree'
unplant
plant "${normal_dependency}s|\"crates/cerebellum-core\"|&, features = [\"test-support-notes\"]|"
expect_release 'a feature whose name only begins like a test feature' 0 'no test feature is on in the release' '-vV tree'
unplant
plant '/^cerebellum-permissions = /d;s|^test-support = .*|test-support = []|'
expect_release 'a release without the permission rules' 1 'cerebellum-permissions is not among the packages of the release' '-vV tree'
unplant
plant '/^cerebellum-desktop = /d;s|^test-support = .*|test-support = []|'
expect_release 'a release without the desktop library' 1 'cerebellum-desktop is not among the packages of the release' '-vV tree'
unplant
plant '/^cerebellum-browser = /d'
expect_release 'a release without the browser library' 1 'cerebellum-browser is not among the packages of the release' '-vV tree'
unplant
plant '/^cerebellum-chrome = /d'
expect_release 'a release without the Chrome library' 1 'cerebellum-chrome is not among the packages of the release' '-vV tree'
unplant
plant '/^cerebellum-ability-service = /d;s|^test-support = .*|test-support = []|'
expect_release 'a release without the ability service' 1 'cerebellum-ability-service is not among the packages of the release' '-vV tree'
unplant
expect_release 'the feature check of a clean workspace' 0 'no test feature is on in the release' '-vV tree'

# The values of review keys with which a test build keeps the fixtures for tests.
# The compiler reads them from the table that the build script uses, so a new one is
# checked here too. None may enter a release: the script refuses each where it takes
# the key from, before Cargo builds anything. In the caller's environment a key that
# only the script may bind is ignored instead.
cat > "$scratch/test-inputs.rs" <<EOF
#[allow(dead_code)]
#[path = "$here/../crates/cerebellum-permissions/fixture_request.rs"]
mod fixture_request;
fn main() {
    for (key, value) in fixture_request::TEST_INPUTS {
        println!("{key}={value}");
    }
}
EOF
PATH="$release_path" rustc --edition=2021 "$scratch/test-inputs.rs" -o "$scratch/test-inputs"
test_inputs=()
while IFS= read -r line; do test_inputs+=("$line"); done < <("$scratch/test-inputs")
checks=$((checks + 1))
if [[ ${#test_inputs[@]} != 21 || $(printf '%s\n' "${test_inputs[@]}" | sort -u | grep -c .) != 21 ]]; then
  printf 'Expected the 21 approved test values of review keys, got %s:\n%s\n' \
    "${#test_inputs[@]}" "${test_inputs[*]}" >&2
  failures=$((failures + 1))
fi
release_arguments=(--output-dir "$scratch/review-output")
unbound=$(preflight LANG=POSIX 2>&1)
for test_input in "${test_inputs[@]}"; do
  name=${test_input%%=*}
  refusal="error: $name (${test_input#*=}) must end in @<commit sha>."
  if is_caller_key "$name"; then
    release_assignment=$test_input
  else
    accepts "$unbound" LANG=POSIX "$test_input"
    set_macos_exports "export $test_input" ''
  fi
  if [[ $name == "$source_key" ]]; then
    expect_release "the test value $test_input" 1 \
      "error: $source_key must have the form mail-source-review/v1@<7–40 lowercase hex digits>." ''
  elif [[ $test_input == "$commands_key=app-commands-ci" ]]; then
    expect_release "the test value $test_input" 1 \
      'error: the app commands test review key cannot be used for release.' '-vV'
  else
    expect_release "the test value $test_input" 1 "$refusal" '-vV'
  fi
  unset release_assignment
  if ! is_caller_key "$name"; then set_macos_exports '' ''; fi
done

# Settings of the local repository must not hide a new file, or make another commit
# an ancestor of the build.
settings_hide() {
  if ! "$@"; then
    printf 'This fixture does not mislead Git: %s\n' "$*" >&2
    failures=$((failures + 1))
  fi
}
git checkout-index --all --prefix="$scratch/elsewhere/"
git config core.worktree "$scratch/elsewhere"
printf 'new\n' > crates/new-build-input
settings_hide test -z "$(git status --porcelain)"
refuses 'release builds require a clean Git worktree'
rm crates/new-build-input
accepts 'preflight-reached (<unset>)'
git config --unset core.worktree
head=$(git rev-parse HEAD)
git replace --graft "$head" "$later_commit"
settings_hide git merge-base --is-ancestor "$later_commit" HEAD
refuses "$key (linux-user-browser-review/v1@$later_commit) does not name an ancestor" \
  "$key=linux-user-browser-review/v1@$later_commit"
git replace -d "$head" > /dev/null
git worktree add -q --detach "$scratch/linked" HEAD
cd "$scratch/linked"
accepts 'preflight-reached (<unset>)'
cd "$scratch/repo"
git worktree remove "$scratch/linked"

# Changing only the capture SHA disqualifies the key from the ancestry
# exception, which is tied to the exact historical name and value.
# The pattern and replacement live in variables: Bash 3.2 (macOS) keeps a
# backslash written inside a ${var/pattern/replacement} replacement.
old_capture='cerebellum-capture-review/v1@cb1f669"'
new_capture="cerebellum-capture-review/v1@$later_commit\""
while IFS= read -r line; do
  printf '%s\n' "${line/$old_capture/$new_capture}"
done < scripts/release-build.sh > replacement
mv replacement scripts/release-build.sh
git add scripts/release-build.sh
git commit -qm 'Change capture key'
refuses "CEREBELLUM_CAPTURE_REVIEW_REVISION (cerebellum-capture-review/v1@$later_commit) does not name an ancestor"

[[ $failures == 0 ]] || exit 1
echo "Release review keys: $checks cases passed"
finished=1
