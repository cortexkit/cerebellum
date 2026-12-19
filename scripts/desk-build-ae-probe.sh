#!/usr/bin/env bash
# Build the attended Automation permission measurement
# (crates/cerebellum/examples/ae_permission_probe.rs) as three signed copies,
# for the Mac's owner to run with the person present. Workers build it but
# never run it.
#
# WHAT IT MEASURES. The release module will need an embedded Info.plist with
# a usage text before macOS asks the person to let it control Mail. Today
# macOS files the module's Accessibility, Screen Recording and Input
# Monitoring grants under its file path, because it has no bundle identifier.
# If an embedded CFBundleIdentifier makes macOS file them under that
# identifier instead, every existing grant would stop applying. The three
# copies differ only in what Info.plist they embed; all are hardened, carry
# the module's Apple Events entitlement and have one signing identifier:
#   V1  no Info.plist;
#   V2  an Info.plist with the usage text and CFBundleName, no CFBundleIdentifier;
#   V3  the V2 keys plus CFBundleIdentifier equal to the signing identifier.
# V2 and V3 run from the same path, one after the other, so a second prompt
# for V3 can only come from the bundle identifier, not from a new path.
#
# Usage: scripts/desk-build-ae-probe.sh
# The copies go to a new ~/ck-desk/ae-probe/<commit> directory, and the
# steps to run and clean up are printed at the end.
set -euo pipefail

repo_root="$(cd -P -- "$(dirname -- "$0")/.." >/dev/null && pwd -P)"
# shellcheck source=lib/desk-apple-events.sh
source "$repo_root/scripts/lib/desk-apple-events.sh"

if [ "$#" -ne 0 ]; then
  echo "usage: $0" >&2
  exit 2
fi
desk_refuse_unless_ready "$repo_root"
head="$(git -C "$repo_root" rev-parse --verify HEAD)"
identifier=ckdev-cerebellum-ae-probe
example=ae_permission_probe
desk_dir="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk/ae-probe/${head:0:8}"
scratch="/tmp/cereb-desk/ae-probe-${head:0:8}"

# Keep the desk build apart from the normal dev and release outputs.
target_dir="$repo_root/target/desk-ae-probe"
mkdir -p -- "$target_dir"
v2_plist="$target_dir/v2.Info.plist"
v3_plist="$target_dir/v3.Info.plist"
desk_info_plist "$repo_root" "$v2_plist" "$identifier"
desk_info_plist "$repo_root" "$v3_plist" "$identifier" "$identifier"

# A signature cannot add or remove an embedded section, so each copy is its
# own link of the same source.
desk_build_example "$repo_root" "$target_dir" "$example" "$target_dir/v1" ""
desk_sign_and_check "$repo_root" "$target_dir/v1" "$identifier" --no-info-plist
desk_build_example "$repo_root" "$target_dir" "$example" "$target_dir/v2" "$v2_plist"
desk_sign_and_check "$repo_root" "$target_dir/v2" "$identifier" --info-plist "$v2_plist"
desk_build_example "$repo_root" "$target_dir" "$example" "$target_dir/v3" "$v3_plist"
desk_sign_and_check "$repo_root" "$target_dir/v3" "$identifier" --info-plist "$v3_plist"

desk_new_dir "$desk_dir"
v1_path="$desk_dir/v1-no-info-plist/$example"
same_path="$desk_dir/v2-then-v3/$example"
v3_held="$desk_dir/held/$example.v3-with-bundle-id"
mkdir -m 700 -- "$desk_dir/v1-no-info-plist" "$desk_dir/v2-then-v3" "$desk_dir/held"
mv -- "$target_dir/v1" "$v1_path"
mv -- "$target_dir/v2" "$same_path"
mv -- "$target_dir/v3" "$v3_held"

printf '\nSigned copies (same identifier, different embedded Info.plist):\n'
for copy in "V1:$v1_path" "V2:$same_path" "V3:$v3_held"; do
  printf '  %s %s\n' "${copy%%:*}" "${copy#*:}"
  desk_signature_lines "${copy#*:}"
done
desk_note_launcher

printf -v run 'CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME=%q %q' "$scratch" "$DESK_DISCLAIM_LAUNCH"
printf '\nWith the person present, open TextEdit and make the private scratch directory:\n'
printf '  mkdir -p /tmp/cereb-desk && chmod 700 /tmp/cereb-desk && mkdir -m 700 %q\n' "$scratch"
printf '\nEach launch is responsible for itself, so a prompt names %s.\n' "$identifier"
printf 'Note for each step whether a prompt appears, and the printed line.\n'
printf '\nStep 1, V1 (no Info.plist); if a prompt appears, allow it:\n  %s %q\n' "$run" "$v1_path"
printf '\nStep 2, V2 (Info.plist without a bundle identifier); allow the prompt:\n  %s %q\n' "$run" "$same_path"
printf '\nStep 3, V3 at the same path (Info.plist with the bundle identifier).\n'
printf 'Replace the file first; removing it before copying gives macOS a new file\n'
printf 'rather than new bytes under a signature it has already read:\n'
printf '  rm -- %q && cp -- %q %q\n' "$same_path" "$v3_held" "$same_path"
printf '  %s %q\n' "$run" "$same_path"
printf '\nReading the results:\n'
printf '  V1: a prompt means no Info.plist is needed; aesend=-1743 with no prompt\n'
printf '      means macOS refuses a program without a usage text, silently.\n'
printf '  V2: a prompt, then aesend=0 reply=yes, means an Info.plist without a\n'
printf '      bundle identifier works and the grant stays filed under the path.\n'
printf '  V3: a new prompt after V2 was allowed means the bundle identifier moved\n'
printf '      the key macOS files grants under; no prompt and aesend=0 means the\n'
printf '      path key still applies.\n'
printf '\nAfterwards, remove every entry for %s under System Settings >\n' "$identifier"
printf 'Privacy & Security > Automation. From a terminal, this clears only an entry\n'
printf 'filed under the bundle identifier:\n'
printf '  tccutil reset AppleEvents %s\n' "$identifier"
printf 'Then delete the copies, the run logs and the scratch directory:\n'
printf '  rm -rf -- %q %q /tmp/cereb-desk/run-ae-probe-*.log\n' "$desk_dir" "$scratch"
