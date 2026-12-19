#!/usr/bin/env bash
# Shared steps of the attended Apple Events desk builds
# (scripts/desk-build-mail.sh and scripts/desk-build-ae-probe.sh). Source it;
# it defines functions and constants and runs nothing.
#
# A desk program that sends Apple Events must be signed the way the release
# module would be: hardened runtime, exactly the Apple Events entitlement the
# module carries in a build with the Mail commands, and an embedded Info.plist
# with the module's usage text. Otherwise macOS refuses the event without a
# prompt, and the desk run measures the signing rather than the permission.

# The identity stage.sh signs with on this Mac. CK_DESK_SIGN_IDENTITY replaces
# it only to exercise these scripts on a Mac without that certificate (for
# example "-" for an ad hoc signature); such copies are useless at the desk,
# because macOS pins a permission to a stable identity.
DESK_IDENTITY="${CK_DESK_SIGN_IDENTITY:-Apple Development: ISMET UFUK ALTINOK (7UX762GU88)}"

# Refuse to build anywhere but on a Mac with a clean tree: the copies must be
# the bytes of a commit, and a desk program only means something on macOS.
desk_refuse_unless_ready() {
  local repo="$1" status
  if [ "$(uname -s)" != Darwin ]; then
    echo "REFUSING DESK BUILD: macOS is required." >&2
    return 1
  fi
  status="$(git -C "$repo" --no-optional-locks status --porcelain --untracked-files=all --ignore-submodules=none)" || return 1
  if [ -n "$status" ]; then
    echo "REFUSING DESK BUILD: the tree has uncommitted changes." >&2
    return 1
  fi
}

# Create <directory> as a new owner-only directory, refusing when it exists
# or when its parent is a symlink, so a run never mixes copies of two builds.
desk_new_dir() {
  local directory="$1" parent
  parent="$(dirname -- "$directory")"
  if [ -L "$parent" ] || [ -e "$directory" ] || [ -L "$directory" ]; then
    printf 'REFUSING DESK BUILD: %s must be new and %s must not be a symlink.\n' "$directory" "$parent" >&2
    return 1
  fi
  mkdir -p -- "$parent"
  mkdir -m 700 -- "$directory"
}

# Write <output>: the module's Info.plist with CFBundleName set to <name> and
# CFBundleIdentifier set to <identifier>, or left out when it is empty. The
# usage text and every other key stay as the module ships them.
desk_info_plist() {
  local repo="$1" output="$2" name="$3" identifier="${4:-}"
  python3 - "$repo/crates/cerebellum/resources/ck-cerebellum-Info.plist" "$output" "$name" "$identifier" <<'PY'
import plistlib, sys

source, output, name, identifier = sys.argv[1:5]
with open(source, "rb") as module:
    info = plistlib.load(module)
info["CFBundleName"] = name
if identifier:
    info["CFBundleIdentifier"] = identifier
else:
    info.pop("CFBundleIdentifier", None)
with open(output, "wb") as desk:
    plistlib.dump(info, desk)
PY
}

# Build one cerebellum example with the app-commands key, copy the result to
# <output>, and embed <plist> as its Info.plist when one is given. Only the
# example's own link step gets the extra arguments (cargo rustc passes them
# to the final target alone), so no other program changes.
desk_build_example() {
  local repo="$1" target_dir="$2" example="$3" output="$4" plist="${5:-}" head
  local link_args=()
  head="$(git -C "$repo" rev-parse --verify HEAD)" || return 1
  if [ -n "$plist" ]; then
    local arg
    for arg in -sectcreate __TEXT __info_plist "$plist"; do
      link_args+=(-C link-arg=-Xlinker -C "link-arg=$arg")
    done
  fi
  (
    cd -- "$repo" &&
      CEREBELLUM_APP_COMMANDS_REVIEW_REVISION="desk-check-only/$head" \
        cargo rustc --locked --profile dev --target-dir "$target_dir" -p cerebellum \
        --features desk-probe --example "$example" -- ${link_args[@]+"${link_args[@]}"}
  ) || return 1
  cp -- "$target_dir/debug/examples/$example" "$output"
}

# Sign <binary> hardened, with the module's Apple Events entitlement and the
# given identifier, then check the signed bytes with the release check and
# the given Info.plist rule (--info-plist <plist> or --no-info-plist).
desk_sign_and_check() {
  local repo="$1" binary="$2" identifier="$3"
  shift 3
  local entitlements="$repo/crates/cerebellum/resources/ck-cerebellum-app-commands.entitlements.plist"
  codesign --force --sign "$DESK_IDENTITY" --options runtime --identifier "$identifier" \
    --entitlements "$entitlements" "$binary" || return 1
  "$repo/scripts/check-placed-hardening.sh" --entitlements "$entitlements" "$@" "$binary"
}

# The codesign -dv lines that say which identity and Info.plist macOS sees.
desk_signature_lines() {
  local binary="$1" info
  info="$(codesign -dv "$binary" 2>&1)" || {
    printf '%s\n' "$info" >&2
    return 1
  }
  printf '%s\n' "$info" | sed -n -e 's/^\(Identifier=.*\)$/    \1/p' -e 's/^\(Info\.plist.*\)$/    \1/p'
}

# The launcher that starts a desk program as responsible for itself, so a
# permission prompt names the program rather than the terminal or agent that
# started it. scripts/desk-build-*.sh print it in their launch commands.
DESK_DISCLAIM_LAUNCH="$HOME/ck-desk/picture-text/disclaim_launch"

desk_note_launcher() {
  if [ ! -x "$DESK_DISCLAIM_LAUNCH" ]; then
    printf '\nThe launcher %s is missing. Build it with\n' "$DESK_DISCLAIM_LAUNCH"
    printf '  cargo build -p cerebellum-macos --features desk-probe --example disclaim_launch\n'
    printf 'and copy target/debug/examples/disclaim_launch there.\n'
  fi
}
