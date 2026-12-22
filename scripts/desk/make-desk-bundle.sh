#!/bin/bash
# Build and sign a self-contained bundle on an Apple silicon Mac. This script
# doesn't launch any of the programs it builds.
set -euo pipefail
if [[ $# != 2 || -z $1 || -z $2 ]]; then
    printf 'usage: make-desk-bundle.sh <signing identity> <new output directory>\n' >&2
    exit 2
fi
if [[ $(uname -s) != Darwin ]]; then
    printf 'Build and sign the desk bundle on macOS.\n' >&2
    exit 2
fi

identity=$1
out=$2
case $out in /*) ;; *) out=$PWD/$out ;; esac
if [[ -e $out || -L $out ]]; then
    printf 'Output already exists: %s\n' "$out" >&2
    exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."

export CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION='private-input-route-review/v1@b3f42392'
if ! grep -Fxq "export CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION=\"$CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION\"" scripts/release-build.sh; then
    printf 'Update the private keyboard route revision to match scripts/release-build.sh.\n' >&2
    exit 2
fi
export CARGO_TARGET_DIR=$PWD/target
cargo build --locked -p cerebellum --features desk-probe --bin ck-cerebellum --example app_use_desk_probe
cargo build --locked -p cerebellum-macos --features desk-probe --example disclaim_launch --example desk_cover_window

umask 077
mkdir -m 700 "$out"
mkdir "$out/examples"
cp "$CARGO_TARGET_DIR/debug/ck-cerebellum" "$out/"
for executable in app_use_desk_probe disclaim_launch desk_cover_window; do
    cp "$CARGO_TARGET_DIR/debug/examples/$executable" "$out/examples/"
done
cp scripts/desk/run-unattended-desk-check.sh "$out/"
cd -- "$out"

# Keep the example's sibling layout: it resolves the cursor helper one
# directory above examples/. Only the probe and helper use the signing
# identifier linked to macOS privacy permissions.
for executable in ck-cerebellum examples/app_use_desk_probe; do
    codesign --force --sign "$identity" --identifier ckdev-cerebellum-desk-probe "$executable"
done
for executable in examples/disclaim_launch examples/desk_cover_window; do
    codesign --force --sign "$identity" "$executable"
done
for executable in ck-cerebellum examples/app_use_desk_probe examples/disclaim_launch examples/desk_cover_window; do
    codesign --verify --strict "$executable"
done
shasum -a 256 ck-cerebellum examples/app_use_desk_probe examples/disclaim_launch \
    examples/desk_cover_window run-unattended-desk-check.sh > SHA256SUMS
printf 'Signed bundle: %s\n' "$out"
