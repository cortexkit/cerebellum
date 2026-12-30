#!/usr/bin/env bash
# Prepare the signed abilities rehearsal for the Mac's owner, who controls its privacy grants.
#
# With --photoshop, build instead the attended check of the two Photoshop
# commands (crates/cerebellum/examples/photoshop_desk_check.rs), put its launcher
# and its one command beside it, and print how to start it. It is signed like the release module, with the same Apple Events
# entitlement, but under its own identifier, so the permission that the person
# gives belongs to the check and never to the installed module. Workers build
# it but never run it.
set -euo pipefail

desk_build() {
  local repo="$1"
  shift
  if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "usage: [CK_DESK_PIM_NO_WRITES=1 | CK_DESK_ORGANIZER_CHANGES=1] $0 <installed module directory>" >&2
    echo "       $0 --photoshop" >&2
    return 2
  fi
  if [ "${CK_DESK_PIM_NO_WRITES:-}" = 1 ] && [ "${CK_DESK_ORGANIZER_CHANGES:-}" = 1 ]; then
    echo "REFUSING DESK BUILD: a helper that can't write can't make changes." >&2
    return 2
  fi

  local installed="$1" binary status head
  [[ "$installed" = /* ]] || installed="./$installed"
  if ! installed="$(cd -P -- "$installed" >/dev/null && pwd -P)"; then
    echo "REFUSING DESK BUILD: the installed module directory must exist." >&2
    return 2
  fi

  status="$(git -C "$repo" --no-optional-locks status --porcelain --untracked-files=all --ignore-submodules=none)" || return 1
  if [ -n "$status" ]; then
    echo "REFUSING DESK BUILD: the tree has uncommitted changes." >&2
    return 1
  fi

  # Look for the deployed helper names, including symlinks with missing targets.
  # Ignore revision-suffixed files staged for later deployment.
  for binary in ck-cerebellum-pim ck-cerebellum-fda; do
    if [ -e "$installed/$binary" ] || [ -L "$installed/$binary" ]; then
      printf 'REFUSING DESK BUILD: installed helper exists: %s\n' "$installed/$binary" >&2
      return 1
    fi
  done

  head="$(git -C "$repo" rev-parse --verify HEAD)" || return 1
  build_sign_place "$repo" "$installed" "$head"
}

build_sign_place() (
  local repo="$1" installed="$2" head="$3" arch target desk_root desk_dir
  cd -- "$repo"
  if [ "$(uname -s)" != Darwin ]; then
    echo "REFUSING DESK BUILD: macOS is required." >&2
    return 1
  fi
  arch="$(uname -m)"
  [ "$arch" != arm64 ] || arch=aarch64
  target="$arch-apple-darwin"

  desk_root="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk"
  desk_dir="$desk_root/abilities-${head:0:8}"
  case "$desk_dir/" in
    "${installed%/}/"*)
      echo "REFUSING DESK BUILD: the desk output would be inside the installed directory." >&2
      return 1
      ;;
  esac
  if [ -L "$desk_root" ] || [ -e "$desk_dir" ] || [ -L "$desk_dir" ]; then
    printf 'REFUSING DESK BUILD: %s must be new and %s must not be a symlink.\n' "$desk_dir" "$desk_root" >&2
    return 1
  fi

  # Keep the desk-only build separate from the normal dev and release outputs.
  local target_dir=target/desk-abilities example=macos_abilities_desk_check
  local pim=ck-cerebellum-pim fda=ck-cerebellum-fda
  local build_dir="$target_dir/$target/debug"
  local cargo_args=(--locked --profile dev --target "$target" --target-dir "$target_dir")
  # Changes to Calendar, Reminders and Contacts items need both review keys in
  # the driver and in the PIM helper. Without the request, both stay readers.
  local readers="desk-check-only/$head" changes=
  if [ "${CK_DESK_ORGANIZER_CHANGES:-}" = 1 ]; then
    changes="desk-check-only/$head"
  fi
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="$readers" \
    CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION="$changes" \
    cargo build "${cargo_args[@]}" -p cerebellum --features desk-probe --example "$example"
  # desk-probe makes these helpers accept only the desk driver's identifier,
  # never ck-cerebellum's, so the desk pair works only with each other.
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="${changes:+$readers}" \
    CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION="$changes" \
    cargo build "${cargo_args[@]}" -p cerebellum-ability-pim --features desk-probe --bin "$pim"
  cargo build "${cargo_args[@]}" -p cerebellum-ability-fda --features desk-probe --bin "$fda"

  # A shared native dependency can pull desktop frameworks into the readers
  # even when their Cargo trees are unchanged. Check both before signing any.
  local helper
  for helper in "$pim" "$fda"; do
    ./scripts/release/check-helper-image.sh --unsigned "$build_dir/$helper" "${helper##*-}" || return 1
  done

  # Match stage.sh's signing identity, but not the module's identifier: the
  # staged and installed helpers accept only ck-cerebellum, so they refuse
  # this driver. Only the helpers access protected data.
  local IDENTITY="Apple Development: ISMET UFUK ALTINOK (7UX762GU88)"
  local sign_args=(--force --sign "$IDENTITY" --options runtime)
  codesign "${sign_args[@]}" --identifier ckdev-cerebellum-desk "$build_dir/examples/$example"
  codesign "${sign_args[@]}" --identifier "$pim" \
    --entitlements crates/cerebellum-ability-pim/entitlements.plist "$build_dir/$pim"
  codesign "${sign_args[@]}" --identifier "$fda" "$build_dir/$fda"
  for helper in "$pim" "$fda"; do
    ./scripts/release/check-helper-image.sh "$build_dir/$helper" "${helper##*-}" || return 1
  done

  mkdir -p -- "$desk_root"
  mkdir -m 700 -- "$desk_dir"
  cp -- "$build_dir/examples/$example" "$build_dir/$pim" "$build_dir/$fda" "$desk_dir/"
  # Leave one signed driver, in the desk directory the last step removes.
  rm -f -- "$build_dir/examples/$example"
  if [ "${CK_DESK_PIM_NO_WRITES:-}" = 1 ]; then
    printf '\nPIM probe mode: Contacts cache and lock writes are disabled.\n'
  fi
  print_desk_commands "$desk_dir/$example" "$desk_dir/$fda" "$desk_dir"
)

print_desk_commands() {
  local example="$1" fda_path="$2" desk_dir="$3" run
  printf -v run 'CK_DESK_PROBE_APPROVED=1 %q' "$example"
  printf '\nBaseline (if it fails, stop and reset nothing):\n  %s cleanup-check\n' "$run"
  printf '\nSetup (check the prompt attribution and text):\n'
  printf '  %s setup %s\n' "$run" calendar "$run" reminders "$run" contacts
  printf '\nGrant Full Disk Access in System Settings to this file only:\n  %s\n' "$fda_path"
  printf 'Then check status:\n  %s status\n' "$run"
  printf '\nRun choices and read for each token: calendar, reminders, contacts, messages, mail.\n'
  printf 'For example (enter the container label and any requested marker at the hidden prompts):\n'
  printf '  %s choices mail\n  %s read mail\n' "$run" "$run"
  if [ "${CK_DESK_ORGANIZER_CHANGES:-}" = 1 ]; then
    printf '\nTry changes to items (reads and writes this Mac'"'"'s stores). It asks first, works only in\n'
    printf 'a calendar, a list and a group that it creates in an account that syncs with nothing,\n'
    printf 'and removes them. If it reports NOT REMOVED, delete what it names by hand:\n'
    printf '  %s changes\n' "$run"
    printf 'Or for one of them: calendar, reminders, contacts. For example:\n'
    printf '  %s changes reminders\n' "$run"
  fi
  printf '\nAfter the run, if the baseline passed, reset the desk PIM grants:\n'
  printf '  tccutil reset %s ck-cerebellum-pim\n' Calendar Reminders AddressBook
  printf '\nRemove the desk Full Disk Access grant. In System Settings > Privacy & Security >\n'
  printf 'Full Disk Access, select the entry for this file and click the minus button:\n  %s\n' "$fda_path"
  printf 'Or reset it from a terminal (this also clears the grant of any installed\n'
  printf 'ck-cerebellum-fda, which has the same identifier and signer):\n'
  printf '  tccutil reset SystemPolicyAllFiles ck-cerebellum-fda\n'
  printf 'Then verify cleanup:\n  %s cleanup-check\n' "$run"
  printf '\nFinally, delete the desk driver and helpers:\n  rm -rf -- %q\n' "$desk_dir"
}

photoshop_desk_build() (
  local repo="$1" head built target_dir="$1/target/desk-photoshop" example=photoshop_desk_check
  desk_refuse_unless_ready "$repo" || return 1
  head="$(git -C "$repo" rev-parse --verify HEAD)" || return 1
  local desk_dir
  desk_dir="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk/photoshop-${head:0:8}"
  mkdir -p -- "$target_dir"
  built="$target_dir/$example.signed"
  desk_build_example "$repo" "$target_dir" "$example" "$built" \
    CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION || return 1
  desk_sign_and_check "$repo" "$built" ckdev-cerebellum-photoshop-desk || return 1
  (
    cd -- "$repo" &&
      cargo build --locked --target-dir "$target_dir" -p cerebellum-macos \
        --features desk-probe --example disclaim_launch
  ) || return 1
  desk_new_dir "$desk_dir" || return 1
  mv -- "$built" "$desk_dir/$example"
  cp -- "$target_dir/debug/examples/disclaim_launch" \
    "$repo/scripts/desk/run-photoshop-check.sh" "$desk_dir/"
  chmod 700 "$desk_dir/disclaim_launch" "$desk_dir/run-photoshop-check.sh"

  printf '\nSigned desk check: %s\n' "$desk_dir/$example"
  desk_signature_lines "$desk_dir/$example"
  print_photoshop_steps "$desk_dir" "$example"
)

print_photoshop_steps() {
  local desk_dir="$1" example="$2" run
  printf -v run 'CK_DESK_PROBE_APPROVED=1 %q' "$desk_dir/run-photoshop-check.sh"
  printf '\nOnly with the person asked beforehand. Photoshop must be running, behind the\n'
  printf 'other windows. Their documents can stay open. One command does everything:\n'
  printf '  %s\n' "$run"
  printf 'If macOS asks whether %s may control Photoshop, the person clicks\n' "$example"
  printf '"Allow" within two minutes. It ends with a table, and exits with 0 only if\n'
  printf 'everything that it could measure was as expected.\n'
  printf '\nWhile a dialog is open: this waits until somebody opens one, and says when.\n'
  printf '  %s busy\n' "$run"
  printf '\nNot needed for the result, and only before anybody has answered macOS about this\n'
  printf 'copy. For the first one nobody answers, for the second click "Don'"'"'t Allow":\n'
  printf '  %s question\n  %s refused\n' "$run" "$run"
  printf 'Afterwards turn on Photoshop under %s in System Settings >\n' "$example"
  printf 'Privacy & Security > Automation.\n'
  printf '\nEvery row about exports must say "confirmed". Otherwise correct the reply table in\n'
  printf 'crates/cerebellum-macos/src/photoshop/replies.rs before the release key is bound.\n'
  printf 'Record the answers in dictionary.md beside it.\n'
  printf '\nAt the very end, turn Photoshop off again under %s in the\n' "$example"
  printf 'Automation settings. Then delete the check, also the folders of exports that\n'
  printf 'Photoshop never answered:\n'
  printf '  rm -rf -- %q\n' "$desk_dir"
  printf '  find "$TMPDIR" -maxdepth 1 -name '"'"'alfonso-photoshop-export-*'"'"' -exec rm -rf -- {} +\n'
}

# Exercise the build of the Photoshop check with a pretend compiler and signer.
check_photoshop_build() (
  local root="$1/photoshop" output
  export HOME="$1/photoshop-home" CALLS="$1/photoshop-calls"
  export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=left-over
  export CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=left-over
  mkdir -p "$root/scripts/desk" "$HOME" "$1/photoshop-bin"
  cp "$repo_root/scripts/desk/run-photoshop-check.sh" "$root/scripts/desk/"
  uname() { echo Darwin; }
  git() { case "$*" in *rev-parse*) echo 12345678abcdef ;; esac; }
  codesign() { printf 'sign %s\n' "$*" >>"$CALLS"; }
  printf '#!/bin/sh\nexit 0\n' >"$root/scripts/check-placed-hardening.sh"
  # `env` starts the compiler, so a shell function can't take its place.
  cat >"$1/photoshop-bin/cargo" <<'SH'
#!/bin/sh
printf 'mail=%s photoshop=%s\n' "$CEREBELLUM_APP_COMMANDS_REVIEW_REVISION" \
  "$CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION" >>"$CALLS"
while [ "$1" != --target-dir ]; do shift; done
examples="$2/debug/examples"
while [ "$1" != --example ]; do shift; done
mkdir -p "$examples" && : >"$examples/$2"
SH
  chmod +x "$root/scripts/check-placed-hardening.sh" "$1/photoshop-bin/cargo"
  export PATH="$1/photoshop-bin:$PATH"
  output="$(photoshop_desk_build "$root")" || return 1
  if [ "$(head -n 1 "$CALLS")" != 'mail= photoshop=desk-check-only/12345678abcdef' ] ||
    ! grep -q -- '--identifier ckdev-cerebellum-photoshop-desk --entitlements .*/app-commands.entitlements.plist' "$CALLS" ||
    [ ! -f "$HOME/ck-desk/photoshop-12345678/photoshop_desk_check" ]; then
    echo 'not ok - the Photoshop check has the wrong key, signature or place:' >&2
    cat "$CALLS" >&2
    return 1
  fi
  # The folder has all it needs, and what is printed starts it from there.
  local file step desk_dir
  desk_dir="$(cd -P -- "$HOME/ck-desk/photoshop-12345678" && pwd -P)"
  for file in disclaim_launch run-photoshop-check.sh; do
    if [ ! -x "$desk_dir/$file" ]; then
      printf 'not ok - %s is missing in the folder of the Photoshop check\n' "$file" >&2
      return 1
    fi
  done
  for step in '' ' busy' ' question' ' refused'; do
    if [[ "$output" != *"  CK_DESK_PROBE_APPROVED=1 $(printf %q "$desk_dir/run-photoshop-check.sh")$step"$'\n'* ]]; then
      printf 'not ok - the command%s is not printed\n' "$step" >&2
      return 1
    fi
  done
  # A second build of the same commit must not mix with the first.
  if photoshop_desk_build "$root" >/dev/null 2>&1; then
    echo 'not ok - an existing Photoshop check was replaced' >&2
    return 1
  fi
  echo 'ok - the Photoshop check is built with its own key, signed and explained'
)

# Exercise the real ordering with empty files, no compiler or signing identity.
# The image checker has its own native tests; here it can fail at each boundary.
check_signing_order() (
  local root="$1/order" installed="$1/installed" stage expected rc
  local destination="$1/order-home/ck-desk/abilities-12345678"
  export HOME="$1/order-home" CHECK_LOG="$1/signing-order" REFUSE_CHECK
  local keys="$1/review-keys" changes
  unset CK_DESK_PIM_NO_WRITES CK_DESK_ORGANIZER_CHANGES
  mkdir -p "$root/scripts/release" "$HOME" "$installed"
  uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }
  cargo() {
    local dir=target/desk-abilities/aarch64-apple-darwin/debug
    mkdir -p "$dir/examples"
    printf '%s readers=%s changes=%s\n' "${!#}" \
      "${CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION:-}" \
      "${CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION:-}" >>"$keys"
    case "$*" in
      *--example*) : >"$dir/examples/macos_abilities_desk_check" ;;
      *--bin*) : >"$dir/${!#}" ;;
      *) return 2 ;;
    esac
  }
  codesign() {
    local binary="${!#}"
    [ -f "$binary" ] || return 2
    printf 'sign %s\n' "${binary##*/}" >>"$CHECK_LOG"
  }
  cat >"$root/scripts/release/check-helper-image.sh" <<'SH'
