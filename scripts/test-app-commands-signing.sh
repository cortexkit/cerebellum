#!/usr/bin/env bash
# Proofs that ck-cerebellum is signed with exactly the entitlements and
# Info.plist its build calls for, and that check-placed-hardening.sh refuses
# anything else:
#   - with the app-commands key bound, the Apple Events entitlement is
#     required, and so is the bound Info.plist while build.rs embeds it;
#   - with the key unbound, no entitlement and no Info.plist are allowed.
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
RESOURCES="$REPO/crates/cerebellum/resources"
MODULE_ENTITLEMENTS="$RESOURCES/app-commands.entitlements.plist"
MODULE_INFO_PLIST="$RESOURCES/module.Info.plist"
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

# A copy of the files signing-inputs.sh reads, with build.rs's Info.plist
# switch set to <true|false>, so both positions are proven whichever one the
# tree is in.
tree_with_switch() {
  local tree="$TMP_DIR/tree-$1"
  mkdir -p "$tree/scripts/release" "$tree/crates/cerebellum/resources" "$tree/crates/cerebellum-ability-pim"
  cp "$REPO/scripts/release/signing-inputs.sh" "$tree/scripts/release/"
  cp "$MODULE_ENTITLEMENTS" "$MODULE_INFO_PLIST" "$tree/crates/cerebellum/resources/"
  cp "$PIM_ENTITLEMENTS" "$tree/crates/cerebellum-ability-pim/"
  sed -E "s/^const EMBED_MODULE_INFO_PLIST: bool = (true|false);$/const EMBED_MODULE_INFO_PLIST: bool = $1;/" \
    "$REPO/crates/cerebellum/build.rs" > "$tree/crates/cerebellum/build.rs"
  printf '%s\n' "$tree"
}

# --- What the signer and the check are told, on any host. ---

on="$(tree_with_switch true)"
off="$(tree_with_switch false)"
inputs_on="$on/scripts/release/signing-inputs.sh"
inputs_off="$off/scripts/release/signing-inputs.sh"
on_entitlements="$on/crates/cerebellum/resources/app-commands.entitlements.plist"
off_entitlements="$off/crates/cerebellum/resources/app-commands.entitlements.plist"
on_info="$on/crates/cerebellum/resources/module.Info.plist"

expect_lines "key bound: the module is signed with the Apple Events entitlement" \
  "$off_entitlements" "$inputs_off" entitlements yes ck-cerebellum
expect_lines "key unbound: the module is signed with no entitlements" \
  "" "$inputs_off" entitlements no ck-cerebellum
expect_lines "key bound, Info.plist switched on: entitlement and bound Info.plist required" \
  "--entitlements
$on_entitlements
--info-plist
$on_info" "$inputs_on" check-args yes ck-cerebellum
expect_lines "key bound, Info.plist switched off: entitlement required, no Info.plist allowed" \
  "--entitlements
$off_entitlements
--no-info-plist" "$inputs_off" check-args yes ck-cerebellum
for tree in "$on" "$off"; do
  expect_lines "key unbound (switch ${tree##*-}): no entitlements and no Info.plist allowed" \
    "--no-info-plist" "$tree/scripts/release/signing-inputs.sh" check-args no ck-cerebellum
done
for bound in yes no; do
  expect_lines "PIM keeps its own entitlements (key bound: $bound)" \
    "--entitlements
$off/crates/cerebellum-ability-pim/entitlements.plist" "$inputs_off" check-args "$bound" ck-cerebellum-pim
  for binary in ck-cerebellum-native-host ck-cerebellum-fda; do
    expect_lines "$binary carries nothing (key bound: $bound)" \
      "" "$inputs_off" check-args "$bound" "$binary"
  done
done
expect "an unknown query is a usage error" 2 "usage:" "$inputs_off" sign yes ck-cerebellum
expect "a bound state other than yes or no is a usage error" 2 "usage:" \
  "$inputs_off" entitlements maybe ck-cerebellum
