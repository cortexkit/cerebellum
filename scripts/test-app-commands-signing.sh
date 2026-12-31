#!/usr/bin/env bash
# Proofs that ck-cerebellum is signed with exactly the entitlements its build
# calls for and embeds no Info.plist, and that check-placed-hardening.sh
# refuses anything else:
#   - with an app-commands key bound (either Mail key or Photoshop's), the Apple Events
#     entitlement is required;
#   - with no command key bound, no entitlement is allowed;
#   - either way the module may not embed an Info.plist. Only the PIM and FDA
#     helpers may, through --allow-info-plist, which allows nothing else.
#
# The answers of scripts/release/signing-inputs.sh are checked on any host.
# The signature proofs need macOS codesign and a C compiler; they sign small
# fixtures ad hoc, which sets the same CodeDirectory flags, entitlements and
# Info.plist binding a real identity would, without a keychain. Elsewhere
# they are skipped, and the summary says so.
#
# The scratch directory is under /tmp, never under $TMPDIR: codesign on a file
# under the per-user $TMPDIR hangs on macOS 27 (see
# check-placed-hardening.test.sh).
set -euo pipefail

SCRIPT_DIR="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null && pwd -P)"
REPO="$(cd -P -- "$SCRIPT_DIR/.." >/dev/null && pwd -P)"
CHECK="$REPO/scripts/check-placed-hardening.sh"
STAGE="$REPO/scripts/stage.sh"
INPUTS="$REPO/scripts/release/signing-inputs.sh"
MODULE_ENTITLEMENTS="$REPO/crates/cerebellum/resources/app-commands.entitlements.plist"
PIM_ENTITLEMENTS="$REPO/crates/cerebellum-ability-pim/entitlements.plist"

# Physical path, so the answers compare equal on hosts where /tmp is a link.
TMP_DIR="$(mktemp -d /tmp/ck-app-commands-signing-test.XXXXXX)"
TMP_DIR="$(cd -P -- "$TMP_DIR" >/dev/null && pwd -P)"
source "$SCRIPT_DIR/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$TMP_DIR"' EXIT

failures=0
checks=0

# expect <case> <exit status> <text the output must contain> <command...>
expect() {
  local name="$1" want="$2" needle="$3" got output
  shift 3
  checks=$((checks + 1))
  set +e
  output="$("$@" 2>&1)"
  got=$?
  set -e
  if [ "$got" -ne "$want" ]; then
    echo "FAIL $name: exit $got, wanted $want" >&2
    printf '%s\n' "$output" | sed 's/^/    /' >&2
    failures=$((failures + 1))
    return
  fi
  case "$output" in
    *"$needle"*) echo "ok   $name" ;;
    *)
      echo "FAIL $name: output does not name '$needle'" >&2
      printf '%s\n' "$output" | sed 's/^/    /' >&2
      failures=$((failures + 1))
      ;;
  esac
}

# expect_lines <case> <expected output> <command...>: the exact answer, line
# for line, so a missing or extra option is caught.
expect_lines() {
  local name="$1" want="$2" output
  shift 2
  checks=$((checks + 1))
  if output="$("$@" 2>&1)" && [ "$output" = "$want" ]; then
    echo "ok   $name"
  else
    echo "FAIL $name: got:" >&2
    printf '%s\n' "$output" | sed 's/^/    /' >&2
    echo "  wanted:" >&2
    printf '%s\n' "$want" | sed 's/^/    /' >&2
    failures=$((failures + 1))
  fi
}

# --- What the signer and the check are told, on any host. ---

expect_lines "key bound: the module is signed with the Apple Events entitlement" \
  "$MODULE_ENTITLEMENTS" "$INPUTS" entitlements yes ck-cerebellum
expect_lines "key unbound: the module is signed with no entitlements" \
  "" "$INPUTS" entitlements no ck-cerebellum
expect_lines "key bound: the entitlement is required, and no Info.plist is allowed" \
  "--entitlements
