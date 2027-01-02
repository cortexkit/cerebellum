#!/usr/bin/env bash
#
# Build the module with the release attestations that have been minted.
#
# Nine identifiers gate what the computer plane may advertise and serve. Each
# attests that something happened OUTSIDE this repository -- a review was
# conducted, a doctrine was written down -- so none of them can be derived from
# the code they govern. They are supplied to the COMPILER rather than read at
# startup, because a value the environment can set is a value that can be set
# after the review it claims to attest, and one the environment can unset is an
# attestation a misconfigured launch can silently revoke.
#
# An identifier absent here suppresses the capabilities that consume it. That is
# the correct behaviour rather than a limitation: not knowing whether a review
# happened is a reason not to offer the capability.
#
# THIS SCRIPT IS THE RECORD OF WHICH ATTESTATIONS EXIST. Adding one is how a
# minted revision enters the build; a revision that lives only in the message
# that announced it is one nobody can rebuild from.
set -Eeuo pipefail
# Several checks here fail with a bare status and no message, so name the
# failing line and command.
trap 'printf "release-build: line %s: exit %s: %s\n" "$LINENO" "$?" "$BASH_COMMAND" >&2' ERR
# Call release_build from clean-env.sh to start this Bash with a clean environment.
# Every successful run prints RELEASE_SUCCESS_MARKER (from clean-env.sh) last on
# standard output; release_build refuses a status 0 run without it.
# These checks can refuse inherited functions and variables, but cannot undo shell startup.
# An inherited function can shadow a shell builtin, so use external tools.
# Stock macOS awk cannot split on NUL. Replace original newlines as well so
# only NUL record separators become line breaks, never newlines in a value.
inherited_functions=$(/usr/bin/env -0 | LC_ALL=C /usr/bin/tr '\000\n' '\n\001' | LC_ALL=C /usr/bin/awk '
  /^BASH_FUNC_[^=]+=/ { found = 1 }
  END { if (found) print "yes" }
')
if [[ -n $inherited_functions ]]; then
  printf 'error: release builds refuse inherited Bash functions; use the clean release launcher.\n' >&2
  exit 1
fi
source "$(dirname "${BASH_SOURCE[0]}")/release/clean-env.sh"
while IFS= read -r name; do
  case "$name" in PWD | SHLVL | _) continue ;; esac
  if release_env_is_source_owned "$name" || ! release_env_allows "$name"; then
    printf 'error: unexpected release environment variable: %s\n' "$name" >&2
    exit 1
  fi
done < <(compgen -e)

# ---------------------------------------------------------------------------
# Minted attestations
# ---------------------------------------------------------------------------

# The capture surface reviewed at source by the reviewer who owns that gate:
# entry points, refusal-path mutations, and a real-capture run record. The
# revision names the commit reviewed. The ancestry check does not attest to
# changes made after that review; a change to the capture surface needs a new
# review and revision.
export CEREBELLUM_CAPTURE_REVIEW_REVISION="cerebellum-capture-review/v1@cb1f669"

# The semantic click path, reviewed at c8e7d2f and amended at 928cf90; re-pinned
# at 4fc7de5a after SubC read the shared settle change that keeps the last
# readable focus and window marks when a post-action read misses. It
# reviewed identifier-addressed computer.click, which vocabulary v13 retired, so
# this key admits no row in the current vocabulary. It stays bound as the record
# of that review; the element-addressed rows that replace click are a new
# semantic surface with their own, still unminted, review.
#
# The amendment scoped element uniqueness to the tree actually read: a partial
# tree no longer refuses outright, and the count of unreadable subtrees is
# disclosed on the resolution outcome, the caller's outcome and the audit
# record. Uniqueness within the read tree is unchanged -- an in-scope duplicate
# still refuses before any action call, which is the property that prevents
# acting on the wrong control. Fenced by mutation:
# a_duplicate_identifier_in_scope_is_refused_before_any_action_call,
# platform_acceptance_discloses_partial_tree_without_claiming_effect, and
# partial_action_tree_disclosure_reaches_caller_and_decoded_audit_entry each
# fail by name when their guard is removed.
export CEREBELLUM_SEMANTIC_ACTUATION_REVIEW_REVISION="semantic-actuation-review/v2@4fc7de5a"

# Windows semantic actuation, reviewed under the v2 shape at 9b59170 (re-pinned
# at 4fc7de5a with the shared settle change above), with the
# differences from macOS recorded here as the Windows appendix. It reviewed UIA
# Invoke on a uniquely resolved element (computer.click, retired in vocabulary
# v13) and computer.wait. With click gone it admits no row of its own: wait
# needs no review key, and Windows has no per-process input path and no capture
# backend, so every other row is withheld by the advertisement rule rather than
# by this key.
#
# Measured on ARM64 Windows 11 from the console session, through the production
# driver: attendance verified, tree read, Close resolved uniquely with its
# alternate key, the neutral press dispatched as Invoke and accepted, after-read
# TargetGone. A duplicate id refused match_count 2 without invoking; an absent
# id refused; one Notepad resolves, two are Ambiguous by count.
#
# What differs from macOS, and why each is load-bearing:
#
# 1. Session provenance precedes everything, in this order: PROVENANCE, then
#    LIVENESS, then VISIBILITY, then RESOLUTION, then the invoke. A UIA read
#    from a service session SUCCEEDS and returns that session's own windows, so
#    an element resolved from it uniquely and correctly still names a control
#    the user cannot see. Measured: session 0 reads six service-desktop windows
#    while the console has ninety-five. The ordering is a rule, pinned by
#    other_session_refuses_actuation_before_liveness_and_before_any_invoke:
#    a service-session actuation of an element that would otherwise resolve
#    refuses by provenance with the liveness probe uncalled and the invoke
#    count zero; moving the check after liveness fails it by name.
#
# 2. Window visibility carries Unknown, never collapsed to NotVisible: a UWP
#    application has no enumerable window, and claiming absence would be false.
#    An Unknown target is actuatable only if resolution is unique; Unknown is
#    not itself a refusal.
#
# 3. The identity a caller names is the executable basename (notepad.exe), not
#    a bundle identifier, which Windows does not have. UWP applications resolve
#    by their own basename; applicationframehost.exe resolves to the host of
#    every UWP frame and is the wrong name. Two executables sharing a basename
#    in different paths resolve Ambiguous by instance count, never by path
#    preference -- the two-Notepad measurement covers that case.
#
# 4. Liveness is checked before visibility, or a dead target reads as
#    "visibility unknown": a process that has exited has no enumerable window
#    either. Found live (a Close whose after-read said unknown where the seam
#    said gone) and fixed at b326b61.
#
# 5. Refusal reasons reach the wire typed, each with its own remedy (44afafc).
#    The generic word had sent a Windows caller in the wrong session to check a
#    macOS screen-recording grant.
#
# NOT COVERED. accepted_by_platform: true from UIA Invoke means the provider's
# handler returned, not that the element did anything. The effect vocabulary
# is unexercised on Windows: the one effect witness in the record is TargetGone
# after Close, for that action alone. Nobody may read the accepted flag as
# verification. Also unmeasured: any application other than Notepad, explorer
# and Calculator, and anything under load.
export CEREBELLUM_WINDOWS_ACTUATION_REVIEW_REVISION="windows-actuation-review/v1@4fc7de5a"

