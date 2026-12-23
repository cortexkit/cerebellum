#!/bin/bash
# Checks that the module restarts Apple Mail by itself when Mail has made too many
# messages for programs and an allowed email waits, and that it doesn't when that could
# cost a person something. Made-up mail only. Only for a test Mac that is a virtual
# machine without private data. It asks nobody anything: the made-up account must
# already be in Mail, as `run-mail-speed.sh --keep-account` leaves it, and
# mail_inbox_probe must already be allowed to control Mail.
#
# Usage: ./run-mail-restart.sh [--only CASE] [--remove-account]
#
#   --only CASE       one of the cases below
#   --remove-account  remove the made-up account afterwards; without this it stays
#
# Each case fills a new Mail with 48 messages and then answers a made-up mail, for
# which the probe says yes to the card:
#
#   window  a visible message with unsaved text is open: no restart
#   front   Mail is the app in front: no restart
#   outbox  an email waits in the outbox, because the server is off: no restart
#   works   nothing is in the way: Mail is restarted and the reply arrives once
#
# Nobody may touch the test Mac meanwhile. The module waits until nobody has used it for
# five minutes; the probe makes that five seconds, because it can't be made up. It takes
# about 15 minutes and ends after 60 in any case, with status 0 only if every case was
# measured and right.
#
# mail-kit.sh, the probe, its launcher, mail_lab.py and mail_answers.py must lie next
# to this script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own
# bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
cases="window front outbox works"
# After this many minutes the run is ended, whatever it is doing. Cleaning up comes on
# top.
limit=60
# The mail that the reply answers. mail_answers.py makes it.
mail=plain
wrong=
server_off=no
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --remove-account) keep_account=no ;;
    --only)
      shift
      case "${1:-}" in
        window | front | outbox | works) cases="$1" ;;
        *) refuse "--only needs one of: $cases" ;;
      esac
      ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
[ -f "$kit/mail_answers.py" ] || refuse "mail_answers.py is missing next to this script"

refuse_unless_ready
start_report mail-restart

watchdog=
start_watchdog() {
  (
    sleep $((limit * 60))
    printf 'The time for the run is over\n'
    # The shell acts on the signal only when the running program has ended.
    pkill -x mail_inbox_probe
    kill -TERM "$$"
  ) &
  watchdog=$!
}

switch_server_on() {
  [ "$server_off" = yes ] || return 0
  lab smtp on >/dev/null || return 1
  server_off=no
}

before_cleanup() {
  local sleeping
  switch_server_on
  [ -n "$watchdog" ] || return 0
  # First the shell, because it goes on when only its sleep has ended.
  sleeping="$(pgrep -P "$watchdog")"
  kill "$watchdog" 2>/dev/null
  kill "$sleeping" 2>/dev/null
  wait "$watchdog" 2>/dev/null
}

# A Mail in which no program made a message, with its main window and nothing else.
new_mail() {
  if mail_runs; then
    # A Mail with an unsaved message doesn't quit when it is asked.
    probe quit-mail 2>/dev/null || end_mail || stop "Mail did not end"
  fi
  open_mail fresh
  check_account
  wait_for_mail "$count" 2
  probe wait-exactly "$count" 300 || stop "Mail does not show all of the made-up mails"
  probe reply-check || stop "replies can't be sent safely here"
  probe reply-clean || stop "Mail could not be brought to a clean state"
  lab clear-sent >/dev/null || stop "the made-up server does not answer"
  progress "Waiting until Mail makes messages quickly"
  probe answers ready || note "Mail was NOT quick when the messages began"
}

run_case() {
  new_mail
  case "$1" in
    front) open -b com.apple.mail || stop "Mail could not be brought to the front" ;;
    # A window of the Finder in front, as the app that has to stay there.
    *) open "$scratch" || stop "the Finder could not be brought to the front" ;;
  esac
  if [ "$1" = outbox ]; then
    lab smtp off >/dev/null || stop "the made-up server could not be switched off"
    server_off=yes
  fi
  progress "Case $1: 48 messages, and then a reply that is allowed"
  if probe restart "$mail" "$1"; then
    note "Case $1: right"
  else
    note "Case $1: NOT right"
    wrong="$wrong $1"
  fi
  switch_server_on || stop "the made-up server could not be switched on"
}

progress "Results go to $report"
note "A restart of the real Mail, started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
start_watchdog
start_server 0
open_mail
check_account
count="$(python3 -B "$kit/mail_answers.py" --folder "$scratch" load)" ||
  stop "the made-up server does not answer"
for case in $cases; do
  run_case "$case"
done
note "Finished at $(date '+%H:%M')"
if [ -n "$wrong" ]; then
  note "NOT everything was measured and right:$wrong. The report says what."
  exit 1
fi
note "Everything was right:" "$cases"
