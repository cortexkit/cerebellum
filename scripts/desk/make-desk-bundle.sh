#!/bin/bash
# Build and sign a self-contained bundle on an Apple silicon Mac. This script
# doesn't launch any of the programs it builds.
#
# With only --build it compiles into target/ and signs nothing, for a Mac
# without the signing identity. --sign then packs what was compiled there.
set -euo pipefail
build=1
case ${1:-} in
    --build) build=only; shift; set -- none "$PWD/unused" ;;
    --sign) build=; shift ;;
esac
if [[ $# != 2 || -z $1 || -z $2 ]]; then
    printf 'usage: make-desk-bundle.sh [--sign] <signing identity> <new output directory>\n       make-desk-bundle.sh --build\n' >&2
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
# The desk check measures times, so its code runs optimized like a release.
export CARGO_PROFILE_DEV_OPT_LEVEL=2 CARGO_PROFILE_DEV_DEBUG=0
if [[ -n $build ]]; then
    cargo build --locked -p cerebellum --features desk-probe --bin ck-cerebellum --example app_use_desk_probe
    cargo build --locked -p cerebellum-macos --features desk-probe --example disclaim_launch --example desk_cover_window
fi
if [[ $build == only ]]; then exit 0; fi

umask 077
mkdir -m 700 "$out"
cover_app=examples/DeskCover.app
mkdir -p "$out/$cover_app/Contents/MacOS"
cp "$CARGO_TARGET_DIR/debug/ck-cerebellum" "$out/"
for executable in app_use_desk_probe disclaim_launch; do
    cp "$CARGO_TARGET_DIR/debug/examples/$executable" "$out/examples/"
done
# The cover is an application bundle, because macOS brings only applications
# started with `open` to the front for a remote shell.
cp "$CARGO_TARGET_DIR/debug/examples/desk_cover_window" "$out/$cover_app/Contents/MacOS/"
cat > "$out/$cover_app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>desk_cover_window</string>
    <key>CFBundleIdentifier</key>
    <string>ckdev-cerebellum-desk-cover</string>
    <key>CFBundleName</key>
    <string>Desk Cover</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
</dict>
</plist>
PLIST
cp scripts/desk/run-unattended-desk-check.sh "$out/"
cd -- "$out"

# Keep the example's sibling layout: it resolves the cursor helper one
# directory above examples/. Only the probe and helper use the signing
# identifier linked to macOS privacy permissions.
for executable in ck-cerebellum examples/app_use_desk_probe; do
    codesign --force --sign "$identity" --identifier ckdev-cerebellum-desk-probe "$executable"
done
for executable in examples/disclaim_launch "$cover_app"; do
    codesign --force --sign "$identity" "$executable"
done
for executable in ck-cerebellum examples/app_use_desk_probe examples/disclaim_launch "$cover_app"; do
    codesign --verify --strict "$executable"
done
shasum -a 256 ck-cerebellum examples/app_use_desk_probe examples/disclaim_launch \
    "$cover_app/Contents/MacOS/desk_cover_window" "$cover_app/Contents/Info.plist" \
    run-unattended-desk-check.sh > SHA256SUMS
printf 'Signed bundle: %s\n' "$out"
