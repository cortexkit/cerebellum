#!/usr/bin/env bash
# Verify the exact signed host that will be placed, without touching a real home.
check_staged_native_host() (
  local host="$1" revision="$2" reported probe_home home manifest
  local expected="^ck-cerebellum-native-host [^[:space:]]+ \($revision\)$"
  if ! reported="$("$host" --version </dev/null)" || [[ ! "$reported" =~ $expected ]]; then
    printf 'REFUSING TO STAGE: native host --version returned %s; expected build %s.\n' \
      "${reported:-no revision}" "$revision" >&2
    return 1
  fi
  if ! "$host" --help </dev/null >/dev/null; then
    echo 'REFUSING TO STAGE: native host --help failed.' >&2
    return 1
  fi

  probe_home="$(mktemp -d /tmp/cereb-native-host.XXXXXX)" || return 1
  trap 'rm -rf -- "$probe_home"' EXIT
  # Registration rejects symlink path components; macOS /tmp is a symlink.
  home="$(cd "$probe_home" && pwd -P)" || return 1
  manifest="$home/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.cortexkit.cerebellum.json"
  # On macOS the host waits until Chrome has made its own folder.
  mkdir -p "$home/Library/Application Support/Google/Chrome" || return 1
  if ! env -i HOME="$home" PATH=/usr/bin:/bin "$host" --register </dev/null; then
    echo 'REFUSING TO STAGE: native host --register failed in a temporary home.' >&2
    return 1
  fi
  if [[ ! -s "$manifest" ]]; then
    printf 'REFUSING TO STAGE: native host --register did not write %s.\n' "$manifest" >&2
    return 1
  fi
)
