#!/bin/bash
# Reports how Apple Mail sends a reply when a program asks it to, with made-up
# mail only. Only for a test Mac that is a virtual machine without private data.
# It asks nobody anything: the made-up account must already be in Mail, as
# `run-mail-speed.sh --keep-account` leaves it, and mail_inbox_probe must already
# be allowed to control Mail.
#
# Usage: ./run-mail-reply.sh [--remove-account]
#
#   --remove-account  remove the made-up account afterwards; without this it stays
#
# mail-kit.sh, the probe, its launcher and mail_lab.py must lie next to this
# script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own bash
# 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
# No case starts after this many minutes.
minutes=60
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --remove-account) keep_account=no ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done

refuse_unless_ready
start_report mail-reply

restart_mail() {
  if mail_runs && ! probe quit-mail; then
    note "Mail did not quit when asked and was ended"
    end_mail || stop "Mail did not end"
  fi
  open_mail
  check_account
  wait_for_mail "$count" 2
}

# No outgoing message open and nothing in the outbox. Mail may keep a message in
# its list after sending it, and then only a new start removes it.
clean_state() {
  probe reply-clean && return
  progress "Starting Mail again for a clean state"
  restart_mail
  probe reply-clean
}

# The folder is emptied afterwards, so what the next case finds in it came late.
describe_received() {
  lab received "$1" >>"$report" || note "  what the server received could not be read"
  lab clear-sent >/dev/null
}

run_case() {
  local name="$1" late
  late="$(lab clear-sent | tr -cd 0-9)"
  [ "$late" = 0 ] || note "($late mails that arrived after the last case were removed)"
  case "$name" in
    8a) lab smtp refuse >/dev/null || return ;;
    8b) lab smtp off >/dev/null || return ;;
  esac
  probe reply "$name" || note "  Case $name ended early"
  describe_received "$name"
  case "$name" in
    8a) lab smtp accept >/dev/null || return ;;
    8b) lab smtp on >/dev/null || return ;;
    *) return 0 ;;
  esac
  probe reply-outbox || note "  the outbox could not be watched"
  describe_received "$name"
}

progress "Results go to $report"
note "How Apple Mail sends a reply, on macOS $(sw_vers -productVersion)"
note "Started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
note "Languages: $(defaults read -g AppleLanguages 2>/dev/null | tr -d ' \n')"
note "What Mail's dictionary says an outgoing message has:"
awk '/<class name="outgoing message"/ { on = 1 } /<\/class>/ { on = 0 }
  on && /<(element|property|contents) / { gsub(/^[ \t]+/, "  "); print }' \
  /System/Applications/Mail.app/Contents/Resources/Mail.sdef >>"$report"

start_server 0
lab load-replies >/dev/null || stop "the server could not load the mails"
names="$(lab reply-names)" || stop "the names of the cases could not be read"
count="$(printf '%s\n' "$names" | wc -l | tr -d ' ')"

open_mail
check_account
restart_mail
probe reply-check || stop "replies can't be sent safely here"

for name in $names; do
  if [ "$SECONDS" -ge $((minutes * 60)) ]; then
    note "Case $name: not run, because $minutes minutes were over"
  elif ! clean_state; then
    note "Case $name: not run, because Mail could not be brought to a clean state"
  else
    progress "Case $name"
    run_case "$name" || note "  Case $name: the made-up server could not be switched"
  fi
done
note ""
note "Finished $(date '+%Y-%m-%d %H:%M')."
