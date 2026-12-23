#!/bin/bash
# These fixtures never call macOS APIs or launch the real examples.
set -euo pipefail
here=$(cd -- "$(dirname -- "$0")" && pwd)
scratch=$(mktemp -d /tmp/cereb-desk-script-test.XXXXXXXX)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
bundle=$scratch/bundle
cover=examples/DeskCover.app/Contents/MacOS/desk_cover_window
mkdir -p "$bundle/${cover%/*}"
cp "$here/run-unattended-desk-check.sh" "$bundle/"

cat > "$bundle/driver" <<'EOF'
#!/bin/bash
source "$(dirname -- "$0")/run-unattended-desk-check.sh"
desk_root=$FAKE_ROOT
overdue_grace=2
private_dir() {
    local owner_mode
    case $(uname -s) in
        Darwin) owner_mode=$(stat -f '%Lp:%u' "$1") ;;
        *) owner_mode=$(stat -c '%a:%u' "$1") ;;
    esac
    [[ -d $1 && ! -L $1 && $owner_mode == "700:$UID" ]]
}
pause() {
    sleep 0.05
    if [[ -n $arm_pid && -f $desk_root/tick && ! -e $desk_root/jumped ]]; then
        touch "$desk_root/jumped"
        SECONDS=$((SECONDS + 241))
    fi
}
# `open` starts the cover as an unrelated process; so does this.
start_cover() { nohup "$cover" "$run" </dev/null > "$cover_log" 2>&1 & }
activate_cover() { echo opened >> "$desk_root/opened"; }
main "$@"
EOF

cat > "$bundle/$cover" <<'EOF'
#!/bin/bash
if [[ $1 == --check-session ]]; then
    case $FAKE_SCENARIO in
        locked) echo 'REFUSED: desktop is locked' >&2; exit 2 ;;
        textedit) echo 'REFUSED: TextEdit is already running' >&2; exit 2 ;;
    esac
    exit 0
fi
if [[ $1 == --check-front ]]; then
    [[ $2 == 123 && $FAKE_SCENARIO == scratch-in-front ]]
    exit $?
fi
if [[ $FAKE_SCENARIO == no-cover ]]; then exit 2; fi
echo "COVER PID: $$"
echo 'READY start'
previous=
while [[ -d $1 ]]; do
    if [[ -r $1/cover-command ]] && read -r sequence action < "$1/cover-command" && [[ $sequence != "$previous" ]]; then
        previous=$sequence
        echo "$action" >> "$FAKE_ROOT/cover-actions"
        if [[ $action == quit ]]; then exit 0; fi
        echo "READY $sequence"
    fi
    sleep 0.02
done
EOF

cat > "$bundle/examples/disclaim_launch" <<'EOF'
#!/bin/bash
[[ $2 == --approve-desk-probe ]] || exit 99
exec "$@"
EOF

cat > "$bundle/examples/app_use_desk_probe" <<'EOF'
#!/bin/bash
set -eu
arm=${2#--}
echo "$arm" >> "$FAKE_ROOT/invocations"
exec > "$FAKE_ROOT/run-$arm.log" 2>&1
echo "PROBE PID: $$"
[[ $CK_DESK_COVER_PID =~ ^[0-9]+$ ]] || exit 92
case $FAKE_SCENARIO in
    permission) echo 'TCC Input Monitoring: false'; exit 2 ;;
    revoked) echo 'RECORD reply {"outcome":"permission_missing"}'; exit 2 ;;
    held) echo 'FAIL held input is still reported; stop the run'; exit 1 ;;
    leftover) echo 'LEFT RUNNING: pid 123, not provably the probe’s'; exit 2 ;;
    scratch-in-front|other-app-in-front)
        if [[ $arm == first-chord-restart ]]; then
            echo 'WAITING for the desk cover to return from scratch TextEdit PID 123'
            for ((i=0; i<40; i++)); do
                if grep -Fxq 'reclaim 123' "$FAKE_ROOT/cover-actions"; then break; fi
                sleep 0.05
            done
            if (( i == 40 )); then echo 'UNMEASURABLE: cover did not return'; exit 2; fi
        fi ;;
    slow|hung)
        touch "$FAKE_ROOT/tick"
        if [[ $FAKE_SCENARIO == hung ]]; then
            while [[ -d $FAKE_ROOT && ! -f $FAKE_ROOT/finish ]]; do sleep 0.05; done
        else
            while [[ ! -f $FAKE_ROOT/jumped ]]; do sleep 0.05; done
            sleep 0.5
        fi
        echo 'RECORD cleanup finished'
        exit 0 ;;
