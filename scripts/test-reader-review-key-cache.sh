#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
unset CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION \
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION \
  CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION

# Use the real build script in a small Cargo workspace so this checks Cargo's
# cached build-script output, not just a fresh invocation of its stale check.
mkdir "$scratch/repo"
cd "$scratch/repo"
# The build script's reviewed paths include .github/workflows/release.yml;
# Cargo reruns a build script on every build while a watched path is missing.
cp -R "$here/../crates" "$here" "$here/../.github" "$here/../engram-catalog.json" .
# A release branch may carry the binding lines of the four keys that name a
# reviewed commit. The fixture binds its own in those places, so start without them.
grep -v -E '^export CEREBELLUM_(MACOS_ABILITY_READERS|MACOS_PICTURE_TEXT|APP_COMMANDS|PHOTOSHOP_EXPORT|MAIL_SOURCE)_REVIEW_REVISION=' \
  "$here/release-build.sh" > scripts/release-build.sh
cat > Cargo.toml <<'EOF'
[workspace]
members = ["crates/cerebellum", "crates/cerebellum-ability-fda", "crates/cerebellum-ability-pim", "crates/cerebellum-ability-service", "crates/cerebellum-browser", "crates/cerebellum-chrome", "crates/cerebellum-desktop", "crates/cerebellum-permissions"]
resolver = "2"
EOF
cat > crates/cerebellum/Cargo.toml <<'EOF'
[package]
name = "reader-key-fixture"
version = "0.0.0"
edition = "2021"
[features]
desk-probe = []
test-support = []
module-fixtures = []
ability-agreement = ["dep:cerebellum-ability-service"]
[lib]
path = "fixture.rs"
[dependencies]
cerebellum-ability-service = { path = "../cerebellum-ability-service", optional = true }
[build-dependencies]
cortexkit-windows-program-info = { path = "../program-info-stand-in" }
EOF
mkdir -p crates/program-info-stand-in
cat > crates/program-info-stand-in/Cargo.toml <<'EOF'
[package]
name = "cortexkit-windows-program-info"
version = "0.0.0"
edition = "2021"
[lib]
path = "../../scripts/lib/windows-program-info-stand-in.rs"
EOF
cat > crates/cerebellum/fixture.rs <<'EOF'
#[cfg(all(not(macos_ability_readers_reviewed), not(feature = "module-fixtures")))]
compile_error!("the fixture did not bind the reader review key");
#[cfg(feature = "ability-agreement")]
mod ability_review_agreement;
EOF
cat > crates/cerebellum-ability-service/Cargo.toml <<'EOF'
[package]
name = "cerebellum-ability-service"
version = "0.0.0"
edition = "2021"
autotests = false
[features]
test-support = []
module-test-support = []
[lib]
path = "fixture.rs"
EOF
printf '#[path = "src/review_flags.rs"]\npub mod review_flags;\n' > crates/cerebellum-ability-service/fixture.rs
cat > crates/cerebellum-permissions/Cargo.toml <<'EOF'
[package]
name = "cerebellum-permissions"
version = "0.0.0"
edition = "2021"
autotests = false
[features]
desk-probe = []
module-test-support = []
test-support = []
[lib]
path = "fixture.rs"
EOF
: > crates/cerebellum-permissions/fixture.rs
cat > crates/cerebellum-desktop/Cargo.toml <<'EOF'
[package]
name = "cerebellum-desktop"
version = "0.0.0"
edition = "2021"
autotests = false
[features]
desk-probe = []
module-test-support = []
test-support = []
[lib]
path = "fixture.rs"
EOF
: > crates/cerebellum-desktop/fixture.rs
cat > crates/cerebellum-browser/Cargo.toml <<'EOF'
[package]
name = "cerebellum-browser"
version = "0.0.0"
edition = "2021"
autotests = false
[features]
test-support = []
[lib]
path = "fixture.rs"
EOF
: > crates/cerebellum-browser/fixture.rs
cat > crates/cerebellum-chrome/Cargo.toml <<'EOF'
[package]
name = "cerebellum-chrome"
version = "0.0.0"
edition = "2021"
autotests = false
[features]
test-support = []
[lib]
path = "fixture.rs"
EOF
: > crates/cerebellum-chrome/fixture.rs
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
build_output="$PWD/build-output"
ambient_build="$scratch/ambient-build"
reader_build() {
  CARGO_BUILD_BUILD_DIR="$build_output" CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="$key" \
    cargo check --color never --target-dir "$build_output" -p reader-key-fixture --lib --offline --locked --verbose "$@"
}
reject_stale_reader_build() {
  local description=$1 output
  shift
  if output=$(reader_build "$@" 2>&1) || [[ $output != *'the key is stale'* ]]; then
    printf 'Expected the warmed reader build to reject %s as stale:\n%s\n' "$description" "$output" >&2
    exit 1
  fi
}
CARGO_BUILD_BUILD_DIR="$ambient_build" reader_build
if [[ -e $ambient_build || ! -d $build_output/debug/build ]]; then
  echo 'The reader build did not keep its build-script artifacts in its fixture target.' >&2
  exit 1
fi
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