# Synthetic input: manufacturing input events rather than asking an element to
# invoke its own action. Reviewed against measurements rather than intentions --
# the review required a live end-to-end run on the served wire path as a
# prerequisite, and that run corrected the claim twice before it was granted.
#
# What it admits is type and keys. It never covered pointer rows: per-process
# posting carries keyboard events and not pointer events, measured with a
# control arm. Vocabulary v13 retired the old scroll, move and drag rows; their
# pointer work returns as the takeover rows, which will need the global-dispatch
# key below AND their own takeover review, because a new mechanism is a new
# containment story.
#
# The rung those rows serve is pid_structural, backed by kernel start-time
# re-verification before every post and atomically bound to each delivery. That
# claim is derived from counted witnesses rather than asserted: hoisting a check
# out of the per-post loop, or posting nothing at all, both fail it by name.
export CEREBELLUM_INPUT_REVIEW_REVISION="synthetic-input-review/v1@a39a2373"

# Attendance: who owns the schema the dispatch gate reads, and which revision.
# Bound in the same ceremony as the input review deliberately -- both are
# consumed only by the input dispatch gate, so minting them apart would leave
# one gate standing unbacked with nothing serving in the window.
export CEREBELLUM_ATTENDANCE_CONTRACT_OWNER="subc"
export CEREBELLUM_ATTENDANCE_CONTRACT_REVISION="v1"

# The fleet's stage-sign doctrine: sign at build or stage with pinned
# per-deployment identifiers, place with a plain copy, keep environments on
# distinct identities. Held in the subconscious repository at
# docs/specs/signing-topology.md.
#
# The revision advances only when a rule changes MEANING, not when its wording
# changes. That matters more than it sounds: a gate that churns on rewording
# trains whoever maintains this file to rebind without reading, which turns an
# attestation into a version string someone bumps.
# v2 rather than v1, and the difference is operational rather than editorial.
# v1 permitted ad-hoc signing, under which TCC pins a grant to the binary's
# CDHASH -- so every rebuild silently orphaned Screen Recording and
# Accessibility while System Settings kept showing the toggle on, because the
# pane displays the record rather than whether it still applies. This module
# consumes both permissions, so it is precisely the consumer the note in the
# fleet spec means when it says a consumer requiring rebuild-stable grants
# binds v2 specifically.
#
# Binding v2 is a claim about how the binary is SIGNED, which a build cannot
# verify about itself. scripts/stage.sh is what makes the claim true: it signs
# with the fleet identity under a pinned identifier, and checks the designated
# requirement names that identifier and a certificate rather than a cdhash.
export CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION="signing-topology/v2"

# Global observed dispatch: the macOS session-global pointer stream. It was
# reviewed on computer.move, computer.scroll and computer.drag, which vocabulary
# v13 retired, so it admits no row today. Its successors are the three takeover
# rows (computer.takeover_move, computer.takeover_drag,
# computer.takeover_scroll), which have no wire handler yet; when they do, they
# need this key AND their own takeover review before they are admitted.
# Session-global pointer posting at the session tap, the top containment rung
# (global_none, tier 4), reviewed at subconscious 5a89716c
# (docs/reviews/global-dispatch-review-v1.md) against cerebellum 1e675685,
# from a packet run over the wire on a macOS VM under its own daemon:
#   - global_none / tier 4 on wire and journal for all three rows;
#   - focus TOCTOU: a target that is not frontmost is refused with no post;
#   - idle gate: passes after 2 s of no input, refuses at 1-9 ms after a
#     person's input;
#   - seize mid-sequence: input from another pid (hardware, and a second
#     process) stops the sequence at the next post, attributed, at 0 ms
#     detection latency against a 50 ms bound, and input after the last post
#     lets the sequence complete.
# The review records the four defects the packet found and their fixes
# (gate reading the age of its own posts; estimator dying with the
# per-dispatch driver; frontmost read at 170-260 ms per post; sleep-then-drain
# making the bound unmeetable), each with a test that reddens on the old
# shape, and the one mutation invisible to every other assertion (tap
# created after the idle read) as a failure line.
#
# Scope: macOS global-stream pointer operations only. Windows and any non-HID
# delivery path are v2 by policy; a seize the count discriminator fails to
# catch is a taxonomy change, not a tuning change.
export CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION="global-dispatch/v1@5a89716c"

