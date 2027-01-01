#!/usr/bin/env bash
set -euo pipefail

if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
  echo 'Run the browser handoff suite on a disposable GitHub-hosted runner.' >&2
  exit 2
fi

coord=$(mktemp -d /tmp/ckbridge-ci.XXXXXXXX)
export CK_BRIDGE_CI_COORD="$coord"
# The daemon and the host accept each other only from one folder, under these names.
export CK_BRIDGE_CI_SERVER="$coord/install/ckdev-cerebellum"
mkdir -m 0700 "$coord/install"
daemon_pid=
cleanup() {
  touch "$coord/stop"
  if [[ -n $daemon_pid ]]; then wait "$daemon_pid" || true; fi
  rm -rf "$coord"
}
trap cleanup EXIT
artifact=$(dirname "$0")/cargo-executable.py
fixture=$(dirname "$0")/extension-session.py
python3 "$(dirname "$0")/extension-session.test.py"
# These tests need the test root key, which ordinary test runs don't contain. One
# of them checks its own process for loader variables, and Cargo sets one.
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER='env -u LD_LIBRARY_PATH' \
  cargo test --locked --release -p cerebellum-bridge-protocol --features bridge-test-identities
CK_IMAGE_TEST_TRAILER=$(cargo build --locked --release -p cerebellum-bridge-protocol --features bridge-test-identities \
  --bin peer-trailer --message-format=json | python3 "$artifact" peer-trailer)
export CK_IMAGE_TEST_TRAILER
plain_host=$(cargo build --locked --release -p cerebellum-native-host --no-default-features \
  --bin ck-cerebellum-native-host --message-format=json | python3 "$artifact" ck-cerebellum-native-host)
python3 "$fixture" --scan-release "$plain_host"
cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities \
  --test real_browser_ci --no-run --message-format=json > "$coord/host.json"
host=$(python3 "$artifact" ck-cerebellum-native-host < "$coord/host.json")
# This test drives the service through its fixtures. Release builds leave those
# out, so it uses the optimized profile that has them, as on Windows.
cargo test --locked --profile test-optimized -p cerebellum --features bridge-test-identities \
  --test bridge_peer_ci --no-run --message-format=json > "$coord/cargo.json"
daemon=$(python3 "$artifact" bridge_peer_ci < "$coord/cargo.json")
server=$(python3 "$artifact" ck-cerebellum < "$coord/cargo.json")
cp "$server" "$CK_BRIDGE_CI_SERVER"
"$CK_IMAGE_TEST_TRAILER" test-sign "$CK_BRIDGE_CI_SERVER" cerebellum x86_64-unknown-linux-gnu
"$CK_IMAGE_TEST_TRAILER" test-key-list "$coord/data"
"$daemon" --exact scratch_subc_serves_the_signed_bridge --nocapture &
daemon_pid=$!
filter=()
# The Debian container runs as root. Prove the procfs denial in the Ubuntu
# leg, where the runner has no ptrace capability over a non-dumpable parent.
if [[ $(id -u) == 0 ]]; then filter+=(--skip rejects_a_non_dumpable_parent); fi
cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities \
  --test real_browser_ci release_sessions::signed_release -- --ignored --nocapture --test-threads=1 "${filter[@]}"
touch "$coord/stop"
wait "$daemon_pid"
daemon_pid=

. /etc/os-release
case "$ID" in
  ubuntu)
    # Chrome Stable removed --load-extension in branded builds.
    xvfb-run -a python3 "$fixture" cdp /usr/bin/google-chrome-stable \
      "$CK_IMAGE_TEST_TRAILER" "$host" "$daemon" "$PWD/extension"
    ;;
  debian)
    # Chromium still accepts --load-extension. Launch its sandbox as a normal user.
    session=(python3 "$fixture" load-extension /usr/bin/chromium
      "$CK_IMAGE_TEST_TRAILER" "$host" "$daemon" "$PWD/extension")
    runuser -u ck-browser-ci -- xvfb-run -a "${session[@]}"
    # The runner's kernel is newer than Debian 12's. Repeat the sessions the way
    # they run on Debian 12's own kernel, which has no SO_PEERPIDFD.
    runuser -u ck-browser-ci -- xvfb-run -a env CK_BRIDGE_TEST_NO_PEER_PIDFD=1 "${session[@]}"
    ;;
  fedora)
    session=(python3 "$fixture" cdp /usr/bin/google-chrome-stable
      "$CK_IMAGE_TEST_TRAILER" "$host" "$daemon" "$PWD/extension")
    runuser -u ck-browser-ci -- xvfb-run -a "${session[@]}"
    # RHEL 9 has both an rpm database and a kernel without SO_PEERPIDFD.
    runuser -u ck-browser-ci -- xvfb-run -a env CK_BRIDGE_TEST_NO_PEER_PIDFD=1 "${session[@]}"
    ;;
  *) echo "Unexpected browser fixture distribution: $ID" >&2; exit 2 ;;
esac
