#!/usr/bin/env bash
# What each macOS release binary is signed with, and what its signature is
# checked against. stage.sh and the release workflow both ask this script, so
# the signer and the hardening check cannot disagree about a binary.
#
# A release packs ck-cerebellum and the two helpers as apps, stage.sh places
# them as plain programs. The entitlements are the same either way. The options
# from check-args describe the plain program; check-macos-app.sh adapts them,
# because an app always has an Info.plist.
#
# Usage:
#   signing-inputs.sh entitlements <Mail events bound: yes|no> <binary name>
#     Prints the absolute path of the entitlements plist to sign with, or
#     nothing when the binary is signed with no entitlements.
#   signing-inputs.sh check-args <Mail events bound: yes|no> <binary name>
#     Prints the scripts/check-placed-hardening.sh options for the binary, one
#     argument per line (possibly none), to pass before its path.
#
# "App commands bound" is the answer of `release_build --app-commands-bound`:
# whether the build carries CEREBELLUM_APP_COMMANDS_REVIEW_REVISION (the Mail
# commands), CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION (Photoshop export),
# CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION (mail to an assigned address) or
# CEREBELLUM_NOTES_REVIEW_REVISION (Apple Notes).
#
# WHY. These parts send Apple Events to another app. macOS refuses that from
# a hardened program unless its signature carries
# com.apple.security.automation.apple-events, and refuses it without asking
# the person. So a build with any of them signs ck-cerebellum with that one
# entitlement, and a build with none of them signs it with none: a capability the
# module never uses must not be granted to it.
#
# The PIM helper keeps its own entitlements plist. Every other binary is
# signed with none.
#
# Only the PIM and FDA helpers may embed an Info.plist (their own). The
# module embeds none: macOS asks the person for Automation without a usage
# text, and a bundle identifier could re-file the module's existing
# path-keyed grants under that identifier. The app that a release packs has an
# Info.plist too, but it is a file of the app and not part of the program.
#
# Exit status: 0 with the answer on stdout, 2 on a usage error.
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
module_entitlements="$root/crates/cerebellum/resources/app-commands.entitlements.plist"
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
case "$binary" in
  ck-cerebellum-pim) printf '%s\n' --allow-info-plist ;;
  ck-cerebellum-fda) printf '%s\n' --allow-info-plist ;;
esac
