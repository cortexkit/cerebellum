#!/usr/bin/env bash
# What each macOS release binary is signed with, and what its signature is
# checked against. stage.sh and the release workflow both ask this script, so
# the signer and the hardening check cannot disagree about a binary.
#
# Usage:
#   signing-inputs.sh entitlements <app commands bound: yes|no> <binary name>
#     Prints the absolute path of the entitlements plist to sign with, or
#     nothing when the binary is signed with no entitlements.
#   signing-inputs.sh check-args <app commands bound: yes|no> <binary name>
#     Prints the scripts/check-placed-hardening.sh options for the binary, one
#     argument per line (possibly none), to pass before its path.
#
# "App commands bound" is the answer of `release_build --app-commands-bound`:
# whether the build carries CEREBELLUM_APP_COMMANDS_REVIEW_REVISION.
#
# WHY. The Mail commands send Apple Events to Mail. macOS refuses that from a
# hardened program unless its signature carries
# com.apple.security.automation.apple-events, and refuses it without asking
# the person. So a build with the Mail commands signs ck-cerebellum with that
# one entitlement, and a build without them signs it with none: a capability
# the module never uses must not be granted to it.
#
# The PIM helper keeps its own entitlements plist. Every other binary is
# signed with none.
#
# Exit status: 0 with the answer on stdout, 2 on a usage error or when
# crates/cerebellum/build.rs no longer states its Info.plist switch in the
# form read below.
set -euo pipefail

usage() {
  echo "usage: $0 entitlements|check-args <yes|no> <binary name>" >&2
  exit 2
}

[ "$#" -eq 3 ] || usage
query="$1" bound="$2" binary="$3"
case "$query" in entitlements | check-args) ;; *) usage ;; esac
case "$bound" in yes | no) ;; *) usage ;; esac
[ -n "$binary" ] || usage

root="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." >/dev/null && pwd -P)"
module_entitlements="$root/crates/cerebellum/resources/ck-cerebellum-app-commands.entitlements.plist"
module_info_plist="$root/crates/cerebellum/resources/ck-cerebellum-Info.plist"
pim_entitlements="$root/crates/cerebellum-ability-pim/entitlements.plist"

entitlements=
case "$binary" in
  ck-cerebellum) [ "$bound" = no ] || entitlements="$module_entitlements" ;;
  ck-cerebellum-pim) entitlements="$pim_entitlements" ;;
esac

if [ "$query" = entitlements ]; then
  [ -z "$entitlements" ] || printf '%s\n' "$entitlements"
  exit 0
fi

[ -z "$entitlements" ] || printf '%s\n' --entitlements "$entitlements"
[ "$binary" = ck-cerebellum ] || exit 0

# build.rs embeds the module's Info.plist only in a build with the app
# commands, and only while this switch is on. Read the switch from the file
# that acts on it rather than restating it here, and refuse to guess when
# the line has changed form.
switch="$(sed -n -E 's/^const EMBED_MODULE_INFO_PLIST: bool = (true|false);$/\1/p' \
  "$root/crates/cerebellum/build.rs")"
case "$switch" in
  true | false) ;;
  *)
    echo "CANNOT DECIDE: crates/cerebellum/build.rs must state exactly one" >&2
    echo "'const EMBED_MODULE_INFO_PLIST: bool = true|false;' line." >&2
    exit 2
    ;;
esac
if [ "$bound" = yes ] && [ "$switch" = true ]; then
  printf '%s\n' --info-plist "$module_info_plist"
else
  printf '%s\n' --no-info-plist
fi
