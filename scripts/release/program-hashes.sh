#!/usr/bin/env bash
# Show that the programs being signed or packed are the ones the build produced.
#
#   program-hashes.sh record DIR          Print the SHA-256 and name of each file in DIR.
#   program-hashes.sh check DIR RECORDED  Print "unchanged" if DIR still matches.
#
# Steps written elsewhere run between building, signing and packing. Without this
# check, a changed step could replace a program in DIR and have it signed or
# released. It looks at the files in DIR only, never into an app or a ZIP: the
# program inside each macOS app is compared by compare-app-program.sh.
set -euo pipefail

mode=${1:?usage: program-hashes.sh record DIR | check DIR RECORDED}
dir=${2:?missing folder with the built programs}

hashes() {
  local file hash found=no
  shopt -s nullglob dotglob
  for file in "$dir"/*; do
    if [[ ! -f $file || -L $file ]]; then
      printf 'error: expected only programs in the build folder, found: %s\n' "${file##*/}" >&2
      return 1
    fi
    if command -v sha256sum >/dev/null; then
      hash=$(sha256sum < "$file")
    else
      hash=$(shasum -a 256 < "$file")
    fi
    printf '%s  %s\n' "${hash%% *}" "${file##*/}"
    found=yes
  done
  if [[ $found == no ]]; then
    printf 'error: the build folder holds no programs\n' >&2
    return 1
  fi
}

case "$mode:$#" in
  record:2) hashes ;;
  check:3)
    if [[ -z $3 ]]; then
      printf 'error: no hashes were recorded after the build\n' >&2
      exit 1
    fi
    current=$(hashes)
    if [[ $current != "$3" ]]; then
      printf 'error: the programs changed since they were recorded.\nBuilt:\n%s\nNow:\n%s\n' \
        "$3" "$current" >&2
      exit 1
    fi
    printf 'unchanged\n' ;;
  *) printf 'usage: program-hashes.sh record DIR | check DIR RECORDED\n' >&2; exit 2 ;;
esac
