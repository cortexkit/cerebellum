#!/usr/bin/env bash
# The checks of an app's files run everywhere. Those of its signature need
# macOS with Apple's command line tools. No program here is ever started.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
scratch=$(mktemp -d /tmp/ckdev-macos-app.XXXXXX)
source "$here/../lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
checker="$here/check-macos-app.sh"
module_entitlements="$root/crates/cerebellum/resources/app-commands.entitlements.plist"
pim_entitlements="$root/crates/cerebellum-ability-pim/entitlements.plist"
printf 'not a program\n' > "$scratch/text"

# An unsigned app that holds the program $3, in the new unpacked ZIP $1.
app() {
  local name=$1 identifier=$2 program=$3 source=$4
  unpacked="$scratch/$name"
  contents="$unpacked/Some Name.app/Contents"
  mkdir -p "$contents/MacOS" "$contents/Resources"
  cp "$source" "$contents/MacOS/$program"
  chmod +x "$contents/MacOS/$program"
  printf 'notices\n' > "$contents/Resources/THIRD-PARTY-NOTICES.md"
  python3 - "$contents/Info.plist" "$identifier" "$program" <<'PY'
import plistlib
import sys

path, identifier, program = sys.argv[1:]
with open(path, "wb") as file:
    plistlib.dump({"CFBundleIdentifier": identifier, "CFBundleExecutable": program,
                   "CFBundlePackageType": "APPL"}, file)
PY
}

refuses() {
  local name=$1 expected=$2 output status=0
  shift 2
  output=$(bash "$checker" "$@" 2>&1) || status=$?
  if [[ $status != 1 || $output != *"$expected"* ]]; then
    printf 'Expected %s to be refused (%s), got status %s:\n%s\n' "$name" "$expected" "$status" "$output" >&2
    exit 1
  fi
  printf 'ok: refused %s\n' "$name"
}

mkdir "$scratch/empty" "$scratch/plain"
refuses 'an empty ZIP' 'is empty' "$scratch/empty" ck-cerebellum ad-hoc no
cp "$scratch/text" "$scratch/plain/ck-cerebellum"
printf 'notices\n' > "$scratch/plain/THIRD-PARTY-NOTICES.md"
refuses 'a plain program without an app' 'expected one app and nothing beside it' \
  "$scratch/plain" ck-cerebellum ad-hoc no
app beside io.cortexkit.cerebellum ck-cerebellum "$scratch/text"
printf 'extra\n' > "$unpacked/.extra"
refuses 'a file beside the app' 'nothing beside it, found: .extra Some Name.app' "$unpacked" ck-cerebellum ad-hoc no
app two-programs io.cortexkit.cerebellum ck-cerebellum "$scratch/text"
cp "$scratch/text" "$contents/MacOS/other"
refuses 'a second program in the app' 'expected only the program ck-cerebellum in' "$unpacked" ck-cerebellum ad-hoc no
app swapped io.cortexkit.cerebellum-pim ck-cerebellum-pim "$scratch/text"
refuses "another program's app" 'expected only the program ck-cerebellum-fda in' "$unpacked" ck-cerebellum-fda ad-hoc no
app no-program io.cortexkit.cerebellum ck-cerebellum "$scratch/text"
rm "$contents/MacOS/ck-cerebellum"
refuses 'an app without a program' 'holds no program' "$unpacked" ck-cerebellum ad-hoc no
app link io.cortexkit.cerebellum ck-cerebellum "$scratch/text"
ln -s MacOS "$contents/Link"
refuses 'a link in the app' 'the app holds links' "$unpacked" ck-cerebellum ad-hoc no
refuses 'the native host' "doesn't ship as an app" "$scratch/plain" ck-cerebellum-native-host ad-hoc no

if [[ $(uname -s) != Darwin ]]; then
  echo 'skipped: the checks of signatures need macOS'
  finished=1
  exit
fi

fixture() {
  local name=$1
  shift
  printf 'int main(void) { return 0; }\n' | cc -x c - -o "$scratch/$name" "$@"
}
embed() {
  printf '%s' "-Wl,-sectcreate,__TEXT,__info_plist,$root/crates/cerebellum-ability-$1/Info.plist"
}
fixture module
fixture pim "$(embed pim)"
fixture fda "$(embed fda)"

sign() {
  codesign --force --sign - "$@" "$unpacked/Some Name.app" > /dev/null 2>&1
}

accepts() {
  local output
  output=$(bash "$checker" "$unpacked" "$@" 2> "$scratch/stderr") || {
    printf 'Expected the app of %s to pass, got:\n%s\n' "$1" "$(<"$scratch/stderr")" >&2
    exit 1
  }
  if [[ $output != "$contents/MacOS/$1" ]]; then
    printf 'Expected the path of %s, got: %s\n' "$1" "$output" >&2
    exit 1
  fi
  printf 'ok: accepted the app of %s\n' "$1"
}

app module-app io.cortexkit.cerebellum ck-cerebellum "$scratch/module"
sign --options runtime
accepts ck-cerebellum ad-hoc no
refuses 'an app without our certificate' "isn't intact or doesn't meet" "$unpacked" ck-cerebellum 5R5846NBPW no
refuses 'a module without its entitlement for Mail' 'expected exactly the entitlements in' "$unpacked" ck-cerebellum ad-hoc yes
sign --options runtime --entitlements "$module_entitlements"
accepts ck-cerebellum ad-hoc yes
refuses 'a module with an entitlement that it must not have' 'expected an empty entitlement dictionary' \
  "$unpacked" ck-cerebellum ad-hoc no
sign
refuses 'an app without the hardened runtime' 'signed without hardened runtime' "$unpacked" ck-cerebellum ad-hoc no
sign --options runtime
printf 'changed\n' >> "$contents/Resources/THIRD-PARTY-NOTICES.md"
refuses 'an app that changed after signing' "isn't intact or doesn't meet" "$unpacked" ck-cerebellum ad-hoc no

app pim-app io.cortexkit.cerebellum-pim ck-cerebellum-pim "$scratch/pim"
sign --options runtime --entitlements "$pim_entitlements"
accepts ck-cerebellum-pim ad-hoc no
app fda-app io.cortexkit.cerebellum-fda ck-cerebellum-fda "$scratch/fda"
sign --options runtime
accepts ck-cerebellum-fda ad-hoc no

# The name that each program is signed with outside an app, and another app's.
app old-name ck-cerebellum ck-cerebellum "$scratch/module"
sign --options runtime
refuses 'the identifier of the plain program' 'identifier "io.cortexkit.cerebellum"' "$unpacked" ck-cerebellum ad-hoc no
app wrong-name io.cortexkit.cerebellum ck-cerebellum-fda "$scratch/fda"
sign --options runtime
refuses "the module's identifier on a reader" 'identifier "io.cortexkit.cerebellum-fda"' "$unpacked" ck-cerebellum-fda ad-hoc no

app embedded io.cortexkit.cerebellum ck-cerebellum "$scratch/fda"
sign --options runtime
refuses 'a module with an Info.plist of its own' 'embeds an Info.plist of its own' "$unpacked" ck-cerebellum ad-hoc no
finished=1
