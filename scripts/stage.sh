#!/usr/bin/env bash
# Build, sign, and stage ck-cerebellum and its companion binaries for placement:
# the native host, and the two reader helpers when the readers key is bound.
#
# WHAT THIS EXISTS TO PREVENT, and both have happened in this fleet:
#
#   A STALE ARTIFACT PUBLISHED AS A FRESH ONE. A build step can be skipped,
#   filtered by a pipe, or silently reuse a previous target directory, and the
#   bytes in the staging directory are what actually gets placed. So the gate
#   asks the ARTIFACT what it is rather than trusting that the build ran. A
#   build that did not happen cannot pass, however its output was displayed.
#
#   AD-HOC SIGNING ORPHANING TCC GRANTS. An ad-hoc signature has no stable
#   designated requirement, so macOS pins the grant to the binary's cdhash and
#   every rebuild silently revokes it -- while System Settings keeps showing
#   the toggle on, because the pane displays the record rather than whether it
#   still applies. This module needs Screen Recording and Accessibility, so it
#   is exactly the consumer signing-topology v2 was written for.
#
# The dangerous command is ABSENT here rather than present with the right flag:
# there is no `codesign --sign -` anywhere in this file, and placement is a
# plain copy, because a pin is not sticky and any later re-sign replaces it.
#
# To let the agent that develops the desktop app drive the app's review copy
# (crates/cerebellum/src/computer_capability/operator_apps.rs), name that agent:
#   CEREBELLUM_REVIEW_COPY_DRIVER=agent_<hex digits> scripts/stage.sh
# Without it the staged build refuses the review copy to every agent, as a
# public release always does.
#
# scripts/stage.sh --prebuilt <directory> compiles nothing here: it takes what
# scripts/build-for-stage.sh made from the same commit on another Mac.
set -euo pipefail

cd "$(dirname "$0")/.."
source scripts/release/clean-env.sh

# THE HARDENING GATE, as a function so it can be exercised on its own (see
# the dry path just below). A binary signed without hardened runtime, or
# carrying com.apple.security.get-task-allow, can have a debugger attached by
# any other program running as the same user, which can then read the
# module's memory and the launch secret in it. The checks themselves live in
# scripts/check-placed-hardening.sh, the same script the placement gate runs
# on the placed copy, so staging and placement cannot disagree about what
# "hardened" means.
#
# Usage: refuse_unless_hardened <binary> [check-placed-hardening.sh options]
# The options name what the binary's signature must carry; they come from
# scripts/release/signing-inputs.sh, which the signer below asks too.
refuse_unless_hardened() {
  local binary="$1" findings
  shift
  if findings="$(./scripts/check-placed-hardening.sh "$@" "$binary" 2>&1)"; then
    return 0
  fi
  echo >&2
  echo "REFUSING TO STAGE: the signed binary is not hardened." >&2
  printf '%s\n' "$findings" | sed 's/^/  /' >&2
  echo "Without hardened runtime, or with get-task-allow, any same-user program" >&2
  echo "can attach a debugger and read the module's memory. Sign with" >&2
  echo "--options runtime and exactly the entitlements its build requires." >&2
  return 1
}

# The check-placed-hardening.sh options for one binary, one per line, given
# whether the build carries the app-commands key (yes or no).
hardening_check_args() {
  ./scripts/release/signing-inputs.sh check-args "$1" "$2"
}

# A dry path that runs only the hardening gate on a given file, and does
# nothing else: no build, no signing, nothing written under ~/ck-stage or the
# fleet staging directory. It exists so the gate's refusal can be proven
# (scripts/check-placed-hardening.test.sh) without staging anything. It comes
# before the dirty-tree refusal on purpose: it stages nothing, so the tree's
# state is irrelevant to it.
if [ "${1:-}" = "--check-hardening-only" ]; then
  if [ -z "${2:-}" ]; then
    echo "usage: $0 --check-hardening-only <path to binary> [check-placed-hardening.sh options]" >&2
    exit 2
  fi
  check_args=("${@:3}")
  if [ "$#" -eq 2 ]; then
    # With no options, the file name decides what is expected, as it does when
    # staging a build without the Mail commands: the Calendar and Contacts
    # helper must carry exactly its own entitlements, and every other binary
    # none.
    args_text="$(hardening_check_args no "$(basename -- "$2")")"
    while IFS= read -r arg; do
      [ -z "$arg" ] || check_args+=("$arg")
    done <<< "$args_text"
  fi
  refuse_unless_hardened "$2" ${check_args[@]+"${check_args[@]}"} || exit 1
  echo "hardening gate passed: $2"
  exit 0
