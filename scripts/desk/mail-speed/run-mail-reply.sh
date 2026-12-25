#!/bin/bash
# Reports how Apple Mail sends a reply when a program asks it to, which ways of
# putting a text into a message reach the recipient as normal text, and whether the
# commands create_draft and send get different texts there unchanged, with made-up
# mail only. Only for a test Mac that is a virtual machine without private data.
# It asks nobody anything: the made-up account must already be in Mail, as
# `run-mail-speed.sh --keep-account` leaves it, and mail_inbox_probe must already
# be allowed to control Mail.
#
# Usage: ./run-mail-reply.sh [--only replies|text|product] [--remove-account]
#                            [--copy-to-sender cc|bcc|both]
#
#   --only replies    only how Mail sends a reply
#   --only text       only the ways of putting a text into a message; this brings
#                     Finder and Mail to the front and takes 70 minutes at most
#   --only product    only the commands' own code: ten emails and ten drafts with
#                     different texts, 25 minutes at most. A run without --only
#                     leaves this out
#   --copy-to-sender X  only with --only product: start Mail as if it were set to put
#                     the person into Cc, into Bcc or into both of every message. That
#                     holds for this run only and changes no setting. An email or draft
#                     is right when it has the copy. The same is expected without this
#                     option when Mail itself is set so
#   --remove-account  remove the made-up account afterwards; without this it stays
#
# mail-kit.sh, the probe, its launcher and mail_lab.py must lie next to this
# script, as scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own bash
# 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
keep_account=yes
replies=yes
texts=yes
product=no
# No case of the replies starts after this many minutes of the run.
minutes=60
# No case of the texts starts after this many minutes of that part.
text_minutes=50
# After this many minutes that part is ended, whatever it is doing. Cleaning up
# comes on top.
text_limit=60
# The same two for the commands' own code.
product_minutes=15
product_limit=25
# The last one lets Mail save every open message once more.
seconds_after_last=40
texts_started=no
table=text-table
# The option for the table of the commands' own code.
copied=()
watchdog=
# shellcheck source=mail-kit.sh
source "$kit/mail-kit.sh" || exit 2

while [ "$#" -gt 0 ]; do
  case "$1" in
    --only)
      case "${2:-}" in
        replies) texts=no ;;
        text) replies=no ;;
        product)
          replies=no
          texts=no
          product=yes
          text_limit=$product_limit
          table=product-table
          ;;
        *) refuse "--only needs replies, text or product" ;;
      esac
      shift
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

[ "${#copied[@]}" = 0 ] || [ "$product" = yes ] ||
  refuse "--copy-to-sender needs --only product"

refuse_unless_ready
start_report mail-reply

# With `now`, Mail is ended without asking it, because a window that asks
# something keeps it from quitting.
restart_mail() {
  if [ "${1:-}" = now ]; then
    end_mail || stop "Mail did not end"
    open_mail fresh
  else
    if mail_runs && ! probe quit-mail; then
      note "Mail did not quit when asked and was ended"
      end_mail || stop "Mail did not end"
    fi
    open_mail
  fi
  check_account
  wait_for_mail "$count" 2
}

after_restart() { wait_for_mail "$count" 2; }

# No outgoing message open and nothing in the outbox. Mail may keep a message in
# its list after sending it, and then only a new start removes it.
clean_state() {
  probe reply-clean && return
  progress "Starting Mail again for a clean state"
  restart_mail
  probe reply-clean
}

# -- how Mail sends a reply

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

run_replies() {
  local names name
  lab load-replies >/dev/null || stop "the server could not load the mails"
  names="$(lab reply-names)" || stop "the names of the cases could not be read"
  count="$(printf '%s\n' "$names" | wc -l | tr -d ' ')"
  restart_mail
  probe reply-check || stop "replies can't be sent safely here"
  for name in $names; do
    make_room 1
    if [ "$SECONDS" -ge $((minutes * 60)) ]; then
      note "Case $name: not run, because $minutes minutes were over"
    elif ! clean_state; then
      note "Case $name: not run, because Mail could not be brought to a clean state"
    else
      progress "Case $name"
      run_case "$name" || note "  Case $name: the made-up server could not be switched"
    fi
  done
}

# -- how a text gets into a message

# The probe remembers Mail's format for new messages in its private folder before
# it changes it. A folder of an earlier run is still there when that run was
# killed, so this puts right what it left, too.
put_format_back() {
  local file folder try
  for file in "$root"/mail-reply-*/format-before; do
    [ -f "$file" ] || continue
    folder="$(dirname -- "$file")"
    mail_runs || (open_mail fresh)
    # A Mail that has just started may not list its account yet, and the probe
    # refuses to change anything then.
    for try in 1 2 3 4 5; do
      scratch="$folder" probe text-format-back && continue 2
      [ "$try" -eq 5 ] || sleep 5
    done
    note "Mail's format for new messages was $(cat "$file") and could NOT be put back."
    note "Set it by hand: Mail > Settings > Composing > Message format"
  done
}

start_watchdog() {
  [ -z "$watchdog" ] || return 0
  (
    sleep $((text_limit * 60))
    printf 'The time for the cases is over\n'
    # The shell acts on the signal only when the running program has ended.
    pkill -x mail_inbox_probe
    kill -TERM "$$"
  ) &
  watchdog=$!
}

clean_text_state() {
  if [ ! -e "$scratch/restart-mail" ] && probe reply-clean; then
    return
  fi
  rm -f "$scratch/restart-mail"
  progress "Starting Mail again for a clean state"
  restart_mail now
  probe reply-clean
}