# The application-state read, computer.read_state: an application's windows,
# sheets and menu bar as a text tree with element ids that persist across
# reads, the diff between reads, and the optional image of its frontmost
# window taken through capture custody. A new semantic surface, so it has its
# own review, minted in subconscious docs/reviews/app-state-review-v1.md on
# b3f42392 against ck-cerebellum ca6b54d.
export CEREBELLUM_APP_STATE_REVIEW_REVISION="app-state-review/v1@b3f42392"

# Acting on an element through accessibility: computer.press_element (AXPress
# on an element a state read numbered), computer.press_point (a point in a
# returned image, hit-tested within that image's own application and pressed
# the same way; the pointer never moves), and computer.write_text (AXValue or
# AXSelectedText written, then read back). Retained-handle actions are a new
# semantic surface, apart from reading the tree, so they have their own
# review, minted in subconscious docs/reviews/element-addressed-review-v1.md
# on b3f42392 against ck-cerebellum ca6b54d.
export CEREBELLUM_ELEMENT_ADDRESSED_REVIEW_REVISION="element-addressed-review/v1@b3f42392"

# Anything that can take the person's input focus: the takeover pointer rows,
# and the fronting bracket computer.type and computer.keys use to reach an
# application that is not frontmost (bring it forward for at most 100 ms at a
# time, post, put the previous application back, under the idle gate and the
# seize watcher). v2 adds what v1 lacked: the bracket now runs under the
# process-wide fronting lock, and an activation that lands after the call has
# replied is put back by a bounded watcher (5 s, only while the person is idle).
# Minted by SUBC on 2026-11-10 against ck-cerebellum 454cef4b (review record:
# subconscious .cortexkit/internal-docs/audits/
# 2026-11-10-takeover-dispatch-review-v2.md); v1@ada9eb93 covered abe8e3a.
# Without it, type and keys still serve a frontmost target under the input
# review above, and refuse a background one with keystrokes_need_foreground.
export CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION="takeover-dispatch-review/v2@454cef4b"

# Keystrokes posted to one process through the private SkyLight route
# (SLEventPostToPid), which reaches a background Chromium or Electron app that
# the public per-process post does not wake. Fails closed: no fallback to the
# public route when the private one is missing or its authentication fails.
# Reviewed in subconscious docs/reviews/private-input-route-review-v1.md on
# b3f42392 against ck-cerebellum ca6b54d; a change to this route's code paths
# needs a new revision. Without it, type and keys use the public route only.
export CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION="private-input-route-review/v1@b3f42392"

# Background app use, CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION. Its scope is
# two mechanisms the takeover review above does not cover:
#   - fronting outside the keystroke bracket: foreground mode's one-way front
#     of the target before each action, and in background mode bringing an
#     application forward under the app grant alone for a press on an element
#     disabled in the background or a Command/Control/Option chord, then
#     restoring the previous application (or not, when the person switched
#     apps), with the restore held until a held key's release is confirmed;
#   - preview capture: the background-mode preview's capture of a covered
#     window's pixels, outside capture custody;
#   - a picture of a covered window under the app grant alone, which briefly
#     brings the application forward for the capture, then restores.
# It gates no capability row. With the takeover review it admits that
# fronting; with the capture review it admits preview capture. Once the module
# consults it, a build without it acts in foreground mode without fronting,
# refuses a press on a disabled element with element_disabled, keeps the
# takeover bracket for chords, and shows the application's icon in the preview.
# v2 was minted by SUBC over 1e916cd2..c4310e1a after eight review rounds of the
# single-owner restore design Ufuk approved: one thread fronts, acts and
# restores within his 200 ms bound, and after the bound nothing new is sent or
# captured. It replaces v1 (d5c517a7), which did not cover pictures. Bind it
# only on builds from c4310e1a or later.
export CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION="app-use-fronting-review/v2@c4310e1a"

# Takeover pointer gestures (move, scroll, click, drag) on a covered app: the
# module brings the app forward for the one gesture, then restores the person's
# app. Click and drag also depend on the measured mouse-up routing
# (DOWN_GESTURE_RECOVERY_MEASURED). Minted by SUBC as v2 against ck-cerebellum
# c1b894e8. Binding it changes the computer_use definition (it adds
# takeover_click), so heads re-pin the tool after one tool_schema_changed
# refusal.
export CEREBELLUM_TAKEOVER_POINTER_FRONTING_REVIEW_REVISION="takeover-pointer-fronting-review/v2@c1b894e8"

# Linux desktop control (Wayland: no typing, pictures or mouse takeover). Each
# key admits its own rows and was minted by SUBC after source review; the v2
# re-mints are recorded in subconscious
# .cortexkit/internal-docs/audits/2026-12-11-linux-key-remint-v2.md.
#   - app identity: which installed program a running process is, from the
#     package manager's record and the program file;
#   - semantic: listing, reading, pressing, writing into fields and waiting
#     through the accessibility bus, bound to the proven session and server;
#   - X11 capture: pictures of one application's windows;
#   - X11 takeover: agent mouse gestures and the attempt to release every
#     pressed button (an attempt can be withheld or end unknown).
# The README's Platforms section states what other programs on the same
# account can still do; these keys depend on that text shipping with them.
export CEREBELLUM_LINUX_APP_IDENTITY_REVIEW_REVISION="linux-app-identity-review/v2@91b90fc2"
export CEREBELLUM_LINUX_SEMANTIC_REVIEW_REVISION="linux-semantic-review/v2@4fc7de5a"
export CEREBELLUM_LINUX_X11_CAPTURE_REVIEW_REVISION="linux-x11-capture-review/v2@6e416910"
export CEREBELLUM_LINUX_X11_TAKEOVER_REVIEW_REVISION="linux-x11-takeover-review/v2@bba17148"
#   - launch: opening a packaged app in its own systemd scope, refusing
#     privilege helpers and terminal commands; minted after a hosted pass of
#     the launch fixture at the release commit;
#   - X11 fronting: bringing an app forward for typing and keys, and the
#     bounded switch back, with the limits the README's "Typing on Linux
#     (X11)" section states.
export CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION="linux-launch-review/v1@5cef645e"
export CEREBELLUM_LINUX_X11_FRONTING_REVIEW_REVISION="linux-x11-fronting-review/v2@0efd5a84"

