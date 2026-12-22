#!/bin/bash
# Measures how fast Apple Mail answers about a large inbox of made-up mail.
# Only for a test Mac that is a virtual machine without private data. A person
# must be at its screen for the first run, because macOS asks two questions.
#
# Usage: ./run-mail-speed.sh [--sizes "200 5000 30000"] [--hand-move] [--keep-account]
#
#   --sizes         inbox sizes to measure, one after the other
#   --hand-move     also ask the person to move one mail out and back in Mail
#   --keep-account  leave the made-up account in Mail for another run
#
# The probe, its launcher and mail_lab.py must lie next to this script, as
# scripts/desk-build-mail-speed.sh puts them. Runs on macOS's own bash 3.2.
set -uo pipefail

kit="$(cd -P -- "$(dirname -- "$0")" >/dev/null && pwd -P)"
root=/tmp/cereb-desk
profile_id=com.example.mail-speed
sizes="200 5000 30000"
hand_move=no
keep_account=no

refuse() {
  printf 'REFUSED: %s\n' "$*" >&2
  exit 2
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --sizes) sizes="${2:?--sizes needs a value}"; shift ;;
    --hand-move) hand_move=yes ;;
    --keep-account) keep_account=yes ;;
    *) refuse "unknown option $1" ;;
  esac
  shift
done
for size in $sizes; do
  case "$size" in
    *[!0-9]* | 0*) refuse "a size must be a number: $size" ;;
  esac
  [ "$size" -ge 200 ] || refuse "a size must be at least 200"
done

# These checks come before anything that starts, opens or writes something.
[ "$(uname -s)" = Darwin ] || refuse "this needs macOS"
[ "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" = 1 ] ||
  refuse "this is not a virtual machine, so its mail may be private"
[ "$(id -u)" != 0 ] || refuse "run it as the signed-in person, not as root"
for file in mail_inbox_probe disclaim_launch mail_lab.py; do
  [ -f "$kit/$file" ] || refuse "$file is missing next to this script"
done
# Without the command line tools, python3 only opens an installer window.
if [ "$(command -v python3)" = /usr/bin/python3 ]; then
  xcode-select -p >/dev/null 2>&1 || refuse "python3 needs: xcode-select --install"
fi
python3 -c 'import sys; sys.exit(sys.version_info < (3, 9))' ||
  refuse "Python 3.9 or later is needed"

umask 077
mkdir -p "$root" || refuse "cannot make $root"
if [ -L "$root" ] || [ ! -O "$root" ]; then
  refuse "$root belongs to someone else"
fi
chmod 700 "$root" || refuse "cannot make $root private"
stamp="$(date +%Y%m%d-%H%M%S)"
scratch="$root/mail-speed-$stamp"
report="$root/run-mail-speed-$stamp.log"
mkdir -m 700 "$scratch" || refuse "cannot make $scratch"

server_pid=
mail_checked=no
account_asked=no

# Progress goes to the screen and results to the report.
progress() { printf '%s  %s\n' "$(date +%H:%M:%S)" "$*"; }
note() {
  progress "$*"
  printf '%s\n' "$*" >>"$report"
}
lab() { python3 -B "$kit/mail_lab.py" --folder "$scratch" "$@"; }
# The launcher makes the probe responsible for itself, so macOS asks about the
# probe and not about the terminal.
probe() {
  CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME="$scratch" \
    "$kit/disclaim_launch" "$kit/mail_inbox_probe" --report "$report" "$@"
}
mail_runs() { pgrep -x Mail >/dev/null; }
# macOS may keep a profile where only an administrator can list it, so "not
# listed" doesn't prove that it isn't installed.
profile_listed() { profiles list 2>/dev/null | grep -qF "$profile_id"; }

stop() {
  note "STOPPED: $*"
  exit 1
}

cleanup() {
  status=$?
  trap - EXIT
  trap '' INT TERM
  progress "Cleaning up"
  # Mail is asked to quit only after the check has shown that it holds nothing
  # but the made-up account.
  if mail_runs; then
    if [ "$mail_checked" = no ] || ! probe quit-mail; then
      progress "Please quit Mail by hand"
    fi
  fi
  if [ "$keep_account" = no ]; then
    if profile_listed; then
      profiles remove -identifier "$profile_id" -forced >/dev/null 2>&1
      profile_listed || account_asked=no
    fi
    if profile_listed || [ "$account_asked" = yes ]; then
      note "Check that the made-up account is gone, and remove it by hand if not:"
      note "System Settings > General > Device Management > Mail speed test > minus sign"
    fi
  fi
  if [ -n "$server_pid" ]; then
    if [ -s "$scratch/server.log" ]; then
      {
        printf '\nRequests the made-up server refused (count, request):\n'
        sort "$scratch/server.log" | uniq -c | sort -rn | head -20
      } >>"$report"
    fi
    lab stop >/dev/null 2>&1 || kill "$server_pid" 2>/dev/null
    wait "$server_pid" 2>/dev/null
  fi
  rm -rf -- "$scratch"
  printf '\nResults: %s\n' "$report"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

quit_mail() {
  mail_runs || return 0
  probe quit-mail || stop "Mail did not quit"
}

# Wait until Mail has the whole inbox. The server counts the mails that Mail
# has read since the last change, because Mail's own count can still be the one
# it remembered from before.
wait_for_mail() {
  local expected="$1" minutes="$2" end fetched=0
  end=$((SECONDS + minutes * 60))
  while [ "$SECONDS" -lt "$end" ]; do
    fetched="$(lab status --field fetched)" || stop "the made-up server does not answer"
    [ "$fetched" -lt "$expected" ] || break
    sleep 5
  done
  [ "$fetched" -ge "$expected" ] ||
    note "Mail read only $fetched of $expected mails from the server in $minutes minutes"
  probe wait-synced "$expected" $((minutes * 60)) ||
    note "The numbers below may include work Mail was still doing"
}

minutes_for() {
  if [ "$1" -le 1000 ]; then
    echo 10
  elif [ "$1" -le 10000 ]; then
    echo 45
  else
    echo 180
  fi
}

open_mail() {
  open -g -b com.apple.mail || stop "Mail could not be opened"
  local tries=0
  until mail_runs; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || stop "Mail did not start"
    sleep 1
  done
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
python3 -B "$kit/mail_lab.py" --folder "$scratch" serve --count 200 &
server_pid=$!
tries=0
until lab status >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 30 ] || ! kill -0 "$server_pid" 2>/dev/null; then
    stop "the made-up mail server did not start"
  fi
  sleep 1
done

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
probe accounts || stop "Mail does not hold exactly the made-up account, or access was not allowed"
mail_checked=yes

first=yes
for size in $sizes; do
  progress "Loading $size mails"
  quit_mail
  lab load "$size" >/dev/null || stop "the server could not load $size mails"
  open_mail
  wait_for_mail "$size" "$(minutes_for "$size")"
  progress "Measuring $size mails"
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
