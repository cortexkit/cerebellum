#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
source "$here/../lib/fail-closed-exit.sh"
scratch=$(mktemp -d)
trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
programs="$scratch/programs"
mkdir "$programs"
hashes=(bash "$here/program-hashes.sh")

expect() {
  local check=$1 status=0 wanted=$2 text=$3 output
  shift 3
  output=$("$@" 2>&1) || status=$?
  if [[ $status != "$wanted" || $output != *"$text"* ]]; then
    printf 'not ok: %s (got status %s, expected %s)\n%s\n' "$check" "$status" "$wanted" "$output" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$check"
}

expect 'an empty build folder is refused' 1 'holds no programs' "${hashes[@]}" record "$programs"
printf 'module' > "$programs/ck-cerebellum"
printf 'host' > "$programs/ck-cerebellum-native-host"
recorded=$("${hashes[@]}" record "$programs")
# Computed separately with: printf module | sha256sum
if [[ $recorded != *'120970d812836f19888625587a4606a5ad23cef31c8684e601771552548fc6b9  ck-cerebellum'$'\n'* ]]; then
  printf 'not ok: unexpected hashes:\n%s\n' "$recorded" >&2
  exit 1
fi
expect 'untouched programs pass' 0 unchanged "${hashes[@]}" check "$programs" "$recorded"
expect 'missing hashes are refused' 1 'no hashes were recorded' "${hashes[@]}" check "$programs" ''
printf 'foreign' > "$programs/ck-cerebellum"
expect 'a replaced program stops the release' 1 'changed between building and signing' \
  "${hashes[@]}" check "$programs" "$recorded"
printf 'module' > "$programs/ck-cerebellum"
printf 'extra' > "$programs/extra"
expect 'an added program stops the release' 1 'changed between building and signing' \
  "${hashes[@]}" check "$programs" "$recorded"
rm "$programs/extra" "$programs/ck-cerebellum-native-host"
expect 'a removed program stops the release' 1 'changed between building and signing' \
  "${hashes[@]}" check "$programs" "$recorded"
mkdir "$programs/ck-cerebellum-native-host"
expect 'a folder is not a program' 1 'expected only programs' "${hashes[@]}" record "$programs"
rmdir "$programs/ck-cerebellum-native-host"
ln -s "$programs/ck-cerebellum" "$programs/ck-cerebellum-native-host"
if [[ -L $programs/ck-cerebellum-native-host ]]; then
  expect 'a link is not a program' 1 'expected only programs' "${hashes[@]}" record "$programs"
else
  # Git Bash on Windows makes a copy instead of a link unless told otherwise.
  printf 'skipped: a link is not a program (this shell makes no links)\n'
fi
finished=1
