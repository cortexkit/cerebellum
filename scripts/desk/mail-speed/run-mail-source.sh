#!/bin/bash
# Checks the reader for one mail address against the real Apple Mail, with made-up
# mail only. Every answer is compared with what the made-up server sent, by
# mail_source.py. Only for a test Mac that is a virtual machine without private
# data. It asks nobody anything: the made-up account must already be in Mail, as
# `run-mail-speed.sh --keep-account` leaves it, and mail_inbox_probe must already
# be allowed to control Mail.
#
# Usage: ./run-mail-source.sh [--sizes "200 5000 30000"] [--remove-account]
#
#   --sizes           inbox sizes to check, one after the other; 5000 without this
#   --remove-account  remove the made-up account afterwards; without this it stays
#
# It ends with a table of all cases, and with status 0 only if every case passed.
# A case that could not be measured has not passed. Each call of the reader with its
# answer stays in /tmp/cereb-desk/run-mail-source-TIME-calls.log.
#
# mail-kit.sh, the probe, its launcher, mail_lab.py and mail_source.py must lie
# next to this script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's
# own bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
sizes=5000
table_printed=no
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --sizes) sizes="${2:?--sizes needs a value}"; shift ;;
    --remove-account) keep_account=no ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
[ -n "${sizes// /}" ] || refuse "--sizes names no size"
for size in $sizes; do
  case "$size" in
    *[!0-9]* | 0*) refuse "a size must be a number: $size" ;;
  esac
  # A smaller inbox doesn't have enough mails of every kind.
  [ "$size" -ge 200 ] || refuse "a size must be at least 200"
done
[ -f "$kit/mail_source.py" ] || refuse "mail_source.py is missing next to this script"

refuse_unless_ready
start_report mail-source
calls="${report%.log}-calls.log"

judge() { python3 -B "$kit/mail_source.py" --folder "$scratch" --calls "$calls" "$@"; }

# What the server says a reader should answer now. The numbers of mails after the
# name add their texts.
truth() {
  local step="$1"
  shift
  if [ "$#" -gt 0 ]; then
    lab source-truth "$size-$step" --texts "$@" >/dev/null
  else
    lab source-truth "$size-$step" >/dev/null
  fi || stop "the made-up server does not answer"
}

# Let the reader make the calls of one step. A step that ends early is judged like
# any other, by the answers it left.
ask() {
  local step="$1"
  shift
  progress "Step $step"
  probe source "$size-$step" "$@" || note "  $size mails: the step $step ended early"
}

# Wait until Mail shows exactly the mails that the server has. If it never does,
# the comparison says which one is wrong.
settle() {
  local count
  count="$(lab status --field inbox)" || stop "the made-up server does not answer"
  probe wait-exactly "$count" "$1" || note "  $size mails: Mail does not show all of them"
}

start_mail() {
  local count
  open_mail
  check_account
  count="$(lab status --field inbox)" || stop "the made-up server does not answer"
  wait_for_mail "$count" "$(minutes_for "$count")"
  settle 600
}

check_single_mails() {
  local numbers messages
  numbers="$(judge picked number "$size")" || return
  messages="$(judge picked message_id "$size")" || return
  # shellcheck disable=SC2086
  truth get $numbers
  # shellcheck disable=SC2086
  ask read-before read-states $messages
  # shellcheck disable=SC2086
  ask get get $ids
  # Mail tells the server a little later that a mail was read.
  sleep 15
  # shellcheck disable=SC2086
  ask read-after read-states $messages
  truth get-end
}

check_new_mail() {
  local cursor
  truth new-before
  ask new-first check
  cursor="$(judge cursor "$size-new-first")"
  [ -n "$cursor" ] || return
  ask new-none check "$cursor"
  cursor="$(judge cursor "$size-new-none")"
  lab add-three >/dev/null || stop "the server could not add three mails"
  settle 900
  truth new-three
  [ -n "$cursor" ] || return
  ask new-three check "$cursor"
  cursor="$(judge cursor "$size-new-three")"
  [ -n "$cursor" ] || return
  ask new-last check "$cursor"
}

check_moves() {
  local number="$1" id="$2"
  lab move-out --number "$number" >/dev/null || stop "the server could not move a mail"
  settle 600
  truth out
  ask out get "$id"
  ask out list
  lab move-back >/dev/null || stop "the server could not move the mail back"
  settle 600
  truth back "$number"
  ask back get "$id"
}

check_new_numbers() {
  local numbers
  numbers="$(judge picked number "$size")" || return
  quit_mail
  lab renumber >/dev/null || stop "the server could not renumber the mails"
  start_mail
  # shellcheck disable=SC2086
  truth numbers $numbers
  # shellcheck disable=SC2086
  ask numbers get $ids
}

check_closed_mail() {
  local runs=null second
  quit_mail
  ask closed closed "$1"
  # Mail needs a moment to start, so look for longer than the calls take.
  for second in 1 2 3 4 5 6 7 8 9 10; do
    pgrep -x Mail >/dev/null
    case $? in
      0) runs=true ;;
      1) runs=false ;;
      *) runs=null ;;
    esac
    [ "$runs" = false ] || break
    [ "$second" = 10 ] || sleep 1
  done
  printf '{"label": "%s-closed", "operation": "mail-process", "input": {}, "answer": {"runs": %s}}\n' \
    "$size" "$runs" >>"$calls"
}

check_size() {
  local ids number id
  note ""
  note "$size mails, started $(date '+%H:%M')"
  quit_mail
  lab load-source "$size" >/dev/null || stop "the server could not load $size mails"
  start_mail

  note "  Mail has them since $(date '+%H:%M')"
  truth list
  ask list list
  truth list-end
  if ! judge pick "$size" || ! ids="$(judge picked id "$size")" ||
    ! number="$(judge newest number "$size")" || ! id="$(judge newest id "$size")"; then
    note "  The list is not complete enough for the other cases"
    return
  fi
  check_single_mails
  check_new_mail
  check_moves "$number" "$id"
  check_new_numbers
  check_closed_mail "$id"
  note "  Finished at $(date '+%H:%M')"
}

print_table() {
  local result
  table_printed=yes
  # shellcheck disable=SC2086
  judge table $sizes >"$scratch/table"
  result=$?
  {
    printf '\nThe reader for one mail address, on macOS %s\n\n' "$(sw_vers -productVersion)"
    cat "$scratch/table"
  } | tee -a "$report"
  return "$result"
}

# A run that ends early still says which cases it measured.
before_cleanup() {
  [ "$table_printed" = yes ] || print_table
}

progress "Results go to $report"
note "The reader for one mail address, started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
start_server 0
open_mail
check_account
for size in $sizes; do
  check_size
done
print_table
