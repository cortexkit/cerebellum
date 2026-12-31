# Source from a trusted caller, then call release_build before starting a new
# Bash. An inner re-exec would be too late to prevent Bash startup hooks.
# On Windows, run releases only from a trusted native environment. Program Files,
# ProgramData and the installed SDK roots are trusted inputs, just like PATH and HOME.

# The identifiers the compiler reads. The launcher recognizes these names and
# the release script uses the same inventory to check and report its inputs.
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
  CEREBELLUM_APP_STATE_REVIEW_REVISION
  CEREBELLUM_ELEMENT_ADDRESSED_REVIEW_REVISION
  CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION
  CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION
  # Installed ability execution.
  CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION
  # Built-in macOS readers; leave unset until the review is issued.
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION
  # Changes by those readers' abilities; leave unset until the review is issued.
  CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION
  CEREBELLUM_NOTES_REVIEW_REVISION
  # App commands (Mail drafts and send); leave unset until the review is issued.
  CEREBELLUM_APP_COMMANDS_REVIEW_REVISION
  CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION
  # Photoshop export; leave unset until the review is issued.
  CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION
  CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION
  # Notices about macOS's permission windows; leave unset until the review is issued.
  CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION
  CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION
  CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION
  CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION
  CEREBELLUM_INPUT_REVIEW_REVISION
  CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION
  CEREBELLUM_ATTENDANCE_CONTRACT_OWNER
  CEREBELLUM_ATTENDANCE_CONTRACT_REVISION
  # Not an attestation: the one agent that may drive the desktop app's review
  # copy (crates/cerebellum/review_copy_driver.rs). It is in this list so that
  # release_build drops it from every caller's environment, which leaves a public
  # release without one. Only stage.sh passes an id on, as an argument.
  CEREBELLUM_REVIEW_COPY_DRIVER
)

# release-build.sh prints this line last on standard output on every run that
# succeeds. Under Windows on Arm, Git Bash's x64 MSYS runtime runs in emulation
# and has been seen to end a release Bash early with status 0, no output and no
# EXIT trap (actions/runner-images#14052), so status 0 alone does not show that
# the script finished. release_build strips this line and requires it exactly
# once, with its newline, at the end of the output.
readonly RELEASE_SUCCESS_MARKER='release-build.sh: finished'
readonly RELEASE_UNFINISHED_ERROR='error: release-build.sh exited 0 without its success marker, so it did not finish.'

# These identifiers enter shipping builds only through their source exports in
# release-build.sh. An unbound one must stay unbound regardless of the caller.
# The agent that may drive the review copy has no source export: it enters only
# through release-build.sh's --review-copy-driver argument.
# Only the two keys for the person's own Chrome (*_USER_BROWSER_*) come from the
# caller, because the release workflow binds each of them for one platform. A
# new identifier is owned by the source as soon as it is in the list above.
release_env_is_source_owned() {
  local attestation
  case "$1" in
    CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION | CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION) return 1 ;;
  esac
  for attestation in "${ATTESTATIONS[@]}"; do
    [[ $1 != "$attestation" ]] || return 0
  done
  return 1
}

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

# Git for the checks of a release or a staging. Call it at the root of the
# checkout. Local settings must not decide what the tree holds: core.worktree
# makes Git look at another folder, a replaced commit shows another tree, and a
# program named as fsmonitor says which files changed. Git looks for its own
# directory from the current one upwards, also through the .git file of a linked
# worktree. No setting changes that, but a variable such as GIT_DIR does.
checkout_git() (
  unset "${!GIT_@}"
  git_dir=$(git rev-parse --absolute-git-dir) || exit 1
  git --git-dir="$git_dir" --work-tree=. --no-replace-objects -c core.fsmonitor=false "$@"
)

# Everything in which the checkout differs from its commit, one line each. Call it
# at the root of the checkout. Git's status alone says nothing about a file that
# is marked in the index as not to be looked at, nor about a new one that is
# ignored, which .git/info/exclude can do. The second only matters where Cargo or
# the packing of the extension could take it.
checkout_changes() {
  local listed
  listed=$(checkout_git ls-files -v) || return 1
  sed '/^H /d' <<<"$listed"
  checkout_git status --porcelain --untracked-files=all --ignore-submodules=none || return 1
  listed=$(checkout_git status --porcelain --untracked-files=all --ignored=matching -- crates extension) || return 1
  sed -n -e '/\/\.DS_Store$/d' -e '/^!! /p' <<<"$listed"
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
# marker. Create the file named by $1 only after validating the marker at EOF
# and forwarding all other lines successfully. This reader is itself a Bash
# process that could end early with status 0, so its status alone is not proof.
release_forward_output() {
  local line complete markers=0 final_marker=no write_status=0
  while :; do
    if IFS= read -r line; then
      complete=yes
    elif [ -n "$line" ]; then
      complete=no
    else
      break
    fi
    if [ "$line" = "$RELEASE_SUCCESS_MARKER" ]; then
      markers=$((markers + 1))
      final_marker=$complete
    else
      final_marker=no
      # Keep reading: closing the pipe early could change the child's status.
      printf '%s\n' "$line" || write_status=1
    fi
  done
  [ "$write_status" -eq 0 ] || return "$write_status"
  if [ "$markers" -eq 1 ] && [ "$final_marker" = yes ]; then
    : > "$1" || return 1
  fi
  return 0
}

release_build() {
  local script name program_files_x86 marker_dir marker_seen statuses
  local release_env=("PATH=$PATH" "HOME=$HOME")
  script="$(dirname "${BASH_SOURCE[0]}")/../release-build.sh"
  while IFS= read -r name; do
    case "$name" in PATH | HOME) continue ;; esac
    if release_env_is_source_owned "$name"; then continue; fi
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
  [ "${statuses[1]}" -eq 0 ] || return "${statuses[1]}"
  if [ "$marker_seen" != yes ]; then
    printf '%s\n' "$RELEASE_UNFINISHED_ERROR" >&2
    return 1
  fi
  return 0
}