# The 30-minute takeover approval, on every platform: a person can approve
# agent mouse and keyboard control for 30 minutes per agent instead of once
# per action. Minted by SUBC after two re-reviews and Ufuk's approval of the
# card wording (recorded in the same audit file as the Linux keys).
export CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION="takeover-timed-approval-review/v1@c9386cc6"

# Installed abilities from the catalog: the package host, the copy store, the
# catalog consumer and its reconciler (including the strict archive and Wasm
# checks before the card), and use reports. Minted by SUBC after its reviews
# and re-reviews (audits/abilities-2-*.md, abil-paths-*.md), with Ufuk's
# approval of the install and refusal text. The reviewed commit must stay an
# ancestor of the release commit, and any later change under those paths goes
# back to SUBC.
export CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION="ability-package-host-review/v1@d2f93228"

# The Fonso's own browser on Windows: launch, custody, profiles, the Automatic
# browser mode and the final image check before resume. Minted by SUBC
# (.cortexkit/internal-docs/audits/windows-agent-browser-review-key-0bf97107.md),
# with Ufuk's acceptance of the same-user tampering limit. The build commit
# must have 0bf971070 as an ancestor, and any later change to those paths goes
# back to SUBC.
export CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION="windows-agent-browser-review/v1@dc770e199"

# Desktop control on Windows. The keys are deliberately UNSET until SUBC has
# reviewed their parts. Every action needs the app identity key, and every one
# but opening an app also the app state key (windows_desktop.rs lists which key
# each action needs).
#   - app identity: which installed program a running process is, from its files,
#     its signature and Windows' own install records;
#   - app launch: opening an installed app;
#   - app state: listing apps and reading an app's contents;
#   - capture: pictures of one app's windows;
#   - element addressed: pressing, and writing into, an element that was read;
#   - fronting: the short switch to an app that is behind, and back;
#   - input bracket: typing and shortcuts;
#   - takeover: moving and scrolling the real mouse. Clicks and drags stay off,
#     because the release of a held button isn't measured on Windows yet.
# docs/windows-desktop.md states what they don't cover, and the keys depend on
# that page shipping with them. Bind each with a line of this form:
#   export CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION="windows-app-identity-review/v1@<sha>"
export CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION="windows-app-identity-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_APP_LAUNCH_REVIEW_REVISION="windows-app-launch-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_APP_STATE_REVIEW_REVISION="windows-app-state-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_CAPTURE_REVIEW_REVISION="windows-capture-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_ELEMENT_ADDRESSED_REVIEW_REVISION="windows-element-addressed-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_FRONTING_REVIEW_REVISION="windows-fronting-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_INPUT_BRACKET_REVIEW_REVISION="windows-input-bracket-review/v1@dc770e199"
export CEREBELLUM_WINDOWS_TAKEOVER_REVIEW_REVISION="windows-takeover-review/v1@dc770e199"

# The macOS built-in readers (Calendar, Reminders, Contacts, Mail, Messages):
# the two signed helpers, their launch and caller checks, and the read-only
# Mail and Messages store reader, which must never block the apps' own writes.
# The release ships the two helpers only while this key is set (see
# --readers-bound below), and only from a build whose train CI is green.
#
# The key is deliberately UNSET on main. It is bound only on a readers release
# branch, after the reviewer has read the change to the reviewed paths since
# the last review. Those paths (crates/cerebellum/readers_review_paths.rs)
# cover the whole cerebellum crate, so any later change there makes the key
# stale, and build.rs refuses to build with a stale key.
#
# On that branch, bind it with exactly one line of this form, unquoted, with
# nothing after the value, placed directly below the anchor line that closes
# this block ("# The readers binding line goes directly below this line."):
#   export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@<sha>
# build.rs ignores that one line in that one position when it compares this
# script with the reviewed commit (crates/cerebellum/readers_review_binding.rs);
# any other form, any other position, a second such line, or any other edit to
# this script makes the key stale. A new key name (v2 and later) needs that
# guard updated first.
#
# Last minted value, kept as history: macos-ability-readers-review/v1@eee514ae
# (minted by SUBC after its source reviews;
# audits/macos-ability-readers-review-key-eee514ae.md).
# The readers binding line goes directly below this line.
export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@292142a9f

# Private picture text on macOS is compiled out unless the reviewed source
# matches. After review, insert one unquoted export directly below the anchor,
# with 7 to 40 lowercase hex digits for the reviewed ancestor's Git SHA:
#   export CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION=macos-picture-text-review/v1@<sha>
# macOS picture-text review binding (leave unbound until reviewed).
export CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION=macos-picture-text-review/v1@292142a9f

# The Apple Mail commands: making a draft and sending an email in Mail. The
# key is deliberately UNSET until its review is issued. It covers the same
# paths as the readers key above, and build.rs refuses to build when any of
# them changed after the reviewed commit. This key calls for the Apple Events
# entitlement (see --app-commands-bound below).
#
# Bind it with exactly one line of this form, unquoted, with nothing after the
# value, placed directly below the anchor line that closes this block:
#   export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=macos-app-commands-review/v1@<sha>
#
# Binding lines may go in after a reviewed commit, in any order, and several keys
# may name the same commit. build.rs compares the tree with the commits of five
# keys: the readers, picture text, the Mail commands and Photoshop export. For
# each it sets aside the key's own line and the exact lines of the other four
# that this build is bound with. A line in another place, a second one or one with
# another value makes the keys stale (crates/cerebellum/readers_review_binding.rs,
# app_commands_review.rs).
# The app commands binding line goes directly below this line.
export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=macos-app-commands-review/v1@292142a9f