esac
if [[ $arm == first-chord-cold ]]; then echo sample > "$XDG_DATA_HOME/cold"; fi
if [[ $arm == first-chord-restart ]]; then [[ -f $XDG_DATA_HOME/cold ]] || exit 90; fi
wait_for_cover() {
    local i
    for ((i=0; i<100; i++)); do
        if [[ $(tail -n 1 "$FAKE_ROOT/cover-actions") == "$1" ]]; then return 0; fi
        sleep 0.05
    done
    exit 91
}
if [[ $arm == takeover-timing || $arm == cancel-drag ]]; then
    echo 'WAITING up to 150 s for a visible scratch image; keep the original app in front'
    wait_for_cover uncover
fi
echo "WAITING up to 30 s for the person's front app to cover the scratch TextEdit window"
wait_for_cover cover
echo "RECORD $arm"
EOF
chmod +x "$bundle/driver" "$bundle/$cover" "$bundle/examples/"{disclaim_launch,app_use_desk_probe}

fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
scenario() {
    export FAKE_SCENARIO=$1 FAKE_ROOT=$scratch/$1
    mkdir -m 700 "$FAKE_ROOT" "$FAKE_ROOT/run"
    shift
    status=0
    "$bundle/driver" "$FAKE_ROOT/run" "$@" > "$FAKE_ROOT/table" 2> "$FAKE_ROOT/diagnostics" || status=$?
}

export CK_DESK_PROBE_APPROVED=0
scenario no-approval --typing-timing
[[ $status == 2 && ! -e $FAKE_ROOT/cover-actions ]] || fail 'unapproved run started'
export CK_DESK_PROBE_APPROVED=1
for precondition in locked textedit; do
    scenario "$precondition" --typing-timing
    [[ $status == 2 && ! -e $FAKE_ROOT/cover-actions && ! -e $FAKE_ROOT/unattended.lock ]] ||
        fail "started a run with $precondition"
done
scenario unpaired --first-chord-restart
[[ $status == 2 && ! -e $FAKE_ROOT/cover-actions ]] || fail 'accepted restart without cold'
scenario no-cover --typing-timing
[[ $status == 2 && ! -e $FAKE_ROOT/invocations && ! -e $FAKE_ROOT/unattended.lock ]] || fail 'ran without a cover'
printf 'PASS approval, session, cover and cold/restart guards\n'

scenario success --takeover-timing --cancel-drag --typing-timing --cancel-type --fronted-press \
    --first-chord-cold --first-chord-restart --covered-picture
