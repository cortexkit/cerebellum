#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
scratch=$(cd "$scratch" && pwd -P)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
unset CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION \
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION

# Use the real build script in a small Cargo workspace so this checks Cargo's
# cached build-script output, not just a fresh invocation of its stale check.
mkdir "$scratch/repo"
cd "$scratch/repo"
# The build script's reviewed paths include .github/workflows/release.yml;
# Cargo reruns a build script on every build while a watched path is missing.
cp -R "$here/../crates" "$here" "$here/../.github" "$here/../engram-catalog.json" .
# A release branch already carries the binding lines of the four keys that name a
# reviewed commit. The fixture binds its own in those places, so start without them.
grep -v -E '^export CEREBELLUM_(MACOS_ABILITY_READERS|MACOS_PICTURE_TEXT|APP_COMMANDS|MAIL_ADDRESS)_REVIEW_REVISION=' \
  "$here/release-build.sh" > scripts/release-build.sh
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
[features]
desk-probe = []
[lib]
path = "fixture.rs"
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
build_output="$PWD/build-output"
ambient_build="$scratch/ambient-build"
reader_build() {
  CARGO_BUILD_BUILD_DIR="$build_output" CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="$key" \
    cargo check --color never --target-dir "$build_output" --lib --offline --locked --verbose "$@"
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
#[cfg(all(target_os = "macos", not(macos_picture_text_reviewed)))]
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

# The Mail commands key covers the same paths. Its review can be a later one
# than that of the readers and picture-text keys bound in the same build.
commands_key=CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
commands="macos-app-commands-review/v1@$bound_tip"
commands_build() {
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION="$commands" paired_build
}
commands_build
for unreviewed in app-commands-ci desk-check-only/fixture; do
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION="$unreviewed" \
    CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION="$picture" reader_build
  commands="$unreviewed" expect_refused "Mail key $unreviewed in a release build" \
    'must not be used in a release build' commands_build
done
for malformed in x "macos-app-commands-review/v2@$bound_tip" "$bound_tip" "$commands "; do
  commands="$malformed" expect_refused "Mail key '$malformed'" \
    "$commands_key: must have the form" commands_build
done
commands="macos-app-commands-review/v1@$unknown" expect_refused 'unknown Mail review revision' \
  'names an unknown or ambiguous commit' commands_build
commands="macos-app-commands-review/v1@$descendant" expect_refused 'non-ancestor Mail review revision' \
  'is not an ancestor of the commit being built' commands_build

commands_anchor='# The app commands binding line goes directly below this line.'
awk -v a="$commands_anchor" -v c="$commands" '
  {print}
  $0 == a { print "export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=" c }
' "$release_script" > "$scratch/commands-script"
cat "$scratch/commands-script" > "$release_script"
grep -Fqx -- "export $commands_key=$commands" "$release_script"
git add "$release_script"
git commit -qm 'Bind the Mail commands fixture review'
commands_build
expect_refused 'the Mail binding line in a build without the key' 'the key is stale' paired_build
printf '\necho unreviewed\n' >> "$release_script"
expect_refused 'release script edit beside the Mail binding line' \
  "$commands_key ($commands): scripts/release-build.sh changed after" commands_build
git restore -- "$release_script"

# The key for Mail to one address has the same rules. Here it names the same
# reviewed commit, and its line goes in after that of the Mail commands.
address_key=CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION
address="mail-address-review/v1@$bound_tip"
address_build() {
  CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION="$address" commands_build
}
address_build
for unreviewed in mail-address-ci desk-check-only/fixture; do
  address="$unreviewed" expect_refused "Mail address key $unreviewed in a release build" \
    'must not be used in a release build' address_build
done
for malformed in x "mail-address-review/v2@$bound_tip" "$commands" "$address "; do
  address="$malformed" expect_refused "Mail address key '$malformed'" \
    "$address_key: must have the form" address_build
done
address="mail-address-review/v1@$descendant" expect_refused 'non-ancestor Mail address review revision' \
  'is not an ancestor of the commit being built' address_build
address_anchor='# Mail address review binding (leave unbound until reviewed).'
cp "$release_script" "$scratch/without-address"
bind_address() {
  awk -v a="$address_anchor" -v c="$1" '
    {print}
    $0 == a { print "export CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION=" c }
  ' "$scratch/without-address" > "$release_script"
}
bind_address "$address"
grep -Fqx -- "export $address_key=$address" "$release_script"
git add "$release_script"
git commit -qm 'Bind the Mail address fixture review'
address_build
expect_refused 'the Mail address binding line in a build without the key' 'the key is stale' commands_build
printf 'export %s=%s\n' "$address_key" "$address" >> "$release_script"
expect_refused 'a second Mail address binding line' 'the key is stale' address_build
{ cat "$scratch/without-address"; printf 'export %s=%s\n' "$address_key" "$address"; } > "$release_script"
expect_refused 'the Mail address binding line in another place' 'the key is stale' address_build
bind_address "mail-address-review/v1@$tip"
expect_refused 'a Mail address binding line with another value' 'the key is stale' address_build
git restore -- "$release_script"
address_build

mail_source=crates/cerebellum-macos/src/apple_mail/native.rs
for flag in assume-unchanged skip-worktree; do
  git update-index --"$flag" "$mail_source"
  printf '\n// hidden edit\n' >> "$mail_source"
  expect_refused "Mail source marked $flag" \
    "$commands_key ($commands): the Mail index has entries Git cannot treat as ordinary tracked files" address_build
  commands='' expect_refused "Mail source marked $flag, with only the Mail address key" \
    "$address_key ($address): the Mail index has entries Git cannot treat as ordinary tracked files" address_build
  git update-index --"no-$flag" "$mail_source"
  git restore -- "$mail_source"
done
address_build

# A submodule can ask Git to leave it out of every comparison.
submodule=crates/cerebellum/src/fixture_module
mkdir "$submodule"
printf '[submodule "fixture"]\n\tpath = %s\n\turl = ./fixture\n\tignore = all\n' "$submodule" > .gitmodules
git update-index --add --cacheinfo "160000,$tip,$submodule"
git add .gitmodules
git commit -qm 'Add a submodule that Git leaves out'
expect_refused 'a new submodule that .gitmodules leaves out' \
  "$commands_key ($commands): the reviewed Mail paths changed after" address_build
git reset -q --hard HEAD^
rm -rf "$submodule"
address_build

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
  "$commands_key ($commands): the reviewed Mail paths hold files that differ" address_build
expect_tree dirty 'an edit that an fsmonitor program hides'
git config --unset core.fsmonitor
git update-index --no-fsmonitor
git restore -- "$mail_source"
address_build

git show "HEAD:$mail_source" > "$scratch/committed-source"
git config filter.hide.clean "cat '$scratch/committed-source'"
printf '%s filter=hide\n' "$mail_source" > .git/info/attributes
printf '\n// hidden edit\n' >> "$mail_source"
git add "$mail_source"
expect_hidden_from_status 'filter'
expect_refused 'Mail source edit that a local filter hides' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ from the commit, and the key is stale while they do: $mail_source" address_build
rm .git/info/attributes
git config --unset filter.hide.clean
# The index still counts the edited file as unchanged, so Git would leave it there.
rm "$mail_source"
git restore -- "$mail_source"
address_build

# Git looks at a clean copy here, while Cargo would compile the new file.
git checkout-index --all --prefix="$scratch/elsewhere/"
git config core.worktree "$scratch/elsewhere"
new_build_script=crates/cerebellum-ability-host/build.rs
test ! -e "$new_build_script"
printf 'fn main() {}\n' > "$new_build_script"
expect_hidden_from_status 'core.worktree'
expect_refused 'a new build script that core.worktree hides' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ from the commit, and the key is stale while they do: ?? $new_build_script" address_build
expect_tree dirty 'a new build script that core.worktree hides'
rm "$new_build_script"
git config --unset core.worktree
address_build

# In a linked worktree .git is a file that names the directory.
git worktree add -q --detach "$scratch/linked" HEAD
(cd "$scratch/linked" && address_build)
echo 'ok   a linked worktree accepts the keys'
git worktree remove "$scratch/linked"

printf '\n// unreviewed edit\n' >> "$mail_source"
git commit -qam 'Unreviewed Mail edit behind a replaced commit'
reviewed_parent=$(git rev-parse "$bound_tip^")
git replace "$bound_tip" "$(git commit-tree 'HEAD^{tree}' -p "$reviewed_parent" -m 'Bind both fixture reviews')"
expect_refused 'committed Mail source edit that a replaced commit hides' \
  "$commands_key ($commands): the reviewed Mail paths changed after" address_build
git replace -d "$bound_tip" > /dev/null
git reset -q --hard HEAD^
address_build

printf '\n// unreviewed edit\n' >> "$mail_source"
expect_refused 'uncommitted Mail source edit' \
  "$commands_key ($commands): the reviewed Mail paths hold files that differ" address_build
commands='' expect_refused 'uncommitted Mail source edit, with only the Mail address key' \
  "$address_key ($address): the reviewed Mail paths hold files that differ" address_build
git commit -qam 'Unreviewed Mail edit'
expect_refused 'committed Mail source edit' \
  "$commands_key ($commands): the reviewed Mail paths changed after" address_build
commands='' expect_refused 'committed Mail source edit, with only the Mail address key' \
  "$address_key ($address): the reviewed Mail paths changed after" address_build

if [ "$failures" -ne 0 ]; then exit 1; fi
echo 'Reader build review key cache: source, toolchain, catalog, Cargo configs, desk-probe, paired and both Mail reviews checked'
finished=1