#!/usr/bin/env bash
set -eu
stage=signed
if [ "$1" = --unsigned ]; then stage=unsigned; shift; fi
[ "$#" -eq 2 ] && [ -f "$1" ] && [ "${1##*/}" = "ck-cerebellum-$2" ] || exit 2
printf '%s %s\n' "$stage" "$2" >>"$CHECK_LOG"
[ "$REFUSE_CHECK" != "$stage $2" ]
SH
  chmod +x "$root/scripts/release/check-helper-image.sh"
  # Put the successful control last. None of the earlier cases may create
  # the output directory, even if both signatures were already checked.
  for stage in 'unsigned pim' 'unsigned fda' 'signed pim' 'signed fda' 'accept'; do
    REFUSE_CHECK="$stage"
    : >"$CHECK_LOG"
    set +e
    (set -e; build_sign_place "$root" "$installed" 12345678) >/dev/null
    rc=$?
    set -e
    expected='unsigned pim'
    if [ "$stage" != 'unsigned pim' ]; then expected+=$'\nunsigned fda'; fi
    if [[ "$stage" != unsigned* ]]; then
      expected+=$'\nsign macos_abilities_desk_check\nsign ck-cerebellum-pim\nsign ck-cerebellum-fda\nsigned pim'
      if [ "$stage" != 'signed pim' ]; then expected+=$'\nsigned fda'; fi
    fi
    if [ "$(<"$CHECK_LOG")" != "$expected" ]; then
      printf 'not ok - incorrect order at %s:\n' "$stage" >&2
      cat "$CHECK_LOG" >&2
      return 1
    fi
    if [ "$stage" = accept ]; then
      [ "$rc" -eq 0 ] && [ -f "$destination/macos_abilities_desk_check" ] &&
        [ -f "$destination/ck-cerebellum-pim" ] && [ -f "$destination/ck-cerebellum-fda" ] || return 1
    else
      [ "$rc" -eq 1 ] && [ ! -e "$destination" ] || return 1
    fi
    printf 'ok - desk signing order: %s\n' "$stage"
  done

  # The last case above left the output directory, which every build refuses.
  for changes in '' 1; do
    rm -rf -- "$destination"
    : >"$keys"
    (set -e; CK_DESK_ORGANIZER_CHANGES="$changes" build_sign_place "$root" "$installed" 12345678) >/dev/null
    expected='macos_abilities_desk_check readers=desk-check-only/12345678 changes='
    expected+=$'\nck-cerebellum-pim readers= changes=\nck-cerebellum-fda readers= changes='
    if [ "$changes" = 1 ]; then
      local both='readers=desk-check-only/12345678 changes=desk-check-only/12345678'
      expected="macos_abilities_desk_check $both"$'\n'"ck-cerebellum-pim $both"
      expected+=$'\nck-cerebellum-fda readers= changes='
    fi
    if [ "$(<"$keys")" != "$expected" ]; then
      printf 'not ok - review keys with changes=%s:\n' "$changes" >&2
      cat "$keys" >&2
      return 1
    fi
    printf 'ok - desk review keys with changes=%s\n' "${changes:-0}"
  done
)

