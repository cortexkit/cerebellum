#!/bin/bash
# Reports which signature Apple Mail adds by itself to a message that a program
# makes, and whether the commands' emails go out with their own text only while the
# person has signatures of their own. Made-up mail only. Only for a test Mac that is
# a virtual machine without private data. It asks nobody anything: the made-up
# account must already be in Mail, as `run-mail-speed.sh --keep-account` leaves it,
# and mail_inbox_probe must already be allowed to control Mail.
#
# Usage: ./run-mail-signatures.sh [--remove-account] [--only SETTING]
#
#   --remove-account  remove the made-up account afterwards; without this it stays
#   --only SETTING    only one of the four: none, own, random or old
#
# In four settings (no signature chosen; one own signature; at random with two; at
# random with an old temporary signature of ours in the list, too) it sends new
# emails and replies, each made once by script without the commands and once by the
# commands' own code. Mail is started again in between, because on macOS 27 it answers
# no program after 63 messages; the settings are kept. All four take about an hour,
# and it ends after 90 minutes in any case. It ends with a table, and with status 0
# only if every email of ours was right. Where Mail adds nothing to the emails made
# without the commands, the table says that the others prove nothing about signatures.
# However the run ends, Mail's signatures and the choice between them are put back.
# After a run that was killed, the next one puts them back first.
#
# mail-kit.sh, the probe, its launcher, mail_lab.py, mail_answers.py and
# mail_signatures.py must lie next to this script, as scripts/desk-build-mail-speed.sh
# puts them. Runs on macOS's own bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
# No step starts after this many minutes, and after the second number the run is
# ended, whatever it is doing. Cleaning up comes on top.
minutes=75
limit=90
loaded=no
count=0
table_printed=no
watchdog=
only=()
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --remove-account) keep_account=no ;;
    --only)
      only=(--only "${2:-}")
      shift
      ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
for file in mail_answers.py mail_signatures.py; do
  [ -f "$kit/$file" ] || refuse "$file is missing next to this script"
done

refuse_unless_ready
start_report mail-signatures

# An empty list counts as unset in macOS's own bash 3.2.
judge() { python3 -B "$kit/mail_signatures.py" --folder "$scratch" ${only[@]+"${only[@]}"} "$@"; }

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

# The probe writes what has to be put back into its private folder before it changes
# anything. A folder of an earlier run is still there when that run was killed, so
# this puts right what it left, too.
put_signatures_back() {
  local file folder try
  for file in "$root"/mail-signatures-*/signatures-before; do
    [ -f "$file" ] || continue
    folder="$(dirname -- "$file")"
    mail_runs || (open_mail fresh)
    # A Mail that has just started may not list its account yet, and the probe
    # refuses to change anything then.
    for try in 1 2 3 4 5; do
      scratch="$folder" probe signatures back && continue 2
      [ "$try" -eq 5 ] || sleep 5
    done
    note "Mail's signatures could NOT be put back. Before the run Mail had this choice:"
    note "$(cat "$file")"
    note "Set it by hand in Mail > Settings > Signatures, and delete there the signatures"
    note "Own A, Own B and each one that begins with \"Alfonso temporary text\"."
  done
}

# What Mail has to do after each start before the emails go on.
after_restart() {
  wait_for_mail "$count" 5
  probe wait-exactly "$count" 300 || note "Mail does not show all of the made-up mails"
  progress "Waiting until Mail makes messages quickly"
  probe answers ready || note "Mail was NOT quick when the emails went on"
}

# Mail with the mails to answer, nothing open and nothing in the outbox.
start_mail() {
  count="$(judge load)" || stop "the made-up server does not answer"
  loaded=yes
  quit_mail
  open_mail
  check_account
  put_signatures_back
  wait_for_mail "$count" 5
  probe wait-exactly "$count" 300 || note "Mail does not show all of the made-up mails"
  probe reply-check || stop "messages can't be sent safely here"
  probe reply-clean || stop "Mail could not be brought to a clean state"
  lab clear-sent >/dev/null || stop "the made-up server does not answer"
  progress "Waiting until Mail makes messages quickly"
  probe answers ready || note "Mail was NOT quick when the emails began"
}

run_steps() {
  local steps step name end planted=yes chosen=yes room=no
  end=$((SECONDS + minutes * 60))
  steps="$(judge steps)" || stop "the steps could not be read"
  while IFS= read -r step; do
    name="${step##* }"
    if [ "$SECONDS" -ge "$end" ]; then
      note "Not run, because $minutes minutes were over: $step"
      continue
    fi
    # Without its own input the probe would take the other steps' lines. Emails that
    # don't have their setting are not run, because they would say nothing about it.
    case "$step" in
      "signatures choose "*)
        chosen=yes
        # shellcheck disable=SC2086
        probe $step </dev/null || chosen=no
        [ "$chosen" = yes ] || note "The setting \"$name\" could not be made"
        planted=yes
        ;;
      "signatures plant")
        planted=yes
        # Mail must not be started again between this and the email.
        make_room 1
        room=yes
        # shellcheck disable=SC2086
        probe $step </dev/null || planted=no
        ;;
      *)
        [ "$room" = yes ] || make_room 1
        room=no
        if [ "$chosen" = no ] || [ "$planted" = no ]; then
          note "Not run, because its setting could not be made: $step"
          : >"$scratch/step-failed-$name"
          continue
        fi
        progress "Email $name"
        # shellcheck disable=SC2086
        probe $step </dev/null || note "  $name ended early"
        ;;
    esac
  done <<<"$steps"
}

print_table() {
  local result
  table_printed=yes
  judge table >"$scratch/table"
  result=$?
  {
    printf '\nSignatures of Apple Mail in emails, on macOS %s\n\n' "$(sw_vers -productVersion)"
    cat "$scratch/table"
  } | tee -a "$report"
  return "$result"
}

# However the run ends, Mail has its signatures and the choice between them back.
before_cleanup() {
  stop_watchdog
  put_signatures_back
  [ "$loaded" = yes ] || return 0
  [ "$table_printed" = yes ] || print_table
  if [ "$mail_checked" = yes ] && mail_runs; then
    probe reply-clean 2>/dev/null
  fi
}

progress "Results go to $report"
note "Signatures of the real Mail, started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
start_watchdog
start_server 0
open_mail
check_account
start_mail
probe signatures begin || stop "the signatures for the run could not be made"
run_steps
note "Finished at $(date '+%H:%M')"
print_table