# Notices about macOS's permission windows: one accessibility observer on
# Apple's UserNotificationCenter, which the module starts when it isn't there,
# one notice to the person's phone while nobody is at the Mac, the setting
# computer_use.permission_notices, and the operation macos.permission_windows.
# The key is deliberately UNSET until SUBC has reviewed this part and names the
# reviewed commit. A build without it has none of these. build.rs accepts this
# form:
#   export CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION=permission-notice-review/v1@<sha>
export CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION=permission-notice-review/v1@dc770e199

# Photoshop export: saving a picture of an open Photoshop document. The key is
# deliberately UNSET until its review is issued. It follows the rules of the
# Mail commands key above: it covers the same paths, which hold the Photoshop
# files too, and a build with it signs the module with the Apple Events
# entitlement as well.
#
# Bind it with exactly one line of this form, unquoted, with nothing after the
# value, placed directly below the anchor line that closes this block:
#   export CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=macos-photoshop-export-review/v1@<sha>
# build.rs sets that one line aside, for this key and the other reviewed keys
# listed above.
# The Photoshop export binding line goes directly below this line.
export CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=macos-photoshop-export-review/v1@292142a9f

# Changes to Calendar, Reminders and Contacts are compiled out unless this key
# and the readers key above are both bound. Only an export in this script can
# bind it for release; preflight checks the ancestor. Accepted form:
#   export CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION=organizer-changes-review/v1@<sha>
# Organizer changes review binding (leave unbound until reviewed).
export CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION=organizer-changes-review/v1@dc770e199

# Apple Notes: reading notes in picked folders, and changing them when the
# organizer key above is bound, too. The key is deliberately UNSET until its
# review is issued. A build with it signs the module with the Apple Events
# entitlement. Only an export in this script can bind it for release; preflight
# checks the ancestor. Accepted form, directly below the anchor:
#   export CEREBELLUM_NOTES_REVIEW_REVISION=notes-review/v1@<sha>
# The Notes binding line goes directly below this line.
export CEREBELLUM_NOTES_REVIEW_REVISION=notes-review/v1@dc770e199

# Assigned Apple Mail stays compiled out until its local authority and
# recovery checks have been reviewed. When binding the review, put exactly
# this export directly below the anchor, with the reviewed ancestor's SHA:
#   export CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION=mail-source-review/v1@<sha>
# The Mail source binding line goes directly below this line.
export CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION=mail-source-review/v1@292142a9f

# When a new identifier is added, leave it UNSET here until its review exists,
# rather than filling it with a placeholder. The gate rejects "placeholder",
# "tbd" and "unknown" outright, so a stand-in fails louder than absence -- but
# the reason to leave it unset is not that a stand-in would be caught. It is
# that absence is TRUE, and the module withholds the capability with a named
# reason while it is.
#
# ---------------------------------------------------------------------------

# scripts/release/check-workflow-pins.py checks that the release workflows install
# this version.
readonly REVIEWED_RUST_VERSION=1.101.0
readonly REVIEWED_RUSTC_COMMIT=4fe83d837d4fb63f0c49e9bf5c74ea07cb8ced25
readonly REVIEWED_CARGO_COMMIT=6b5fa4792519f6f5da5af5cc67d7f00ae8170532

# The features that only tests and desk checks may turn on, one per package entry.
# Each counts by itself: module-test-support of the permission rules can be on
# while cerebellum's own test-support is off.
readonly TEST_FEATURES=(
  'cerebellum module-fixtures'
  'cerebellum test-support'
  'cerebellum test-observer'
  'cerebellum-ability-service test-support'
  'cerebellum-ability-service module-test-support'
  'cerebellum-agent-data test-support'
  'cerebellum-browser test-support'
  'cerebellum-chrome test-support'
  'cerebellum-computer test-support'
  'cerebellum-core test-support'
  'cerebellum-desktop test-support'
  'cerebellum-desktop module-test-support'
  'cerebellum-desktop desk-probe'
  'cerebellum-permissions test-support'
  'cerebellum-permissions module-test-support'
  'cerebellum-permissions desk-probe'
)
# For platform-specific crates, list the targets that build them, then the
# package and forbidden feature.
readonly PLATFORM_TEST_FEATURES=(
  '*-apple-darwin* cerebellum-macos test-support'
  '*-linux-* cerebellum-linux atspi-test-support'
  '*-linux-* cerebellum-linux x11-test-support'
  '*-windows-* cerebellum-windows spawn-test-fixtures'
)
# A program that includes one of these packages' fixtures carries its marker bytes.
readonly TEST_SUPPORT_MARKERS=(
  CEREBELLUM_WHOLE_MODULE_FIXTURES_V1
  CEREBELLUM_ABILITY_SERVICE_TEST_SUPPORT_V1
  CEREBELLUM_AGENT_DATA_TEST_SUPPORT_V1
  CEREBELLUM_PERMISSIONS_TEST_SUPPORT_V1
  CEREBELLUM_DESKTOP_TEST_SUPPORT_V1
  CEREBELLUM_BROWSER_TEST_SUPPORT_V1
  CEREBELLUM_CHROME_TEST_SUPPORT_V1
)