fi

HEAD_REV="$(git rev-parse HEAD)"

PREBUILT=
if [ "${1:-}" = "--prebuilt" ] && [ "$#" -eq 2 ]; then
  PREBUILT="$2"
  if [[ "$PREBUILT" != /* ]] || [ "$(cat -- "$PREBUILT/commit" 2>/dev/null)" != "$HEAD_REV" ]; then
    echo "REFUSING TO STAGE: $PREBUILT isn't a complete build of $HEAD_REV." >&2
    exit 1
  fi
elif [ "$#" -ne 0 ]; then
  echo "usage: $0 [--prebuilt <absolute path>] | --check-hardening-only <binary> [options]" >&2
  exit 2
fi
STAGE="$HOME/ck-stage/cerebellum-$(date -u +%Y%m%dT%H%M%SZ)"

# The fleet identity on this host, from the Apple Developer account. The
# identifier is the DEPLOYED name rather than the built one; they coincide here,
# but a rig binary carrying production's identifier would inherit or disturb
# production's TCC grant row invisibly.
IDENTITY="Apple Development: ISMET UFUK ALTINOK (7UX762GU88)"
DEPLOYED_NAME="ck-cerebellum"
HOST_NAME="ck-cerebellum-native-host"
PIM_NAME="ck-cerebellum-pim"
FDA_NAME="ck-cerebellum-fda"
# The reader helpers ship only in a build that carries the macOS readers key,
# the same rule release-build.sh applies when it builds them. A staged helper
# the module never launches would only invite a Full Disk Access grant.
HELPERS=()
# A plain assignment, so set -e stops here if the script itself fails.
READERS_BOUND="$(release_build --readers-bound)"
if [ "$READERS_BOUND" = yes ]; then
  HELPERS=("$PIM_NAME" "$FDA_NAME")
fi
BINARIES=("$DEPLOYED_NAME" "$HOST_NAME" ${HELPERS[@]+"${HELPERS[@]}"})
# Whether this build may send events to Mail, which decides the module's
# entitlements (scripts/release/signing-inputs.sh). Asked of release-build.sh,
# which binds the keys, so signing follows the build that ran.
MAIL_EVENTS_BOUND="$(release_build --mail-events-bound)"

# A dirty tree produces bytes that no commit describes: the rev the binary
# reports would name a commit that does not contain them. Refused here rather
# than noted, because the whole point of the artifact check below is that the
# reported rev means something. Git's fsmonitor and replaced objects are left out,
# because they are local settings that can hide a change.
worktree_status="$(git --no-replace-objects -c core.fsmonitor=false status --porcelain --untracked-files=all --ignore-submodules=none)"
if [ -n "$worktree_status" ]; then
  echo "REFUSING TO STAGE: the tree has uncommitted changes." >&2
  echo "The staged bytes would report a commit that does not contain them." >&2
  git status --short >&2
  exit 1
fi

# THE FORMAT FLOOR GATE, before anything is built for release. Every writer
# raises a floor in the data tree it writes into (the journal tree and the
# browser tree each keep one) before it first writes a format, so the floors
# name at least every record version on this disk. A build that reads less
# would refuse those records once placed -- placing a build from before the
# custody lock's v2 while a browser holds a profile leaves that profile locked
# until the lock is deleted by hand -- so it is refused here, naming each
# format it falls short on. The floor paths come from the tree's own
# `format_versions` example, through the module's data-home resolver: this
# script resolves no data home itself, so it cannot disagree with the module
# about where the floors are.
stage_tmp="$(mktemp -d)"
source scripts/lib/fail-closed-exit.sh
trap 'fail_closed_exit rm -rf "$stage_tmp"' EXIT
FORMAT_VERSIONS="$stage_tmp/format-versions.json"
if [ -n "$PREBUILT" ]; then
  format_report="$(XDG_DATA_HOME="${XDG_DATA_HOME:-}" "$PREBUILT/tools/format_versions")"
  printf '%s\n' "$format_report" | scripts/lib/format-floor-gate.sh "$FORMAT_VERSIONS"
else
  release_build --check-format-floor "$FORMAT_VERSIONS" "${XDG_DATA_HOME:-}"
fi

# Unfiltered and unpiped: this script's refusals must reach the terminal. The
# fleet lost a refusal twice by sending it through a filter whose exit code
# replaced the script's.
REVIEW_COPY_DRIVER="${CEREBELLUM_REVIEW_COPY_DRIVER:-}"
if [ -n "$PREBUILT" ]; then
  # The driver is compiled in, so only the build can have named it.
  if [ -n "$REVIEW_COPY_DRIVER" ]; then
    echo "REFUSING TO STAGE: name the review copy's driver to build-for-stage.sh." >&2
    exit 1
  fi
  REVIEW_COPY_DRIVER="$(cat -- "$PREBUILT/review-copy-driver")"
  RELEASE_DIR="$PREBUILT/release"
else
  RELEASE_DIR="$stage_tmp/release"
  mkdir -- "$RELEASE_DIR"
  # release_build drops the variable from the environment, so it is passed on
  # as an argument.
  driver_args=()
  if [ -n "$REVIEW_COPY_DRIVER" ]; then
    driver_args=(--review-copy-driver "$REVIEW_COPY_DRIVER")
  fi
  release_build --output-dir "$RELEASE_DIR" ${driver_args[@]+"${driver_args[@]}"}
fi

# Only a finished build fills this directory, and the checks below ask the
# programs themselves which commit they are.
for binary in "${BINARIES[@]}"; do
  if [ ! -f "$RELEASE_DIR/$binary" ] || [ ! -x "$RELEASE_DIR/$binary" ]; then
    echo "REFUSING TO STAGE: missing executable $RELEASE_DIR/$binary." >&2
    exit 1
  fi
done
mkdir -p "$STAGE"
for binary in "${BINARIES[@]}"; do
  cp "$RELEASE_DIR/$binary" "$STAGE/"
done

# A release binary must carry no debug-map (STABS) entries. Cargo strips them
# by running rust-objcopy, and when that step fails it only warns and the build
# still succeeds: on 2026-10-02 a rustc wrapper that dropped
# DYLD_FALLBACK_LIBRARY_PATH made rust-objcopy abort, and two staged builds
# shipped with 3,528 entries naming this machine's build paths, with nothing
# failing. nm prints a debug-map entry with "-" in its second column.
for binary in "${BINARIES[@]}"; do
  debug_entries="$(nm -a "$STAGE/$binary" 2>/dev/null | awk '$2 == "-"' | wc -l | tr -d ' ')"
  if [ "$debug_entries" != 0 ]; then
    echo "refused: $binary still carries $debug_entries debug-map entries;" >&2
    echo "the release build's strip step failed (look for 'rust-objcopy failed' in" >&2
    echo "the build output) and must be fixed before staging." >&2
    rm -rf "$STAGE"
    exit 1
  fi
done
# What this build reads, beside the binary, so the placer can check it against
# the floor on the machine it places onto rather than trusting this host's.
# SUBC's placement tool reads `<staged binary>.format-versions.json`, so the
# map is written under that name too.
cp "$FORMAT_VERSIONS" "$STAGE/format-versions.json"
cp "$FORMAT_VERSIONS" "$STAGE/ck-cerebellum.format-versions.json"

# The backup catalog travels with the binary as a reviewable copy. It lives in
# the repo because it is a declaration rather than generated state. The module
# compiles these same bytes in and writes them into its own data directory at
# startup, where the fleet's enrollment scanner looks for them, so no placement
# step has to copy it: a catalog that needs a manual copy is missing on every
# machine where nobody made the copy.
cp engram-catalog.json "$STAGE/"

# The Chrome extension this build talks to, from the same commit (the tree is
# clean, refused above otherwise). Chrome keeps running whichever unpacked copy
# it was pointed at and nothing else updates that copy, so one left behind by an
# earlier build makes every browser:"user" action refuse as extension_outdated.
# It is staged here, not installed: installing it before this binary is placed
# would put a newer extension in front of the cerebellum still running.
# scripts/install-extension.sh installs it after placement, as the last lines
# this script prints say.
mkdir -p "$STAGE/extension"
cp -R extension/. "$STAGE/extension/"
rm -rf "$STAGE/extension/tests"
EXTENSION_REVISION="$(sed -n 's/^export const EXTENSION_REVISION = \([0-9][0-9]*\);$/\1/p' "$STAGE/extension/revision.mjs")"

# Hardened runtime prevents a same-user debugger from attaching. Entitlements
# come from scripts/release/signing-inputs.sh: PIM's for Calendar and
# Contacts, and Apple Events for the module in a build with the Mail commands.
for binary in "${BINARIES[@]}"; do
  sign_args=(--force --sign "$IDENTITY" --identifier "$binary" --options runtime)
  entitlements="$(./scripts/release/signing-inputs.sh entitlements "$MAIL_EVENTS_BOUND" "$binary")"
  if [ -n "$entitlements" ]; then
    sign_args+=(--entitlements "$entitlements")
  fi
  codesign "${sign_args[@]}" "$STAGE/$binary"
  codesign --verify --strict "$STAGE/$binary"
  # Read back from the signed bytes: if signing dropped the flag, do not publish.
  args_text="$(hardening_check_args "$MAIL_EVENTS_BOUND" "$binary")"
  check_args=()
  while IFS= read -r arg; do
    [ -z "$arg" ] || check_args+=("$arg")
  done <<< "$args_text"
  refuse_unless_hardened "$STAGE/$binary" ${check_args[@]+"${check_args[@]}"} || {
    rm -rf "$STAGE"
    exit 1
  }
done

# THE ARTIFACT GATE. Ask the signed bytes what they are, after signing, on the
# exact file that will be placed. Execute a hard link with a dev name: the
# deployed artifact keeps its production name, while macOS sees only ckdev- for
# this off-staging verification run.
DEV_NAME="ckdev-${DEPLOYED_NAME#ck-}"
ln "$STAGE/$DEPLOYED_NAME" "$STAGE/$DEV_NAME"
reported="$("$STAGE/$DEV_NAME" --version)"
reported_rev="$(printf '%s' "$reported" | grep -oE '\([0-9a-f]{40}\)' | tr -d '()' || true)"
reported_tree="$(printf '%s' "$reported" | grep -oE 'tree=[a-z]+' | cut -d= -f2 || true)"

if [ "$reported_rev" != "$HEAD_REV" ]; then
  echo >&2
  echo "REFUSING TO STAGE: the artifact reports rev '${reported_rev:-none}'," >&2
  echo "                   the tree is on $HEAD_REV." >&2
  echo "The staged bytes are not this commit. A previous build was reused, or" >&2
  echo "the build did not run. Nothing has been published." >&2
  rm -rf "$STAGE"
  exit 1
fi

if [ "$reported_tree" != "clean" ]; then
  echo >&2
  echo "REFUSING TO STAGE: the artifact was built from a ${reported_tree:-unknown} tree." >&2
  rm -rf "$STAGE"
  exit 1
fi

# The placement gate runs `--manifest` under an empty home and refuses the card
# when the build commit it reports differs from the declared revision, so the
# declaration below is checked against the same answer, asked the same way.
manifest_home="$(mktemp -d /tmp/cereb-manifest.XXXXXX)"
manifest_rev="$(env -i HOME="$manifest_home" XDG_CONFIG_HOME="$manifest_home/config" \
  XDG_DATA_HOME="$manifest_home/data" PATH=/usr/bin:/bin "$STAGE/$DEV_NAME" --manifest |
  python3 -c 'import json, sys; print((json.load(sys.stdin).get("provenance") or {}).get("build_git_sha") or "")' ||
  true)"
rm -rf "$manifest_home"
if [ "$manifest_rev" != "$HEAD_REV" ]; then
  echo >&2
  echo "REFUSING TO STAGE: --manifest reports build commit '${manifest_rev:-none}'," >&2
  echo "                   the tree is on $HEAD_REV." >&2
  rm -rf "$STAGE"
  exit 1
fi
rm "$STAGE/$DEV_NAME"

# The host can report the same package version for many different commits.
# Ask the signed bytes for their revision and exercise the setup commands.
source scripts/lib/check-staged-native-host.sh
DEV_HOST_NAME="ckdev-${HOST_NAME#ck-}"
ln "$STAGE/$HOST_NAME" "$STAGE/$DEV_HOST_NAME"
check_staged_native_host "$STAGE/$DEV_HOST_NAME" "$HEAD_REV" || {
  rm -rf "$STAGE"
  exit 1
}
rm "$STAGE/$DEV_HOST_NAME"

# THE SIGNATURE GATE, and it checks the property v2 is about rather than the
# fact that signing happened. A transitioned binary's designated requirement
# names its identifier and a certificate; an ad-hoc one names a cdhash, which
# is what dies on the next rebuild.
# codesign prints the requirement as `# designated => ...` on some paths and
# `designated => ...` on others, so both prefixes are stripped. Getting this
# wrong yields an EMPTY string, which falls to the refusing branch below and
# looks like a working gate while actually having read nothing -- a gate that
# refuses for the wrong reason passes its own test and fails the next one.
read_identity_requirement() {
  local binary="$1" requirement
  if ! requirement="$(codesign -d -r- "$STAGE/$binary" 2>&1 |
    sed -n -e 's/^# designated => //p' -e 's/^designated => //p')" || [ -z "$requirement" ]; then
    echo >&2
    echo "REFUSING TO STAGE: could not read the designated requirement for $binary." >&2
    codesign -d -r- "$STAGE/$binary" >&2
    return 1
  fi
  case "$requirement" in
    *"identifier \"$binary\""*"certificate"*) printf '%s\n' "$requirement" ;;
    *)
      echo >&2
      echo "REFUSING TO STAGE: the designated requirement for $binary is not identity-based." >&2
      echo "  got: $requirement" >&2
      echo "A cdhash-based requirement means TCC grants die on the next rebuild," >&2
      echo "which is the failure signing-topology v2 exists to end." >&2
      return 1
      ;;
  esac
}
if ! requirement="$(read_identity_requirement "$DEPLOYED_NAME")"; then
  rm -rf "$STAGE"
  exit 1
fi
for binary in "$HOST_NAME" ${HELPERS[@]+"${HELPERS[@]}"}; do
  read_identity_requirement "$binary" >/dev/null || {
    rm -rf "$STAGE"
    exit 1
  }
done

for binary in ${HELPERS[@]+"${HELPERS[@]}"}; do
  ./scripts/release/check-helper-image.sh "$STAGE/$binary" "${binary##*-}"
  dev_name="ckdev-${binary#ck-}"
  ln "$STAGE/$binary" "$STAGE/$dev_name"
  if [ -n "$PREBUILT" ]; then
    hello=("$PREBUILT/tools/ability_helper_hello")
  else
    hello=(env CARGO_BUILD_BUILD_DIR="$stage_tmp/tools-target"
      cargo run --locked --quiet --target-dir "$stage_tmp/tools-target"
      -p cerebellum --example ability_helper_hello --)
  fi
  "${hello[@]}" "$STAGE/$dev_name" "$HEAD_REV" || {
    rm -rf "$STAGE"
    exit 1
  }
  rm "$STAGE/$dev_name"
done

# The digest sidecar, in `shasum -c` form, hashed from the bytes AT REST in the
# staging directory after signing -- never from the build output, which the
# signature step has since rewritten. Placement refuses a bare binary: the
# sidecar is what lets the placer prove the bytes it copies are the bytes
# this gate examined, without trusting this script's own printout.
for binary in "${BINARIES[@]}"; do
  (cd "$STAGE" && shasum -a 256 "$binary" > "$binary.sha256" \
    && shasum -a 256 -c "$binary.sha256" >/dev/null) || {
    echo "REFUSING: could not write or verify the digest sidecar for $binary" >&2
    exit 1
  }
done

# The fleet staging card. The placement gate reads `ck-<module>.current` to
# learn which staged artifact the owner is handing over; without it the gate
# infers the card from mtime, which nearly placed a superseded binary once.
# It is written in the gate's key form, overwritten on every stage so a
# superseded card is superseded here too:
#   stage=<the card's path>
#   revision=<the commit the card was built from>
#   declared_at=<UTC time>
# The gate compares `revision=` with the card's own `--manifest` answer, and
# takes the bytes' identity from the `.sha256` sidecar beside the card, whose
# digest is re-read here from the copied bytes at rest. The gate refuses when
# two declarations for one binary disagree, so the old `cerebellum.current`
# spelling is removed.
FLEET_STAGING="$HOME/.local/share/cortexkit/staging"
SHORT_REV="${HEAD_REV:0:8}"
CARD="$DEPLOYED_NAME.$SHORT_REV"
mkdir -p "$FLEET_STAGING"
for binary in "$HOST_NAME" ${HELPERS[@]+"${HELPERS[@]}"} "$DEPLOYED_NAME"; do
  cp "$STAGE/$binary" "$FLEET_STAGING/$binary.$SHORT_REV"
done
cp "$STAGE/format-versions.json" "$FLEET_STAGING/$CARD.format-versions.json"

# Check the complete fleet inventory before altering either declaration.
for binary in "${BINARIES[@]}"; do
  fleet_binary="$binary.$SHORT_REV"
  (cd "$FLEET_STAGING" && shasum -a 256 "$fleet_binary" > "$fleet_binary.sha256" \
    && shasum -a 256 -c "$fleet_binary.sha256" >/dev/null \
    && [ "$(cut -d' ' -f1 "$fleet_binary.sha256")" = "$(cut -d' ' -f1 "$STAGE/$binary.sha256")" ]) || {
    echo "REFUSING: the fleet copy $fleet_binary does not match the staged bytes" >&2
    exit 1
  }
done
rm -f "$FLEET_STAGING/${DEPLOYED_NAME#ck-}.current"
printf 'stage=%s\nrevision=%s\ndeclared_at=%s\n' "$FLEET_STAGING/$CARD" "$HEAD_REV" \
  "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$FLEET_STAGING/$DEPLOYED_NAME.current"

echo
# The DECLARED path leads, because that is the only one a placement gate can
# read as a declaration. Naming the build directory first invited placing from
# a path with no manifest beside it, where the gate falls back to inferring
# currency from mtime -- a guess that has shipped a stale binary elsewhere in
# this fleet. The build directory is still printed, as provenance rather than
# as the thing to place.
echo "==> staged $FLEET_STAGING/$CARD"
echo "    declared in: $FLEET_STAGING/$DEPLOYED_NAME.current"
echo "    built at:    $STAGE/$DEPLOYED_NAME  (same bytes, provenance only)"
echo "    rev:         $HEAD_REV"
echo "    sha256:      $(cut -d' ' -f1 "$STAGE/$DEPLOYED_NAME.sha256")  (sidecar beside both copies)"
echo "    lc_uuid:     $(dwarfdump --uuid "$STAGE/$DEPLOYED_NAME" | awk '{print $2}')"
echo "    requirement: $requirement"
echo "    reads:       $(cat "$STAGE/format-versions.json")  ($CARD.format-versions.json beside the card)"
echo "    review copy: ${REVIEW_COPY_DRIVER:-no agent} may drive the desktop app's review copy"
echo "    extension:   $STAGE/extension  (contract revision ${EXTENSION_REVISION:-unknown})"
for binary in "$HOST_NAME" ${HELPERS[@]+"${HELPERS[@]}"}; do
  echo "==> staged $FLEET_STAGING/$binary.$SHORT_REV"
  echo "    rev:         $HEAD_REV"
  echo "    sha256:      $(cut -d' ' -f1 "$STAGE/$binary.sha256")  (sidecar beside both copies)"
done
echo
echo "Placement is a PLAIN COPY -- never re-sign at placement, because a"
echo "re-sign replaces the pin and invalidates the sha above. Run these checks"
echo "after copying, substituting the destination directory for each file:"
for binary in "${BINARIES[@]}"; do
  # The same options the gate above used, with the entitlement paths of this
  # checkout; run from a checkout of the staged commit.
  args_text="$(hardening_check_args "$MAIL_EVENTS_BOUND" "$binary")"
  quoted=
  while IFS= read -r arg; do
    [ -z "$arg" ] || quoted+="$(printf '%q' "$arg") "
  done <<< "$args_text"
  printf '    scripts/check-placed-hardening.sh %s"<placed directory>/%s"\n' "$quoted" "$binary"
done
echo "Refuse placement if any check fails: each file must still carry hardened"
echo "runtime, no get-task-allow and exactly its build's entitlements, or a"
echo "same-user debugger can read it, or the Mail commands are refused. Gatekeeper"
echo "assesses each file on its own first exec, so warm the PLACED copy on the"
echo "deploy path: a multi-second first exec inside a supervisor health window"
echo "reads as a failed start."
echo
echo "Then install the Alfonso extension staged with this build, so the copy Chrome"
echo "runs speaks the same contract, and ask the person to reload it in"
echo "chrome://extensions:"
echo "    scripts/install-extension.sh $STAGE/extension"
finished=1
