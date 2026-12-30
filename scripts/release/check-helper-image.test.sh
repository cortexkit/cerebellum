#!/usr/bin/env bash
# These fixtures are inspected, never executed. Xcode's command-line tools
# provide Mach-O linking, load-command inspection and ad-hoc signing.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"
checker="$here/check-helper-image.sh"
scratch=$(mktemp -d /tmp/ckdev-helper-image.XXXXXX)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT

printf 'fn main() {}\n' > "$scratch/fixture.rs"
pim_info="$root/crates/cerebellum-ability-pim/Info.plist"
fda_info="$root/crates/cerebellum-ability-fda/Info.plist"
pim_entitlements="$root/crates/cerebellum-ability-pim/entitlements.plist"

build() {
  local role=$1 info=$2 name=$3
  shift 3
  local frameworks=(CoreFoundation Security)
  local flags=()
  case "$role" in
    pim)
      frameworks+=(Foundation EventKit Contacts)
      flags+=(-C 'link-arg=-Wl,-needed-lobjc')
      ;;
    fda) flags+=(-C 'link-arg=-Wl,-needed-liconv' -C 'link-arg=-Wl,-needed-lsqlite3') ;;
    *) return 2 ;;
  esac
  local framework
  for framework in "${frameworks[@]}"; do
    flags+=(-C "link-arg=-Wl,-needed_framework,$framework")
  done
  rustc -C opt-level=3 -C "link-arg=-Wl,-sectcreate,__TEXT,__info_plist,$info" \
    "${flags[@]}" "$@" "$scratch/fixture.rs" -o "$scratch/$name"
}

sign() {
  local name=$1
  shift
  codesign --force --sign - "$@" "$scratch/$name" > /dev/null 2>&1
}

refuses() {
  local name=$1 expected=$2 output
  shift 2
  if output=$("$checker" "$@" 2>&1) || [[ "$output" != *"$expected"* ]]; then
    printf 'Expected %s to be refused (%s), got:\n%s\n' "$name" "$expected" "$output" >&2
    exit 1
  fi
  printf 'ok: refused %s\n' "$name"
}

build pim "$pim_info" pim
build fda "$fda_info" fda
sign pim --entitlements "$pim_entitlements"
sign fda
"$checker" "$scratch/pim" pim
"$checker" "$scratch/fda" fda

# In an app, the sentences that people see come from the app's Info.plist.
in_app() {
  local role=$1 info=$2
  contents="$scratch/$role app/Some Name.app/Contents"
  rm -rf -- "$scratch/$role app"
  mkdir -p "$contents/MacOS"
  cp "$info" "$contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier io.cortexkit.cerebellum-$role" "$contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Add :CFBundleExecutable string ck-cerebellum-$role" "$contents/Info.plist"
  cp "$scratch/$role" "$contents/MacOS/ck-cerebellum-$role"
}
sign_app() {
  codesign --force --sign - "$@" "${contents%/Contents}" > /dev/null 2>&1
}
in_app pim "$pim_info"
sign_app --entitlements "$pim_entitlements"
"$checker" "$contents/MacOS/ck-cerebellum-pim" pim
/usr/libexec/PlistBuddy -c 'Set :NSContactsUsageDescription Other words.' "$contents/Info.plist"
sign_app --entitlements "$pim_entitlements"
refuses 'PIM app with another sentence' 'the sentences for permission windows are' "$contents/MacOS/ck-cerebellum-pim" pim
in_app fda "$fda_info"
sign_app
"$checker" "$contents/MacOS/ck-cerebellum-fda" fda
/usr/libexec/PlistBuddy -c 'Add :NSContactsUsageDescription string Other words.' "$contents/Info.plist"
sign_app
refuses 'FDA app with a sentence' 'the sentences for permission windows are' "$contents/MacOS/ck-cerebellum-fda" fda

# libc requests libiconv for both helpers. Only the Mail and Messages helper
# lists it as a dependency. Check the actual install name in the diff.
build pim "$pim_info" pim-iconv -C 'link-arg=-Wl,-needed-liconv'
refuses 'PIM with unused libiconv' '+/usr/lib/libiconv.2.dylib' --unsigned "$scratch/pim-iconv" pim

# Only browser setup needs to query the user at the console.
for role in pim fda; do
  build "$role" "$root/crates/cerebellum-ability-$role/Info.plist" "$role-console" \
    -C 'link-arg=-Wl,-needed_framework,SystemConfiguration'
  refuses "$role with the console framework" \
    '+/System/Library/Frameworks/SystemConfiguration.framework/Versions/A/SystemConfiguration' \
    --unsigned "$scratch/$role-console" "$role"
done