expected=$'activate\nuncover\ncover\nactivate\nuncover\ncover\nactivate\ncover\nactivate\ncover\nactivate\ncover\nactivate\ncover\nactivate\ncover\nactivate\ncover\nquit'
[[ $status == 0 && $(< "$FAKE_ROOT/cover-actions") == "$expected" ]] || fail 'unexpected cover sequence'
[[ $(wc -l < "$FAKE_ROOT/opened") -eq 8 ]] || fail 'did not open the cover again before every arm'
[[ $(grep -c $'\t0\tRECORD ' "$FAKE_ROOT/table") == 8 && ! -e $FAKE_ROOT/unattended.lock ]] || fail 'missing records or lock cleanup'
mkdir -m 700 "$FAKE_ROOT/new"
status=0
"$bundle/driver" "$FAKE_ROOT/new" --takeover-timing > "$scratch/reused.log" 2>&1 || status=$?
archives=("$FAKE_ROOT"/previous-logs.*/run-takeover-timing.log)
[[ $status == 0 && $(grep -c '^takeover-timing$' "$FAKE_ROOT/invocations") == 2 && ${#archives[@]} == 1 ]] || fail 'did not repeat the arm with a new probe log'
grep -Fxq 'RECORD takeover-timing' "${archives[0]}" || fail 'did not preserve the previous probe log'
printf 'PASS eight-arm schedule, shared cold data and preserved logs\n'

scenario scratch-in-front --first-chord-cold --first-chord-restart
[[ $status == 0 && $(grep -c '^reclaim' "$FAKE_ROOT/cover-actions") == 1 ]] || fail 'did not take the front back at the scratch probe request'
scenario other-app-in-front --first-chord-cold --first-chord-restart --covered-picture
[[ $status == 1 && $(grep -c '^reclaim' "$FAKE_ROOT/cover-actions") == 0 ]] || fail 'took the front from an unrelated app'
grep -Fq -- $'--first-chord-restart\t2\t-' "$FAKE_ROOT/table" || fail 'did not report an unmeasurable arm'
grep -Fq -- $'--covered-picture\t0\tRECORD covered-picture' "$FAKE_ROOT/table" || fail 'did not continue after an unmeasurable arm'
printf 'PASS cover reactivation only from scratch TextEdit; unmeasurable arms do not stop the run\n'

for stop in permission revoked held leftover; do
    scenario "$stop" --takeover-timing --typing-timing
    [[ $status == 1 && $(< "$FAKE_ROOT/invocations") == takeover-timing ]] || fail "did not stop after $stop"
    grep -Fq 'Stopping on a desk safety warning' "$FAKE_ROOT/diagnostics" || fail "missing $stop diagnostic"
done
printf 'PASS safety warnings stop subsequent arms\n'

scenario slow --takeover-timing --typing-timing
[[ $status == 1 && $(< "$FAKE_ROOT/invocations") == takeover-timing ]] || fail 'overdue run continued'
grep -Fq $'0 (overdue)\tRECORD cleanup finished' "$FAKE_ROOT/table" || fail 'did not wait for cleanup'
[[ $(tail -n 1 "$FAKE_ROOT/cover-actions") == quit ]] || fail 'cover did not quit after cleanup'
scenario hung --takeover-timing --typing-timing
[[ $status == 1 && $(< "$FAKE_ROOT/invocations") == takeover-timing && -d $FAKE_ROOT/unattended.lock ]] || fail 'hung arm did not preserve the run'
grep -Eq 'left running: probe PID [0-9]+, launcher PID [0-9]+, cover PID [0-9]+; log ' "$FAKE_ROOT/diagnostics" || fail 'missing live process details'
[[ $(< "$FAKE_ROOT/cover-actions") == activate ]] || fail 'driver touched the cover after timeout'
# Finish only the fake programs left behind by the timeout case.
touch "$FAKE_ROOT/finish"
printf '99 quit\n' > "$FAKE_ROOT/run/test-quit"
mv "$FAKE_ROOT/run/test-quit" "$FAKE_ROOT/run/cover-command"
for ((i=0; i<100; i++)); do
    if grep -Fq 'RECORD cleanup finished' "$FAKE_ROOT/run-takeover-timing.log" &&
        grep -Fxq quit "$FAKE_ROOT/cover-actions"; then break; fi
    sleep 0.05
done
(( i < 100 )) || fail 'fake processes did not finish'
printf 'PASS soft deadline and left-running grace period\n'

# Exercise staging with Cargo and codesign stand-ins; signing state on the
# real Keychain is intentionally outside this test.
checkout=$scratch/checkout
mkdir -p "$checkout/scripts/desk" "$scratch/bin"
cp "$here/make-desk-bundle.sh" "$here/run-unattended-desk-check.sh" "$checkout/scripts/desk/"
cp "$here/../release-build.sh" "$checkout/scripts/"
cat > "$scratch/bin/uname" <<'EOF'
#!/bin/bash
echo Darwin
EOF
cat > "$scratch/bin/cargo" <<'EOF'
#!/bin/bash
set -eu
[[ $CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION == private-input-route-review/v1@b3f42392 ]] || exit 1
echo "$*" >> "$FAKE_BUNDLE_LOG"
mkdir -p "$CARGO_TARGET_DIR/debug/examples"
case "$*" in
    'build --locked -p cerebellum --features desk-probe --bin ck-cerebellum --example app_use_desk_probe')
        printf 'helper\n' > "$CARGO_TARGET_DIR/debug/ck-cerebellum"
        printf 'probe\n' > "$CARGO_TARGET_DIR/debug/examples/app_use_desk_probe" ;;
    'build --locked -p cerebellum-macos --features desk-probe --example disclaim_launch --example desk_cover_window')
        printf 'launcher\n' > "$CARGO_TARGET_DIR/debug/examples/disclaim_launch"
        printf 'cover\n' > "$CARGO_TARGET_DIR/debug/examples/desk_cover_window" ;;
    *) exit 99 ;;
esac
EOF
cat > "$scratch/bin/codesign" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" >> "$FAKE_BUNDLE_LOG"
EOF
chmod +x "$scratch/bin/"*
export FAKE_BUNDLE_LOG=$scratch/bundle.log
out=$scratch/'bundle output'
PATH="$scratch/bin:$PATH" bash "$checkout/scripts/desk/make-desk-bundle.sh" 'Fake signing identity' "$out"
[[ $(grep -c '^--force --sign Fake signing identity --identifier ckdev-cerebellum-desk-probe ' "$FAKE_BUNDLE_LOG") == 2 ]] || fail 'wrong TCC signing commands'
[[ $(grep -c '^--verify --strict ' "$FAKE_BUNDLE_LOG") == 4 ]] || fail 'did not verify all executables'
(cd "$out" && shasum -c SHA256SUMS)
printf 'PASS bundle staging, signing arguments and manifest\n'
finished=1