desk_build_self_test() (
  local scratch_root scratch test_repo installed reached head binary
  mkdir -p "$1/target/scratch"
  scratch_root="$(cd -P -- "$1/target/scratch" && pwd -P)"
  scratch="$(mktemp -d "$scratch_root/desk-build-abilities.XXXXXXXX")"
  trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
  check_signing_order "$scratch"
  check_photoshop_build "$scratch"
  "$repo_root/scripts/desk/test-photoshop-check.sh"
  test_repo="$scratch/checkout"
  installed="$scratch/installed module"
  reached="$scratch/build-called"
  export HOME="$scratch/home" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
  export FLEET_STAGING="$scratch/fleet staging"
  mkdir -- "$test_repo" "$installed" "$HOME" "$FLEET_STAGING"
  git -C "$test_repo" init --quiet --template=
  git -C "$test_repo" -c user.name=Desk -c user.email=desk@example.invalid \
    commit --quiet --allow-empty -m 'Clean desk build fixture'
  head="$(git -C "$test_repo" rev-parse HEAD)"

  build_sign_place() {
    printf '%s\n' "$2" "$3" > "$reached"
  }

  assert_refuses() {
    local expected="$1" diagnostic="$2" rc=0 output
    shift 2
    output="$(desk_build "$test_repo" "$@" 2>&1)" || rc=$?
    if [ "$rc" -ne "$expected" ] || [[ "$output" != *"$diagnostic"* ]] || [ -e "$reached" ]; then
      printf 'not ok - expected %s before build (exit %s): %s\n' "$diagnostic" "$rc" "$output" >&2
      return 1
    fi
    printf 'ok - %s\n' "$diagnostic"
  }

  assert_refuses 2 '<installed module directory>'
  assert_refuses 2 'directory must exist' "$scratch/not installed"

  CK_DESK_PIM_NO_WRITES=1 CK_DESK_ORGANIZER_CHANGES=1 \
    assert_refuses 2 "can't write can't make changes" "$installed"

  touch "$test_repo/untracked"
  assert_refuses 1 'uncommitted changes' "$installed"
  rm -- "$test_repo/untracked"

  touch "$installed/ck-cerebellum-pim"
  assert_refuses 1 'installed helper exists' "$installed"
  rm -- "$installed/ck-cerebellum-pim"
  ln -s missing "$installed/ck-cerebellum-fda"
  assert_refuses 1 'installed helper exists' "$installed"
  rm -- "$installed/ck-cerebellum-fda"

  for binary in ck-cerebellum-pim ck-cerebellum-fda; do
    touch "$FLEET_STAGING/$binary.${head:0:8}" "$FLEET_STAGING/$binary.${head:0:8}.sha256"
  done
  printf 'revision=%s\n' "$head" > "$FLEET_STAGING/ck-cerebellum.current"
  cd -- "$scratch"
  desk_build "$test_repo" 'installed module'
  if [ ! -f "$reached" ]; then
    echo 'not ok - staged cards did not reach the build' >&2
    return 1
  fi
  if [ "$(< "$reached")" != "$installed"$'\n'"$head" ]; then
    printf 'not ok - staged cards reached the build with unexpected directory or HEAD:\n%s\n' "$(< "$reached")" >&2
    return 1
  fi
  echo 'ok - staged cards reach the build with the installed directory and HEAD'
  finished=1
)

repo_root="$(cd -P -- "$(dirname -- "$0")/.." >/dev/null && pwd -P)"
# shellcheck source=lib/fail-closed-exit.sh
source "$repo_root/scripts/lib/fail-closed-exit.sh"
# shellcheck source=lib/desk-apple-events.sh
source "$repo_root/scripts/lib/desk-apple-events.sh"
if [ "$#" -eq 1 ] && [ "$1" = --self-test ]; then
  desk_build_self_test "$repo_root"
elif [ "$#" -eq 1 ] && [ "$1" = --photoshop ]; then
  photoshop_desk_build "$repo_root"
else
  desk_build "$repo_root" "$@"
fi