$MODULE_ENTITLEMENTS" "$INPUTS" check-args yes ck-cerebellum
expect_lines "key unbound: no entitlements and no Info.plist are allowed" \
  "" "$INPUTS" check-args no ck-cerebellum
for bound in yes no; do
  expect_lines "PIM keeps its own entitlements and Info.plist (key bound: $bound)" \
    "--entitlements
$PIM_ENTITLEMENTS
--allow-info-plist" "$INPUTS" check-args "$bound" ck-cerebellum-pim
  expect_lines "FDA keeps its own Info.plist and no entitlements (key bound: $bound)" \
    "--allow-info-plist" "$INPUTS" check-args "$bound" ck-cerebellum-fda
  expect_lines "the native host carries nothing (key bound: $bound)" \
    "" "$INPUTS" check-args "$bound" ck-cerebellum-native-host
done
expect "an unknown query is a usage error" 2 "usage:" "$INPUTS" sign yes ck-cerebellum
expect "a bound state other than yes or no is a usage error" 2 "usage:" \
  "$INPUTS" entitlements maybe ck-cerebellum

# The reviewed entitlements file grants exactly one entitlement.
expect "the module's entitlements plist grants Apple Events and nothing else" 0 "" \
  python3 -c 'import plistlib, sys
e = plistlib.load(open(sys.argv[1], "rb"))
ok = e == {"com.apple.security.automation.apple-events": True}
sys.exit(0 if ok and type(e["com.apple.security.automation.apple-events"]) is bool else 1)' \
  "$MODULE_ENTITLEMENTS"
expect "stage.sh signs the module with the identifier ck-cerebellum" 0 "" \
  grep -q '^DEPLOYED_NAME="ck-cerebellum"$' "$STAGE"

# release-build.sh answers the question the signers ask from the keys it binds.
source "$SCRIPT_DIR/release/clean-env.sh"
mail_key=CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
photoshop_key=CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION
source_key=CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION
notes_key=CEREBELLUM_NOTES_REVIEW_REVISION
bound_line="$(grep -cE "^export ($mail_key|$photoshop_key|$source_key|$notes_key)=" "$REPO/scripts/release-build.sh" || true)"
want=no
[ "$bound_line" = 0 ] || want=yes
expect_lines "release-build.sh --app-commands-bound follows the keys it binds" "$want"$'\n'"$RELEASE_SUCCESS_MARKER" \
  env -i PATH="$PATH" HOME="$HOME" bash --noprofile --norc "$REPO/scripts/release-build.sh" --app-commands-bound

# No key, each key alone, and all together.
mkdir -p "$TMP_DIR/keys/scripts/release"
cp "$REPO/scripts/release/clean-env.sh" "$TMP_DIR/keys/scripts/release/"
for keys in "" "$mail_key" "$photoshop_key" "$source_key" "$notes_key" \
  "$mail_key $photoshop_key $source_key $notes_key"; do
  awk -v keys="$keys" -v mail="$mail_key" -v photoshop="$photoshop_key" \
    -v source="$source_key" -v notes="$notes_key" '
    BEGIN {
      n = split(keys, keys_to_bind, " ")
      for (i = 1; i <= n; i++) bound[keys_to_bind[i]] = 1
    }
    index($0, "export " mail "=") == 1 ||
    index($0, "export " photoshop "=") == 1 ||
    index($0, "export " source "=") == 1 ||
    index($0, "export " notes "=") == 1 { next }
    { print }
    $0 == "# The app commands binding line goes directly below this line." && bound[mail] {
      print "export " mail "=macos-app-commands-review/v1@0123abcd"
    }
    $0 == "# The Photoshop export binding line goes directly below this line." && bound[photoshop] {
      print "export " photoshop "=macos-photoshop-export-review/v1@0123abcd"
    }
    $0 == "# The Mail source binding line goes directly below this line." && bound[source] {
      print "export " source "=mail-source-review/v1@0123abcd"
    }
    $0 == "# The Notes binding line goes directly below this line." && bound[notes] {
      print "export " notes "=notes-review/v1@0123abcd"
    }
  ' "$REPO/scripts/release-build.sh" > "$TMP_DIR/keys/scripts/release-build.sh"
  want=no
  [ -z "$keys" ] || want=yes
  expect_lines "release-build.sh --app-commands-bound with ${keys:-no key}" \
    "$want"$'\n'"$RELEASE_SUCCESS_MARKER" \
    env -i PATH="$PATH" HOME="$HOME" bash --noprofile --norc \
    "$TMP_DIR/keys/scripts/release-build.sh" --app-commands-bound