# Binding the key writes its export line into the reviewed release-build.sh
# after the reviewed commit, directly below the anchor comment. That one line
# there must not make the key stale, unstaged, staged or committed; the same
# line anywhere else, or any other edit to the script, still does.
release_script=scripts/release-build.sh
binding="export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@${key##*@}"
anchor='# The readers binding line goes directly below this line.'
unbound="$scratch/unbound-release-build.sh"
cp "$release_script" "$unbound"
# Write the unbound script back with <line> directly below the anchor.
bind_below_anchor() {
  awk -v anchor="$anchor" -v line="$1" '{ print } $0 == anchor { print line }' \
    "$unbound" > "$release_script"
  if ! grep -Fqx -- "$1" "$release_script"; then
    echo "release-build.sh has no anchor line to bind the readers key below." >&2
    exit 1
  fi
}
bind_below_anchor "$binding"
reader_build
git add "$release_script"
reader_build
git commit -qm 'Bind the readers key'
reader_build
printf 'echo unreviewed\n' >> "$release_script"
reject_stale_reader_build 'another release script line beside the binding line'
git restore -- "$release_script"
bind_below_anchor "$binding; echo unreviewed"
reject_stale_reader_build 'a command appended to the binding line'
git restore -- "$release_script"
{ cat "$unbound"; printf '%s\n' "$binding"; } > "$release_script"
reject_stale_reader_build 'the binding line at the end of the script, away from the anchor'
git restore -- "$release_script"
reader_build

reader_build --release
printf 'new workspace toolchain input\n' > rust-toolchain.fixture
reject_stale_reader_build 'the untracked workspace toolchain input' --release
rm rust-toolchain.fixture

