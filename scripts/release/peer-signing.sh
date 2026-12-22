#!/usr/bin/env bash
# Run the tool that signs and checks the Linux and Windows programs, after making
# sure that it trusts the right root key.
#
#   peer-signing.sh release|rehearsal PATH_TO_TOOL TOOL_ARGUMENTS...
#
# A release and a rehearsal run the same commands. They differ only in the root
# key behind the list of signing keys: a release needs CortexKit's own, and a
# rehearsal uses a root made for that run. Only a test build of the tool knows
# throwaway roots, and it knows no other, so neither can pass for the other.
set -euo pipefail

mode=${1:?usage: peer-signing.sh release|rehearsal TOOL ARGUMENTS...}
tool=${2:?missing path of the peer-trailer tool}
shift 2
case "$mode" in
  release) expected=production ;;
  rehearsal) expected=throwaway ;;
  *) printf 'error: unknown signing mode: %s\n' "$mode" >&2; exit 2 ;;
esac
# Windows programs can end the line with a carriage return.
trusted=$("$tool" trust-root | tr -d '\r')
if [[ $trusted != "$expected" ]]; then
  printf 'error: a %s needs a peer-trailer tool that trusts the %s root key; this one trusts: %s\n' \
    "$mode" "$expected" "${trusted:-nothing}" >&2
  exit 1
fi
exec "$tool" "$@"
