#!/bin/bash
# Lets the finished `messages.reply` answer made-up mails in the real Apple Mail, and
# compares each reply with what the made-up server sent and got, by mail_answers.py.
# No person sees the question whether to send a reply: the probe says yes to it. All
# else is the code of the module. Only for a test Mac that is a virtual machine
# without private data. It asks nobody anything: the made-up account must already be
# in Mail, as `run-mail-speed.sh --keep-account` leaves it, and mail_inbox_probe must
# already be allowed to control Mail.
#
# Usage: ./run-mail-answers.sh [--signature-below | --copy-to-sender cc|bcc|both]
#                              [--remove-account]
#
#   --signature-below  start Mail as if its setting "Place signature above quoted text"
#                      were off. That holds for this run only and changes no setting.
#                      Mail then puts each reply below the original, so a case passes
#                      when messages.reply refused it and nothing was sent
#   --copy-to-sender X start Mail as if it were set to put the person into Cc, into Bcc or
#                      into both of every message. That holds for this run only, too. A
#                      case passes when the copy went out with the reply and
#                      messages.reply says so. The same is expected without this option
#                      when Mail itself is set so
#   --remove-account   remove the made-up account afterwards; without this it stays
#
# It takes about 10 minutes and ends after 40 in any case. It ends with a table of all
# cases, and with status 0 only if every case passed. A case that could not be measured
# has not passed.
#
# mail-kit.sh, the probe, its launcher, mail_lab.py and mail_answers.py must lie next
# to this script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own
# bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
# No step starts after this many minutes, and after the second number the run is
# ended, whatever it is doing. Cleaning up comes on top.
minutes=25
limit=40
# Mail saves an open message within 30 seconds, so a draft of ours shows by then.
seconds_after_last=40
loaded=no
count=0
table_printed=no
watchdog=
# The options for the judge.
below=()
copied=()
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --signature-below)
      below=(--signature-below)
      mail_arguments+=(-SignaturePlacedAboveQuotedText NO)
      ;;
    --copy-to-sender)
      copy_to_sender "${2:-}"
      copied=(--copy-to-sender "$2")
      shift
      ;;
    --remove-account) keep_account=no ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
[ -f "$kit/mail_answers.py" ] || refuse "mail_answers.py is missing next to this script"

refuse_unless_ready
start_report mail-answers

judge() { python3 -B "$kit/mail_answers.py" --folder "$scratch" "$@"; }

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

stop_watchdog() {
  local sleeping
  [ -n "$watchdog" ] || return 0
  # First the shell, because it goes on when only its sleep has ended.
  sleeping="$(pgrep -P "$watchdog")"
  kill "$watchdog" 2>/dev/null
  kill "$sleeping" 2>/dev/null
  wait "$watchdog" 2>/dev/null
  watchdog=
}

# What Mail has to do after each start before the replies go on.
after_restart() {
  wait_for_mail "$count" 2
  probe wait-exactly "$count" 300 || note "Mail does not show all of the made-up mails"
  progress "Waiting until Mail makes messages quickly"
  probe answers ready || note "Mail was NOT quick when the replies went on"
}

# Mail with the made-up mails, nothing open and nothing in the outbox. A message that
# Mail keeps in its list after closing it goes only with a new start.
start_mail() {
  count="$(judge load)" || stop "the made-up server does not answer"
  loaded=yes
  quit_mail
  open_mail
  check_account
  wait_for_mail "$count" 2
  probe wait-exactly "$count" 300 || note "Mail does not show all of the made-up mails"
  probe reply-check || stop "replies can't be sent safely here"
  probe reply-clean || stop "Mail could not be brought to a clean state"
  lab clear-sent >/dev/null || stop "the made-up server does not answer"
  progress "Waiting until Mail makes messages quickly"
  probe answers ready || note "Mail was NOT quick when the replies began"
}

run_steps() {
  local steps step end
  end=$((SECONDS + minutes * 60))
  steps="$(judge steps)" || stop "the steps could not be read"
  while IFS= read -r step; do
    if [ "$SECONDS" -ge "$end" ]; then
      note "Not run, because $minutes minutes were over: $step"
      continue
    fi
    make_room 2
    progress "Case ${step#* }"
    # Without its own input the probe would take the other steps' lines.
    # shellcheck disable=SC2086
    probe answers $step </dev/null || note "  ${step#* } ended early"
  done <<<"$steps"
}

look_afterwards() {
  progress "Waiting $seconds_after_last seconds for drafts that Mail leaves"
  sleep "$seconds_after_last"
  judge after || note "The server's folders could not be read"
  probe answers end || note "What is left in Mail could not be read"
}

print_table() {
  local result
  table_printed=yes
  {
    printf '\nWhat the server got\n-------------------\n\n'
    judge mails
  } >>"$report"
  # In macOS's bash an empty list counts as unset.
  judge table ${below[@]+"${below[@]}"} ${copied[@]+"${copied[@]}"} >"$scratch/table"
  result=$?
  {
    printf '\nmessages.reply in Apple Mail, on macOS %s\n\n' "$(sw_vers -productVersion)"
    cat "$scratch/table"
  } | tee -a "$report"
  return "$result"
}

# However the run ends, it says which cases it measured, and Mail keeps no message of
# the kit open. Mail lists closed messages until its next start, which the kit's
# clean-up brings by quitting Mail.
before_cleanup() {
  stop_watchdog
  [ "$loaded" = yes ] || return 0
  [ "$table_printed" = yes ] || print_table
  if [ "$mail_checked" = yes ] && mail_runs; then
    probe reply-clean 2>/dev/null
  fi
}

progress "Results go to $report"
note "messages.reply with the real Mail, started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
[ "${#below[@]}" = 0 ] || note "Mail puts signatures below the quoted text in this run."
[ "${#copied[@]}" = 0 ] || note "Mail puts the sender into every message in this run: ${copied[1]}."
start_watchdog
start_server 0
open_mail
check_account
start_mail
run_steps
look_afterwards
note "Finished at $(date '+%H:%M')"
print_table
