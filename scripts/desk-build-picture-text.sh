#!/usr/bin/env bash
# Build and sign the attended picture-text desk test for the Mac's owner, who
# runs it and controls its privacy grants. This script never runs the test.
#
# Output: ~/ck-desk/picture-text-<first 8 of HEAD>/ holding
#   PictureTextDeskTest.app  the signed driver, with picture_text_window beside
#                            its executable, as the driver expects
#   disclaim_launch          the signed launcher that keeps the terminal's
#                            privacy grants away from the driver
# Cargo honours CARGO_BUILD_JOBS from the environment to limit the build.
set -euo pipefail

desk_build() {
  local repo="$1"
  shift
  if [ "$#" -ne 0 ]; then
    echo "usage: [CARGO_BUILD_JOBS=N] $0" >&2
    return 2
  fi

  local status head
  status="$(git -C "$repo" --no-optional-locks status --porcelain --untracked-files=all --ignore-submodules=none)" || return 1
  if [ -n "$status" ]; then
    echo "REFUSING DESK BUILD: the tree has uncommitted changes." >&2
    return 1
  fi
  head="$(git -C "$repo" rev-parse --verify HEAD)" || return 1
  build_sign_place "$repo" "$head"
}

build_sign_place() (
  local repo="$1" head="$2" arch target desk_root desk_dir
  cd -- "$repo"
  if [ "$(uname -s)" != Darwin ]; then
    echo "REFUSING DESK BUILD: macOS is required." >&2
    return 1
  fi
  arch="$(uname -m)"
  [ "$arch" != arm64 ] || arch=aarch64
  target="$arch-apple-darwin"

  desk_root="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk"
  desk_dir="$desk_root/picture-text-${head:0:8}"
  if [ -L "$desk_root" ] || [ -e "$desk_dir" ] || [ -L "$desk_dir" ]; then
    printf 'REFUSING DESK BUILD: %s must be new and %s must not be a symlink.\n' "$desk_dir" "$desk_root" >&2
    return 1
  fi

  # Keep the desk-only build separate from the normal dev and release outputs.
  local target_dir=target/desk-picture-text
  local driver=picture_text_desk_test window=picture_text_window launcher=disclaim_launch
  local build_dir="$target_dir/$target/debug/examples"
  local cargo_args=(--locked --profile dev --target "$target" --target-dir "$target_dir" --features desk-probe)
  cargo build "${cargo_args[@]}" -p cerebellum --example "$driver" --example "$window"
  cargo build "${cargo_args[@]}" -p cerebellum-macos --example "$launcher"

  # The driver's identity is its own app bundle, so LaunchServices and the
  # privacy grants name the test rather than the terminal or the module.
  local app_id=dev.cortexkit.cerebellum.picture-text-desk
  local IDENTITY="Apple Development: ISMET UFUK ALTINOK (7UX762GU88)"
  local sign_args=(--force --sign "$IDENTITY" --options runtime)

  mkdir -p -- "$desk_root"
  mkdir -m 700 -- "$desk_dir"
  local app="$desk_dir/PictureTextDeskTest.app"
  mkdir -m 700 -- "$app" "$app/Contents" "$app/Contents/MacOS"
  cp -- crates/cerebellum/examples/support/picture_text_desk/Info.plist "$app/Contents/Info.plist"
  cp -- "$build_dir/$driver" "$build_dir/$window" "$app/Contents/MacOS/"
  cp -- "$target_dir/$target/debug/examples/$launcher" "$desk_dir/"
  # Sign the nested window program before the bundle that seals it. The
  # driver copies it into the test app bundles it stages at run time.
  codesign "${sign_args[@]}" --identifier "ckdev-$window" "$app/Contents/MacOS/$window"
  codesign "${sign_args[@]}" --identifier "$app_id" "$app"
  codesign "${sign_args[@]}" --identifier "ckdev-$launcher" "$desk_dir/$launcher"
  codesign --verify --strict --deep "$app"
  # Leave one signed copy of each program, in the desk directory.
  rm -f -- "$build_dir/$driver" "$build_dir/$window" "$target_dir/$target/debug/examples/$launcher"
  print_desk_commands "$desk_dir" "$app/Contents/MacOS/$driver"
)

print_desk_commands() {
  local desk_dir="$1" driver="$2" scratch=/tmp/cereb-desk/picture-text-data
  printf '\nGrant Screen Recording, Accessibility and Input Monitoring to:\n  %s\n' \
    "$desk_dir/PictureTextDeskTest.app"
  printf '\nPrepare the scratch folder (owner-only, directly under /tmp/cereb-desk):\n'
  printf '  mkdir -p -m 700 /tmp/cereb-desk && mkdir -m 700 %q\n' "$scratch"
  printf '\nRun (the log name must be new):\n'
  # The $(date) is printed for the operator to run, not expanded here.
  # shellcheck disable=SC2016
  printf '  CK_DESK_PROBE_LOG=/tmp/cereb-desk/run-picture-text-$(date +%%s).log CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME=%q %q %q\n' \
    "$scratch" "$desk_dir/disclaim_launch" "$driver"
  printf '\nFinally, delete the desk build:\n  rm -rf -- %q\n' "$desk_dir"
}

repo_root="$(cd -P -- "$(dirname -- "$0")/.." >/dev/null && pwd -P)"
desk_build "$repo_root" "$@"