done

# --- The signature proofs, on macOS. ---

if [ "$(uname -s)" != Darwin ] || ! command -v codesign >/dev/null 2>&1 || ! command -v cc >/dev/null 2>&1; then
  echo "skip signature proofs: they need macOS codesign and cc"
else
  # A tiny program, with <plist> embedded as its Info.plist when given.
  fixture() {
    local path="$1" plist="${2:-}" link=()
    [ -z "$plist" ] || link=("-Wl,-sectcreate,__TEXT,__info_plist,$plist")
    printf 'int main(void) { return 0; }\n' |
      cc -x c -o "$path" - ${link[@]+"${link[@]}"}
  }
  # A copy of <fixture> at <path>, ad hoc signed hardened under <identifier>
  # with the remaining codesign options.
  signed() {
    local source="$1" path="$2" identifier="$3"
    shift 3
    cp "$source" "$path"
    codesign --force --sign - --identifier "$identifier" --options runtime "$@" "$path" 2>/dev/null
  }
  # check-placed-hardening.sh with the options signing-inputs.sh gives for
  # <binary name>. An unanswered question is a failure here, never a check run
  # without options.
  check_as() {
    local bound="$1" name="$2" binary="$3" args=() arg answer
    answer="$("$INPUTS" check-args "$bound" "$name")" || return 3
    while IFS= read -r arg; do
      [ -z "$arg" ] || args+=("$arg")
    done <<< "$answer"
    "$CHECK" ${args[@]+"${args[@]}"} "$binary"
  }

  # The kind of Info.plist someone might add to the module: a usage text and
  # the module's identifier.
  module_info="$TMP_DIR/module-Info.plist"
  python3 - "$module_info" <<'PY'