helper_build() {
  local role=$1
  shift
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --target-dir "$build_output" --release --offline --locked \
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
# Preflight compiles the shared scanner with rustc. If Cargo was launched via
# rustup, use the selected toolchain directly with the fixture's isolated HOME.
release_path="$PATH"
if toolchain_rustc=$(rustup which rustc 2>/dev/null); then
  release_path="$(dirname "$toolchain_rustc"):$PATH"
fi
release_preflight() {
  PATH="$scratch/cargo-stub:$release_path" HOME="$scratch/home" \
    release_build --preflight "$@"
}
source scripts/release/clean-env.sh
expect_refused 'release-build.sh with crate Cargo config' \
  "release builds refuse repository Cargo config: $script_config" release_preflight
git rm -q "$script_config"
git commit -qm 'Remove release script config fixture'

mkdir .CARGO
printf '[build]\n' > .CARGO/CONFIG.TOML
expect_refused 'release-build.sh with case-variant Cargo config' \
  "$refusal" release_preflight
rm -r .CARGO

# Build in a fresh target so Cargo cannot reuse a build-script result from
# before the machine-level config was installed.
key="fixture@$(git rev-parse HEAD)"
release_builds_accept_machine_config() {
  local build_output="$build_output/$1"
  # Let the file supply the ambient build-dir, not the runner's environment.
  (unset CARGO_BUILD_BUILD_DIR; reader_build --release; helper_build fda; helper_build pim)
  if [[ -e $ambient_build || ! -d $build_output/release/build ]]; then
    echo "The $1 config redirected the fixture's build-script artifacts." >&2
    exit 1
  fi
  printf 'ok   build scripts with %s config\n' "$1"
}

printf '[build]\nbuild-dir = "%s"\n' "$ambient_build" > "$scratch/cargo-home/config.toml"
CARGO_HOME="$scratch/cargo-home" release_builds_accept_machine_config CARGO_HOME
rm "$scratch/cargo-home/config.toml"

mkdir "$scratch/.cargo"
printf '[build]\nbuild-dir = "%s"\n' "$ambient_build" > "$scratch/.cargo/config.toml"
expect_refused 'release-build.sh with ancestor Cargo config' \
  "release builds refuse ancestor Cargo config: $scratch/.cargo/config.toml" release_preflight
release_builds_accept_machine_config ancestor
rm "$scratch/.cargo/config.toml"

expect_refused 'release-build.sh with --config value' \
  'usage: release-build.sh' release_preflight --config 'build.rustflags=[]'
expect_refused 'release-build.sh with --config=value' \
  'usage: release-build.sh' release_preflight '--config=build.rustflags=[]'

effective_desk_probe() {
  CARGO_ENCODED_RUSTFLAGS=$'--cfg\x1ffeature="desk-probe"' "$@"
}
expect_refused 'FDA helper with effective desk-probe cfg' 'desk-probe pairs this helper' effective_desk_probe helper_build fda

key="fixture@$(git rev-parse HEAD)"
reader_build --features desk-probe
reader_build --profile test --features desk-probe
desk_refusal='desk-probe must not be used in a cerebellum release build'
expect_refused 'cerebellum release with desk-probe feature' "$desk_refusal" \
  reader_build --release --features desk-probe
expect_refused 'cerebellum release with effective desk-probe cfg' "$desk_refusal" \
  effective_desk_probe reader_build --release

reader_build --release
printf '\n' >> engram-catalog.json
git add engram-catalog.json
git commit -qm 'Unreviewed backup catalog edit'
expect_refused 'committed backup catalog edit' 'the key is stale' reader_build --release

# Exercise the same pair of exports against both production build guards in
# this disposable workspace. The fixture never builds the real tools.
picture_anchor='# macOS picture-text review binding (leave unbound until reviewed).'
cat "$unbound" > "$release_script"
cat >> crates/cerebellum/fixture.rs <<'EOF'
// The app command rows further down bind the readers without the picture key.
#[cfg(all(target_os = "macos", not(macos_picture_text_reviewed), not(no_picture_key_here)))]
compile_error!("the paired fixture did not bind the picture review key");
#[cfg(all(not(target_os = "macos"), macos_picture_text_reviewed))]
compile_error!("the picture review key admitted another platform");
EOF
git config core.filemode true
chmod +x "$release_script"
git add "$release_script" crates/cerebellum/fixture.rs
git commit -qm 'Review the unbound pair'
tip=$(git rev-parse HEAD)
key="macos-ability-readers-review/v1@$tip"
picture="macos-picture-text-review/v1@$tip"
cp "$release_script" "$unbound"
awk -v a="$anchor" -v b="$picture_anchor" -v r="$key" -v p="$picture" '
  {print}
  $0 == a { print "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=" r }
  $0 == b { print "export CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION=" p }
' "$unbound" > "$release_script"
git add "$release_script"
git commit -qm 'Bind both fixture reviews'
bound_tip=$(git rev-parse HEAD)
paired_build() {
  CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION="$picture" reader_build --release
}
paired_build
# Only the picture review covers the whole scripts directory. Even a target
# that cannot activate picture text must reject a stale pair.
printf 'unreviewed\n' > scripts/fixture-picture-only
# The refusal names the file, so a leftover isn't mistaken for a source change.
expect_refused 'picture-only change in a paired build' \
  'while they do: ?? scripts/fixture-picture-only' paired_build
rm scripts/fixture-picture-only
paired_build
picture="macos-picture-text-review/v1@$bound_tip"
expect_refused 'two different active review revisions' 'both macOS reviews must name the same revision' paired_build
abbrev=$(git rev-parse --short=7 "$tip")
picture="macos-picture-text-review/v1@$abbrev"
expect_refused 'two spellings of the same review revision' 'both macOS reviews must name the same revision' paired_build
picture="macos-picture-text-review/v1@$tip"

unknown=0000000000000000000000000000000000000000
key="macos-ability-readers-review/v1@$unknown" picture="macos-picture-text-review/v1@$unknown" \
  expect_refused 'paired unknown review revision' 'names an unknown or ambiguous commit' paired_build
descendant=$(git commit-tree 'HEAD^{tree}' -p "$bound_tip" -m 'Not an ancestor of the build')
key="macos-ability-readers-review/v1@$descendant" picture="macos-picture-text-review/v1@$descendant" \
  expect_refused 'paired non-ancestor review revision' 'is not an ancestor of the commit being built' paired_build

invalid_utf8=$(printf '\377')
key="$invalid_utf8" expect_refused 'non-UTF-8 readers value in a paired build' \
  'CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION must be UTF-8' paired_build
picture="$invalid_utf8" expect_refused 'non-UTF-8 picture value in a paired build' \
  'CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION must be UTF-8' paired_build
paired_build

# Change only one release script copy at a time: working tree, index, then HEAD.
printf '\n' >> "$release_script"
expect_refused 'working copy edit beside both binding lines' 'the key is stale' paired_build
git add "$release_script"
git restore --source=HEAD -- "$release_script"
expect_refused 'index-only edit beside both binding lines' 'the key is stale' paired_build
git commit -qm 'Keep the unreviewed script only in HEAD'
git restore --source="$bound_tip" --staged --worktree -- "$release_script"
expect_refused 'HEAD-only edit beside both binding lines' 'the key is stale' paired_build
git reset -q --hard "$bound_tip"

chmod -x "$release_script"
expect_refused 'release script executable mode changed' 'its mode or type changed' paired_build
git restore -- "$release_script"
cp "$release_script" "$scratch/paired-script"
rm "$release_script"
ln -s "$scratch/paired-script" "$release_script"
expect_refused 'release script replaced with a symlink to the same bytes' 'its mode or type changed' paired_build
git restore -- "$release_script"

# Git's status and diff say nothing about a changed file with one of these flags.
# Only the picture review covers the second file.
for flag in assume-unchanged skip-worktree; do
  for marked in "reader $identity" 'picture-text scripts/fast-gate.sh'; do
    file=${marked#* }
    git update-index --"$flag" "$file"
    printf '\n// hidden edit\n' >> "$file"
    expect_refused "$file marked $flag" \
      "${marked%% *} index has entries Git cannot treat as ordinary tracked files" paired_build
    git update-index --"no-$flag" "$file"
    git restore -- "$file"
  done
done
paired_build

# The keys of the Mail commands and of Photoshop export cover the same paths as
# the readers key. Their reviews can be later ones than that of the readers and
# picture-text keys bound in the same build.
commands_key='' commands=''
commands_build() {
  (export "$commands_key=$commands"; paired_build)
}
# Write the line that binds the current key directly below <anchor>.
bind_commands_line() {
  awk -v a="$1" -v line="export $commands_key=$commands" '
    {print}
    $0 == a { print line }
  ' "$release_script" > "$scratch/commands-script"
  cat "$scratch/commands-script" > "$release_script"
  grep -Fqx -- "export $commands_key=$commands" "$release_script"
}
check_commands_key() {
  local label=$1 form=$2 test_value=$3 other_form=$4 anchor=$5 subject=$6 source=$7
  local unreviewed malformed
  commands_key=$8
  commands="$form$bound_tip"
  commands_build
  for unreviewed in "$test_value" desk-check-only/fixture; do
    (export "$commands_key=$unreviewed" "CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION=$picture"
      reader_build)
    commands="$unreviewed" expect_refused "$label key $unreviewed in a release build" \
      'must not be used in a release build' commands_build
  done
  for malformed in x "${form/v1/v2}$bound_tip" "$other_form$bound_tip" "$bound_tip" "$commands "; do
    commands="$malformed" expect_refused "$label key '$malformed'" \
      "$commands_key: must have the form $form" commands_build
  done
  commands="$form$unknown" expect_refused "unknown $label review revision" \
    'names an unknown or ambiguous commit' commands_build
  commands="$form$descendant" expect_refused "non-ancestor $label review revision" \
    'is not an ancestor of the commit being built' commands_build

  bind_commands_line "$anchor"
  git add "$release_script"
  git commit -qm "Bind the $label fixture review"
  commands_build
  expect_refused "the $label binding line in a build without the key" 'the key is stale' paired_build
  printf '\necho unreviewed\n' >> "$release_script"
  expect_refused "release script edit beside the $label binding line" \
    "$commands_key ($commands): scripts/release-build.sh changed after" commands_build
  git restore --source="$bound_tip" -- "$release_script"
  printf 'export %s=%s\n' "$commands_key" "$commands" >> "$release_script"
  expect_refused "the $label binding line at the end of the script" \
    "$commands_key ($commands): scripts/release-build.sh changed after" commands_build
  git restore -- "$release_script"

  printf '\n// unreviewed edit\n' >> "$source"
  expect_refused "uncommitted $label source edit" \
    "$commands_key ($commands): the reviewed $subject paths hold files that differ" commands_build
  git commit -qam "Unreviewed $label edit"
  expect_refused "committed $label source edit" \
    "$commands_key ($commands): the reviewed $subject paths changed after" commands_build
  git reset -q --hard "$bound_tip"
}
mail_key=CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
mail_form='macos-app-commands-review/v1@'
mail_anchor='# The app commands binding line goes directly below this line.'
photoshop_key=CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION
photoshop_form='macos-photoshop-export-review/v1@'
photoshop_anchor='# The Photoshop export binding line goes directly below this line.'
check_commands_key Mail "$mail_form" app-commands-ci "$photoshop_form" "$mail_anchor" \
  Mail crates/cerebellum-macos/src/apple_mail/mod.rs "$mail_key"
check_commands_key Photoshop "$photoshop_form" photoshop-export-ci "$mail_form" "$photoshop_anchor" \
  photoshop-export crates/cerebellum-macos/src/photoshop/mod.rs "$photoshop_key"

# Both keys in one build. Photoshop is reviewed after the line of the Mail
# review was committed, so that line must not make either review stale.
commands_key=$mail_key commands="$mail_form$bound_tip"
bind_commands_line "$mail_anchor"
git add "$release_script"
git commit -qm 'Bind the Mail fixture review first'
mail_review=$commands
commands_key=$photoshop_key commands="$photoshop_form$(git rev-parse HEAD)"
bind_commands_line "$photoshop_anchor"
git add "$release_script"
git commit -qm 'Bind the Photoshop fixture review as well'
both_commands_build() {
  (export "$mail_key=$mail_review"; commands_build)
}
both_commands_build
mail_review='' expect_refused 'the Mail binding line in a build with only the Photoshop key' \
  'the key is stale' both_commands_build
commands='' expect_refused 'the Photoshop binding line in a build with only the Mail key' \
  'the key is stale' both_commands_build
printf '\necho unreviewed\n' >> "$release_script"
expect_refused 'release script edit beside both app command binding lines' \
  'the key is stale' both_commands_build
git restore -- "$release_script"
git reset -q --hard "$bound_tip"
commands_key=$mail_key commands="$mail_form$bound_tip" commands_anchor=$mail_anchor
bind_commands_line "$commands_anchor"
git add "$release_script"
git commit -qm 'Bind the Mail fixture review'

mail_source=crates/cerebellum-macos/src/apple_events/native.rs
for flag in assume-unchanged skip-worktree; do
  git update-index --"$flag" "$mail_source"
  printf '\n// hidden edit\n' >> "$mail_source"
  expect_refused "Mail source marked $flag" \
    "$commands_key ($commands): the Mail index has entries Git cannot treat as ordinary tracked files" commands_build
  git update-index --"no-$flag" "$mail_source"
  git restore -- "$mail_source"
done
commands_build

# The permission rules are a package of their own, whose build script compiles the
# same validators. Build each of the two alone, so that neither hides behind the other.
rules_check() {
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p cerebellum-permissions --lib --offline --locked --verbose "$@"
}
desktop_check() {
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p cerebellum-desktop --lib --offline --locked --verbose "$@"
}
browser_check() {
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p cerebellum-browser --lib --offline --locked --verbose "$@"
}
chrome_check() {
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p cerebellum-chrome --lib --offline --locked --verbose "$@"
}
ability_check() {
  CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p cerebellum-ability-service --lib --offline --locked --verbose "$@"
}
expect_fresh() {
  local label=$1 output
  shift
  output=$("$@" 2>&1)
  if [[ $output != *"Fresh "* || $output == *"Checking "* ]]; then
    printf 'FAIL %s: expected a build that reuses everything:\n%s\n' "$label" "$output" >&2
    failures=$((failures + 1))
  else
    printf 'ok   %s\n' "$label"
  fi
}
# Bind keys at one reviewed commit: the lines go in after it, all naming it.
bind_line() {
  awk -v a="$1" -v line="$2" '{ print } $0 == a { print line }' "$release_script" > "$scratch/bound-script"
  cat "$scratch/bound-script" > "$release_script"
  grep -Fqx -- "$2" "$release_script"
}
joint_tip=$(git rev-parse HEAD)
git reset -q --hard "$tip"
joint_readers="macos-ability-readers-review/v1@$tip"
joint_commands="macos-app-commands-review/v1@$tip"
joint_photoshop="macos-photoshop-export-review/v1@$tip"
joint() {
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="$joint_readers" \
    CEREBELLUM_APP_COMMANDS_REVIEW_REVISION="$joint_commands" \
    CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION="$joint_photoshop" "$@"
}
module_check() {
  CARGO_ENCODED_RUSTFLAGS=$'--cfg\x1fno_picture_key_here' CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo check --color never --target-dir "$build_output" -p reader-key-fixture --lib --offline --locked --verbose "$@"
}
both_accept() {
  local label=$1 package
  for package in module_check rules_check; do
    if joint "$package" > /dev/null 2>&1; then
      printf 'ok   %s: %s\n' "$package" "$label"
    else
      printf 'FAIL %s: %s\n' "$package" "$label" >&2
      joint "$package" >&2 || true
      failures=$((failures + 1))
    fi
  done
}
both_refuse() {
  local label=$1 expected=$2 package
  for package in module_check rules_check; do
    expect_refused "$package: $label" "$expected" joint "$package"
  done
}
bind_line "$anchor" "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=$joint_readers"
bind_line "$commands_anchor" "export $commands_key=$joint_commands"
git commit -qam 'Bind the readers and the Mail commands at one commit'
both_accept 'Mail with the readers'
stale="$commands_key ($joint_commands): scripts/release-build.sh changed after"
joint_readers='' both_refuse 'the readers key unset beside its line' "$stale"
joint_readers="macos-ability-readers-review/v1@$(git rev-parse --short=12 "$tip")" \
  both_refuse 'the readers key changed beside its line' "$stale"
both_accept 'every companion key restored'
bind_line "$photoshop_anchor" "export $photoshop_key=$joint_photoshop"
git commit -qam 'Bind Photoshop alongside the Mail commands and readers'
both_accept 'all app command keys and the readers'
joint_photoshop='' both_refuse 'the Photoshop key unset beside its line' "$stale"
for package in module_check rules_check; do
  # The edits below for the other package changed a file that this one compiles too.
  joint "$package" > /dev/null 2>&1
  expect_fresh "$package: a second build of the bound keys" joint "$package"
  for edited in crates/cerebellum-permissions/src/computer_grants.rs crates/cerebellum/review_keys.rs; do
    printf '\n// unreviewed edit\n' >> "$edited"
    expect_refused "$package: an edit of $edited" 'the key is stale' joint "$package"
    git restore -- "$edited"
    joint "$package" > /dev/null 2>&1
    expect_fresh "$package: $edited restored" joint "$package"
  done
done
expect_refused 'the permission rules in a release with the desk-probe feature' "$desk_refusal" \
  rules_check --release --features desk-probe
expect_refused 'the permission rules in a release with the desk-probe cfg' "$desk_refusal" \
  effective_desk_probe rules_check --release
expect_refused 'the desktop in a release with the desk-probe feature' "$desk_refusal" \
  desktop_check --release --features desk-probe
expect_refused 'the desktop in a release with the desk-probe cfg' "$desk_refusal" \
  effective_desk_probe desktop_check --release

# What a build script tells the code about the keys that both packages consult.
key_state() {
  "$@" --message-format=json 2> "$scratch/key-state" |
    jq -r 'select(.reason == "build-script-executed") | (.cfgs[], (.env[] | join("=")))' |
    grep -E '^(takeover_timed_approval_reviewed|ability_package_host_reviewed|windows_agent_browser_reviewed|(app_commands|any_app_commands|mail|mail_source|photoshop_export)_reviewed|app_commands_test_support|mail_command_worker|CEREBELLUM_(BOUND_HOST_BUILTINS|BUILD_REV|BUILD_TREE)=.*)$' |
    LC_ALL=C sort
}
same_state() {
  local label=$1 expected=$2 module rules
  module=$(key_state module_check "${module_args[@]+"${module_args[@]}"}")
  rules=$(key_state rules_check "${rules_args[@]+"${rules_args[@]}"}")
  if [[ $module != "$rules" || $module != *'CEREBELLUM_BUILD_REV='* ]] ||
    { [[ -n $expected ]] && ! grep -Fqx -- "$expected" <<< "$rules"; }; then
    printf 'FAIL %s: cerebellum has\n%s\nand the permission rules have\n%s\n' "$label" "$module" "$rules" >&2
    failures=$((failures + 1))
  else
    printf 'ok   %s\n' "$label"
  fi
}
module_args=() rules_args=()
# The fixture's own program insists on the readers key; no review is bound here.
export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=desk-check-only/fixture
same_state 'no key' ''
unkeyed=$(key_state rules_check)
source_cfg=''
if [[ $(uname -s) == Darwin ]]; then source_cfg=mail_source_reviewed; fi
export CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION=mail-source-ci
same_state 'the assigned Mail key' "$source_cfg"
if [[ -z $source_cfg && $(key_state rules_check) != "$unkeyed" ]]; then
  printf 'FAIL a non-Mac target bound the assigned Mail key\n' >&2
  failures=$((failures + 1))
fi
unset CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION
same_state 'the assigned Mail key unset again' ''
if [[ $(key_state rules_check) != "$unkeyed" ]]; then
  printf 'FAIL the permission rules keep something of the assigned Mail key\n' >&2
  failures=$((failures + 1))
fi
for keyed in \
  'TAKEOVER_TIMED_APPROVAL takeover-timed-approval-ci takeover_timed_approval_reviewed' \
  'ABILITY_PACKAGE_HOST ability-package-host-ci ability_package_host_reviewed' \
  'APP_COMMANDS app-commands-ci app_commands_reviewed' \
  'PHOTOSHOP_EXPORT photoshop-export-ci photoshop_export_reviewed' \
  'WINDOWS_AGENT_BROWSER windows-browser-ci '; do
  read -r name value cfg <<< "$keyed"
  name="CEREBELLUM_${name}_REVIEW_REVISION"
  export "$name=$value"
  same_state "$name=$value" "$cfg"
  unset "$name"
  same_state "$name unset again" ''
  if [[ $(key_state rules_check) != "$unkeyed" ]]; then
    printf 'FAIL the permission rules keep something of %s\n' "$name" >&2
    failures=$((failures + 1))
  fi
done
module_args=(--features test-support) rules_args=(--features module-test-support)
CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci same_state 'the Mail fixture of the module switch' app_commands_test_support
CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=photoshop-export-ci same_state 'the Photoshop fixture of the module switch' app_commands_test_support
for package in "module_check --features test-support" "rules_check --features module-test-support"; do
  # shellcheck disable=SC2086
  CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION="ability-package-host-review/v1@$tip" \
    expect_refused "$package with a reviewed package host" \
    'test-support cannot be combined with a reviewed ability package host' $package
done

# Force a cfg only on the module's rustc command, not on its dependencies or
# build script. This checks the same compile-time comparison as the real module.
agreement() {
  CARGO_ENCODED_RUSTFLAGS=$'--cfg\x1fno_picture_key_here' CARGO_BUILD_BUILD_DIR="$build_output" \
    cargo rustc --color never --target-dir "$build_output" \
    -p reader-key-fixture --lib --offline --locked --features ability-agreement "$@"
}
agreement
expect_refused 'ability review switches that differ across the crate boundary' \
  'ability review switches disagree' agreement -- --cfg ability_package_host_reviewed

# `cargo rustc` above emitted linkable code; warm the `cargo check` target before
# requiring it to reuse metadata.
ability_check > /dev/null 2>&1
for input in \
  'APP_COMMANDS app-commands-ci' \
  'ABILITY_PACKAGE_HOST ability-package-host-ci' \
  'ORGANIZER_CHANGES organizer-changes-ci' \
  'NOTES desk-check-only/ci' \
  'MACOS_ABILITY_READERS desk-check-only/ci' \
  'PHOTOSHOP_EXPORT photoshop-export-ci' \
  'MAIL_SOURCE mail-source-ci' \
  'WINDOWS_AGENT_BROWSER windows-browser-ci'; do
  read -r name value <<< "$input"
  input="CEREBELLUM_${name}_REVIEW_REVISION"
  expect_fresh "ability service build before $input changes" ability_check
  assert_revision_change=$(export "$input=$value"; ability_check 2>&1)
  if [[ $assert_revision_change == *"the env variable $input changed"* ]]; then
    printf 'ok   ability service rebuilds when %s changes\n' "$input"
  else
    printf 'FAIL ability service did not notice %s:\n%s\n' "$input" "$assert_revision_change" >&2
    failures=$((failures + 1))
  fi
  ability_check > /dev/null 2>&1
done
# Picture text accepts only a commit-bound key. A malformed key must rerun the
# warm build script and fail, on Mac and non-Mac targets alike.
CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION=invalid \
  expect_refused 'a new malformed picture-text key for the ability service' \
    'CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION: must have the form' ability_check

# The feature only asks for the fixtures; the owning build script can refuse it.
expect_fixtures() {
  local wanted=$1 label=$2 cfg checker feature output found
  shift 2
  for cfg in permission_fixtures desktop_fixtures browser_fixtures chrome_fixtures ability_fixtures module_fixtures; do
    feature=test-support
    case $cfg in
      permission_fixtures) checker=rules_check ;;
      desktop_fixtures) checker=desktop_check ;;
      browser_fixtures) checker=browser_check ;;
      chrome_fixtures) checker=chrome_check ;;
      ability_fixtures) checker=ability_check ;;
      module_fixtures) checker=module_check; feature=module-fixtures ;;
    esac
    found=no
    output=$("$checker" --features "$feature" --message-format=json "$@")
    if jq -e --arg cfg "$cfg" 'select(.reason == "build-script-executed") | select(.cfgs | index($cfg))' \
      <<< "$output" > /dev/null; then
      found=yes
    fi
    if [[ $found != "$wanted" ]]; then
      printf 'FAIL %s (%s): expected fixtures=%s\n' "$label" "$cfg" "$wanted" >&2
      failures=$((failures + 1))
    else
      printf 'ok   %s (%s): fixtures=%s\n' "$label" "$cfg" "$found"
    fi
  done
}
unset CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION
expect_fixtures yes 'an unoptimized development build that asks'
expect_fixtures no 'a release that asks' --release
CARGO_PROFILE_RELEASE_OPT_LEVEL=0 expect_fixtures no 'a release without optimization' --release
CARGO_PROFILE_DEV_OPT_LEVEL=1 expect_fixtures no 'an optimized development build'
CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION="private-input-route-review/v1@$tip" \
  expect_fixtures no 'a real review of another key'
CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci expect_fixtures yes 'a key of the tests'
CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=photoshop-export-ci expect_fixtures yes 'the Photoshop key of the tests'
CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=app-commands-ci \
  CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION="private-input-route-review/v1@$tip" \
  expect_fixtures no 'a key of the tests beside a real review'
expect_fixtures yes 'the same build again, without any key'

# The empty fixture library cannot observe option_env! changes on its own.
browser_input=CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION
unset "$browser_input"
browser_check > /dev/null 2>&1
expect_fresh "browser build before $browser_input changes" browser_check
change=$(export "$browser_input=windows-browser-ci"; browser_check 2>&1)
if [[ $change == *"the env variable $browser_input changed"* ]]; then
  printf 'ok   browser rebuilds when %s changes\n' "$browser_input"
else
  printf 'FAIL browser build did not notice %s:\n%s\n' "$browser_input" "$change" >&2
  failures=$((failures + 1))
fi

# These keys are read in the bridge on Linux and Windows. An empty
# fixture can only observe them through the build script's subscriptions.
for chrome_input in CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION; do
  unset "$chrome_input"
  chrome_check > /dev/null 2>&1
  expect_fresh "Chrome build before $chrome_input changes" chrome_check
  change=$(export "$chrome_input=ci-unreviewed"; chrome_check 2>&1)
  if [[ $change == *"the env variable $chrome_input changed"* ]]; then
    printf 'ok   Chrome rebuilds when %s changes\n' "$chrome_input"
  else
    printf 'FAIL Chrome build did not notice %s:\n%s\n' "$chrome_input" "$change" >&2
    failures=$((failures + 1))
  fi