# Refuse a test feature in what ck-cerebellum is built from on target $1. Cargo
# resolves the features without the development dependencies here, as it does for
# the program. A package can appear more than once, with other features when a
# build script uses it, so read every entry.
refuse_test_features() {
  local tree forbidden package feature features entry found targets
  local -a checked=("${TEST_FEATURES[@]}")
  for forbidden in "${PLATFORM_TEST_FEATURES[@]}"; do
    targets=${forbidden%% *}
    # shellcheck disable=SC2053 # the entry holds a pattern
    if [[ $1 == $targets ]]; then checked+=("${forbidden#* }"); fi
  done
  if ! tree=$(cargo tree --locked -p cerebellum --target "$1" --edges normal,build \
    --prefix none --format '{f}|{p}'); then
    echo "error: Cargo can't list the features of the release, so whether test code ships is unknown." >&2
    exit 1
  fi
  for forbidden in "${checked[@]}"; do
    package=${forbidden%% *}
    feature=${forbidden#* }
    found=no
    while IFS='|' read -r features entry; do
      if [[ ${entry%% *} != "$package" ]]; then continue; fi
      found=yes
      if [[ ",$features," == *",$feature,"* ]]; then
        printf 'error: %s has the feature %s, which must not ship in a release.\n' "$package" "$feature" >&2
        exit 1
      fi
    done <<< "$tree"
    if [[ $found != yes ]]; then
      printf 'error: %s is not among the packages of the release, so its features were not checked.\n' "$package" >&2
      exit 1
    fi
  done
  echo '==> no test feature is on in the release'
}

# Refuse a built program that has the fixtures, whatever the feature list says.
refuse_test_program() {
  local program=$1 marker
  shift
  for marker in "$@"; do
    refuse_fixture_marker "$program" "$marker"
  done
}

refuse_fixture_marker() {
  local status=0
  if [[ -f $1 && -s $1 ]]; then
    LC_ALL=C grep -aqF -- "$2" "$1" || status=$?
  else
    status=2
  fi
  case $status in
    1) ;;
    0)
      printf 'error: %s contains the fixtures for tests, so it must not ship.\n' "$1" >&2
      exit 1 ;;
    *)
      printf "error: %s is missing or can't be read, so whether it contains test code is unknown.\n" "$1" >&2
      exit 1 ;;
  esac
}

