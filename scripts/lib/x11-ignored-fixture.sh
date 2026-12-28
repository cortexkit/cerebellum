#!/usr/bin/env bash
set -euo pipefail
if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
    echo 'Isolated X11 tests require a disposable GitHub-hosted runner' >&2
    exit 2
fi

kind=$1
shift
test_args=("$@" --ignored --exact --color never --show-output)
xvfb=(xvfb-run -a)
# Every display has -noreset. Without it, Xvfb starts over when its last program
# leaves, and a test that connects again at that moment loses its connection.
case "$kind" in
    plain) xvfb+=(-s '-screen 0 1280x1024x24 -noreset') ;;
    noreset) xvfb+=(-s '-screen 0 1024x768x24 -noreset') ;;
    no-record) xvfb+=(-s '-screen 0 1024x768x24 -extension RECORD -noreset') ;;
    two-screens) xvfb+=(-s '-screen 0 1024x768x24 -screen 1 800x600x24 -noreset') ;;
    two-displays|window-manager) ;;
    *) echo "Unknown X11 fixture: $kind" >&2; exit 2 ;;
esac
if [[ $kind != two-displays && $kind != window-manager ]]; then
    exec "${xvfb[@]}" bash -c 'export CK_X11_POINTER_DISPLAY="$DISPLAY"; exec "$@"' _ "${test_args[@]}"
fi

# These tests connect through a proven socket without an auth cookie. Xvfb
# chooses unused local sockets atomically; it never listens on the network.
source "$(dirname "${BASH_SOURCE[0]}")/fail-closed-exit.sh"
work=$(mktemp -d /tmp/ck-x11-ignored.XXXXXXXX)
pids=()
cleanup() {
    if ((${#pids[@]})); then
        kill "${pids[@]}" 2>/dev/null || true
        wait "${pids[@]}" 2>/dev/null || true
    fi
    rm -rf -- "$work"
}
trap 'fail_closed_exit cleanup' EXIT
trap 'exit 1' HUP INT TERM
unset XAUTHORITY
start_display() {
    local file=$1 number
    Xvfb -displayfd 3 -screen 0 1024x768x24 -nolisten tcp -noreset -ac \
        3>"$file" >"$file.log" 2>&1 &
    pids+=("$!")
    for ((attempt = 0; attempt < 100; attempt++)); do
        if read -r number <"$file" && [[ $number =~ ^[0-9]+$ ]]; then
            display=":$number"
            return 0
        fi
        sleep .05
    done
    printf 'Xvfb did not publish its display number (%s)\n' "$file" >&2
    return 1
}
start_display "$work/first"
export DISPLAY=$display
if [[ $kind == two-displays ]]; then
    start_display "$work/second"
    CK_X11_PROOF_FIRST=$DISPLAY CK_X11_PROOF_SECOND=$display "${test_args[@]}"
    finished=1
    exit 0
fi

openbox --sm-disable --startup "touch -- $work/wm-ready" >"$work/wm.log" 2>&1 &
pids+=("$!")
for ((attempt = 0; attempt < 100; attempt++)); do
    [[ -f $work/wm-ready ]] && break
    sleep .05
done
[[ -f $work/wm-ready ]] || { printf 'Openbox did not become ready\n' >&2; exit 1; }
xmessage -title 'Replay target' -geometry 200x120+40+40 'Replay target' &
pids+=("$!")
xmessage -title 'Initially focused' -geometry 200x120+520+40 'Initially focused' &
pids+=("$!")
target=$(xdotool search --sync --onlyvisible --name '^Replay target$')
focused=$(xdotool search --sync --onlyvisible --name '^Initially focused$')
xdotool windowactivate --sync "$focused" mousemove --window "$target" 50 50
[[ $(xdotool getactivewindow) == "$focused" ]] || { printf 'The other window did not keep the focus\n' >&2; exit 1; }
# The measurement reads one prepared trial and acknowledges it after release.
printf 'ready 0x%x\nend\n' "$target" >"$work/ready"
touch "$work/next"
CK_REPLAY_READY=$work/ready CK_REPLAY_NEXT=$work/next "${test_args[@]}"
[[ $(<"$work/next") == next ]] || { printf 'Replay trial was not acknowledged\n' >&2; exit 1; }
finished=1
