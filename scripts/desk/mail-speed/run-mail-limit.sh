#!/bin/bash
# Makes messages in Apple Mail until it answers no program any more, and checks what
# the commands for emails and the reader for one mail address say near that limit and
# at it, and that they make and send nothing then. Made-up mail only. Only for a test
# Mac that is a virtual machine without private data. It asks nobody anything: the
# made-up account must already be in Mail, as `run-mail-speed.sh --keep-account`
# leaves it, and mail_inbox_probe must already be allowed to control Mail.
#
# Usage: ./run-mail-limit.sh [--remove-account]
#
#   --remove-account  remove the made-up account afterwards; without this it stays
#
# It takes about 5 minutes and ends after 30 in any case, with status 0 only if
# everything was measured and right. Mail is started again at the end, because until
# then no program gets an answer from it. That leaves about 60 empty drafts of the kit
# at the made-up server, which goes with the run.
#
# mail-kit.sh, the probe, its launcher, mail_lab.py and mail_answers.py must lie next
# to this script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own
# bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
# After this many minutes the run is ended, whatever it is doing. Cleaning up comes on
# top.
limit=30
# The mail that the reply answers and the reader reads. mail_answers.py makes it.
mail=plain
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --remove-account) keep_account=no ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
[ -f "$kit/mail_answers.py" ] || refuse "mail_answers.py is missing next to this script"

refuse_unless_ready
start_report mail-limit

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

# A Mail at its limit can't be asked to quit. The kit's clean-up notices that and ends
# it, also when this run stops early.
before_cleanup() {
  local sleeping
  [ -n "$watchdog" ] || return 0
  # First the shell, because it goes on when only its sleep has ended.
  sleeping="$(pgrep -P "$watchdog")"
  kill "$watchdog" 2>/dev/null
  kill "$sleeping" 2>/dev/null
  wait "$watchdog" 2>/dev/null
}

progress "Results go to $report"
note "The limit of the real Mail, started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
start_watchdog
start_server 0
open_mail
check_account
count="$(python3 -B "$kit/mail_answers.py" --folder "$scratch" load)" ||
  stop "the made-up server does not answer"
# Programs may have made messages in the Mail that was open.
quit_mail
open_mail
check_account
wait_for_mail "$count" 2
probe wait-exactly "$count" 300 || stop "Mail does not show all of the made-up mails"
probe reply-check || stop "messages can't be sent safely here"
progress "Waiting until Mail makes messages quickly"
probe answers ready || note "Mail was NOT quick when the messages began"

progress "Making messages until Mail answers no program any more"
probe limit "$mail"
result=$?

progress "Starting Mail again"
end_mail || stop "Mail did not end"
open_mail fresh
check_account
probe room 1 || stop "the new Mail counts messages that nobody made in it"
note "After its restart Mail answers again"
note "Finished at $(date '+%H:%M')"
if [ "$result" = 0 ]; then
  note "Everything was right near the limit and at it."
else
  note "NOT everything was measured and right. The report says what."
fi
exit "$result"
