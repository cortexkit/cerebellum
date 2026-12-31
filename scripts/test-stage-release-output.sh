#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
mkdir -p "$scratch/repo/scripts/lib" "$scratch/repo/scripts/release" "$scratch/repo/target/release" \
  "$scratch/home" "$scratch/bin" "$scratch/earlier/release" "$scratch/data"
floor="$scratch/data/cortexkit/cerebellum/journal/format-floor.json"
mkdir -p "${floor%/*}"
cd "$scratch/repo"
cp "$here/stage.sh" "$here/build-for-stage.sh" scripts/
cp "$here/lib/fail-closed-exit.sh" "$here/lib/format-floor-gate.sh" scripts/lib/
cp "$here/release/clean-env.sh" scripts/release/
cat > "$scratch/bin/ambient-format-versions" <<'EOF'
#!/usr/bin/env bash
printf '{"supported":{"fixture":999},"floor_paths":{"journal":"%s/cortexkit/cerebellum/journal/format-floor.json"}}\n' "$XDG_DATA_HOME"
EOF
cat > scripts/release-build.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
source scripts/release/clean-env.sh
if [[ ${1:-} == --readers-bound || ${1:-} == --app-commands-bound ]]; then
  echo no; printf '%s\n' "$RELEASE_SUCCESS_MARKER"; exit
