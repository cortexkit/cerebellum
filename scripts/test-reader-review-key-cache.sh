#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT

# Use the real build script in a small Cargo workspace so this checks Cargo's
# cached build-script output, not just a fresh invocation of its stale check.
mkdir "$scratch/repo"
cd "$scratch/repo"
# The build script's reviewed paths include .github/workflows/release.yml;
# Cargo reruns a build script on every build while a watched path is missing.
cp -R "$here/../crates" "$here" "$here/../.github" "$here/../engram-catalog.json" .
cat > Cargo.toml <<'EOF'
[workspace]
members = ["crates/cerebellum", "crates/cerebellum-ability-fda", "crates/cerebellum-ability-pim"]
resolver = "2"
EOF
cat > crates/cerebellum/Cargo.toml <<'EOF'
[package]
name = "reader-key-fixture"
version = "0.0.0"
edition = "2021"
[lib]
path = "fixture.rs"
EOF
cat > crates/cerebellum/fixture.rs <<'EOF'
#[cfg(not(macos_ability_readers_reviewed))]
compile_error!("the fixture did not bind the reader review key");
EOF
for role in fda pim; do
  cat > "crates/cerebellum-ability-$role/Cargo.toml" <<EOF
[package]
name = "cerebellum-ability-$role"
version = "0.0.0"
edition = "2021"
autobins = false
autolib = false
[features]
desk-probe = []
[[bin]]
name = "ck-cerebellum-$role"
path = "fixture.rs"
EOF
  printf 'fn main() {}\n' > "crates/cerebellum-ability-$role/fixture.rs"
done
printf '/build-output/\n' > .gitignore
cargo generate-lockfile --offline --quiet
git init -q
git config user.name 'Reader review fixture'
git config user.email 'reader-review@example.invalid'
git add .
git commit -qm 'Reviewed reader fixture'
key="fixture@$(git rev-parse HEAD)"
reader_build() {
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="$key" \
    cargo check --target-dir "$PWD/build-output" --lib --offline --locked --verbose "$@"
}
reject_stale_reader_build() {
  local description=$1 output
  shift
  if output=$(reader_build "$@" 2>&1) || [[ $output != *'the key is stale'* ]]; then
    printf 'Expected the warmed reader build to reject %s as stale:\n%s\n' "$description" "$output" >&2
    exit 1
  fi
}
reader_build
warm=$(reader_build 2>&1)
if [[ $warm != *'Fresh reader-key-fixture'* ]]; then
  printf 'The reader build did not reuse the cached build script:\n%s\n' "$warm" >&2
  exit 1
fi
page=crates/cerebellum-ability/src/page.rs
printf '\n// unstaged edit\n' >> "$page"
reject_stale_reader_build 'the unstaged shared paging edit'
git add "$page"
reject_stale_reader_build 'the staged shared paging edit'
git commit -qm 'Unreviewed paging edit'
reject_stale_reader_build 'a change committed after the review'
key="fixture@$(git rev-parse HEAD)"
reader_build
added=crates/cerebellum-ability/src/fixture_untracked.rs
printf '// untracked reader source\n' > "$added"
reject_stale_reader_build 'the untracked file in the reviewed source directory'
rm -- "$added"
reader_build
ignored=crates/cerebellum-ability/src/ignored_reader.rs
printf '/%s\n' "$ignored" > .git/info/exclude
printf '// ignored reader source\n' > "$ignored"
reject_stale_reader_build 'the ignored file in the reviewed source directory'
rm -- "$ignored"
reader_build
identity=crates/cerebellum-core/src/identity.rs
printf '\n// unstaged shared identity edit\n' >> "$identity"
reject_stale_reader_build 'the unstaged shared identity edit'
git restore -- "$identity"

reader_build --release
printf 'new workspace toolchain input\n' > rust-toolchain.fixture
reject_stale_reader_build 'the untracked workspace toolchain input' --release
rm rust-toolchain.fixture

helper_build() {
  local role=$1
  shift
  cargo check --target-dir "$PWD/build-output" --release --offline --locked \
    -p "cerebellum-ability-$role" --bin "ck-cerebellum-$role" "$@"
}
helper_build fda
helper_build pim

failures=0
expect_refused() {
  local label=$1 expected=$2 output
  shift 2
  if output=$("$@" 2>&1) || [[ $output != *"$expected"* ]]; then
    printf 'FAIL %s: expected refusal containing %q:\n%s\n' "$label" "$expected" "$output" >&2
    failures=$((failures + 1))
  else
    printf 'ok   %s\n' "$label"
  fi
}

