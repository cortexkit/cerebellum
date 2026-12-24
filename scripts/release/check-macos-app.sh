#!/usr/bin/env bash
# Check one unpacked release ZIP that ships a program inside a macOS app, and
# print the path of the program there. Nothing here starts the program.
#
# Usage: check-macos-app.sh <unpacked folder> <program name> <team id | ad-hoc> <app commands bound: yes|no>
#
# The shared step that packs the app compares it with a table of names in
# another repository. This script compares it with what this repository needs:
# our programs accept each other only under the identifiers written here, so an
# app with another identifier would be correctly signed and still not work.
set -euo pipefail

fail() {
  printf 'REFUSING APP: %s\n' "$*" >&2
  exit 1
}

if [[ $# != 4 || -z $1 || -z $2 || -z $3 ]]; then
  echo "usage: $0 <unpacked folder> <program name> <team id | ad-hoc> <app commands bound: yes|no>" >&2
  exit 2
fi
folder=$1 program=$2 team=$3 app_commands=$4
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

case "$program" in
  ck-cerebellum | ck-cerebellum-pim | ck-cerebellum-fda) identifier="io.cortexkit.${program#ck-}" ;;
  *) fail "$program doesn't ship as an app" ;;
esac

shopt -s nullglob dotglob
found=("$folder"/*)
[[ ${#found[@]} != 0 ]] || fail "$folder is empty, expected the app of $program"
[[ ${#found[@]} == 1 && ${found[0]} == *.app && -d ${found[0]} && ! -L ${found[0]} ]] ||
  fail "expected one app and nothing beside it, found: ${found[*]##*/}"
app=${found[0]}
links=$(find "$app" -type l)
[[ -z $links ]] || fail "the app holds links: $links"
programs=("$app/Contents/MacOS"/*)
[[ ${#programs[@]} != 0 ]] || fail "${app##*/} holds no program"
image="$app/Contents/MacOS/$program"
[[ ${#programs[@]} == 1 && ${programs[0]} == "$image" && -f $image && -x $image ]] ||
  fail "expected only the program $program in ${app##*/}, found: ${programs[*]##*/}"

requirement="identifier \"$identifier\""
if [[ $team != ad-hoc ]]; then
  requirement+=" and anchor apple generic and certificate leaf[subject.OU] = \"$team\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
fi
codesign --verify --strict -R="$requirement" "$app" >&2 ||
  fail "the signature of ${app##*/} isn't intact or doesn't meet: $requirement"

# The same options as for the plain program, with one difference: an app always
# has an Info.plist, and the hardening check sees that one. A program that must
# not carry an Info.plist of its own is therefore looked at here.
answers=$(bash "$here/signing-inputs.sh" check-args "$app_commands" "$program")
options=()
own_info=no
while IFS= read -r option; do
  [[ -n $option ]] || continue
  options+=("$option")
  [[ $option != --allow-info-plist ]] || own_info=yes
done <<< "$answers"
if [[ $own_info == no ]]; then
  options+=(--allow-info-plist)
  sections=$(otool -l "$image")
  [[ $sections == *'sectname __text'* ]] || fail "otool can't read the sections of $program"
  [[ $sections != *'sectname __info_plist'* ]] || fail "$program embeds an Info.plist of its own"
fi
bash "$here/../check-placed-hardening.sh" "${options[@]}" "$image" >&2

printf '%s\n' "$image"
