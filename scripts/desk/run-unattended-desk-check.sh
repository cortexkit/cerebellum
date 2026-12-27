#!/bin/bash
# The desk state comes from the signed-in user's session, not the SSH terminal.

desk_root=/tmp/cereb-desk
overdue_grace=300
cover_ready_limit=8

arm_limit() {
    case $1 in
        # These two may wait 150 s for their first picture.
        --takeover-timing|--cancel-drag) echo 240 ;;
        --typing-timing|--cancel-type|--fronted-press|--first-chord-cold|--first-chord-restart|--keyboard-layout|--menu-keys) echo 90 ;;
        --covered-picture) echo 180 ;;
        *) return 1 ;;
    esac
}

refuse() { printf 'REFUSED: %s\n' "$*" >&2; return 2; }
private_dir() { [[ -d $1 && ! -L $1 && $(stat -f '%Lp:%u' "$1") == "700:$UID" ]]; }
running() { [[ -n $1 ]] && kill -0 "$1" 2>/dev/null; }
pause() { sleep 0.2; }

# macOS brings an application to the front when `open` launches it or opens it
# again. A program started from a remote shell can't do that for itself.
start_cover() {
    : > "$cover_log" && open -n --env CK_DESK_PROBE_APPROVED=1 --stdout "$cover_log" \
        --stderr "$cover_log.err" "$cover_app" --args "$run"
}
activate_cover() { open "$cover_app"; }

