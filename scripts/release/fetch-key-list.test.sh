#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
source "$here/../lib/fail-closed-exit.sh"
scratch=$(mktemp -d)
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
mkdir "$scratch/downloads"
export FETCH_FIXTURE="$scratch" TMPDIR="$scratch/downloads"

cat > "$scratch/curl" <<'EOF'
#!/usr/bin/env bash
set -eu
# Do not let a user curl config turn redirects on or change the transfer.
[[ $1 == --disable ]] || exit 1
shift
while [[ $# -gt 1 ]]; do
  case "$1" in
    --proto) [[ $2 == '=https' ]] || exit 1; https=yes; shift 2 ;;
    --connect-timeout) [[ $2 -gt 0 ]] || exit 1; connect=yes; shift 2 ;;
    --max-time) [[ $2 -gt 0 ]] || exit 1; time=yes; shift 2 ;;
    --max-filesize) [[ $2 == 1048576 ]] || exit 1; size=yes; shift 2 ;;
    --silent|--show-error) shift ;;
    --write-out) [[ $2 == '%{http_code}' ]] || exit 1; status=yes; shift 2 ;;
    --output) out=$2; shift 2 ;;
    *) exit 80 ;;
  esac
done
[[ $https == yes && $connect == yes && $time == yes && $size == yes && $status == yes ]] || exit 1
host=${1#https://}
host=${host%/.well-known/cortexkit-keys.json}
[[ $1 == "https://$host/.well-known/cortexkit-keys.json" ]] || exit 1
printf '%s\n' "$host" >> "$FETCH_FIXTURE/hosts"
printf '%s\n' "$host" > "$out"
case "$FETCH_SCENARIO:$host" in
  mixed:cortexkit.io) printf 302 ;;
  mixed:models.cortexkit.io|refused:models.cortexkit.io) printf 200 ;;
  mixed:rdv.cortexkit.io) printf 200; exit 28 ;;
  oversized:cortexkit.io) dd if=/dev/zero of="$out" bs=1048577 count=1 2>/dev/null; printf 200 ;;
  *) printf 404 ;;
esac
EOF

cat > "$scratch/peer-trailer" <<'EOF'
#!/usr/bin/env bash
set -eu
if [[ $1 == trust-root ]]; then
  printf 'production\n'
  exit 0
fi
printf '%s\n' "$1" >> "$FETCH_FIXTURE/commands"
if [[ $1 == check-bundled-list && $# -eq 1 ]]; then
  [[ $FETCH_SCENARIO != old-program ]] || exit 24
  exit 0
fi
[[ $1 == newest-key-list && $# -eq 3 ]] || exit 1
[[ $(< "$3") == models.cortexkit.io ]] || exit 1
if [[ $FETCH_SCENARIO == refused ]]; then exit 23; fi
cp -- "$3" "$2"
EOF
chmod +x "$scratch/curl" "$scratch/peer-trailer"
export PATH="$scratch:$PATH"

run_fetch() {
  local check=$1 scenario=$2 expected_status=$3 actual_status=0
  local hosts=$'cortexkit.io\nmodels.cortexkit.io\nrdv.cortexkit.io'
  [[ $scenario != old-program ]] || hosts=
  shift 3
  : > "$scratch/hosts"
  : > "$scratch/commands"
  rm -f -- "$scratch/selected.json"
  FETCH_SCENARIO="$scenario" bash "$here/fetch-key-list.sh" "$scratch/peer-trailer" "$scratch/selected.json" \
    > "$scratch/log" 2>&1 || actual_status=$?
  if [[ $actual_status != "$expected_status" ]] ||
     [[ $(< "$scratch/hosts") != "$hosts" ]] ||
     ! "$@" || compgen -G "$TMPDIR/*" >/dev/null; then
    printf 'not ok: %s (got status %s, expected %s)\n%s\n' \
      "$check" "$actual_status" "$expected_status" "$(< "$scratch/log")" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$check"
}

only_the_200_response() {
  [[ $(< "$scratch/commands") == $'check-bundled-list\nnewest-key-list' && $(< "$scratch/selected.json") == models.cortexkit.io ]] &&
    [[ $(< "$scratch/log") == *'HTTP 302'* && $(< "$scratch/log") == *'rdv.cortexkit.io'* ]]
}

no_selection() {
  [[ $(< "$scratch/commands") == check-bundled-list && ! -e "$scratch/selected.json" && $(< "$scratch/log") == *'no key list could be downloaded'* ]]
}

no_oversized_selection() {
  no_selection && [[ $(< "$scratch/log") == *'size limit'* ]]
}

selection_refusal() {
  [[ $(< "$scratch/commands") == $'check-bundled-list\nnewest-key-list' && ! -e "$scratch/selected.json" ]]
}

no_download() {
  [[ $(< "$scratch/commands") == check-bundled-list && ! -e "$scratch/selected.json" ]]
}

run_fetch 'only_http_200_and_complete_downloads_reach_the_selector' mixed 0 only_the_200_response
run_fetch 'all_unavailable_downloads_fail_before_selection' missing 1 no_selection
run_fetch 'an_oversized_response_is_not_a_candidate' oversized 1 no_oversized_selection
run_fetch 'selector_refusal_fails_the_fetch' refused 23 selection_refusal
run_fetch 'a_program_with_an_old_built_in_list_stops_the_release' old-program 24 no_download
finished=1