# Reject earlier wording for each permission, including the version that
# mentioned contact groups but omitted accounts.
for key in NSCalendarsFullAccessUsageDescription NSRemindersFullAccessUsageDescription NSContactsUsageDescription; do
  cp "$pim_info" "$scratch/wrong-usage.plist"
  case "$key" in
    NSCalendarsFullAccessUsageDescription)
      wording='Browser and Computer Use reads the calendars you choose for your Alfonsos.' ;;
    NSRemindersFullAccessUsageDescription)
      wording='Browser and Computer Use reads the reminder lists you choose for your Alfonsos.' ;;
    NSContactsUsageDescription)
      wording='Browser and Computer Use reads the contact groups you choose for your Alfonsos.' ;;
  esac
  /usr/libexec/PlistBuddy -c "Set :$key $wording" "$scratch/wrong-usage.plist"
  build pim "$scratch/wrong-usage.plist" wrong-usage
  refuses "PIM wrong $key wording" "$key must match approved wording" \
    --unsigned "$scratch/wrong-usage" pim
done

# The compiler may have produced an ad-hoc signature even before codesign ran.
cp "$scratch/fda" "$scratch/unsigned"
codesign --remove-signature "$scratch/unsigned"
refuses 'unsigned image on signed path' 'codesign --verify failed' "$scratch/unsigned" fda
out=$("$checker" --unsigned "$scratch/unsigned" fda)
[[ "$out" == *'signature and entitlements NOT checked'* ]] || exit 1
echo 'ok: explicit unsigned mode reports the skipped signature checks'

for key in calendars addressbook; do
  cp "$pim_entitlements" "$scratch/missing.plist"
  /usr/libexec/PlistBuddy -c "Delete :com.apple.security.personal-information.$key" "$scratch/missing.plist"
  cp "$scratch/pim" "$scratch/missing"
  sign missing --entitlements "$scratch/missing.plist"
  refuses "PIM missing $key entitlement" 'entitlements: wrong keys' "$scratch/missing" pim
done

cp "$pim_entitlements" "$scratch/false.plist"
/usr/libexec/PlistBuddy -c 'Set :com.apple.security.personal-information.calendars false' "$scratch/false.plist"
cp "$scratch/pim" "$scratch/false"
sign false --entitlements "$scratch/false.plist"
refuses 'PIM false entitlement' 'calendars must be true' "$scratch/false" pim

cp "$pim_entitlements" "$scratch/extra.plist"
/usr/libexec/PlistBuddy -c 'Add :com.apple.security.get-task-allow bool true' "$scratch/extra.plist"
cp "$scratch/pim" "$scratch/extra"
sign extra --entitlements "$scratch/extra.plist"
refuses 'PIM extra entitlement' 'entitlements: wrong keys' "$scratch/extra" pim

cp "$scratch/fda" "$scratch/fda-entitled"
sign fda-entitled --entitlements "$pim_entitlements"
refuses 'FDA with entitlements' 'entitlements: wrong keys' "$scratch/fda-entitled" fda

cp "$fda_info" "$scratch/wrong-id.plist"
/usr/libexec/PlistBuddy -c 'Set :CFBundleIdentifier ck-wrong' "$scratch/wrong-id.plist"
build fda "$scratch/wrong-id.plist" wrong-id
sign wrong-id
refuses 'wrong embedded identifier' 'expected identifier ck-cerebellum-fda' "$scratch/wrong-id" fda

cp "$fda_info" "$scratch/extra-info.plist"
/usr/libexec/PlistBuddy -c 'Add :NSContactsUsageDescription string synthetic' "$scratch/extra-info.plist"
build fda "$scratch/extra-info.plist" extra-info
sign extra-info
refuses 'extra embedded Info.plist key' 'Info.plist: wrong keys' "$scratch/extra-info" fda

for role in pim fda; do
  case "$role" in
    pim) info=$pim_info ;;
    fda) info=$fda_info ;;
  esac
  build "$role" "$info" unlisted -C link-arg=-Wl,-needed_framework,CoreLocation
  if [[ "$role" == pim ]]; then
    sign unlisted --entitlements "$pim_entitlements"
  else
    sign unlisted
  fi
  refuses "$role with an unlisted load command" '+/System/Library/Frameworks/CoreLocation.framework/' \
    "$scratch/unlisted" "$role"
done

# Change only the observed package inventory, not either checked-in pin.
export REAL_CARGO
REAL_CARGO=$(command -v cargo)
cat > "$scratch/cargo" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
"$REAL_CARGO" "$@"
if [[ " $* " == *" --target $EXTRA_TARGET "* ]]; then
  printf 'unlisted-fixture v1.2.3\n'
fi
SH
chmod +x "$scratch/cargo"
for role in pim fda; do
  "$checker" --cargo-tree "$role"
  for arch in aarch64 x86_64; do
    EXTRA_TARGET="$arch-apple-darwin" PATH="$scratch:$PATH" \
      refuses "$role with an unlisted package on $arch" '+unlisted-fixture v1.2.3' --cargo-tree "$role"
  done
done
finished=1
