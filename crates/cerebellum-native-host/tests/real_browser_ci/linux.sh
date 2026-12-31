#!/usr/bin/env bash
set -euo pipefail

if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
  echo 'Run the browser image suite on a disposable GitHub-hosted runner.' >&2
  exit 2
fi

. /etc/os-release
case "$ID" in
  ubuntu) skip=(--skip linux::refusals::debian_) ;;
  debian) skip=(--skip linux::refusals::ubuntu_); export CK_IMAGE_TEST_DPKG_DISPOSABLE=1 ;;
  fedora)
    skip=(--skip linux::refusals::debian_ --skip linux::refusals::ubuntu_)
    # The tests below only show refusals before the package check. This one asks rpm
    # as a normal user, like the native host, and prints how long that took.
    rpm_test=$(cargo test --locked --release -p cerebellum-bridge-protocol --lib --no-run --message-format=json |
      python3 "$(dirname "$0")/cargo-executable.py" cerebellum_bridge_protocol)
    install -m 755 -- "$rpm_test" /opt/ck-rpm-test
    chrome_case=linux::rpm::tests::native_rpm_names_the_installed_google_chrome
    chromium_case=linux::rpm::tests::native_rpm_names_the_installed_fedora_chromium
    find_rpm_package() {
      for rpm_case in "$chrome_case" "$chromium_case"; do
        echo "$rpm_case with $1:"
        runuser -u ck-browser-ci -- /opt/ck-rpm-test "$rpm_case" --exact --ignored --nocapture | tee /tmp/ck-rpm-test.log
        grep -Fq '1 passed' /tmp/ck-rpm-test.log
      done
    }
    for _ in 1 2 3 4 5; do find_rpm_package 'no dpkg'; done
    # Some people install the dpkg program on Fedora. Its database is then empty in
    # different ways, and Chrome still comes from its .rpm package.
    dnf install -y diffutils dpkg
    find_rpm_package 'an unused dpkg'
    mkdir -p /tmp/ck-tiny/DEBIAN
    printf '%s\n' 'Package: ck-tiny' 'Version: 1' 'Architecture: all' \
      'Maintainer: CI <ci@example.invalid>' 'Description: test package' > /tmp/ck-tiny/DEBIAN/control
    dpkg-deb --build /tmp/ck-tiny /tmp/ck-tiny.deb
    dpkg -i /tmp/ck-tiny.deb
    find_rpm_package 'a package installed by dpkg'
    dpkg -P ck-tiny
    find_rpm_package 'a used dpkg without packages'
    dnf remove -y dpkg
    ls -lR /var/lib/dpkg || true
    find_rpm_package 'dpkg removed after use'
    # The tests after this one see an ordinary Fedora again.
    rm -rf /var/lib/dpkg
    ;;
  *) echo "Unexpected browser fixture distribution: $ID" >&2; exit 2 ;;
esac
export CK_IMAGE_TEST_DISTRO="$ID"

chrome_path_stat() {
  stat -c 'mode=%a (%A) uid=%u gid=%g %N' -- \
    / /opt /opt/google /opt/google/chrome /opt/google/chrome/chrome \
    /var /var/lib /var/lib/dpkg /var/lib/dpkg/status /var/lib/dpkg/info \
    /var/lib/dpkg/info/google-chrome-stable*.list
  # These launcher links are not part of the product's executable path walk.
  namei -l -- /usr/bin/google-chrome /usr/bin/google-chrome-stable || true
}

if [[ $ID == ubuntu ]]; then
  echo 'Chrome path on the unmodified runner after package install:'
  chrome_path_stat
fi

test_command=(cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities
  --test real_browser_ci)
unprotected_test=linux::refusals::ubuntu_unprotected_opt_is_refused
if [[ $ID == ubuntu ]]; then
  opt_mode=$(stat -c '%a' -- /opt)
  if (( 8#$opt_mode & 8#022 )); then
    "${test_command[@]}" "$unprotected_test" -- --ignored --exact --nocapture
  else
    echo '/opt is already protected against group/other writes; no unrepaired layout to test.'
  fi

  # The hosted image makes /opt writable. Keep Chrome at its real dpkg path,
  # but restore the ancestor directory modes required for browser attestation.
  sudo chmod go-w -- /opt /opt/google /opt/google/chrome
  writable_file=$(find /opt/google/chrome -type f -perm /022 -print -quit)
  if [[ -n $writable_file ]]; then
    echo "Reinstalling Chrome to restore package file modes (found writable file: $writable_file)"
    sudo apt-get install -y --reinstall "$RUNNER_TEMP/google-chrome-stable.deb"
  fi
  echo 'Chrome path before testing the protected layout:'
  chrome_path_stat
fi

snap_skip=()
if [[ $ID == ubuntu && ${CK_SNAP_CHROMIUM_UNAVAILABLE:-} == 1 ]]; then
  echo 'NOT VERIFIED: linux::refusals::ubuntu_snap_chromium_is_refused (classified Snap Store network failures during Chromium install)'
  snap_skip=(--skip linux::refusals::ubuntu_snap_chromium_is_refused)
fi

run_tests=("${test_command[@]}" linux:: --)
if [[ $ID == fedora ]]; then
  # rpm changes its database's files when root asks it something, and the check
  # refuses a database that changes meanwhile. A person's Chrome never runs as root.
  image_test=$("${test_command[@]}" --no-run --message-format=json |
    python3 "$(dirname "$0")/cargo-executable.py" real_browser_ci)
  # One test needs to be allowed to write to its own program file.
  install -m 755 -o ck-browser-ci -- "$image_test" /opt/ck-image-test
  run_tests=(runuser -u ck-browser-ci -- /opt/ck-image-test linux::)
fi
"${run_tests[@]}" --ignored --skip linux::fixture_entry "${skip[@]}" \
  --skip "$unprotected_test" "${snap_skip[@]}" --nocapture --test-threads=1

if [[ $ID == ubuntu ]]; then
  frame_fixture=$(mktemp -d)
  trap 'rm -rf -- "$frame_fixture"' EXIT
  export CK_FRAME_MASK_FIXTURE="$frame_fixture/frames.json"
  node --test "$(dirname "$0")/frame-privacy.mjs"
  node --test "$(dirname "$0")/press-reply.mjs"
  node --test "$(dirname "$0")/checked-edit.mjs"
  for case in \
    person::frame_privacy::unapproved_frame_pixels_are_blank_in_the_viewport_and_region \
    person::frame_privacy::whole_capture_blackout_covers_a_panned_scaled_viewport_and_region \
    person::image_frames::chromes_webp_at_quality_100_is_lossless_and_leaves_as_it_is; do
    output=$(cargo test --locked -p cerebellum --test browsers "$case" -- --exact --color never)
    printf '%s\n' "$output"
    if ! grep -Fxq "test $case ... ok" <<< "$output"; then
      echo "Missing successful mask check: $case" >&2
      exit 1
    fi
  done
fi
