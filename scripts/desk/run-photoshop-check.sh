#!/bin/bash
# The whole attended check of the Photoshop commands, in one command. It lies in
# the folder that `scripts/desk-build-abilities.sh --photoshop` makes, beside the
# signed check and its launcher. Photoshop must be running already.
#
#   CK_DESK_PROBE_APPROVED=1 ./run-photoshop-check.sh
#
# Stay nearby. Even with dialogs turned off, Photoshop can show an error window
# that stops cleanup until it is dismissed. Ctrl-C stops after the current call.
#
# With one of the words `busy`, `question` or `refused` it runs that step alone.
# Each of them needs a person, so none is part of the whole check.

desk_root=/tmp/cereb-desk

say() { printf '%s\n' "$*"; }
refuse() { printf '%s\n' "$*" >&2; }
running() { kill -0 "$1" 2>/dev/null; }

# Asks macOS, not Photoshop, and starts nothing.
photoshop_runs() { [[ $(/usr/bin/lsappinfo find bundleid=com.adobe.Photoshop) == *ASN:* ]]; }
owner_mode() { /usr/bin/stat -f '%Lp:%u' "$1"; }
private_dir() { [[ -d $1 && ! -L $1 && $(owner_mode "$1") == "700:$UID" ]]; }

# A disk of 2 MB that the check can fill without touching the person's own. If it
# can't be made, the check says that a full disk wasn't measured.
make_small_disk() {
    mkdir "$scratch/full" &&
        hdiutil create -quiet -size 2m -fs HFS+ -volname desk-full "$scratch/full.dmg" &&
        hdiutil attach -quiet -nobrowse -mountpoint "$scratch/full" "$scratch/full.dmg"
}

remove_small_disk() {
    [[ -e $scratch/full.dmg ]] || return 0
    local try
    # An image that was never attached can be deleted right away.
    if hdiutil info | grep -Fq "$scratch/full.dmg"; then
        for try in 1 2 3; do
            if hdiutil detach -quiet "$scratch/full"; then break; fi
            if ((try == 3)) && ! hdiutil detach -quiet -force "$scratch/full"; then
                refuse "The small disk is still there. Remove it with: hdiutil detach -force $scratch/full"
                return 1
            fi
            sleep 1
        done
    fi
    rm -f -- "$scratch/full.dmg"
}

# The check looks for this file, stops before its next request and cleans up.
stop_check() {
    ((stopping)) && return
    stopping=1
    : >"$scratch/stop"
    say 'Stopping. The check first closes its own documents, which can take a minute.'
}

# Print a line once the check has made the file for it.
once_ready() {
    local file=$1 text=$2
    until [[ -e $scratch/$file ]]; do
        running "$check" || return
        sleep 0.2
    done
    say "$text"
}

main() {
    if [[ ${CK_DESK_PROBE_APPROVED:-} != 1 ]]; then
        refuse 'This check drives the real Photoshop. Start it only when its owner agrees, with CK_DESK_PROBE_APPROVED=1.'
        return 2
    fi
    local step=${1:-all}
    case "$#:$step" in
        0:all | 1:busy | 1:question | 1:refused) ;;
        *)
            refuse "usage: $0 [busy|question|refused]"
            return 2
            ;;
    esac
    local kit launcher program
    kit=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P) || return 2
    launcher=$kit/disclaim_launch
    program=$kit/photoshop_desk_check
    if [[ ! -x $launcher || ! -x $program ]]; then
        refuse "The check or its launcher is missing in $kit."
        return 2
    fi
    if ! photoshop_runs; then
        refuse "Photoshop isn't running. Start it, then start this check again."
        return 2
    fi

    umask 077
    [[ -e $desk_root ]] || mkdir -m 700 "$desk_root"
    if ! private_dir "$desk_root"; then
        refuse "$desk_root must be a folder that only you can open."
        return 2
    fi
    scratch=$(mktemp -d "$desk_root/photoshop.XXXXXXXX") || return 2

    stopping=0
    trap stop_check INT TERM HUP
    if [[ $step == all ]]; then
        say 'The check takes about five minutes. Keep Photoshop open behind the other windows.'
        say 'If macOS asks whether photoshop_desk_check may control Photoshop, click "Allow".'
        say 'Stay nearby. If Photoshop shows an export error, dismiss it so the check can clean up.'
        make_small_disk || refuse 'The small disk image could not be made.'
    fi

    # The check and its launcher ignore the signals themselves. Ctrl-C would
    # otherwise end them before they have closed the documents.
    (
        trap '' INT TERM HUP
        export XDG_DATA_HOME=$scratch
        exec "$launcher" "$program" "$step"
    ) </dev/null &
    check=$!
    if [[ $step == busy ]]; then
        once_ready ready 'Now open Image > Image Size in Photoshop, within a minute, and leave it open.'
        once_ready dialog-over 'Cancel the dialog now.'
    fi
    local status
    while :; do
        wait "$check"
        status=$?
        # A signal ends the waiting, but not the check.
        running "$check" || break
    done

    remove_small_disk || status=1
    if [[ ! -s $scratch/table.txt ]]; then
        refuse "The check ended without a table (exit status $status). Its logs are $desk_root/run-photoshop-*.log."
        return 1
    fi
    say ''
    cat "$scratch/table.txt"
    say "Afterwards, delete the pictures and documents of this run: rm -rf -- $scratch"
    if ((stopping)); then
        say 'The check was stopped, so it is not complete.'
        return 1
    fi
    ((status == 0))
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    main "$@"
fi
