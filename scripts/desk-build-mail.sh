#!/usr/bin/env bash
# Build the attended Apple Mail desk check (crates/cerebellum/examples/
# mail_desk_check.rs) signed the way the release module is signed in a build
# with the Mail commands, for the Mac's owner to run with the person present.
# Workers build it but never run it.
#
# The copy carries the module's Info.plist under its own identifier and name
# (ckdev-cerebellum-mail-desk), is hardened, and carries exactly the module's
# Apple Events entitlement. So the Automation prompt and its usage text are
# the ones a release would show, and the permission the person grants belongs
# to the desk program, never to the installed module.
#
# Usage: scripts/desk-build-mail.sh
# The signed copy goes to a new ~/ck-desk/mail-<commit> directory, and the
# commands to launch and clean up are printed at the end.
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
identifier=ckdev-cerebellum-mail-desk
example=mail_desk_check
desk_dir="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk/mail-${head:0:8}"
scratch="/tmp/cereb-desk/mail-${head:0:8}"

# Keep the desk build apart from the normal dev and release outputs.
target_dir="$repo_root/target/desk-mail"
mkdir -p -- "$target_dir"
plist="$target_dir/$identifier.Info.plist"
desk_info_plist "$repo_root" "$plist" "$identifier" "$identifier"
built="$target_dir/$example.signed"
desk_build_example "$repo_root" "$target_dir" "$example" "$built" "$plist"
desk_sign_and_check "$repo_root" "$built" "$identifier" --info-plist "$plist"

desk_new_dir "$desk_dir"
mv -- "$built" "$desk_dir/$example"

printf '\nSigned desk check: %s\n' "$desk_dir/$example"
desk_signature_lines "$desk_dir/$example"
desk_note_launcher
printf '\nWith the person present and Mail open, make the private scratch directory:\n'
printf '  mkdir -p /tmp/cereb-desk && chmod 700 /tmp/cereb-desk && mkdir -m 700 %q\n' "$scratch"
printf '\nLaunch it as responsible for itself, so the Automation prompt names\n'
printf '%s and not the terminal or agent that started it:\n' "$identifier"
printf '  CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME=%q %q %q --from ADDRESS\n' \
  "$scratch" "$DESK_DISCLAIM_LAUNCH" "$desk_dir/$example"
printf 'Add --send-to ADDRESS to also send the one fixed test message.\n'
printf 'The run log is under /tmp/cereb-desk; the check prints nothing.\n'
printf '\nAfterwards, remove the desk grant: in System Settings > Privacy & Security >\n'
printf 'Automation, turn off Mail under %s, or from a terminal\n' "$identifier"
printf '(this clears an entry filed under that identifier only):\n'
printf '  tccutil reset AppleEvents %s\n' "$identifier"
printf 'Then delete the desk copy and scratch directory:\n'
printf '  rm -rf -- %q %q\n' "$desk_dir" "$scratch"