sed -i.bak '/^const EMBED_MODULE_INFO_PLIST/d' "$off/crates/cerebellum/build.rs"
expect "a missing Info.plist switch is refused, not guessed" 2 \
  "must state exactly one" "$inputs_off" check-args yes ck-cerebellum
mv "$off/crates/cerebellum/build.rs.bak" "$off/crates/cerebellum/build.rs"
cp "$off/crates/cerebellum/build.rs" "$TMP_DIR/build.rs.off"
printf 'const EMBED_MODULE_INFO_PLIST: bool = true;\n' >> "$off/crates/cerebellum/build.rs"
expect "two Info.plist switches are refused, not guessed" 2 \
  "must state exactly one" "$inputs_off" check-args yes ck-cerebellum
mv "$TMP_DIR/build.rs.off" "$off/crates/cerebellum/build.rs"
expect "this tree's build.rs states its Info.plist switch once" 0 "--entitlements" \
  "$REPO/scripts/release/signing-inputs.sh" check-args yes ck-cerebellum

# The reviewed files themselves: exactly one entitlement, and an Info.plist
# whose identifier is the module's signing identifier, so a bound plist
# cannot give the module a second name.
expect "the module's entitlements plist grants Apple Events and nothing else" 0 "" \
  python3 -c 'import plistlib, sys
e = plistlib.load(open(sys.argv[1], "rb"))
ok = e == {"com.apple.security.automation.apple-events": True}
sys.exit(0 if ok and type(e["com.apple.security.automation.apple-events"]) is bool else 1)' \
  "$MODULE_ENTITLEMENTS"
expect "the module's Info.plist names the signing identifier and has a usage text" 0 "" \
  python3 -c 'import plistlib, sys
i = plistlib.load(open(sys.argv[1], "rb"))
sys.exit(0 if i.get("CFBundleIdentifier") == "ck-cerebellum"
         and i.get("NSAppleEventsUsageDescription") else 1)' "$MODULE_INFO_PLIST"
expect "stage.sh signs the module with the identifier ck-cerebellum" 0 "" \
  grep -q '^DEPLOYED_NAME="ck-cerebellum"$' "$STAGE"

# release-build.sh answers the question the signers ask from the key it binds.
bound_line="$(grep -c '^export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=' "$REPO/scripts/release-build.sh" || true)"
want=no
[ "$bound_line" = 0 ] || want=yes
expect_lines "release-build.sh --app-commands-bound follows the key it binds" "$want" \
  env -i PATH="$PATH" HOME="$HOME" bash --noprofile --norc "$REPO/scripts/release-build.sh" --app-commands-bound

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
  # A copy of <fixture> at <path>, ad hoc signed hardened with the remaining
  # codesign options.
  signed() {
    local source="$1" path="$2"
    shift 2
    cp "$source" "$path"
    codesign --force --sign - --identifier ck-cerebellum --options runtime "$@" "$path" 2>/dev/null
  }
  # check-placed-hardening.sh with the options signing-inputs.sh gives. An
  # unanswered question is a failure here, never a check run without options.
  check_as() {
    local inputs="$1" bound="$2" binary="$3" args=() arg answer
    answer="$("$inputs" check-args "$bound" ck-cerebellum)" || return 3
    while IFS= read -r arg; do
      [ -z "$arg" ] || args+=("$arg")
    done <<< "$answer"
    "$CHECK" ${args[@]+"${args[@]}"} "$binary"
  }

  other_info="$TMP_DIR/other-Info.plist"
  python3 - "$MODULE_INFO_PLIST" "$other_info" <<'PY'
