#!/bin/bash
# Measures how fast Apple Mail answers about a large inbox of made-up mail.
# Only for a test Mac that is a virtual machine without private data. A person
# must be at its screen for the first run, because macOS asks two questions.
#
# Usage: ./run-mail-speed.sh [--sizes "200 5000 30000"] [--hand-move] [--keep-account]
#        ./run-mail-speed.sh --only filters [--sizes "2000 30000"]
#
#   --only filters  measure only Mail's own filters, and from 30,000 mails on also
#                   several events at a time. This asks nobody anything: the
#                   made-up account must already be in Mail, as --keep-account
#                   leaves it, and it stays there. mail_inbox_probe must already
#                   be allowed to control Mail, in this same folder.
#   --sizes         inbox sizes to measure, one after the other
#   --hand-move     also ask the person to move one mail out and back in Mail
#   --keep-account  leave the made-up account in Mail for another run
#
# mail-kit.sh, the probe, its launcher and mail_lab.py must lie next to this
# script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
sizes=
only=
hand_move=no
keep_account=no
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --only)
      only="${2:?--only needs a value}"
      [ "$only" = filters ] || refuse "--only knows filters, not $only"
      shift
      ;;
    --sizes) sizes="${2:?--sizes needs a value}"; shift ;;
    --hand-move) hand_move=yes ;;
    --keep-account) keep_account=yes ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
smallest=200
if [ "$only" = filters ]; then
  [ "$hand_move" = no ] || refuse "--hand-move needs a run without --only"
  sizes="${sizes:-2000 30000}"
  smallest=1000
  keep_account=yes
fi
sizes="${sizes:-200 5000 30000}"
for size in $sizes; do
  case "$size" in
    *[!0-9]* | 0*) refuse "a size must be a number: $size" ;;
  esac
  [ "$size" -ge "$smallest" ] || refuse "a size must be at least $smallest"
done

refuse_unless_ready
start_report mail-speed

# How long Mail gets to read an inbox of this size from the server. Afterwards it
# gets as long again to become quiet.
minutes_for() {
  if [ "$1" -le 1000 ]; then
    echo 10
  elif [ "$1" -le 10000 ]; then
    echo 45
  else
    echo 180
  fi
}

load_inbox() {
  local size="$1"
  progress "Loading $size mails"
  quit_mail
  lab load "$size" >/dev/null || stop "the server could not load $size mails"
  open_mail
  wait_for_mail "$size" "$(minutes_for "$size")"
  progress "Measuring $size mails"
}

compare_ids_after() {
  note "Ids after $1:"
  probe compare-ids "$2" || note "  the comparison failed"
}

# Three things that happen to every mailbox. Each comparison starts from a
# fresh list, so that one event doesn't hide behind the one before.
check_ids() {
  local size="$1" minutes
  minutes="$(minutes_for "$size")"
  note ""
  note "Do ids stay the same? ($size mails)"

  probe save-ids start || stop "the ids could not be read"
  quit_mail
  open_mail
  probe wait-synced "$size" 600 || note "  Mail was not quiet after the restart"
  compare_ids_after "quitting and starting Mail" start

  probe save-ids move || stop "the ids could not be read"
  lab move-out >/dev/null || stop "the server could not move a mail"
  probe wait-synced $((size - 1)) 600 || note "  Mail still shows the moved mail"
  lab move-back >/dev/null || stop "the server could not move the mail back"
  probe wait-synced "$size" 600 || note "  Mail does not show the mail again"
  compare_ids_after "one mail was moved out and back on the server" move

  if [ "$hand_move" = yes ]; then
    probe save-ids hand || stop "the ids could not be read"
    printf '\nIn Mail: drag the newest mail from the inbox to Archive, then back.\n'
    read -r -p 'Press Return when both moves are done. ' _ || stop "no answer"
    probe wait-synced "$size" 600 || note "  Mail was not quiet after the move"
    compare_ids_after "one mail was moved out and back in Mail" hand
  fi

  probe save-ids numbers || stop "the ids could not be read"
  quit_mail
  lab renumber >/dev/null || stop "the server could not renumber the mails"
  open_mail
  wait_for_mail "$size" "$minutes"
  compare_ids_after "the server gave every mail a new number" numbers
}

progress "Results go to $report"
note "Apple Mail speed on macOS $(sw_vers -productVersion), $(sysctl -n hw.ncpu) processors, $(($(sysctl -n hw.memsize) / 1073741824)) GB"
note "Started $(date '+%Y-%m-%d %H:%M'). Made-up mail only. Times are in milliseconds."

# The number of mails for the first start is small, so that the account can be
# checked before a large inbox is loaded.
start_server 200

if [ "$only" = filters ]; then
  open_mail
  check_account
  for size in $sizes; do
    load_inbox "$size"
    probe filters || note "The filters at $size mails ended early"
    if [ "$size" -ge 30000 ]; then
      probe parallel || note "Several events at a time at $size mails ended early"
    fi
  done
  note ""
  note "Finished $(date '+%Y-%m-%d %H:%M')."
  exit 0
fi

if ! profile_listed; then
  mail_runs && stop "quit Mail first, then start this script again"
  account="$(lab profile)" || stop "the account profile could not be written"
  open "$account" || stop "the account profile could not be opened"
  account_asked=yes
  cat <<'STEPS'

Install the made-up account, once:
  1. Open System Settings > General > Device Management.
  2. Double-click "Mail speed test (made-up account)".
  3. Click Install, and confirm with this Mac's password.
STEPS
  read -r -p 'Press Return when it is installed. ' _ || stop "no answer"
fi

open_mail
printf '\nIf Mail shows a welcome window, close it. When macOS asks whether\n'
printf 'mail_inbox_probe may control Mail, click Allow.\n\n'
check_account

first=yes
for size in $sizes; do
  load_inbox "$size"
  probe measure || note "The measurements at $size mails ended early"
  probe order || note "The order at $size mails could not be read"
  if [ "$first" = yes ]; then
    # What happens to ids doesn't depend on the size, and a small inbox shows
    # it in minutes instead of hours.
    check_ids "$size"
    first=no
  fi
  note ""
  note "One new mail arrives while Mail runs ($size mails before):"
  arrived="$SECONDS"
  lab add >/dev/null || stop "the server could not add a mail"
  probe wait-synced $((size + 1)) 900 || note "  Mail did not show it"
  note "  This took $((SECONDS - arrived)) s, of which at least 6 s are waiting for quiet"
  probe order || note "The order after the new mail could not be read"
done
note ""
note "Finished $(date '+%Y-%m-%d %H:%M')."
