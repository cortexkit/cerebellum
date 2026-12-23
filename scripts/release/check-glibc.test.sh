#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
checker=${1:-$here/check-glibc.py}
scratch=$(mktemp -d)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
cat > "$scratch/readelf" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ "$LC_ALL" == C && "$#" == 4 && "$1 $2 $3" == '--wide --version-info --' ]] || exit 1
case "$4" in
  /fixture/module) need=GLIBC_2.28 flags=none ;;
  /fixture/native-host) need=$HOST_NEED flags=$HOST_FLAGS ;;
  *) exit 98 ;;
esac
cat <<VERSIONS
Version definition section '.gnu.version_d' contains 1 entry:
  0x0000: Rev: 1  Flags: none  Index: 2  Cnt: 1  Name: GLIBC_2.99

Version needs section '.gnu.version_r' contains 1 entry:
  0x0000: Version: 1  File: libc.so.6  Cnt: 2
  0x0010:   Name: GLIBC_2.9  Flags: none  Version: 3
  0x0020:   Name: $need  Flags: $flags  Version: 4
VERSIONS
exit "$READELF_STATUS"
EOF
chmod +x "$scratch/readelf"

check() {
  PATH="$scratch:$PATH" HOST_NEED=$1 HOST_FLAGS=$2 READELF_STATUS=$3 \
    python3 "$checker" /fixture/module /fixture/native-host
}

refuses() {
  local expected=$1 output
  shift
  if output=$(check "$@" 2>&1) || [[ "$output" != *"$expected"* ]]; then
    printf 'Expected refusal containing %q, got:\n%s\n' "$expected" "$output" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$expected"
}

output=$(check GLIBC_2.28 none 0)
[[ "$output" == *'/fixture/module: requires GLIBC_2.28 (limit GLIBC_2.28)'* &&
   "$output" == *'/fixture/native-host: requires GLIBC_2.28 (limit GLIBC_2.28)'* ]] || exit 1
echo 'ok: accepts GLIBC_2.28 needs and ignores newer definitions'
refuses '/fixture/native-host: requires GLIBC_2.29, exceeds GLIBC_2.28' GLIBC_2.29 none 0
refuses '/fixture/native-host: requires GLIBC_2.29, exceeds GLIBC_2.28' GLIBC_2.29 WEAK 0
refuses '/fixture/native-host: cannot verify GLIBC_ABI_DT_RELR' GLIBC_ABI_DT_RELR none 0
refuses '/fixture/module: readelf failed' GLIBC_2.28 none 1
finished=1