archive_logs() {
    local log archive
    local -a existing=()
    for log in "$@"; do
        if [[ -L $log || ( -e $log && ! -f $log ) ]]; then
            refuse "not a regular log file: $log"
            return 2
        fi
        if [[ -f $log ]]; then existing+=("$log"); fi
    done
    if (( ${#existing[@]} == 0 )); then return 0; fi
    archive=$(mktemp -d "$desk_root/previous-logs.XXXXXXXX") || return 2
    mv "${existing[@]}" "$archive/" || return 2
    printf 'Previous logs: %s\n' "$archive"
}

find_cover_pid() {
    local end=$((SECONDS + cover_ready_limit))
    while (( SECONDS < end )); do
        cover_pid=$(awk '/^COVER PID: [0-9]+$/ { print $3; exit }' "$cover_log" 2>/dev/null)
        [[ -z $cover_pid ]] || return 0
        pause
    done
    # It may still start; then it reads this first.
    send_cover quit
    refuse "cover window did not start; see $cover_log and $cover_log.err"
}

send_cover() {
    ((cover_seq += 1))
    printf '%s %s\n' "$cover_seq" "$1" > "$run/cover-command.new" &&
        mv -f "$run/cover-command.new" "$run/cover-command"
}

await_cover() {
    local token=$1 end=$((SECONDS + cover_ready_limit))
    while running "$cover_pid"; do
        grep -Fxq "READY $token" "$cover_log" && return 0
        (( SECONDS < end && ! interrupted )) || break
        pause
    done
    refuse "cover window not ready; see $cover_log and $cover_log.err"
}

stop_reported() {
    grep -Eq -e 'LEFT RUNNING|^(FAIL|UNMEASURABLE:).*held input' \
        -e '^REFUSED: missing |^UNMEASURABLE: this process may not use accessibility' \
        -e '^TCC (Accessibility|Screen Recording|Input Monitoring): false$' \
        -e '"outcome"[[:space:]]*:[[:space:]]*"permission_missing"' "$1"
}

cleanup() {
    # A probe owns its input transaction and verifies its TextEdit before
    # closing it. Never interrupt it or remove its cover during cleanup.
    if (( leave_running )) || running "$arm_pid"; then return; fi
    if running "$cover_pid"; then
        if ! send_cover quit; then
            printf 'Could not tell cover PID %s to quit; keeping %s\n' "$cover_pid" "$lock" >&2
            return
        fi
        local end=$((SECONDS + cover_ready_limit))
        while running "$cover_pid" && (( SECONDS < end )); do pause; done
        if running "$cover_pid"; then
            printf 'Cover PID %s did not exit; keeping %s\n' "$cover_pid" "$lock" >&2
            return
        fi
    fi
    if [[ -n $cover_pid ]]; then wait "$cover_pid" 2>/dev/null; fi
    rmdir "$lock"
}

run_arm() {
    local arm=$1 log=$2 launch_log=$3 limit=$4
    local end=$((SECONDS + limit)) grace_end=0 overdue=0 stage=0 failed_cover=0
    local probe_pid scratch_front='' reactivated=0
    arm_status=2
    CK_DESK_COVER_PID=$cover_pid nohup "$launcher" "$probe" --approve-desk-probe "$arm" </dev/null > "$launch_log" 2>&1 &
    arm_pid=$!
    while running "$arm_pid"; do
        if (( ! overdue && SECONDS >= end )); then
            overdue=1
            if (( grace_end == 0 )); then grace_end=$((SECONDS + overdue_grace)); fi
            printf '%s overdue; waiting for the probe to clean up: %s\n' "$arm" "$log" >&2
        fi
        if (( interrupted && grace_end == 0 )); then
            grace_end=$((SECONDS + overdue_grace))
        fi
        if (( grace_end && SECONDS >= grace_end )); then
            leave_running=1
            arm_status='left running'
            if (( overdue )); then arm_status='left running (overdue)'; fi
            probe_pid=$(awk '/^PROBE PID: [0-9]+$/ { print $3; exit }' "$log" 2>/dev/null)
            printf '%s left running: probe PID %s, launcher PID %s, cover PID %s; log %s (launcher log %s)\n' \
                "$arm" "${probe_pid:-unknown}" "$arm_pid" "$cover_pid" "$log" "$launch_log" >&2
            return 1
        fi
        if (( ! overdue && ! interrupted && ! failed_cover )) && [[ -f $log && ! -L $log ]] && ! stop_reported "$log"; then
            # Only the probe's requests change the cover once the arm starts.
            if (( stage == 0 )); then
                # The probe asks again when the scratch app keeps the front.
                read -r asked scratch_front < <(awk '/^WAITING for the desk cover to return from scratch TextEdit PID [0-9]+$/ { n++; pid = $NF } END { print n + 0, pid }' "$log")
                if (( asked > reactivated )); then
                    reactivated=$asked
                    # Do not take the front away from an unrelated application.
                    if "$cover" --check-front "$scratch_front" </dev/null; then
                        send_cover "reclaim $scratch_front" || failed_cover=1
                        # Once the scratch app is hidden, macOS may give the front to
                        # Finder instead of the cover. Opening the cover takes it back.
                        pause; pause; activate_cover || failed_cover=1
                    fi
                fi
            fi
            if (( stage < 2 )) && grep -Eq '^WAITING up to [0-9]+ s for .* to cover the scratch TextEdit' "$log"; then
                stage=2
                send_cover cover || failed_cover=1
            elif (( stage == 0 )) && grep -Eq '^WAITING up to [0-9]+ s for a visible scratch image' "$log"; then
                stage=1
                send_cover uncover || failed_cover=1
            fi
        fi
        pause
    done
    wait "$arm_pid"
    arm_status=$?
    arm_pid=
    if (( overdue )); then arm_status="$arm_status (overdue)"; fi
    if (( failed_cover )); then
        printf 'Could not command the cover; see %s\n' "$cover_log" >&2
    fi
    if [[ -f $log && ! -L $log ]] && stop_reported "$log"; then
        printf 'Stopping on a desk safety warning: %s\n' "$log" >&2
        return 1
    fi
    (( ! overdue && ! failed_cover && ! interrupted )) && [[ $arm_status -lt 128 ]] && running "$cover_pid"
}

print_table() {
    local i log record
    printf 'arm\texit code\tRECORD lines\n'
    for ((i=0; i<${#arms[@]}; i++)); do
        log=$desk_root/run-${arms[i]#--}.log
        if [[ -n ${results[i]} && -f $log && ! -L $log ]] && grep -q '^RECORD ' "$log"; then
            while IFS= read -r record; do
                printf '%s\t%s\t%s\n' "${arms[i]}" "${results[i]}" "$record"
            done < <(grep '^RECORD ' "$log")
        else
            printf '%s\t%s\t%s\n' "${arms[i]}" "${results[i]:-not run}" '-'
        fi
    done
}

main() {
    [[ ${CK_DESK_PROBE_APPROVED:-} == 1 ]] || { refuse 'CK_DESK_PROBE_APPROVED=1 is required'; return 2; }
    if (( $# < 2 )); then
        refuse 'usage: run-unattended-desk-check.sh <empty 0700 run folder under /tmp/cereb-desk> <arm>...'
        return 2
    fi
    run=${1%/}; shift
    run_name=${run##*/}
    if [[ ${run%/*} != "$desk_root" || ! $run_name =~ ^[A-Za-z0-9._-]+$ || $run_name == . || $run_name == .. ]] ||
        ! private_dir "$desk_root" || ! private_dir "$run"; then
        refuse 'run folder must be an owner-only, non-symlink directory directly under the private desk root'
        return 2
    fi
    local -a contents
    shopt -s dotglob nullglob
    contents=("$run"/*)
    if (( ${#contents[@]} )); then refuse 'run folder is not empty'; return 2; fi
    local bundle cover cover_app arm prior log launch_log limit i code=0 cold_seen=0
    bundle=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P) || return 2
    launcher=$bundle/examples/disclaim_launch
    probe=$bundle/examples/app_use_desk_probe
    cover_app=$bundle/examples/DeskCover.app
    cover=$cover_app/Contents/MacOS/desk_cover_window
    if [[ ! -x $launcher || ! -x $probe || ! -x $cover ]]; then
        refuse 'launcher, probe or cover is missing from this bundle'; return 2
    fi
    arms=()
    results=()
    for arm in "$@"; do
        if ! arm_limit "$arm" >/dev/null; then refuse "unknown arm: $arm"; return 2; fi
        for prior in "${arms[@]}"; do
            if [[ $prior == "$arm" ]]; then refuse "duplicate arm: $arm"; return 2; fi
        done
        if [[ $arm == --first-chord-restart ]] && (( ! cold_seen )); then
            refuse '--first-chord-restart requires --first-chord-cold earlier in this run'; return 2
        fi
        if [[ $arm == --first-chord-cold ]]; then cold_seen=1; fi
        arms+=("$arm")
    done
    umask 077
    set -C
    # A Ctrl-C for the driver must not also hit the arm's cleanup handler.
    # Give each background job its own group, even in a noninteractive shell.
    set -m
    lock=$desk_root/unattended.lock
    mkdir "$lock" || { refuse "another run owns $lock; inspect before removing it"; return 2; }
    arm_pid='' cover_pid='' cover_seq=0 interrupted=0 leave_running=0
    trap cleanup EXIT
    trap 'interrupted=1' HUP INT TERM
    cover_log=$desk_root/run-unattended-cover-$run_name.log
    local -a logs=("$cover_log" "$cover_log.err")
    for arm in "${arms[@]}"; do
        log=$desk_root/run-${arm#--}.log
        launch_log=$desk_root/run-unattended-$run_name-${arm#--}.log
        logs+=("$log" "$launch_log")
    done
    export XDG_DATA_HOME=$run
    "$cover" --check-session </dev/null || return 2
    archive_logs "${logs[@]}" || return 2
    if ! start_cover || ! find_cover_pid || ! await_cover start; then print_table; return 2; fi

    for ((i=0; i<${#arms[@]}; i++)); do
        arm=${arms[i]}
        log=$desk_root/run-${arm#--}.log
        launch_log=$desk_root/run-unattended-$run_name-${arm#--}.log
        if (( interrupted )) || ! "$cover" --check-session </dev/null ||
            ! send_cover activate || ! activate_cover || ! await_cover "$cover_seq"; then
            code=1
            break
        fi
        limit=$(arm_limit "$arm")
        if ! run_arm "$arm" "$log" "$launch_log" "$limit"; then
            results[i]=$arm_status
            code=1
            break
        fi
        results[i]=$arm_status
        if (( arm_status != 0 )); then code=1; fi
    done
    print_table
    return "$code"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    main "$@"
fi