import plistlib, sys
plistlib.dump({
    "CFBundleIdentifier": "ck-cerebellum",
    "NSAppleEventsUsageDescription": "Lets the module control Mail.",
}, open(sys.argv[1], "wb"))
PY
  fixture "$TMP_DIR/plain"
  fixture "$TMP_DIR/with-info" "$module_info"
  fixture "$TMP_DIR/pim-source" "$REPO/crates/cerebellum-ability-pim/Info.plist"
  fixture "$TMP_DIR/fda-source" "$REPO/crates/cerebellum-ability-fda/Info.plist"

  signed "$TMP_DIR/plain" "$TMP_DIR/bound-plain" ck-cerebellum --entitlements "$MODULE_ENTITLEMENTS"
  signed "$TMP_DIR/plain" "$TMP_DIR/unbound-plain" ck-cerebellum
  signed "$TMP_DIR/with-info" "$TMP_DIR/bound-info" ck-cerebellum --entitlements "$MODULE_ENTITLEMENTS"
  signed "$TMP_DIR/with-info" "$TMP_DIR/unentitled-info" ck-cerebellum
  signed "$TMP_DIR/pim-source" "$TMP_DIR/pim" ck-cerebellum-pim --entitlements "$PIM_ENTITLEMENTS"
  signed "$TMP_DIR/fda-source" "$TMP_DIR/fda" ck-cerebellum-fda

  # Key bound: the entitlement, and no Info.plist.
  expect "key bound: the entitlement without an Info.plist passes" 0 \
    "no Info.plist" check_as yes ck-cerebellum "$TMP_DIR/bound-plain"
  expect "key bound: a module signed without the entitlement is refused" 1 \
    "carries no entitlements; expected exactly the entitlements in" \
    check_as yes ck-cerebellum "$TMP_DIR/unbound-plain"
  expect "key bound: an embedded Info.plist is refused" 1 \
    "has an embedded Info.plist; expected none" check_as yes ck-cerebellum "$TMP_DIR/bound-info"

  # Key unbound: nothing is allowed.
  expect "key unbound: no entitlement and no Info.plist pass" 0 \
    "no entitlements, no Info.plist" check_as no ck-cerebellum "$TMP_DIR/unbound-plain"
  expect "key unbound: the Apple Events entitlement is refused" 1 \
    "carries com.apple.security.automation.apple-events; expected an empty entitlement dictionary" \
    check_as no ck-cerebellum "$TMP_DIR/bound-plain"
  expect "key unbound: an embedded Info.plist is refused" 1 \
    "has an embedded Info.plist; expected none" check_as no ck-cerebellum "$TMP_DIR/unentitled-info"

  # The check refuses an Info.plist unless it is told otherwise, and only the
  # helpers are told otherwise.
  for bound in yes no; do
    expect "the PIM helper with its Info.plist passes (key bound: $bound)" 0 \
      "Info.plist allowed and not examined" check_as "$bound" ck-cerebellum-pim "$TMP_DIR/pim"
    expect "the FDA helper with its Info.plist passes (key bound: $bound)" 0 \
      "Info.plist allowed and not examined" check_as "$bound" ck-cerebellum-fda "$TMP_DIR/fda"
  done
  expect "the native host may not embed an Info.plist" 1 \
    "has an embedded Info.plist; expected none" \
    check_as no ck-cerebellum-native-host "$TMP_DIR/unentitled-info"
  expect "a helper's Info.plist without --allow-info-plist is refused" 1 \
    "has an embedded Info.plist; expected none" \
    "$CHECK" --entitlements "$PIM_ENTITLEMENTS" "$TMP_DIR/pim"
  expect "no option at all refuses an embedded Info.plist" 1 \
    "has an embedded Info.plist; expected none" "$CHECK" "$TMP_DIR/fda"
  expect "--allow-info-plist allows no entitlements" 1 \
    "expected an empty entitlement dictionary" "$CHECK" --allow-info-plist "$TMP_DIR/pim"
  expect "--allow-info-plist given twice is a usage error" 2 "usage:" \
    "$CHECK" --allow-info-plist --allow-info-plist "$TMP_DIR/fda"

  # stage.sh passes the same options to the same check.
  expect "stage.sh refuses a key-bound module signed without the entitlement" 1 \
    "REFUSING TO STAGE: the signed binary is not hardened." \
    "$STAGE" --check-hardening-only "$TMP_DIR/unbound-plain" --entitlements "$MODULE_ENTITLEMENTS"
  expect "stage.sh refuses a module with an embedded Info.plist" 1 \
    "has an embedded Info.plist; expected none" \
    "$STAGE" --check-hardening-only "$TMP_DIR/bound-info" --entitlements "$MODULE_ENTITLEMENTS"
  expect "stage.sh accepts a key-bound module signed with the entitlement" 0 \
    "hardening gate passed: $TMP_DIR/bound-plain" \
    "$STAGE" --check-hardening-only "$TMP_DIR/bound-plain" --entitlements "$MODULE_ENTITLEMENTS"
fi

# A run that checked nothing prints nothing alarming, so the count is part of
# the verdict.
if [ "$failures" -ne 0 ]; then
  echo "app-commands signing: $failures of $checks cases failed" >&2
  exit 1
fi
echo "app-commands signing: all $checks cases passed"
finished=1
