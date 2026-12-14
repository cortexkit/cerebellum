#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
mkdir -p "$scratch/repo/scripts/lib" "$scratch/repo/scripts/release" "$scratch/repo/target/release" \
  "$scratch/home" "$scratch/bin" "$scratch/earlier/release"
cd "$scratch/repo"
cp "$here/stage.sh" scripts/
cp "$here/lib/fail-closed-exit.sh" scripts/lib/
cp "$here/release/clean-env.sh" scripts/release/
cat > scripts/lib/format-floor-gate.sh <<'EOF'
#!/usr/bin/env bash
printf '{}\n' > "$1"
EOF
cat > scripts/release-build.sh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ ${1:-} == --readers-bound ]]; then echo no; exit; fi
if [[ $# == 0 ]]; then exit; fi
[[ $# == 2 && $1 == --output-dir && -d $2 ]]
for binary in ck-cerebellum ck-cerebellum-native-host; do
  printf '#!/bin/sh\n# fresh release output for %s\n' "$binary" > "$2/$binary"
  chmod +x "$2/$binary"
done
EOF
# Stop at the first verification after the copy, before reaching signing.
printf '#!/bin/sh\nexit 42\n' > "$scratch/bin/nm"
chmod +x scripts/release-build.sh scripts/lib/format-floor-gate.sh "$scratch/bin/nm"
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

status=0
HOME="$scratch/home" PATH="$scratch/bin:$PATH" CARGO_TARGET_DIR="$scratch/earlier" \
  bash scripts/stage.sh || status=$?
[[ $status == 42 ]] || { echo "stage did not reach artifact verification (exit $status)" >&2; exit 1; }
for binary in ck-cerebellum ck-cerebellum-native-host; do
  staged=("$scratch/home/ck-stage"/cerebellum-*/"$binary")
  if [[ ${#staged[@]} != 1 || $(<"${staged[0]}") != *"fresh release output for $binary" ]]; then
    printf 'stage did not copy the fresh release output for %s\n' "$binary" >&2
    exit 1
  fi
done
echo 'Stage release handoff: both binaries copied from fresh release output'
finished=1
