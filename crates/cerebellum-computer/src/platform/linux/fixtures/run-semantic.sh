#!/usr/bin/env bash
set -euo pipefail

if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
    printf '%s\n' 'These fixtures require a GitHub-hosted Linux runner.' >&2
    exit 2
fi

fixture_dir=crates/cerebellum-computer/src/platform/linux/fixtures
root=$(mktemp -d /tmp/cereb-semantic.XXXXXXXX)
children=()
cleanup_children() {
    local i pid
    for ((i=${#children[@]} - 1; i >= 0; i--)); do
        pid=${children[i]}
        kill -TERM "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    children=()
}
finish() {
    local status=$?
    trap - EXIT
    cleanup_children
    if ((status != 0)); then
        for log in "$root"/*/*.log; do
            [[ ! -f $log ]] || { printf '\n%s\n' "$log"; tail -n 25 "$log"; }
        done
    fi
    rm -rf -- "$root"
    exit "$status"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

timeout --kill-after=10s 4m cargo test --locked -p cerebellum-linux --features atspi-test-support --lib \
    atspi::tests::native_daemon_process_is_bound_to_the_socket_peer -- --ignored --exact

start() {
    local log=$1
    shift
    timeout --kill-after=2s 7m "$@" >"$log" 2>&1 &
    children+=("$!")
}

# Each readiness wait gets 30 s. On 30 Nov a hosted runner's Xvfb, started
# right after the step's large package install, had compiled its keymap but
# not reported its display after 10 s; the same fixture is ready in about a
# second otherwise. A wait that never succeeds still fails the step.
await() {
    for _ in {1..300}; do
        if "$@"; then return 0; fi
        sleep 0.1
    done
    printf 'Fixture did not become ready: %s\n' "$*" >&2
    return 1
}

owns_focus() {
    local active rest
    [[ -s $1 ]] || return 1
    IFS=$'\t' read -r active rest < "$1"
    [[ $active == 1 ]]
}

wm_ready() {
    local reply
    [[ -f $1 ]] || return 1
    reply=$(timeout 1s xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null) || return 1
    [[ $reply == *'window id # 0x'* ]]
}

pointer_active() {
    local active title
    active=$(timeout 1s xprop -root _NET_ACTIVE_WINDOW 2>/dev/null) || return 1
    [[ $active == *'window id # 0x'* ]] || return 1
    title=$(timeout 1s xprop -id "${active##* }" _NET_WM_NAME 2>/dev/null) || return 1
    [[ $title == *"\"$1\"" ]]
}

registry_ready() {
    timeout 2s busctl --address="$AT_SPI_BUS_ADDRESS" --auto-start=no --timeout=1s call \
        org.a11y.atspi.Registry /org/a11y/atspi/accessible/root \
        org.a11y.atspi.Accessible GetChildren
}

start_xvfb() {
    local dir=$1 display
    unset DISPLAY WAYLAND_DISPLAY
    start "$dir/xvfb.log" bash -c 'exec Xvfb -displayfd 3 -screen 0 1024x768x24 -nolisten tcp 3>"$1"' _ "$dir/display"
    await test -s "$dir/display"
    IFS= read -r display < "$dir/display"
    [[ $display =~ ^[0-9]+$ ]] || exit 1
    export DISPLAY=:$display
}

gtk_flags=$(pkg-config --cflags --libs gtk4)
# pkg-config emits shell words for the fixed install under /usr.
# shellcheck disable=SC2086
timeout 45s cc -Wall -Wextra -Werror "$fixture_dir/semantic.c" $gtk_flags -o "$root/editor"
cp -- "$root/editor" "$root/pinentry-semantic-fixture"
gtk_pointer_flags=$(pkg-config --cflags --libs gtk+-3.0)
# GTK 3 exposes X11 screen coordinates through its accessibility Component interface.
# shellcheck disable=SC2086
timeout 45s cc -Wall -Wextra -Werror "$fixture_dir/pointer.c" $gtk_pointer_flags -o "$root/pointer-gtk3"
# shellcheck disable=SC2086
timeout 45s cc -Wall -Wextra -Werror "$fixture_dir/pointer.c" $gtk_flags -o "$root/pointer-gtk4"

for kind in x11 wayland; do
    printf '\nNative semantic fixture: %s\n' "$kind"
    dir=$root/$kind
    mkdir -m 0700 "$dir"
    export XDG_RUNTIME_DIR="$dir"
    export XDG_CONFIG_HOME="$dir/config" XDG_DATA_HOME="$dir/data" GSETTINGS_BACKEND=memory
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$dir/user-bus"
    export AT_SPI_BUS_ADDRESS="unix:path=$dir/a11y-bus"
    start "$dir/user-bus.log" dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS"
    start "$dir/a11y-bus.log" dbus-daemon --session --nofork --print-pid=1 --address="$AT_SPI_BUS_ADDRESS"
    await test -S "$dir/user-bus"
    await test -S "$dir/a11y-bus"
    await test -s "$dir/a11y-bus.log"
    IFS= read -r daemon_pid < "$dir/a11y-bus.log"
    [[ $daemon_pid =~ ^[0-9]+$ ]] || exit 1
    export CK_SEMANTIC_DAEMON_PID=$daemon_pid
    start_xvfb "$dir"
    # Openbox publishes _NET_SUPPORTING_WM_CHECK before it is ready to handle
    # map requests. Its startup command runs after the X event handler is ready.
    # The marker path is in the script's mktemp directory and has no spaces.
    start "$dir/wm.log" openbox --sm-disable --startup "touch -- $dir/wm-ready"
    await wm_ready "$dir/wm-ready"
    # The packaged registry opens an X display at startup. Use this
    # iteration's live display, not one torn down by the preceding test.
    start "$dir/registry.log" /usr/libexec/at-spi2-registryd
    await registry_ready
    if [[ $kind == wayland ]]; then
        # Weston's headless backend creates no seat. Nest it on Xvfb for a
        # virtual keyboard seat; the GTK clients use only native Wayland.
        export WAYLAND_DISPLAY=wayland-semantic
        start "$dir/weston.log" weston --backend=x11-backend.so --use-pixman --socket="$WAYLAND_DISPLAY" --idle-time=0
        await test -S "$dir/$WAYLAND_DISPLAY"
        unset DISPLAY
    fi
    export GDK_BACKEND=$kind GTK_A11Y=atspi
    export CK_SEMANTIC_KIND=$kind CK_SEMANTIC_TARGET="$dir/target" CK_SEMANTIC_OTHER="$dir/other"
    start "$dir/no-tree.log" env GTK_A11Y=none "$root/editor" 'Semantic Hidden Tree' "$dir/no-tree"
    await owns_focus "$dir/no-tree"
    start "$dir/operator.log" "$root/pinentry-semantic-fixture" 'Semantic Operator' "$dir/operator"
    await owns_focus "$dir/operator"
    start "$dir/target.log" "$root/editor" 'Semantic Target' "$dir/target"
    await owns_focus "$dir/target"
    start "$dir/other.log" "$root/editor" 'Semantic Other' "$dir/other"
    await owns_focus "$dir/other"
    timeout --kill-after=10s 6m cargo test --locked -p cerebellum --lib \
        computer_capability::linux::semantic_tests::native_gtk_semantic_actions -- --ignored --exact --nocapture
    if [[ $kind == x11 ]]; then
        for toolkit in gtk3 gtk4; do
            export CK_GTK_POINTER_STATE="$dir/pointer-$toolkit"
            start "$dir/pointer-$toolkit.log" "$root/pointer-$toolkit" "$CK_GTK_POINTER_STATE"
            index=$((${#children[@]} - 1))
            pointer_pid=${children[index]}
            await test -s "$CK_GTK_POINTER_STATE"
            if [[ $toolkit == gtk3 ]]; then
                await pointer_active 'Native Pointer Fixture'
                timeout --kill-after=10s 4m cargo test --locked -p cerebellum --lib \
                    computer_capability::linux::semantic_tests::pointer_tests::native_x11_openbox_gtk_takeover -- --ignored --exact --nocapture
            else
                await pointer_active 'Native Pointer Fixture (GTK 4)'
                timeout --kill-after=10s 4m cargo test --locked -p cerebellum-computer --lib \
                    platform::linux::pointer::tests::native_x11_gtk4_release_receipt -- --ignored --exact --nocapture
            fi
            kill "$pointer_pid"
            wait "$pointer_pid" || true
            unset 'children[index]'
        done
    fi
    cleanup_children
done

printf '\nNative GTK 4 fixture with Openbox replay held past the wait bound\n'
dir=$root/x11-delayed-replay
mkdir -m 0700 "$dir"
timeout 45s cc -Wall -Wextra -Werror -fPIC -shared "$fixture_dir/delay-replay.c" -ldl -o "$dir/delay-replay.so"
export XDG_RUNTIME_DIR="$dir" XDG_CONFIG_HOME="$dir/config" XDG_DATA_HOME="$dir/data"
unset DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
start_xvfb "$dir"
# Only Openbox loads the interposer. A fresh display and window manager
# ensure that the GTK test's click is the first replay on this connection.
start "$dir/wm.log" env LD_PRELOAD="$dir/delay-replay.so" CK_GTK_REPLAY_DELAY_US=750000 \
    openbox --sm-disable --startup "touch -- $dir/wm-ready"
await wm_ready "$dir/wm-ready"
export CK_GTK_POINTER_STATE="$dir/pointer-gtk4"
start "$dir/pointer-gtk4.log" env GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo \
    "$root/pointer-gtk4" "$CK_GTK_POINTER_STATE"
await test -s "$CK_GTK_POINTER_STATE"
await pointer_active 'Native Pointer Fixture (GTK 4)'
timeout --kill-after=10s 4m cargo test --locked -p cerebellum-computer --lib \
    platform::linux::pointer::tests::native_x11_gtk4_release_past_the_wait_bound -- --ignored --exact --nocapture
grep -Fqx 'test hook: allowing first Openbox ReplayPointer' "$dir/wm.log"