fi
if [[ $# == 3 && $1 == --check-format-floor ]]; then
  [[ -z ${FORMAT_VERSIONS_BIN+x} && $3 == /*/data ]] || exit 1
  printf '{"supported":{"fixture":1},"floor_paths":{"journal":"%s/cortexkit/cerebellum/journal/format-floor.json"}}\n' "$3" |
    bash scripts/lib/format-floor-gate.sh "$2"
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  exit
fi
if [[ $# == 0 ]]; then exit; fi
[[ $# == 2 || ($# == 4 && $3 == --review-copy-driver) ]] || exit 1
[[ $1 == --output-dir && -d $2 && -z ${CEREBELLUM_REVIEW_COPY_DRIVER+x} ]] || exit 1
printf 'review copy driver argument: %s\n' "${4-none}"
for binary in ck-cerebellum ck-cerebellum-native-host; do
  printf '#!/bin/sh\n# fresh release output for %s\n' "$binary" > "$2/$binary"
  chmod +x "$2/$binary"
done
printf '%s\n' "$RELEASE_SUCCESS_MARKER"
EOF
# Stop at the first verification after the copy, before reaching signing.
printf '#!/bin/sh\nexit 42\n' > "$scratch/bin/nm"
chmod +x scripts/release-build.sh "$scratch/bin/ambient-format-versions" "$scratch/bin/nm"
printf '/target/\n' > .gitignore
git init -q
git add scripts .gitignore
git -c user.name='Stage test' -c user.email='stage@example.invalid' commit -qm Fixture
for dir in target/release "$scratch/earlier/release"; do
  for binary in ck-cerebellum ck-cerebellum-native-host; do
    printf '#!/bin/sh\n# stale artifact from %s\n' "$dir" > "$dir/$binary"
    chmod +x "$dir/$binary"
  done
done

stage() {
  HOME="$scratch/home" PATH="$scratch/bin:$PATH" CARGO_TARGET_DIR="$scratch/earlier" \
    XDG_DATA_HOME="$scratch/data" FORMAT_VERSIONS_BIN="$scratch/bin/ambient-format-versions" \
    bash scripts/stage.sh "$@"
}

printf '{"version":1,"floors":{"fixture":2}}\n' > "$floor"
status=0
output=$(stage 2>&1) || status=$?
if [[ $status != 1 || $output != *'fixture: on disk at version 2, this build reads up to 1'* ||
      -e $scratch/home/ck-stage ]]; then
  printf 'stage did not refuse the newer floor before staging (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
rm "$floor"

echo 'Stage format floor: ignored the ambient verifier and refused a newer floor'

status=0
stage || status=$?
[[ $status == 42 ]] || { echo "stage did not reach artifact verification (exit $status)" >&2; exit 1; }
for binary in ck-cerebellum ck-cerebellum-native-host; do
  staged=("$scratch/home/ck-stage"/cerebellum-*/"$binary")
  if [[ ${#staged[@]} != 1 || $(<"${staged[0]}") != *"fresh release output for $binary" ]]; then
    printf 'stage did not copy the fresh release output for %s\n' "$binary" >&2
    exit 1
  fi
done
echo 'Stage release handoff: both binaries copied from fresh release output'

for driver in '' agent_5ca1ab1e; do
  output=$(CEREBELLUM_REVIEW_COPY_DRIVER="$driver" stage 2>&1) || true
  if [[ $'\n'$output$'\n' != *$'\n'"review copy driver argument: ${driver:-none}"$'\n'* ]]; then
    printf 'stage did not pass on the review copy driver [%s]:\n%s\n' "$driver" "$output" >&2
    exit 1
  fi
done
echo 'Stage review copy driver: passed on when named, absent otherwise'

# A build from another Mac: nothing is compiled, and only its own commit counts.
prebuilt="$scratch/prebuilt"
mkdir -p "$prebuilt/release" "$prebuilt/tools"
for binary in ck-cerebellum ck-cerebellum-native-host; do
  printf '#!/bin/sh\n# prebuilt %s\n' "$binary" > "$prebuilt/release/$binary"
  chmod +x "$prebuilt/release/$binary"
done
cat > "$prebuilt/tools/format_versions" <<'EOF'
#!/usr/bin/env bash
printf '{"supported":{"fixture":1},"floor_paths":{"journal":"%s/cortexkit/cerebellum/journal/format-floor.json"}}\n' "$XDG_DATA_HOME"
EOF
chmod +x "$prebuilt/tools/format_versions"
echo agent_5ca1ab1e > "$prebuilt/review-copy-driver"
printf '#!/bin/sh\necho compiled >&2; exit 43\n' > "$scratch/bin/cargo"
chmod +x "$scratch/bin/cargo"
rm -rf "$scratch/home/ck-stage"

for commit in '' "$(printf '0%.0s' {1..40})"; do
  [[ -z $commit ]] || echo "$commit" > "$prebuilt/commit"
  output=$(stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
  if [[ $status != 1 || $output != *"isn't a complete build of"* || -e $scratch/home/ck-stage ]]; then
    printf 'stage took a build without its commit (exit %s):\n%s\n' "$status" "$output" >&2
    exit 1
  fi
done

git rev-parse HEAD > "$prebuilt/commit"
printf '{"version":1,"floors":{"fixture":2}}\n' > "$floor"
output=$(stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
if [[ $status != 1 || $output != *'fixture: on disk at version 2, this build reads up to 1'* ]]; then
  printf 'stage did not check the floor of a prebuilt build (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
rm "$floor"

output=$(CEREBELLUM_REVIEW_COPY_DRIVER=agent_0ddba11 stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
if [[ $status != 1 || $output != *"name the review copy's driver to build-for-stage.sh"* ]]; then
  printf 'stage took a driver that the build cannot know (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi

output=$(stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
staged=("$scratch/home/ck-stage"/cerebellum-*/ck-cerebellum)
if [[ $status != 42 || ${#staged[@]} != 1 || $(<"${staged[0]}") != *'prebuilt ck-cerebellum' ]]; then
  printf 'stage did not copy the prebuilt programs (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
echo 'Stage prebuilt: takes the build of its own commit only, and compiles nothing'

rm -rf -- "$scratch/home/ck-stage"
mail_floor="${floor%/journal/*}/mail-source/format-floor.json"
mkdir -p "${mail_floor%/*}"
printf '{"version":1,"floors":{"mail-source":2}}\n' > "$mail_floor"
output=$(stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
if [[ $status != 42 || ! -d $scratch/home/ck-stage ]]; then
  printf 'stage did not accept a prebuilt build that predates Mail progress (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
rm -rf -- "$scratch/home/ck-stage"
cat > "$prebuilt/tools/format_versions" <<'EOF'
#!/usr/bin/env bash
printf '{"supported":{"fixture":1,"mail-source":1},"floor_paths":{"journal":"%s/cortexkit/cerebellum/journal/format-floor.json","mail-source":"%s/cortexkit/cerebellum/mail-source/format-floor.json"}}\n' "$XDG_DATA_HOME" "$XDG_DATA_HOME"
EOF
output=$(stage --prebuilt "$prebuilt" 2>&1) && status=0 || status=$?
if [[ $status != 1 || $output != *'mail-source: on disk at version 2, this build reads up to 1'* ]]; then
  printf 'stage did not check the Mail progress floor (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
rm "$mail_floor"
echo 'Stage Mail progress: accepted an older build and checked a current build'

# With core.worktree, Git looks at a clean copy and not at the folder that is built.
git checkout-index --all --prefix="$scratch/elsewhere/"
git config core.worktree "$scratch/elsewhere"
printf 'new\n' > new-file
[[ -z $(git status --porcelain) ]] || { echo 'this fixture does not hide the new file' >&2; exit 1; }
rm -rf "$scratch/home/ck-stage"
output=$(stage 2>&1) && status=0 || status=$?
if [[ $status != 1 || $output != *'REFUSING TO STAGE: the tree has uncommitted changes.'*'?? new-file'* ||
      -e $scratch/home/ck-stage ]]; then
  printf 'stage missed a new file that core.worktree hides (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
mkdir "$scratch/built"
output=$(PATH="$scratch/bin:$PATH" bash scripts/build-for-stage.sh "$scratch/built" 2>&1) && status=0 || status=$?
if [[ $status != 1 || $output != *'REFUSING TO BUILD: the tree has uncommitted changes.'* ]]; then
  printf 'build-for-stage missed a new file that core.worktree hides (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
echo 'Stage clean tree: a new file is seen although core.worktree hides it'
git config --unset core.worktree
rm new-file

# Status says nothing about a file with such a mark, nor about an ignored one.
refuses_change() {
  local wanted=$1 output status
  shift
  output=$("$@" 2>&1) && status=0 || status=$?
  if [[ $status != 1 || $output != *'REFUSING TO STAGE: the tree has uncommitted changes.'*"$wanted"* ||
        -e $scratch/home/ck-stage ]]; then
    printf 'stage missed the change "%s" (exit %s):\n%s\n' "$wanted" "$status" "$output" >&2
    exit 1
  fi
}
for flag in skip-worktree assume-unchanged; do
  git update-index --"$flag" .gitignore
  printf '# hidden edit\n' >> .gitignore
  [[ -z $(git status --porcelain) ]] || { echo "this fixture does not hide the edit ($flag)" >&2; exit 1; }
  refuses_change ' .gitignore' stage
  git update-index --"no-$flag" .gitignore
  git restore -- .gitignore
done
mkdir crates
printf 'new\n' > crates/build.rs
printf 'crates/build.rs\n' >> .git/info/exclude
[[ -z $(git status --porcelain) ]] || { echo 'this fixture does not hide the ignored file' >&2; exit 1; }
refuses_change '!! crates/' stage
rm -r crates
# A variable must not send the question to another repository, whose commit already
# holds the change.
git clone -q . "$scratch/other"
for tree in "$scratch/other" .; do printf 'new\n' > "$tree/new-file"; done
git -C "$scratch/other" add new-file
git -C "$scratch/other" -c user.name='Stage test' -c user.email='stage@example.invalid' commit -qm Other
[[ -z $(GIT_DIR="$scratch/other/.git" GIT_WORK_TREE=. git status --porcelain) ]] || {
  echo 'this fixture does not hide the redirected change' >&2; exit 1; }
refuses_change '?? new-file' env GIT_DIR="$scratch/other/.git" GIT_WORK_TREE="$scratch/other" \
  HOME="$scratch/home" PATH="$scratch/bin:$PATH" CARGO_TARGET_DIR="$scratch/earlier" \
  XDG_DATA_HOME="$scratch/data" bash scripts/stage.sh
echo 'Stage clean tree: marked, ignored and redirected changes are seen'
finished=1
