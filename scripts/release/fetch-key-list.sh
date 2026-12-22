#!/usr/bin/env bash
# Fetch the public lists before the signing tool checks the release key.
#
# The tool refuses a list whose number is below MINIMUM_RELEASE_LIST_NUMBER in
# crates/cerebellum-bridge-protocol/src/peer_trust.rs. A build machine remembers
# no earlier list, so it can't notice by itself that all addresses serve an old one.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  printf 'usage: fetch-key-list.sh PEER_TRAILER OUT\n' >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
source "$here/../lib/fail-closed-exit.sh"

# The list inside the program must reach the same number: a computer without a
# stored list starts from it.
bash "$here/peer-signing.sh" release "$1" check-bundled-list

scratch=$(mktemp -d)
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT

# Match cortexkit_trust::MAX_ENVELOPE_BYTES, the limit for the signed file.
max_bytes=1048576
selection=(newest-key-list "$2")
for host in cortexkit.io models.cortexkit.io rdv.cortexkit.io; do
  url="https://$host/.well-known/cortexkit-keys.json"
  file="$scratch/$host.json"
  : > "$file"
  # Ignore curl configuration so it cannot enable redirects.
  if ! status=$(curl --disable --proto '=https' --connect-timeout 5 --max-time 15 \
      --max-filesize "$max_bytes" --silent --show-error \
      --output "$file" --write-out '%{http_code}' "$url"); then
    printf 'Skipping %s: download failed\n' "$url" >&2
    continue
  fi
  if [[ $status != 200 ]]; then
    printf 'Skipping %s: HTTP %s, expected 200\n' "$url" "$status" >&2
    continue
  fi
  # Older versions of curl do not enforce --max-filesize on chunked responses.
  bytes=$(wc -c < "$file")
  if [[ $bytes -gt $max_bytes ]]; then
    printf 'Skipping %s: response exceeds the %s byte size limit\n' "$url" "$max_bytes" >&2
    continue
  fi
  selection+=("$file")
done

if [[ ${#selection[@]} -eq 2 ]]; then
  printf 'error: no key list could be downloaded\n' >&2
  exit 1
fi
bash "$here/peer-signing.sh" release "$1" "${selection[@]}"
finished=1
