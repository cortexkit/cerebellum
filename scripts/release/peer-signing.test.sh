#!/usr/bin/env bash
# The release must refuse a signing tool that trusts a throwaway root, and a
# rehearsal must refuse the release tool. The tool's own tests cover what each
# root accepts.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT

for root in production throwaway; do
  # A stand-in for the tool: it names its root and records every other call.
  cat > "$scratch/$root" <<EOF
#!/usr/bin/env bash
if [[ "\$*" == trust-root ]]; then echo $root; else printf '%s\n' "\$*" >> "$scratch/calls"; fi
EOF
  chmod +x "$scratch/$root"
done
printf '#!/usr/bin/env bash\nexit 1\n' > "$scratch/broken"
chmod +x "$scratch/broken"

expect() {
  local status=0 wanted=$1 calls=$2
  shift 2
  : > "$scratch/calls"
  "$@" > "$scratch/output" 2>&1 || status=$?
  if [[ $status != "$wanted" || $(<"$scratch/calls") != "$calls" ]]; then
    printf 'Expected status %s and calls %q from %s; got status %s, calls %q:\n%s\n' \
      "$wanted" "$calls" "$*" "$status" "$(<"$scratch/calls")" "$(<"$scratch/output")" >&2
    exit 1
  fi
}

signing=(bash "$here/peer-signing.sh")
expect 0 'sign a b' "${signing[@]}" release "$scratch/production" sign a b
expect 0 'sign a b' "${signing[@]}" rehearsal "$scratch/throwaway" sign a b
expect 1 '' "${signing[@]}" release "$scratch/throwaway" sign a b
expect 1 '' "${signing[@]}" rehearsal "$scratch/production" sign a b
expect 1 '' "${signing[@]}" release "$scratch/broken" sign a b
expect 2 '' "${signing[@]}" other "$scratch/production" sign a b
echo 'ok: a release and a rehearsal each accept only their own signing tool'

# Promotion checks the packaged programs with the same rule.
mkdir "$scratch/assets"
python3 - "$scratch/assets" <<'PY'
import sys
import zipfile
from pathlib import Path

assets = Path(sys.argv[1])
for platform in ("linux-x64", "linux-arm64", "windows-x64", "windows-arm64"):
    suffix = ".exe" if platform.startswith("windows") else ""
    for binary in ("ck-cerebellum", "ck-cerebellum-native-host"):
        with zipfile.ZipFile(assets / f"{binary}-{platform}.zip", "w") as package:
            package.writestr(binary + suffix, b"image")
            package.writestr("THIRD-PARTY-NOTICES.md", b"fixture notices")
PY
verify=(bash "$here/verify-assets.sh" --verify-trailers "$scratch/assets" '{"linux":"reviewed"}')
expect 1 '' "${verify[@]}" "$scratch/throwaway" "$scratch/list"
"${verify[@]}" "$scratch/production" "$scratch/list"
calls=$(sed -E "s#$scratch/list [^ ]*/#LIST #" "$scratch/calls" | sed -E 's# /[^ ]*/# #' | sort)
expected=$(printf '%s\n' \
  'assert-unsigned ck-cerebellum.exe' \
  'assert-unsigned ck-cerebellum.exe' \
  'verify --key-list LIST ck-cerebellum cerebellum aarch64-unknown-linux-gnu' \
  'verify --key-list LIST ck-cerebellum cerebellum x86_64-unknown-linux-gnu' \
  'verify --key-list LIST ck-cerebellum-native-host host aarch64-unknown-linux-gnu' \
  'verify --key-list LIST ck-cerebellum-native-host host x86_64-unknown-linux-gnu')
if [[ $calls != "$expected" ]]; then
  printf 'Unexpected promotion checks:\n%s\n' "$calls" >&2
  exit 1
fi
echo 'ok: promotion checks every open platform against the key list and refuses a rehearsal tool'
finished=1