for config in \
  .cargo/config.toml \
  .CARGO/config.toml \
  .Cargo/CONFIG.TOML \
  crates/cerebellum-ability-pim/.cargo/config; do
  mkdir -p "$(dirname "$config")"
  printf '[build]\n' > "$config"
  git add "$config"
  git commit -qm 'Add Cargo configuration'
  key="fixture@$(git rev-parse HEAD)"
  refusal='release builds refuse repository Cargo config:'
  expect_refused "cerebellum with $config" "$refusal" reader_build --release
  expect_refused "FDA helper with $config" "$refusal" helper_build fda
  expect_refused "PIM helper with $config" "$refusal" helper_build pim
  git rm -q "$config"
  git commit -qm 'Remove Cargo configuration'
done

# Exercise the shell script's own refusal, not only the build scripts it
# invokes. A crate-level extensionless config is invisible to the ancestor
# probes, so this case specifically defends the repository find expression.
script_config=crates/cerebellum-ability-pim/.cargo/config
mkdir -p "$(dirname "$script_config")"
printf '[build]\n' > "$script_config"
git add "$script_config"
git commit -qm 'Add config for release script refusal'
mkdir "$scratch/cargo-stub" "$scratch/cargo-home" "$scratch/home"
cat > "$scratch/cargo-stub/cargo" <<'EOF'
#!/bin/sh
echo 'cargo must not run before the release config refusal' >&2
exit 99
EOF
chmod +x "$scratch/cargo-stub/cargo"
release_preflight() {
  PATH="$scratch/cargo-stub:$PATH" HOME="$scratch/home" CARGO_HOME="$scratch/cargo-home" \
    RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER='' \
    "$@" bash scripts/release-build.sh --preflight
}
expect_refused 'release-build.sh with crate Cargo config' \
  "release builds refuse repository Cargo config: ./$script_config" release_preflight env
git rm -q "$script_config"
git commit -qm 'Remove release script config fixture'

mkdir .CARGO
printf '[build]\n' > .CARGO/CONFIG.TOML
expect_refused 'release-build.sh with case-variant Cargo config' \
  "$refusal" release_preflight env
rm -r .CARGO

printf '[build]\n' > "$scratch/cargo-home/config.toml"
expect_refused 'release-build.sh with CARGO_HOME config' \
  'cargo-home/config.toml' release_preflight env
rm "$scratch/cargo-home/config.toml"

mkdir "$scratch/home/.cargo" "$scratch/.cargo"
printf '[build]\n' > "$scratch/home/.cargo/config"
expect_refused 'release-build.sh with default Cargo home config' \
  'home/.cargo/config' release_preflight env -u CARGO_HOME
rm "$scratch/home/.cargo/config"
printf '[build]\n' > "$scratch/.cargo/config.toml"
expect_refused 'release-build.sh with ancestor Cargo config' \
  "$scratch/.cargo/config.toml" release_preflight env
rm "$scratch/.cargo/config.toml"

for wrapper in RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CARGO_BUILD_RUSTC_WRAPPER CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER; do
  expect_refused "release-build.sh with $wrapper" \
    "release builds refuse compiler wrapper $wrapper." release_preflight env "$wrapper=not-a-release-compiler"
done

release_config_arg() {
  PATH="$scratch/cargo-stub:$PATH" HOME="$scratch/home" CARGO_HOME="$scratch/cargo-home" \
    RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER='' \
    bash scripts/release-build.sh --preflight "$@"
}
expect_refused 'release-build.sh with --config value' \
  'release builds accept no --config arguments' release_config_arg --config 'build.rustflags=[]'
expect_refused 'release-build.sh with --config=value' \
  'release builds accept no --config arguments' release_config_arg '--config=build.rustflags=[]'

effective_desk_probe() {
  CARGO_ENCODED_RUSTFLAGS=$'--cfg\x1ffeature="desk-probe"' helper_build fda
}
expect_refused 'FDA helper with effective desk-probe cfg' 'desk-probe pairs this helper' effective_desk_probe

key="fixture@$(git rev-parse HEAD)"
reader_build --release
printf '\n' >> engram-catalog.json
git add engram-catalog.json
git commit -qm 'Unreviewed backup catalog edit'
expect_refused 'committed backup catalog edit' 'the key is stale' reader_build --release

if [ "$failures" -ne 0 ]; then exit 1; fi
echo 'Reader build review key cache: source, toolchain, catalog, Cargo configs and the effective FDA probe cfg checked'
finished=1