import plistlib, sys
info = plistlib.load(open(sys.argv[1], "rb"))
info["NSAppleEventsUsageDescription"] = "Different words."
plistlib.dump(info, open(sys.argv[2], "wb"))
PY
  fixture "$TMP_DIR/plain"
  fixture "$TMP_DIR/with-info" "$MODULE_INFO_PLIST"
  fixture "$TMP_DIR/other-info" "$other_info"

  signed "$TMP_DIR/plain" "$TMP_DIR/bound-plain" --entitlements "$MODULE_ENTITLEMENTS"
  signed "$TMP_DIR/plain" "$TMP_DIR/unbound-plain"
  signed "$TMP_DIR/with-info" "$TMP_DIR/bound-info" --entitlements "$MODULE_ENTITLEMENTS"
  signed "$TMP_DIR/with-info" "$TMP_DIR/unentitled-info"
  signed "$TMP_DIR/other-info" "$TMP_DIR/bound-other-info" --entitlements "$MODULE_ENTITLEMENTS"

  # Key bound, Info.plist switched on: both are required.
  expect "key bound: entitlement and the bound Info.plist pass" 0 \
    "bound Info.plist exactly as in" check_as "$inputs_on" yes "$TMP_DIR/bound-info"
  expect "key bound: a module signed without the entitlement is refused" 1 \
    "expected exactly the entitlements in" check_as "$inputs_on" yes "$TMP_DIR/unentitled-info"
  expect "key bound: a module without the Info.plist is refused" 1 \
    "has no embedded Info.plist; expected exactly the bound Info.plist" \
    check_as "$inputs_on" yes "$TMP_DIR/bound-plain"
  expect "key bound: another usage text is refused" 1 \
    "expected exactly the bound Info.plist" check_as "$inputs_on" yes "$TMP_DIR/bound-other-info"

  # Key bound, Info.plist switched off: the entitlement alone.
  expect "key bound, switch off: the entitlement without an Info.plist passes" 0 \
    "no Info.plist" check_as "$inputs_off" yes "$TMP_DIR/bound-plain"
  expect "key bound, switch off: a module signed without the entitlement is refused" 1 \
    "carries no entitlements; expected exactly the entitlements in" \
    check_as "$inputs_off" yes "$TMP_DIR/unbound-plain"
  expect "key bound, switch off: an embedded Info.plist is refused" 1 \
    "has an embedded Info.plist; expected none" check_as "$inputs_off" yes "$TMP_DIR/bound-info"

  # Key unbound: nothing is allowed.
  for tree in "$inputs_on" "$inputs_off"; do
    expect "key unbound: no entitlement and no Info.plist pass" 0 \
      "no entitlements, no Info.plist" check_as "$tree" no "$TMP_DIR/unbound-plain"
    expect "key unbound: the Apple Events entitlement is refused" 1 \
      "carries com.apple.security.automation.apple-events; expected an empty entitlement dictionary" \
      check_as "$tree" no "$TMP_DIR/bound-plain"
    expect "key unbound: an embedded Info.plist is refused" 1 \
      "has an embedded Info.plist; expected none" check_as "$tree" no "$TMP_DIR/unentitled-info"
  done

  # Without an Info.plist option the check keeps its earlier behaviour, which
  # the reader helpers rely on: their own Info.plist is not examined here.
  expect "no Info.plist option leaves an embedded Info.plist unexamined" 0 \
    "runtime flag set, no entitlements)" "$CHECK" "$TMP_DIR/unentitled-info"
  expect "--info-plist and --no-info-plist together are a usage error" 2 "usage:" \
    "$CHECK" --info-plist "$MODULE_INFO_PLIST" --no-info-plist "$TMP_DIR/bound-info"

  # stage.sh passes the same options to the same check.
  expect "stage.sh refuses a key-bound module signed without the entitlement" 1 \
    "REFUSING TO STAGE: the signed binary is not hardened." \
    "$STAGE" --check-hardening-only "$TMP_DIR/unbound-plain" --entitlements "$MODULE_ENTITLEMENTS" --no-info-plist
  expect "stage.sh accepts a key-bound module signed with the entitlement" 0 \
    "hardening gate passed: $TMP_DIR/bound-plain" \
    "$STAGE" --check-hardening-only "$TMP_DIR/bound-plain" --entitlements "$MODULE_ENTITLEMENTS" --no-info-plist
fi

# A run that checked nothing prints nothing alarming, so the count is part of
# the verdict.
if [ "$failures" -ne 0 ]; then
  echo "app-commands signing: $failures of $checks cases failed" >&2
  exit 1
fi
echo "app-commands signing: all $checks cases passed"
finished=1
