#!/usr/bin/env bash
set -euo pipefail

if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted || $EUID != 0 || $$ != 1 ]]; then
  echo 'Run only as root in a fresh private PID and mount namespace on the hosted runner.' >&2
  exit 2
fi

scratch=$(mktemp -d /tmp/ck-debian-browser.XXXXXXXX)
root="$scratch/root"
cleanup() {
  if mountpoint -q "$root"; then
    umount --recursive --lazy -- "$root" || return
  fi
  rm -rf --one-file-system -- "$scratch"
}
trap cleanup EXIT
mkdir -- "$root"
# The unprivileged workflow shell opens the artifact. Do not execute it as root.
cat > "$scratch/native-tests"
test -s "$scratch/native-tests"

source_device=$(findmnt -nro SOURCE --target "$root")
if [[ $source_device == /dev/root && ! -b $source_device ]]; then
  device_number=$(findmnt -nro MAJ:MIN --target "$root")
  device_name=$(sed -n 's/^DEVNAME=//p' "/sys/dev/block/$device_number/uevent")
  source_device="/dev/${device_name:?missing kernel name for the backing disk}"
fi
if [[ $source_device != /dev/* || ! -b $source_device ]]; then
  echo 'NOT VERIFIED: Debian fixture requires an actual backing block device.' >&2
  exit 1
fi

debootstrap --variant=minbase --include=ca-certificates --force-check-gpg \
  --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
  bookworm "$root" https://deb.debian.org/debian </dev/null
cat > "$root/etc/apt/sources.list" <<'EOF'
deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] https://deb.debian.org/debian bookworm main
deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] https://deb.debian.org/debian bookworm-updates main
deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] https://deb.debian.org/debian-security bookworm-security main
EOF
printf '#!/bin/sh\nexit 101\n' > "$root/usr/sbin/policy-rc.d"
chmod 755 "$root/usr/sbin/policy-rc.d"

# The self-bind makes the block-backed root visible in the chroot's /proc/self/mountinfo.
for path in proc sys dev dev/pts dev/shm; do
  if [[ -L $root/$path ]]; then
    echo 'NOT VERIFIED: expected private mount directories, not symlinks.' >&2
    exit 1
  fi
done
mount --bind "$root" "$root"
mount -t proc -o nosuid,nodev,noexec proc "$root/proc"
mount -t sysfs -o ro,nosuid,nodev,noexec sysfs "$root/sys"
mkdir -p -- "$root/dev/pts" "$root/dev/shm"
mount -t devpts -o nosuid,noexec,newinstance,ptmxmode=0666,mode=0620,gid=5 devpts "$root/dev/pts"
ln -sfnT pts/ptmx "$root/dev/ptmx"
mount -t tmpfs -o nosuid,nodev,noexec,mode=1777 tmpfs "$root/dev/shm"

# Debootstrap provides the normal character devices. Expose only the real
# backing block node's metadata, without access to the disk or other host devices.
device_target="$root$source_device"
install -D -m 000 /dev/null "$device_target"
# A device node is ambiguous as the only argument to a remount: mount can
# select the filesystem backed by that device instead of the bind target.
# Name both ends and apply the restrictions only to the fixture's file mount.
mount -o bind,ro,nodev,nosuid,noexec --source "$source_device" --target "$device_target"
device_options=",$(findmnt -nro OPTIONS --mountpoint "$device_target"),"
if [[ $device_options != *,ro,* || $device_options != *,nodev,* ]]; then
  echo 'NOT VERIFIED: backing disk node is not metadata-only.' >&2
  exit 1
fi

debian=(chroot "$root" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C)
"${debian[@]}" apt-get -o Acquire::Retries=3 update
"${debian[@]}" DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
  chromium chromium-sandbox xauth xvfb passwd util-linux
"${debian[@]}" useradd --create-home ck-browser-ci
install -m 0555 -- "$scratch/native-tests" "$root/opt/debian-automatic-tests"

test_case=browser_tests::browser_choice::native_tests::linux_browser_real_automatic_launches_debian_chromium
if ! "${debian[@]}" GITHUB_ACTIONS="$GITHUB_ACTIONS" RUNNER_ENVIRONMENT="$RUNNER_ENVIRONMENT" \
    runuser -u ck-browser-ci -- xvfb-run -a /opt/debian-automatic-tests "$test_case" --exact --ignored --color never \
    | tee "$scratch/native.log" || ! grep -Fxq "test $test_case ... ok" "$scratch/native.log"; then
  echo "::error title=NOT VERIFIED::Native Automatic test did not pass: $test_case"
  exit 1
fi