run_text_case() {
  local name="$1"
  lab clear-sent >/dev/null || return
  case "$name" in
    front-*) open -b com.apple.mail ;;
    # With a window of its own, so that Finder also has the topmost window.
    *) open -a Finder "$scratch" ;;
  esac || note "  the app for the front could not be opened"
  printf '%s' "$name" >"$scratch/case-running"
  probe text "$name" || note "  Case $name ended without a result"
  rm -f "$scratch/case-running"
  lab text-result "$name" >>"$report" || note "  what the server received could not be read"
  put_format_back
}

run_texts() {
  local names name end
  start_watchdog
  end=$((SECONDS + text_minutes * 60))
  lab load-texts >/dev/null || stop "the server could not load the mails"
  names="$(lab text-names)" || stop "the names of the cases could not be read"
  count="$(lab text-mails)" || stop "the number of the mails could not be read"
  texts_started=yes
  restart_mail
  put_format_back
  probe reply-check || stop "messages can't be sent safely here"
  for name in $names; do
    make_room 1
    if [ "$SECONDS" -ge "$end" ]; then
      note "Case $name: not run, because $text_minutes minutes were over"
    elif ! clean_text_state; then
      note "Case $name: not run, because Mail could not be brought to a clean state"
    else
      progress "Case $name"
      run_text_case "$name" || note "  Case $name: the made-up server did not answer"
    fi
  done
}

# -- the commands' own code

run_product_cases() {
  local name
  for name in $1; do
    if [ "$SECONDS" -ge "$2" ]; then
      note "Case $name: not run, because $product_minutes minutes were over"
    else
      progress "Case $name"
      probe product "$name" || note "  Case $name ended without a result"
    fi
  done
}

# Nothing is closed or started again between the cases, because the drafts that
# Mail leaves by itself are part of the result.
run_product() {
  local emails drafts end
  start_watchdog
  end=$((SECONDS + product_minutes * 60))
  emails="$(lab product-cases)" || stop "the names of the cases could not be read"
  drafts="$(lab product-drafts)" || stop "the names of the cases could not be read"
  lab product-texts || stop "the texts could not be written"
  count=0
  texts_started=yes
  probe reply-check || stop "messages can't be sent safely here"
  # For all emails and drafts at once, because of the drafts that Mail leaves.
  make_room 25
  clean_state || stop "Mail could not be brought to a clean state"
  lab clear-sent >/dev/null || stop "the made-up server does not answer"
  run_product_cases "$emails" "$end"
  progress "Waiting $seconds_after_last seconds for drafts that Mail leaves"
  sleep "$seconds_after_last"
  lab product-left || note "The drafts could not be counted"
  run_product_cases "$drafts" "$end"
}

put_table_first() {
  {
    printf 'How a text gets into a message of Apple Mail, on macOS %s\n\n' \
      "$(sw_vers -productVersion)"
    # In macOS's bash an empty list counts as unset.
    lab "$table" ${copied[@]+"${copied[@]}"}
    printf '\nDetails\n-------\n\n'
    cat "$report"
  } >"$scratch/whole" && mv -- "$scratch/whole" "$report"
}

# However the run ends, Mail keeps no window, no message and no changed setting.
before_cleanup() {
  local sleeping
  if [ -n "$watchdog" ]; then
    # First the shell, because it goes on when only its sleep has ended.
    sleeping="$(pgrep -P "$watchdog")"
    kill "$watchdog" 2>/dev/null
    kill "$sleeping" 2>/dev/null
    wait "$watchdog" 2>/dev/null
  fi
  [ "$texts_started" = yes ] || return 0
  if [ "$mail_checked" = yes ]; then
    if mail_runs; then
      # `reply-clean` closes the outgoing messages and fails while Mail still has any.
      # Those of a run with --only product stay until Mail quits.
      if [ "$product" = yes ] || [ -e "$scratch/case-running" ] ||
        [ -e "$scratch/restart-mail" ] || ! probe reply-clean; then
        # Started once more, so that Mail also forgets the windows it had.
        end_mail && (open_mail fresh) && sleep 10
      fi
    fi
    put_format_back
  fi
  put_table_first || note "The table could not be written"
}

progress "Results go to $report"
note "How Apple Mail sends a reply, on macOS $(sw_vers -productVersion)"
note "Started $(date '+%Y-%m-%d %H:%M'). Made-up mail only."
note "Languages: $(defaults read -g AppleLanguages 2>/dev/null | tr -d ' \n')"
note "What Mail's dictionary says an outgoing message has:"
dictionary=/System/Applications/Mail.app/Contents/Resources/Mail.sdef
awk '/<class name="outgoing message"/ { on = 1 } /<\/class>/ { on = 0 }
  on && /<(element|property|contents) / { gsub(/^[ \t]+/, "  "); print }' \
  "$dictionary" >>"$report"
if [ "$texts" = yes ]; then
  note "What it says about rich text, links and the default format:"
  awk '/<class name="rich text"/ { on = 1 } /<\/class>/ { on = 0 }
    (on && /<(element|property) /) ||
    /<command name="(mailto|GetURL)"/ || /<property name="default message format"/ {
      gsub(/^[ \t]+/, "  "); print }' "$dictionary" >>"$report"
fi
[ "$replies" = yes ] || start_watchdog

start_server 0
open_mail
check_account
[ "$replies" = no ] || run_replies
[ "$texts" = no ] || run_texts
[ "$product" = no ] || run_product
note ""
note "Finished $(date '+%Y-%m-%d %H:%M')."
