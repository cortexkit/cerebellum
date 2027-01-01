#!/usr/bin/env bash
# When a submission to Apple is repeated. Stand-ins take the place of Apple's
# tools, so this runs everywhere and signs and sends nothing.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d /tmp/ckdev-notarize.XXXXXX)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
mkdir "$scratch/bin"
printf 'program\n' > "$scratch/ck-example"
printf 'notices\n' > "$scratch/THIRD-PARTY-NOTICES.md"
printf 'key\n' > "$scratch/key"

stand_in() {
  printf '#!/usr/bin/env bash\n%s\n' "$2" > "$scratch/bin/$1"
  chmod +x "$scratch/bin/$1"
}
stand_in security 'echo "  1) ABC \"Developer ID Application: Example (TEAM)\""'
stand_in codesign 'exit 0'
stand_in zip 'touch "$3"'
stand_in sleep 'echo "$1" >> "$SCRATCH/waits"'
# Answers with the next file in $SCRATCH/answers, and with the last one from then on.
stand_in xcrun '
[[ $1 == notarytool ]] || exit 0
echo sent >> "$SCRATCH/sent"
n=$(wc -l < "$SCRATCH/sent")
while [[ ! -e "$SCRATCH/answers/$((n))" ]]; do n=$((n - 1)); done
exec bash "$SCRATCH/answers/$((n))"'

offline='echo "Error: HTTPError(statusCode: nil, error: Error Domain=NSURLErrorDomain Code=-1009)" >&2; exit 1'
busy='echo "Error: HTTP status code: 503. statusCode: Optional(503)" >&2; exit 1'
unknown_key='echo "Error: HTTP status code: 401. Unauthenticated" >&2; exit 1'
accepted='echo "{\"status\":\"Accepted\"}"'
invalid='echo "{\"status\":\"Invalid\"}"'

# check NAME STATUS SENT WAITS ANSWER...
check() {
  local name=$1 want_status=$2 want_sent=$3 want_waits=$4 status=0 output sent waits n=0 answer
  shift 4
  rm -rf -- "$scratch/answers" "$scratch/sent" "$scratch/waits" "$scratch/out.zip"
  mkdir "$scratch/answers"
  for answer in "$@"; do
    n=$((n + 1))
    printf '%s\n' "$answer" > "$scratch/answers/$n"
  done
  output=$(SCRATCH="$scratch" PATH="$scratch/bin:$PATH" APP_STORE_CONNECT_API_KEY_PATH="$scratch/key" \
    APP_STORE_CONNECT_API_KEY_ID=id APP_STORE_CONNECT_API_ISSUER_ID=issuer \
    bash "$here/macos-sign-notarize.sh" "$scratch/ck-example" "$scratch/out.zip" \
    "$scratch/THIRD-PARTY-NOTICES.md" 2>&1) || status=$?
  sent=$(wc -l < "$scratch/sent" | tr -d ' ')
  waits=$(cat "$scratch/waits" 2>/dev/null | tr '\n' ' ' || true)
  if [[ "$status/$sent/$waits" != "$want_status/$want_sent/$want_waits" ]]; then
    printf '%s: got status %s, %s sent, waits "%s"\n%s\n' "$name" "$status" "$sent" "$waits" "$output" >&2
    exit 1
  fi
}

check 'accepted at once' 0 1 '' "$accepted"
check 'offline for a moment' 0 2 '30 ' "$offline" "$accepted"
check 'offline, then a busy server' 0 3 '30 60 ' "$offline" "$busy" "$accepted"
check 'offline for good' 1 4 '30 60 120 ' "$offline"
check 'a refused program' 1 1 '' "$invalid" "$accepted"
check 'a refused key' 1 1 '' "$unknown_key" "$accepted"
echo 'Notarizing is repeated only when Apple cannot be reached.'
finished=1
