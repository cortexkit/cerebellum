#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
mkdir -p "$scratch/repo/scripts/lib" "$scratch/repo/scripts/release" "$scratch/repo/target/release" \
  "$scratch/home" "$scratch/bin" "$scratch/earlier/release" "$scratch/data"
cd "$scratch/repo"
cp "$here/stage.sh" scripts/
cp "$here/lib/fail-closed-exit.sh" "$here/lib/format-floor-gate.sh" scripts/lib/
cp "$here/release/clean-env.sh" scripts/release/
cat > "$scratch/bin/ambient-format-versions" <<'EOF'
#!/usr/bin/env bash
printf '{"supported":{"fixture":999},"floor_paths":{"fixture":"%s/format-floor.json"}}\n' "$XDG_DATA_HOME"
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
  printf '{"supported":{"fixture":1},"floor_paths":{"fixture":"%s/format-floor.json"}}\n' "$3" |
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
    bash scripts/stage.sh
}

printf '{"version":1,"floors":{"fixture":2}}\n' > "$scratch/data/format-floor.json"
status=0
output=$(stage 2>&1) || status=$?
if [[ $status != 1 || $output != *'fixture: on disk at version 2, this build reads up to 1'* ||
      -e $scratch/home/ck-stage ]]; then
  printf 'stage did not refuse the newer floor before staging (exit %s):\n%s\n' "$status" "$output" >&2
  exit 1
fi
rm "$scratch/data/format-floor.json"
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
finished=1
