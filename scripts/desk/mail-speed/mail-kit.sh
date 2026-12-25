# Shared by the scripts that try out Apple Mail (run-mail-speed.sh,
# run-mail-reply.sh, run-mail-source.sh, run-mail-answers.sh, run-mail-signatures.sh,
# run-mail-limit.sh and run-mail-restart.sh): the checks, the made-up server, starting and ending Mail,
# the report and the cleanup. Source it from a script that has set `kit` to its own
# folder and `keep_account` to yes or no. A script that must put something right
# while Mail and the server still run defines `before_cleanup`. One that makes
# messages in Mail calls `make_room` first, and may define `after_restart`. Runs on
# macOS's own bash 3.2.
# shellcheck shell=bash disable=SC2154

root=/tmp/cereb-desk
profile_id=com.example.mail-speed
server_pid=
mail_checked=no
mail_started_here=no
account_asked=no
# Arguments for each start of Mail. A script that needs some sets them after it has
# sourced this file.
mail_arguments=()

# Start Mail as if the person had set it to put them into Cc, Bcc or both of every
# message. That holds for this run only and changes no setting.
copy_to_sender() {
  case "$1" in
    cc) mail_arguments+=(-ReplyToSelf YES) ;;
    bcc) mail_arguments+=(-BccSelf YES) ;;
    both) mail_arguments+=(-ReplyToSelf YES -BccSelf YES) ;;
    *) refuse "--copy-to-sender needs cc, bcc or both" ;;
  esac
}

refuse() {
  printf 'REFUSED: %s\n' "$*" >&2
  exit 2
}

# These checks come before anything that starts, opens or writes something.
refuse_unless_ready() {
  [ "$(uname -s)" = Darwin ] || refuse "this needs macOS"
  [ "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" = 1 ] ||
    refuse "this is not a virtual machine, so its mail may be private"
  [ "$(id -u)" != 0 ] || refuse "run it as the signed-in person, not as root"
  local file
  for file in mail_inbox_probe disclaim_launch mail_lab.py; do
    [ -f "$kit/$file" ] || refuse "$file is missing next to this script"
  done
  # Without the command line tools, python3 only opens an installer window.
  if [ "$(command -v python3)" = /usr/bin/python3 ]; then
    xcode-select -p >/dev/null 2>&1 || refuse "python3 needs: xcode-select --install"
  fi
  python3 -c 'import sys; sys.exit(sys.version_info < (3, 9))' ||
    refuse "Python 3.9 or later is needed"
}

# Make the private folder of this run and the report `run-NAME-TIME.log`, and
# clean up from here on, however the script ends.
start_report() {
  umask 077
  mkdir -p "$root" || refuse "cannot make $root"
  if [ -L "$root" ] || [ ! -O "$root" ]; then
    refuse "$root belongs to someone else"
  fi
  chmod 700 "$root" || refuse "cannot make $root private"
  local stamp
  stamp="$(date +%Y%m%d-%H%M%S)"
  scratch="$root/$1-$stamp"
  report="$root/run-$1-$stamp.log"
  mkdir -m 700 "$scratch" || refuse "cannot make $scratch"
  trap cleanup EXIT
  trap 'exit 130' INT TERM
  note "Kit folder: $kit"
}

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
  if declare -F before_cleanup >/dev/null; then before_cleanup; fi
  # A Mail that was already open is left to the person, unless the check has
  # shown that it holds nothing but the made-up account.
  if mail_runs; then
    if [ "$mail_checked" = yes ]; then
      probe quit-mail || end_mail
    elif [ "$mail_started_here" = yes ]; then
      end_mail
    fi
    ! mail_runs || progress "Please quit Mail by hand"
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

quit_mail() {
  mail_runs || return 0
  probe quit-mail || stop "Mail did not quit"
}

# End Mail without asking it, for when it can't be asked or doesn't answer.
end_mail() {
  mail_runs || return 0
  pkill -x Mail
  local tries=0
  while mail_runs; do
    tries=$((tries + 1))
    [ "$tries" -lt 30 ] || return 1
    [ "$tries" -ne 15 ] || pkill -9 -x Mail
    sleep 1
  done
}

# With `fresh`, Mail doesn't open the windows again that it had when it ended.
open_mail() {
  mail_runs || mail_started_here=yes
  local options=(-g -b com.apple.mail)
  [ "${1:-}" != fresh ] || options+=(-F)
  if [ "${#mail_arguments[@]}" -gt 0 ]; then
    options+=(--args "${mail_arguments[@]}")
  fi
  open "${options[@]}" || stop "Mail could not be opened"
  local tries=0
  until mail_runs; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || stop "Mail did not start"
    sleep 1
  done
}

# Mail can start before macOS has handed it the account. It then lists none and
# keeps saying so until it is started again. The probe refuses to ask such a
# Mail anything more, even to quit, so it is ended here.
# Starting Mail again doesn't help when macOS holds the questions back, which the
# probe reports with status 3: macOS asks for the permission of each new path of
# the probe, and only a person at the screen can answer.
check_account() {
  local try status
  for try in 1 2 3 4 5; do
    probe accounts
    status=$?
    if [ "$status" = 0 ]; then
      mail_checked=yes
      return
    fi
    if [ "$status" = 3 ]; then
      stop "Mail did not answer and did nothing meanwhile, so macOS is probably asking for permission on the screen: click Allow there, or put the kit into the folder where it was allowed before, and start this script again"
    fi
    [ "$try" -lt 5 ] || break
    if [ "$status" = 4 ]; then
      progress "Mail answers no program after too many messages, starting it again"
    else
      progress "Mail does not list the made-up account yet, starting it again"
      sleep 10
    fi
    end_mail || stop "Mail did not end"
    sleep 5
    open_mail
    sleep 10
  done
  stop "Mail does not hold exactly the made-up account, or access was not allowed"
}

# Each message that a program makes costs Apple Mail one of 64 threads until it
# quits, and when they are used up it answers no program any more. So a step that
# makes messages, at most $1 of them, is only run in a Mail in which programs then
# have made fewer than 40. Otherwise Mail is started again first, and
# `after_restart` brings it to what the script's steps need. This reads nothing from
# its input, so a loop that reads its steps can call it.
make_room() {
  local status
  mail_runs || return 0
  probe room "$1" </dev/null
  status=$?
  [ "$status" != 0 ] || return 0
  [ "$status" = 4 ] || stop "the messages that programs made in Mail could not be counted"
  note "Mail is started again, before programs have made 40 messages in it"
  probe quit-mail </dev/null || end_mail || stop "Mail did not end"
  open_mail </dev/null
  check_account </dev/null
  if declare -F after_restart >/dev/null; then after_restart </dev/null; fi
}

# Start the made-up server with this many mails.
start_server() {
  python3 -B "$kit/mail_lab.py" --folder "$scratch" serve --count "$1" &
  server_pid=$!
  local tries=0
  until lab status >/dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" -ge 30 ] || ! kill -0 "$server_pid" 2>/dev/null; then
      stop "the made-up mail server did not start"
    fi
    sleep 1
  done
}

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
