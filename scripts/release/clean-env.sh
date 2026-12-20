# Source from a trusted caller, then call release_build before starting a new
# Bash. An inner re-exec would be too late to prevent Bash startup hooks.
# On Windows, run releases only from a trusted native environment. Program Files,
# ProgramData and the installed SDK roots are trusted inputs, just like PATH and HOME.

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
  # App commands (Mail drafts and send); leave unset until the review is issued.
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
  CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION
  CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION
  CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION
  CEREBELLUM_INPUT_REVIEW_REVISION
  CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION
  CEREBELLUM_ATTENDANCE_CONTRACT_OWNER
  CEREBELLUM_ATTENDANCE_CONTRACT_REVISION
)

# release-build.sh prints this line last on standard output on every run that
# succeeds. Under Windows on Arm, Git Bash's x64 MSYS runtime runs in emulation
# and has been seen to end a release Bash early with status 0, no output and no
# EXIT trap (actions/runner-images#14052), so status 0 alone does not show that
# the script finished. release_build strips this line and refuses a status 0
# run that never printed it.
readonly RELEASE_SUCCESS_MARKER='release-build.sh: finished'
readonly RELEASE_UNFINISHED_ERROR='error: release-build.sh exited 0 without its success marker, so it did not finish.'

release_env_allows() {
  local attestation
  case "$1" in
    PATH | HOME | LANG | LC_* | TMPDIR) return 0 ;;
    CEREBELLUM_*)
      for attestation in "${ATTESTATIONS[@]}"; do
        [[ $1 != "$attestation" ]] || return 0
      done ;;
  esac
  if [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]]; then
    # Match the ASCII Windows names regardless of the caller's locale.
    local LC_ALL=C
    # Keep installation discovery inputs, not developer-prompt markers or
    # native search paths. The markers make rustc try the first link.exe on PATH.
    case "${1^^}" in
      SYSTEMROOT | WINDIR | USERPROFILE | APPDATA | LOCALAPPDATA | TEMP | TMP) return 0 ;;
      # rustc locates Visual Studio's vswhere.exe under Program Files.
      PROGRAMFILES | 'PROGRAMFILES(X86)') return 0 ;;
      # The Visual Studio installer reads its installation inventory from ProgramData.
      PROGRAMDATA) return 0 ;;
    esac
  fi
  return 1
}

release_env_program_files_x86() {
  local LC_ALL=C assignment name
  # Bash can pass this Windows name to children without listing it in compgen.
  while IFS= read -r -d '' assignment; do
    name=${assignment%%=*}
    if [[ ${name^^} == 'PROGRAMFILES(X86)' ]]; then
      printf '%s\n' "$assignment"
      return 0
    fi
  done < <(command env -0)
  return 1
}

# Copy the release script's standard output through, without the success
# marker, and create the file named by $1 when the marker arrives. Creating a
# file, rather than exiting 0, is the signal because this reader is itself a
# Bash process that could end early with status 0.
release_forward_output() {
  local line
  while IFS= read -r line || [ -n "$line" ]; do
    if [ "$line" = "$RELEASE_SUCCESS_MARKER" ]; then
      : > "$1"
    else
      printf '%s\n' "$line"
    fi
  done
}

release_build() {
  local script name program_files_x86 marker_dir marker_seen statuses
  local release_env=("PATH=$PATH" "HOME=$HOME")
  script="$(dirname "${BASH_SOURCE[0]}")/../release-build.sh"
  while IFS= read -r name; do
    case "$name" in PATH | HOME) continue ;; esac
    if release_env_allows "$name"; then
      # Handle ProgramFiles(x86) below; Bash cannot always expand that name.
      [[ $name == *'('* ]] || release_env+=("$name=${!name}")
    elif [[ $name == CEREBELLUM_* ]]; then
      printf 'error: %s is set and the compiler reads no such attestation.\n' "$name" >&2
      return 1
    fi
  done < <(compgen -e)
  if [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]]; then
    if program_files_x86=$(release_env_program_files_x86); then
      release_env+=("$program_files_x86")
    # If the caller omitted the variable, Windows folder ID 0x2a locates
    # Program Files (x86) so rustc can find vswhere.exe.
    elif program_files_x86=$(command cygpath -w -F 0x2a 2>/dev/null) && [[ -n $program_files_x86 ]]; then
      release_env+=("ProgramFiles(x86)=$program_files_x86")
    fi
    # Git Bash can recreate MSYSTEM even after env -i. Drop that shell marker
    # only in this clean child. The release script still rejects it on direct entry.
    set -- -c "unset MSYSTEM || exit 1; source \"\$0\" \"\$@\"" "$script" "$@"
  else
    set -- "$script" "$@"
  fi
  marker_dir=$(mktemp -d) || return 1
  # The trailing || keeps the caller's errexit and ERR trap out of the
  # pipeline, so both statuses can be read before deciding.
  {
    command env -i "${release_env[@]}" bash --noprofile --norc "$@" |
      release_forward_output "$marker_dir/finished"
    statuses=("${PIPESTATUS[@]}")
  } || :
  if [ -e "$marker_dir/finished" ]; then marker_seen=yes; else marker_seen=no; fi
  rm -rf -- "$marker_dir"
  [ "${statuses[0]}" -eq 0 ] || return "${statuses[0]}"
  if [ "$marker_seen" != yes ]; then
    printf '%s\n' "$RELEASE_UNFINISHED_ERROR" >&2
    return 1
  fi
  # A failure to copy the output through is a failure of the build step too.
  return "${statuses[1]}"
}
