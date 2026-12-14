#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT

# Use the real build script in a small Cargo workspace so this checks Cargo's
# cached build-script output, not just a fresh invocation of its stale check.
cd "$scratch"
# The build script's reviewed paths include .github/workflows/release.yml;
# Cargo reruns a build script on every build while a watched path is missing.
cp -R "$here/../crates" "$here" "$here/../.github" .
cat > Cargo.toml <<'EOF'
[workspace]
members = ["crates/cerebellum"]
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
echo 'Reader build review key cache: unstaged, staged, committed, untracked and ignored changes refused; shared identity and new release toolchain inputs covered'
finished=1
