# Source from a trusted caller, then call release_build before starting a new
# Bash. An inner re-exec would be too late to prevent Bash startup hooks.

# The identifiers the compiler reads. Both the launcher and the build use
# this list so the environment filter cannot disagree with the review checks.
readonly ATTESTATIONS=(
  CEREBELLUM_TAKEOVER_POINTER_FRONTING_REVIEW_REVISION
  CEREBELLUM_CAPTURE_REVIEW_REVISION
  CEREBELLUM_SEMANTIC_ACTUATION_REVIEW_REVISION
  CEREBELLUM_WINDOWS_ACTUATION_REVIEW_REVISION
  # Windows desktop control rows, each unbound until SUBC reviews its slice.
  CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION
  CEREBELLUM_WINDOWS_APP_LAUNCH_REVIEW_REVISION
  CEREBELLUM_WINDOWS_APP_STATE_REVIEW_REVISION
  CEREBELLUM_WINDOWS_CAPTURE_REVIEW_REVISION
  CEREBELLUM_WINDOWS_ELEMENT_ADDRESSED_REVIEW_REVISION
  CEREBELLUM_WINDOWS_FRONTING_REVIEW_REVISION
  CEREBELLUM_WINDOWS_INPUT_BRACKET_REVIEW_REVISION
  CEREBELLUM_WINDOWS_TAKEOVER_REVIEW_REVISION
  # Linux desktop control rows, each unbound until SUBC reviews its slice.
  CEREBELLUM_LINUX_APP_IDENTITY_REVIEW_REVISION
  CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION
  CEREBELLUM_LINUX_SEMANTIC_REVIEW_REVISION
  CEREBELLUM_LINUX_X11_CAPTURE_REVIEW_REVISION
  CEREBELLUM_LINUX_X11_FRONTING_REVIEW_REVISION
  CEREBELLUM_LINUX_X11_TAKEOVER_REVIEW_REVISION
  # Chrome handoff on Linux and Windows, each unbound until SUBC reviews it.
  CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION
  CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION
  # Windows agent browser, independent of Chrome handoff.
  CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION
  # Public bridge signing key, unbound until the release workflow signs with
  # the vault key so no build trusts a signature nothing produced.
  CEREBELLUM_BRIDGE_PEER_PUBLIC_KEY
  CEREBELLUM_APP_STATE_REVIEW_REVISION
  CEREBELLUM_ELEMENT_ADDRESSED_REVIEW_REVISION
  CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION
  CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION
  # Installed ability execution.
  CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
  # Built-in macOS readers; leave unset until the review is issued.
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION
  CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION
  CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION
  CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION
  CEREBELLUM_INPUT_REVIEW_REVISION
  CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION
  CEREBELLUM_ATTENDANCE_CONTRACT_OWNER
  CEREBELLUM_ATTENDANCE_CONTRACT_REVISION
)

release_env_allows() {
  local attestation
  case "$1" in
    PATH | HOME | LANG | LC_* | TMPDIR) return 0 ;;
    SystemRoot | SYSTEMROOT | WINDIR | windir | USERPROFILE | APPDATA | LOCALAPPDATA | TEMP | TMP)
      [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]]
      return ;;
    CEREBELLUM_*)
      for attestation in "${ATTESTATIONS[@]}"; do
        [[ $1 != "$attestation" ]] || return 0
      done ;;
  esac
  return 1
}

release_build() {
  local script name
  local release_env=("PATH=$PATH" "HOME=$HOME")
  script="$(dirname "${BASH_SOURCE[0]}")/../release-build.sh"
  while IFS= read -r name; do
    case "$name" in PATH | HOME) continue ;; esac
    if release_env_allows "$name"; then
      release_env+=("$name=${!name}")
    elif [[ $name == CEREBELLUM_* ]]; then
      printf 'error: %s is set and the compiler reads no such attestation.\n' "$name" >&2
      return 1
    fi
  done < <(compgen -e)
  command env -i "${release_env[@]}" bash --noprofile --norc "$script" "$@"
}