release_main() {
cd -P "$(dirname "${BASH_SOURCE[0]}")/.."

if [[ ${CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION+x} == x &&
      ! ${CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION:-} =~ ^macos-picture-text-review/v1@[0123456789abcdef]{7,40}$ ]]; then
  printf 'error: CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION must have the form macos-picture-text-review/v1@<7–40 lowercase hex digits>.\n' >&2
  exit 1
fi

if [[ ${CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION+x} == x &&
      ! ${CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION:-} =~ ^mail-source-review/v1@[0123456789abcdef]{7,40}$ ]]; then
  printf 'error: CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION must have the form mail-source-review/v1@<7–40 lowercase hex digits>.\n' >&2
  exit 1
fi

# Whether this build carries the macOS readers key, for the scripts that decide
# whether the two reader helpers ship. A build without the key never launches
# them, so it must not ship them either: a person would be asked to grant Full
# Disk Access to a helper nothing uses, and the grant would stay reachable.
if [[ $# == 1 && $1 == --readers-bound ]]; then
  if [[ -n ${CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION:-} ]]; then echo yes; else echo no; fi
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  exit 0
fi
# Whether this build may send events to Mail, for the scripts that sign
# ck-cerebellum: only such a build is signed with the Apple Events
# entitlement (scripts/release/signing-inputs.sh).
if [[ $# == 1 && $1 == --mail-events-bound ]]; then
  if [[ -n ${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION:-}${CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION:-} ]]; then
    echo yes
  else
    echo no
  fi
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  exit 0
fi
# The signers need Apple Events for app commands, the assigned source and Notes.
if [[ $# == 1 && $1 == --app-commands-bound ]]; then
  if [[ -n ${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION:-}${CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION:-}${CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION:-}${CEREBELLUM_NOTES_REVIEW_REVISION:-} ]]; then
    echo yes
  else
    echo no
  fi
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  exit 0
fi
readers_bound=no
[[ -z ${CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION:-} ]] || readers_bound=yes

# Only stage.sh, which builds for our own Macs, names the agent that may drive
# the desktop app's review copy. A public release must never pass this argument.
if [[ $# == 4 && $1 == --output-dir && $3 == --review-copy-driver && -n $4 ]]; then
  export CEREBELLUM_REVIEW_COPY_DRIVER=$4
  set -- "$1" "$2"
fi

preflight_only=false
features_only=false
output_dir=
format_receipt=
if [[ $# == 1 && $1 == --preflight ]]; then
  preflight_only=true
elif [[ $# == 1 && $1 == --check-features ]]; then
  features_only=true
elif [[ $# == 3 && $1 == --check-format-floor && -n $2 ]]; then
  format_receipt=$2
  format_data_home=$3
elif [[ $# == 2 && $1 == --output-dir ]]; then
  output_dir=$2
  if [[ $output_dir != /* || ! -d $output_dir || -L $output_dir ]] || ! (
    shopt -s nullglob dotglob
    entries=("$output_dir"/*)
    [[ ${#entries[@]} == 0 ]]
  ); then
    echo 'error: release output requires an absolute path to an empty directory, not a symlink.' >&2
    exit 1
  fi
else
  echo 'usage: release-build.sh --output-dir <empty directory> [--review-copy-driver <agent id>] | --preflight | --check-features | --readers-bound | --mail-events-bound | --app-commands-bound | --check-format-floor <receipt> <xdg-data-home>' >&2
  exit 1
fi

# Rustup can find a toolchain file in the checkout or any physical ancestor.
directory=$PWD
while :; do
  for toolchain_file in "${directory%/}/rust-toolchain" "${directory%/}/rust-toolchain.toml"; do
    if [[ -e $toolchain_file || -L $toolchain_file ]]; then
      printf 'error: release builds refuse rustup toolchain file: %s\n' "$toolchain_file" >&2
      exit 1
    fi
  done
  [[ $directory != / ]] || break
  directory=$(dirname "$directory")
done

# Let rustup resolve settings.toml overrides itself, including paths as
# canonicalized by the host. A matching override is forbidden even when it
# names the same version as the default. PATH and HOME must point to trusted
# tools and configuration; fresh Cargo downloads require trusted network access.
rustup_settings="$HOME/.rustup/settings.toml"
if [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]] && [[ -n ${USERPROFILE:-} ]]; then
  rustup_settings="$(cygpath -u "$USERPROFILE")/.rustup/settings.toml"
fi
if [[ -e $rustup_settings || -L $rustup_settings ]]; then
  if ! active_toolchain=$(rustup show active-toolchain) || [[ $active_toolchain != *' (default)' ]]; then
    printf 'error: release builds refuse rustup directory overrides or an unverifiable default: %s\n' "$active_toolchain" >&2
    exit 1
  fi
fi

# Cargo walks up from the checkout even with an empty Cargo home. Check real
# parents, probing the literal names to catch case-insensitive lookup too.
directory=$PWD
while [[ $directory != / ]]; do
  directory=$(dirname "$directory")
  cargo_directory=${directory%/}/.cargo
  for config in "$cargo_directory/config" "$cargo_directory/config.toml" "$cargo_directory"/config*; do
    if [[ -e $config || -L $config ]]; then
      printf 'error: release builds refuse ancestor Cargo config: %s\n' "$config" >&2
      exit 1
    fi
  done
done

# A new private home makes Cargo download registry crates and verify the
# Cargo.lock checksums rather than trust an already unpacked source tree.
release_tmp=$(mktemp -d)
source scripts/lib/fail-closed-exit.sh
trap 'fail_closed_exit rm -rf -- "$release_tmp"' EXIT
release_tmp=$(cd -P "$release_tmp" && pwd)
export CARGO_HOME="$release_tmp/cargo-home"
mkdir -- "$CARGO_HOME"
# Keep compiled build scripts and binaries from earlier builds out of this build.
cargo_target_dir="$release_tmp/target"
# Do not embed either random directory in compiler-produced paths.
remap_home=$CARGO_HOME
remap_target=$cargo_target_dir
if [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]]; then
  remap_home=$(cygpath -aw "$remap_home")
  remap_target=$(cygpath -aw "$remap_target")
fi
# Cargo can keep intermediates outside --target-dir; pin both to the same tree.
export CARGO_BUILD_BUILD_DIR="$remap_target"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$remap_home=/cargo-home"$'\x1f'"--remap-path-prefix=$remap_target=/cargo-target"

rustc_version=$(rustc -vV)
if [[ $'\n'$rustc_version$'\n' != *$'\n'"release: $REVIEWED_RUST_VERSION"$'\n'* ||
      $'\n'$rustc_version$'\n' != *$'\n'"commit-hash: $REVIEWED_RUSTC_COMMIT"$'\n'* ]]; then
  printf 'error: release builds require rustc %s (%s), got:\n%s\n' "$REVIEWED_RUST_VERSION" "$REVIEWED_RUSTC_COMMIT" "$rustc_version" >&2
  exit 1
fi
if [[ $OSTYPE == darwin* ]]; then
  rust_sysroot=$(rustc --print sysroot)
  if [[ $rust_sysroot != /* || $rust_sysroot == *:* || ! -d $rust_sysroot/lib ]]; then
    printf 'error: invalid macOS Rust sysroot for the release library path: %q\n' "$rust_sysroot" >&2
    exit 1
  fi
  # Without the rustup proxy, rust-objcopy needs this path to load libLLVM
  # and strip debug maps. Use only the sysroot reported by the version- and
  # commit-checked compiler on trusted PATH and the system fallback directories.
  export DYLD_FALLBACK_LIBRARY_PATH="$rust_sysroot/lib:/usr/local/lib:/usr/lib"
fi
# Compile the same repository walk used by the crate build scripts, without
# invoking Cargo before the walk has checked the checkout for configuration.
rustc --edition=2021 scripts/release/check-cargo-config.rs -o "$release_tmp/check-cargo-config"
"$release_tmp/check-cargo-config"
cargo_version=$(cargo -vV)
if [[ $'\n'$cargo_version$'\n' != *$'\n'"release: $REVIEWED_RUST_VERSION"$'\n'* ||
      $'\n'$cargo_version$'\n' != *$'\n'"commit-hash: $REVIEWED_CARGO_COMMIT"$'\n'* ]]; then
  printf 'error: release builds require Cargo %s (%s), got:\n%s\n' "$REVIEWED_RUST_VERSION" "$REVIEWED_CARGO_COMMIT" "$cargo_version" >&2
  exit 1
fi

worktree_status=$(checkout_changes)
if [[ -n $worktree_status ]]; then
  echo 'error: release builds require a clean Git worktree.' >&2
  exit 1
fi
build_commit=$(checkout_git rev-parse --verify HEAD)

if [[ ${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION:-} == app-commands-ci ]]; then
  echo 'error: the app commands test review key cannot be used for release.' >&2
  exit 1
fi

for name in "${ATTESTATIONS[@]}"; do
  [[ $name == *_REVIEW_REVISION ]] || continue
  value=${!name:-}
  [[ -n $value ]] || continue
  # Only these exact name/value pairs are exempt from the ancestry check:
  # minted before the 26 Nov 2026 history rewrite; the sha names pre-rewrite or rebased review commits.
  case "$name=$value" in
    'CEREBELLUM_CAPTURE_REVIEW_REVISION=cerebellum-capture-review/v1@cb1f669' | \
    'CEREBELLUM_INPUT_REVIEW_REVISION=synthetic-input-review/v1@a39a2373' | \
    'CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION=global-dispatch/v1@5a89716c' | \
    'CEREBELLUM_APP_STATE_REVIEW_REVISION=app-state-review/v1@b3f42392' | \
    'CEREBELLUM_ELEMENT_ADDRESSED_REVIEW_REVISION=element-addressed-review/v1@b3f42392' | \
    'CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION=takeover-dispatch-review/v2@454cef4b' | \
    'CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION=private-input-route-review/v1@b3f42392' | \
    'CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION=app-use-fronting-review/v2@c4310e1a' | \
    'CEREBELLUM_TAKEOVER_POINTER_FRONTING_REVIEW_REVISION=takeover-pointer-fronting-review/v2@c1b894e8')
      continue ;;
  esac
  if [[ ! $value =~ ^[^@]+@([0-9a-f]{4,64})$ ]]; then
    printf 'error: %s (%s) must end in @<commit sha>.\n' "$name" "$value" >&2
    exit 1
  fi
  sha=${BASH_REMATCH[1]}
  if ! reviewed_commit=$(checkout_git rev-parse --verify --quiet "$sha^{commit}") || [[ $reviewed_commit != "$sha"* ]]; then
    printf 'error: %s (%s) names an unknown or ambiguous commit sha.\n' "$name" "$value" >&2
    exit 1
  fi
  if ! checkout_git merge-base --is-ancestor "$reviewed_commit" "$build_commit"; then
    printf 'error: %s (%s) does not name an ancestor of build commit %s.\n' "$name" "$value" "$build_commit" >&2
    exit 1
  fi
done

linux_review=${CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION:-}
windows_review=${CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION:-}

# Refuse Cargo path dependencies outside this checkout before compiling anything.
scripts/check-repo-path-deps.sh
if $preflight_only; then
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  finished=1
  exit 0
fi

build_host=false
target=$(rustc --print host-tuple)
case "$target" in
  x86_64-pc-windows-msvc|aarch64-pc-windows-msvc)
    # Ship without a VC++ Redistributable install. cc also reads crt-static
    # from Cargo's target features and uses /MT for native MSVC objects.
    CARGO_ENCODED_RUSTFLAGS+=$'\x1f-C\x1ftarget-feature=+crt-static'
    ;;
esac
case "$target" in
  *-linux-*)   [[ -z $linux_review ]] || build_host=true; unset CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION ;;
  *-windows-*) [[ -z $windows_review ]] || build_host=true; unset CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION ;;
  *-apple-darwin)
    build_host=true
    unset CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION ;;
  *) unset CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION ;;
esac

suffix=
if [[ "$target" == *-windows-* ]]; then suffix=.exe; fi
if [[ -n $format_receipt ]]; then
  # XDG_DATA_HOME selects the floors to read, not how Cargo builds the reader.
  if ! cargo build --quiet --locked --target-dir "$cargo_target_dir" -p cerebellum --example format_versions ||
     ! report=$(XDG_DATA_HOME="$format_data_home" "$cargo_target_dir/debug/examples/format_versions$suffix"); then
    echo 'REFUSING: could not build or run the format_versions example,' >&2
    echo 'so what this tree can read, or where its floors are, is unknown.' >&2
    exit 2
  fi
  printf '%s\n' "$report" | scripts/lib/format-floor-gate.sh "$format_receipt"
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  finished=1
  exit 0
fi

refuse_test_features "$target"
if $features_only; then
  printf '%s\n' "$RELEASE_SUCCESS_MARKER"
  finished=1
  exit 0
fi

echo "==> building with the attestations that exist"
for name in "${ATTESTATIONS[@]}"; do
  value=${!name:-<unbound>}
  if [[ "$value" == *$'\n'* || "$value" == *$'\r'* ]]; then
    printf -v value '%q' "$value"
  fi
  printf '    %-48s %s\n' "$name" "$value"
done

packages=(cerebellum)
if $build_host; then
  packages+=(cerebellum-native-host)
fi
if [[ "$target" == *-apple-darwin && $readers_bound == yes ]]; then
  packages+=(cerebellum-ability-pim cerebellum-ability-fda)
fi
images=()
if [[ "$target" == *-linux-* ]]; then
  source scripts/release/linux-zigbuild.sh
  zig_tools="$release_tmp/zig"
  mkdir -- "$zig_tools"
  install_release_zigbuild "$zig_tools" "$target"

  for package in "${packages[@]}"; do
    # Use Zig's glibc 2.28 sysroot, not the runner's glibc.
    cargo zigbuild --release --locked --target "$target.2.28" --target-dir "$cargo_target_dir" \
      -p "$package" --bin "ck-$package"
    images+=("$cargo_target_dir/$target/release/ck-$package")
  done
  python3 scripts/release/check-glibc.py "${images[@]}"

else
  # Build separately so each helper gets only its own macOS features.
  for package in "${packages[@]}"; do
    binary="ck-${package/cerebellum-ability-/cerebellum-}"
    cargo build --release --locked --target-dir "$cargo_target_dir" -p "$package" --bin "$binary"
    images+=("$cargo_target_dir/release/$binary$suffix")
  done
fi

echo
echo "==> what this build advertises"
# Read from the production path rather than restated here, so this cannot claim
# a capability the build does not actually offer.
ships=$(cargo run --release --locked --target-dir "$cargo_target_dir" -q -p cerebellum --example what_ships)
printf '%s\n' "$ships"
# Ask the compiled library whether an agent may drive the desktop app's review
# copy: nobody may, unless this build was asked for one.
driver_line="review copy driver: ${CEREBELLUM_REVIEW_COPY_DRIVER:-none}"
if [[ $'\n'$ships$'\n' != *$'\n'"$driver_line"$'\n'* ]]; then
  printf 'error: the build does not report "%s".\n' "$driver_line" >&2
  exit 1
fi

for image in "${images[@]}"; do refuse_test_program "$image" "${TEST_SUPPORT_MARKERS[@]}"; done
# Only hand the named products of this successful invocation to the caller.
install -m 755 -- "${images[@]}" "$output_dir/"
printf '==> release binaries: %s\n' "$output_dir"
printf '%s\n' "$RELEASE_SUCCESS_MARKER"
finished=1
}

release_main "$@"