done

# Read the inputs at the consumers, not at the build script being checked.
# The fixture library is empty, so only a build-script subscription can make
# these changes dirty in this otherwise identical Cargo invocation.
desktop_inputs=()
while IFS= read -r input; do desktop_inputs+=("$input"); done < <(grep -Eho 'CEREBELLUM_[A-Z0-9_]+' \
  crates/cerebellum-desktop/src/runtime/release.rs \
  crates/cerebellum-desktop/src/computer_capability/linux.rs | sort -u)
if [[ ${#desktop_inputs[@]} != 27 ]]; then
  printf 'FAIL expected 27 desktop release inputs, got %s\n' "${#desktop_inputs[@]}" >&2
  failures=$((failures + 1))
fi
desktop_inputs+=(
  CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
  CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION
  CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION
  CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
  CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION
)
for input in "${desktop_inputs[@]}"; do
  unset "$input"
  desktop_check > /dev/null 2>&1
  expect_fresh "desktop build before $input changes" desktop_check
  # A malformed key may itself be refused, but Cargo must still invalidate the
  # cached build script before the build can notice the bad value.
  change=$(export "$input=desktop-review-cache-control"; desktop_check 2>&1) || :
  if [[ $change == *"the env variable $input changed"* ]]; then
    printf 'ok   desktop rebuilds when %s changes\n' "$input"
  else
    printf 'FAIL desktop build did not notice %s:\n%s\n' "$input" "$change" >&2
    failures=$((failures + 1))
  fi
done
unset CEREBELLUM_REVIEW_COPY_DRIVER
desktop_check > /dev/null 2>&1
expect_fresh 'desktop build before the review copy driver changes' desktop_check
driver=$(CEREBELLUM_REVIEW_COPY_DRIVER=agent_00112233 desktop_check --message-format=json)
if ! jq -e 'select(.reason == "build-script-executed") |
    select(.env | map(. == ["CEREBELLUM_BUILD_REVIEW_COPY_DRIVER", "agent_00112233"]) | any)' \
    <<< "$driver" > /dev/null; then
  printf 'FAIL a warm desktop build did not bind the new review copy driver\n' >&2
  failures=$((failures + 1))
fi
git reset -q --hard "$joint_tip"
commands_build

# A submodule can ask Git to leave it out of every comparison.
submodule=crates/cerebellum/src/fixture_module
mkdir "$submodule"
printf '[submodule "fixture"]\n\tpath = %s\n\turl = ./fixture\n\tignore = all\n' "$submodule" > .gitmodules
git update-index --add --cacheinfo "160000,$tip,$submodule"
git add .gitmodules
git commit -qm 'Add a submodule that Git leaves out'
expect_refused 'a new submodule that .gitmodules leaves out' \
  "$commands_key ($commands): the reviewed Mail paths changed after" commands_build
git reset -q --hard HEAD^
rm -rf "$submodule"
commands_build

# Settings of the local repository can make Git's status say nothing about a changed
# file, or show another tree for the reviewed commit. The build must see it anyway.
expect_hidden_from_status() {
  if [[ -n $(git status --porcelain) ]]; then
    printf 'FAIL %s: this fixture does not hide the change\n' "$1" >&2
    failures=$((failures + 1))
  fi
}
# What the programs of a build say about their tree. The index is touched because
# Cargo runs the build script again only when that or the commit changes.
expect_tree() {
  local wanted=$1 label=$2 tree
  touch .git/index
  tree=$(helper_build fda --message-format=json |
    jq -r 'select(.reason == "build-script-executed") | .env[] | select(.[0] == "CEREBELLUM_BUILD_TREE") | .[1]')
  if [[ $tree != "$wanted" ]]; then
    printf 'FAIL %s: expected the program to say tree=%s, got %q\n' "$label" "$wanted" "$tree" >&2
    failures=$((failures + 1))
  else
    printf 'ok   %s: tree=%s\n' "$label" "$tree"
  fi
}
expect_tree clean 'a committed tree'
# No review key covers this file, so only `tree=dirty` in the program can show it.
host_source=crates/cerebellum-native-host/src/main.rs
git update-index --skip-worktree "$host_source"
printf '\n// hidden edit\n' >> "$host_source"
expect_hidden_from_status 'skip-worktree'
expect_tree dirty 'an edit that a mark in the index hides'
git update-index --no-skip-worktree "$host_source"
# Another repository, whose commit already holds the edit.
git clone -q . "$scratch/other"
cp "$host_source" "$scratch/other/$host_source"
git -C "$scratch/other" -c user.name=Other -c user.email=other@example.invalid commit -qam 'The edit'
export GIT_DIR="$scratch/other/.git" GIT_WORK_TREE=.
expect_hidden_from_status 'GIT_DIR'
expect_tree dirty 'an edit that GIT_DIR hides'
unset GIT_DIR GIT_WORK_TREE
git restore -- "$host_source"
printf '#!/bin/sh\nprintf "token\\0"\n' > "$scratch/no-change"
chmod +x "$scratch/no-change"
git config core.fsmonitor "$scratch/no-change"
git update-index --fsmonitor
git status --porcelain
printf '\n// hidden edit\n' >> "$mail_source"
expect_hidden_from_status 'fsmonitor'
expect_refused 'Mail source edit that an fsmonitor program hides' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ" commands_build
expect_tree dirty 'an edit that an fsmonitor program hides'
git config --unset core.fsmonitor
git update-index --no-fsmonitor
git restore -- "$mail_source"
commands_build

git show "HEAD:$mail_source" > "$scratch/committed-source"
git config filter.hide.clean "cat '$scratch/committed-source'"
printf '%s filter=hide\n' "$mail_source" > .git/info/attributes
printf '\n// hidden edit\n' >> "$mail_source"
git add "$mail_source"
expect_hidden_from_status 'filter'
expect_refused 'Mail source edit that a local filter hides' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ from the commit, and the key is stale while they do: $mail_source" commands_build
rm .git/info/attributes
git config --unset filter.hide.clean
# The index still counts the edited file as unchanged, so Git would leave it there.
rm "$mail_source"
git restore -- "$mail_source"
commands_build

# Git looks at a clean copy here, while Cargo would compile the new file.
git checkout-index --all --prefix="$scratch/elsewhere/"
git config core.worktree "$scratch/elsewhere"
new_build_script=crates/cerebellum-ability-host/build.rs
test ! -e "$new_build_script"
printf 'fn main() {}\n' > "$new_build_script"
expect_hidden_from_status 'core.worktree'
expect_refused 'a new build script that core.worktree hides' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ from the commit, and the key is stale while they do: ?? $new_build_script" commands_build
expect_tree dirty 'a new build script that core.worktree hides'
rm "$new_build_script"
git config --unset core.worktree
commands_build

# In a linked worktree .git is a file that names the directory.
git worktree add -q --detach "$scratch/linked" HEAD
(cd "$scratch/linked" && commands_build)
echo 'ok   a linked worktree accepts the keys'
git worktree remove "$scratch/linked"

printf '\n// unreviewed edit\n' >> "$mail_source"
git commit -qam 'Unreviewed Mail edit behind a replaced commit'
reviewed_parent=$(git rev-parse "$bound_tip^")
git replace "$bound_tip" "$(git commit-tree 'HEAD^{tree}' -p "$reviewed_parent" -m 'Bind both fixture reviews')"
expect_refused 'committed Mail source edit that a replaced commit hides' \
  "$commands_key ($commands): the reviewed Mail paths changed after" commands_build
git replace -d "$bound_tip" > /dev/null
git reset -q --hard HEAD^
commands_build

printf '\n// unreviewed edit\n' >> "$mail_source"
expect_refused 'uncommitted Mail source edit' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ" commands_build
git commit -qam 'Unreviewed Mail edit'
expect_refused 'committed Mail source edit' \
  "$commands_key ($commands): the reviewed Mail paths changed after" commands_build

if [ "$failures" -ne 0 ]; then exit 1; fi
echo 'Reader build review key cache: source, toolchain, catalog, Cargo configs, desk-probe, paired reviews, Mail and Photoshop export, and the permission rules checked'
finished=1
