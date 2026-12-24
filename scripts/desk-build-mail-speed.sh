#!/usr/bin/env bash
# Build the kit that measures Apple Mail on a test Mac: the signed probe
# (crates/cerebellum/examples/mail_inbox_probe.rs), the launcher that makes the
# probe responsible for its own permission, the made-up mail server and the seven
# scripts that run them: for the speed of the inbox, for replies and texts, for the
# reader of the mail to one address, for the replies to that mail, for the
# signatures that Mail adds by itself, for the number of messages after which Mail
# answers no program any more, and for the restart of Mail before that. Copy the
# printed folder to the test Mac.
#
# This only builds and signs. It starts no program of the kit and sends Mail
# nothing, so it is safe on a Mac with private mail.
#
# Usage: scripts/desk-build-mail-speed.sh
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
desk_dir="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk/mail-speed-${head:0:8}"
target_dir="$repo_root/target/desk-mail"
mkdir -p -- "$target_dir"

# Without this key the build leaves out `messages.reply`, which the probe calls.
# Any text turns it on, and this one says that the build is for a check only.
export CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION=mail-address-ci
probe="$target_dir/mail_inbox_probe.signed"
desk_build_example "$repo_root" "$target_dir" mail_inbox_probe "$probe"
desk_sign_and_check "$repo_root" "$probe" ckdev-cerebellum-mail-speed
(
  cd -- "$repo_root" &&
    cargo build --locked --target-dir "$target_dir" -p cerebellum-macos \
      --features desk-probe --example disclaim_launch
)

desk_new_dir "$desk_dir"
mv -- "$probe" "$desk_dir/mail_inbox_probe"
cp -- "$target_dir/debug/examples/disclaim_launch" \
  "$repo_root/scripts/desk/mail-speed/mail_lab.py" \
  "$repo_root/scripts/desk/mail-speed/mail-kit.sh" \
  "$repo_root/scripts/desk/mail-speed/mail_source.py" \
  "$repo_root/scripts/desk/mail-speed/mail_answers.py" \
  "$repo_root/scripts/desk/mail-speed/mail_signatures.py" \
  "$repo_root/scripts/desk/mail-speed/run-mail-speed.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-reply.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-source.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-answers.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-signatures.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-limit.sh" \
  "$repo_root/scripts/desk/mail-speed/run-mail-restart.sh" "$desk_dir/"
chmod 700 "$desk_dir/run-mail-speed.sh" "$desk_dir/run-mail-reply.sh" \
  "$desk_dir/run-mail-source.sh" "$desk_dir/run-mail-answers.sh" \
  "$desk_dir/run-mail-signatures.sh" "$desk_dir/run-mail-limit.sh" \
  "$desk_dir/run-mail-restart.sh"

printf '\nKit: %s\n' "$desk_dir"
desk_signature_lines "$desk_dir/mail_inbox_probe"
printf '\nCopy the folder to the test Mac and run there, at its own screen:\n'
printf '  ./%s/run-mail-speed.sh\n' "$(basename -- "$desk_dir")"
printf 'With the account that --keep-account leaves there, these need nobody, as long\n'
printf 'as macOS has already allowed the probe in this same folder:\n'
printf '  ./%s/run-mail-speed.sh --only filters\n' "$(basename -- "$desk_dir")"
printf '  ./%s/run-mail-reply.sh\n' "$(basename -- "$desk_dir")"
printf 'or only the ways of putting a text into a message (70 minutes at most):\n'
printf '  ./%s/run-mail-reply.sh --only text\n' "$(basename -- "$desk_dir")"
printf 'or the check of the reader for one address:\n'
printf '  ./%s/run-mail-source.sh\n' "$(basename -- "$desk_dir")"
printf 'or the check of messages.reply:\n'
printf '  ./%s/run-mail-answers.sh\n' "$(basename -- "$desk_dir")"
printf 'or what Mail does with the signatures of its settings:\n'
printf '  ./%s/run-mail-signatures.sh\n' "$(basename -- "$desk_dir")"
printf 'or what the commands say when Mail can make no more messages:\n'
printf '  ./%s/run-mail-limit.sh\n' "$(basename -- "$desk_dir")"
printf 'or whether the module restarts Mail for an allowed email:\n'
printf '  ./%s/run-mail-restart.sh\n' "$(basename -- "$desk_dir")"
printf 'They refuse on a Mac that is not a virtual machine.\n'
