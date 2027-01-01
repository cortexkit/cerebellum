#!/usr/bin/env bash
# Sign a plain program, then package and notarize the exact ZIP. Compute its
# checksum only after this script returns.
set -euo pipefail

fail() {
  echo "$*" >&2
  exit 1
}

usage="usage: $0 <binary> <archive> <THIRD-PARTY-NOTICES.md> [entitlements]"
binary="${1:?$usage}"
archive="${2:?$usage}"
notices="${3:?$usage}"
: "${APP_STORE_CONNECT_API_KEY_PATH:?App Store Connect API key path is required}"
: "${APP_STORE_CONNECT_API_KEY_ID:?App Store Connect API key ID is required}"
: "${APP_STORE_CONNECT_API_ISSUER_ID:?App Store Connect API issuer ID is required}"
[[ -r "$APP_STORE_CONNECT_API_KEY_PATH" && -f "$binary" && ! -e "$archive" ]] ||
  fail "Needs a readable API key, the program $binary and no $archive yet."
[[ ${notices##*/} == THIRD-PARTY-NOTICES.md && -f "$notices" && -s "$notices" ]] ||
  fail "Not a non-empty THIRD-PARTY-NOTICES.md: $notices"

all_identities=$(security find-identity -v -p codesigning)
identity=$(awk -F'"' '$2 ~ /^Developer ID Application:/ { print $2 }' <<< "$all_identities")
if [[ -z "$identity" ]]; then
  fail 'No Developer ID Application identity; Apple Development cannot notarize a release.'
fi
[[ "$identity" != *$'\n'* ]] || fail 'More than one Developer ID Application identity; cannot choose a release signer.'

# The module accepts the native host only under its deployed name and
# Team ID 5R5846NBPW. Another valid Developer ID would notarize an unusable pair.
name=${binary##*/}
sign_args=(--force --options runtime --timestamp --identifier "$name" --sign "$identity")
if [[ $# -ge 4 ]]; then
  sign_args+=(--entitlements "${4:?$usage}")
fi
codesign "${sign_args[@]}" "$binary"
codesign --verify --strict \
  -R="identifier \"$name\" and anchor apple generic and certificate leaf[subject.OU] = \"5R5846NBPW\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists" \
  "$binary"

zip -q -j "$archive" "$binary" "$notices"
# A release counts only when all its packages come from one run, so a short loss
# of the connection to Apple must not end it. Submitting the same ZIP twice does
# no harm. An answer from Apple, also a refusal, is never asked for again.
errors="$archive.errors"
for wait in 30 60 120 last; do
  status=0
  result=$(xcrun notarytool submit "$archive" \
    --key "$APP_STORE_CONNECT_API_KEY_PATH" \
    --key-id "$APP_STORE_CONNECT_API_KEY_ID" \
    --issuer "$APP_STORE_CONNECT_API_ISSUER_ID" \
    --wait --output-format json 2> "$errors") || status=$?
  said=$(< "$errors")
  rm -- "$errors"
  [[ $status != 0 ]] || break
  printf '%s\n' "$said" >&2
  if [[ $wait == last ]] || ! grep -Eq 'NSURLErrorDomain|statusCode: (Optional\()?5[0-9]{2}' <<< "$result$said"; then
    fail "Notarization of $archive failed: $result"
  fi
  echo "::warning title=notary-unreachable::Apple's notary service didn't answer. Trying again in $wait seconds."
  sleep "$wait"
done
if ! jq -e '.status == "Accepted"' <<< "$result" >/dev/null; then
  fail "Notarization did not accept $archive: $result"
fi

# A ZIP may be unstapleable. Its accepted ticket is still available online.
if ! xcrun stapler staple "$archive"; then
  echo "::warning title=staple-pending::$archive notarized but not stapled."
fi
