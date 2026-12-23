#!/usr/bin/env bash
# Tests the attended Photoshop check without Photoshop: its one command with
# pretend programs, and its scripts with a pretend Photoshop.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
# shellcheck source=../lib/fail-closed-exit.sh
source "$here/../lib/fail-closed-exit.sh"
scratch=$(mktemp -d "${TMPDIR:-/tmp}/photoshop-check-test.XXXXXXXX")
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT

fail() {
    printf 'not ok - %s\n' "$*" >&2
    if [[ -f ${root:-}/output ]]; then cat "$root/output" "$root/calls" >&2; fi
    exit 1
}

kit=$scratch/kit
mkdir "$kit"
cp "$here/run-photoshop-check.sh" "$kit/"
cat >"$kit/driver" <<'SH'
#!/usr/bin/env bash
source "$(dirname -- "$0")/run-photoshop-check.sh"
desk_root=$FAKE_ROOT/desk
photoshop_runs() { [[ $FAKE != not-running ]]; }
owner_mode() {
    case $(uname -s) in
        Darwin) /usr/bin/stat -f '%Lp:%u' "$1" ;;
        *) stat -c '%a:%u' "$1" ;;
    esac
}
hdiutil() {
    printf 'hdiutil %s\n' "$1" >>"$FAKE_ROOT/calls"
    case $1 in
        create)
            [[ $FAKE != no-disk ]] || return 1
            : >"${!#}"
            ;;
        info) [[ ! -e $FAKE_ROOT/attached ]] || printf 'image-path: %s\n' "$scratch/full.dmg" ;;
        attach) : >"$FAKE_ROOT/attached" ;;
        detach) rm -- "$FAKE_ROOT/attached" ;;
    esac
}
main "$@"
SH
cat >"$kit/disclaim_launch" <<'SH'
#!/usr/bin/env bash
exec "$@"
SH
cat >"$kit/photoshop_desk_check" <<'SH'
#!/usr/bin/env bash
folder=$XDG_DATA_HOME
printf 'check %s approved=%s\n' "$1" "$CK_DESK_PROBE_APPROVED" >>"$FAKE_ROOT/calls"
case $FAKE in
    no-table) exit 1 ;;
    stopped)
        : >"$FAKE_ROOT/started"
        for ((i = 0; i < 200; i++)); do
            if [[ -e $folder/stop ]]; then break; fi
            sleep 0.05
        done
        [[ -e $folder/stop ]] || exit 9
        sleep 0.3
        ;;
    dialog) : >"$folder/ready" ; sleep 0.5 ; : >"$folder/dialog-over" ; sleep 0.5 ;;
esac
printf 'closed the documents\n' >>"$FAKE_ROOT/calls"
printf 'Case  Expected  Answer  Result\n' >"$folder/table.txt"
[[ $FAKE != not-confirmed ]]
SH
chmod +x "$kit"/*

prepare() {
    export FAKE=$1 FAKE_ROOT=$scratch/$1 CK_DESK_PROBE_APPROVED=1
    root=$FAKE_ROOT
    mkdir "$root"
    : >"$root/calls"
}
scenario() {
    prepare "$1"
    shift
    status=0
    "$kit/driver" "$@" >"$root/output" 2>&1 || status=$?
}
folders() { find "$root/desk" -mindepth 1 -maxdepth 1 2>/dev/null | wc -l | tr -d ' '; }

whole=$'hdiutil create\nhdiutil attach\ncheck all approved=1\nclosed the documents\nhdiutil info\nhdiutil detach'
scenario confirmed
[[ $status == 0 && $(<"$root/calls") == "$whole" ]] || fail 'the whole check runs in the wrong order'
grep -Fxq 'Case  Expected  Answer  Result' "$root/output" || fail 'the table is missing'
[[ $(find "$root/desk" -name full.dmg) == '' ]] || fail 'the disk image was left behind'
scenario not-confirmed
[[ $status == 1 && $(<"$root/calls") == "$whole" ]] || fail 'an unconfirmed row passed'
grep -Fxq 'Case  Expected  Answer  Result' "$root/output" || fail 'the table of a failed check is missing'
scenario no-table
[[ $status == 1 && ! -e $root/attached ]] || fail 'a check without a table passed, or kept its disk'
printf 'ok - one command makes the disk, runs the check, removes the disk and prints the table\n'

scenario no-disk
[[ $status == 0 && $(<"$root/calls") != *attach* && $(<"$root/calls") == *'check all'* ]] ||
    fail 'a missing disk image stopped the rest of the check'
printf 'ok - the rest of the check runs without the disk image\n'

scenario not-running
[[ $status == 2 && ! -s $root/calls && $(folders) == 0 ]] || fail 'something began without Photoshop'
[[ $(<"$root/output") == "Photoshop isn't running. Start it, then start this check again." ]] ||
    fail 'the missing Photoshop is not explained in one sentence'
prepare not-approved
status=0
CK_DESK_PROBE_APPROVED=0 "$kit/driver" >"$root/output" 2>&1 || status=$?
[[ $status == 2 && ! -s $root/calls ]] || fail 'an unapproved check began'
scenario unknown-step all
[[ $status == 2 && ! -s $root/calls ]] || fail 'an unknown step began'
prepare open-folder
mkdir "$root/desk"
chmod 755 "$root/desk"
status=0
"$kit/driver" >"$root/output" 2>&1 || status=$?
[[ $status == 2 && ! -s $root/calls ]] || fail 'the check used a folder that others can open'
printf 'ok - nothing begins without Photoshop, the approval, a known step and a private folder\n'

for step in question refused; do
    scenario "$step" "$step"
    [[ $status == 0 && $(<"$root/calls") == "check $step approved=1"* && $(<"$root/calls") != *hdiutil* ]] ||
        fail "the step $step runs more than itself"
done
scenario dialog busy
[[ $status == 0 && $(<"$root/calls") == 'check busy approved=1'* ]] || fail 'the step busy did not run'
said=$(grep -n -E 'Now open|Cancel the dialog' "$root/output" | cut -d: -f2 | cut -d' ' -f1-2)
[[ $said == $'Now open\nCancel the' ]] || fail 'the person is not told when to open and cancel the dialog'
printf 'ok - the three steps with a person run alone\n'

# Job control gives the driver a group of its own, as a terminal does. The signal
# goes to all of it, like a Ctrl-C.
for signal in INT TERM; do
    prepare stopped
    set -m
    "$kit/driver" >"$root/output" 2>&1 &
    driver=$!
    set +m
    for ((i = 0; i < 200; i++)); do
        if [[ -e $root/started ]]; then break; fi
        sleep 0.05
    done
    kill -s "$signal" -- "-$driver"
    status=0
    wait "$driver" || status=$?
    [[ $status == 1 && $(<"$root/calls") == "$whole" ]] || fail "$signal ended the check before it closed its documents"
    grep -Fq 'not complete' "$root/output" || fail 'a stopped check looks complete'
    rm -rf -- "$root"
done
printf 'ok - after a signal the check closes its documents, and then the disk is removed\n'

node "$here/test-photoshop-scripts.mjs"
finished=1
