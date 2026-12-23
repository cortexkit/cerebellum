#!/usr/bin/env bash
# Prepare the signed abilities rehearsal for the Mac's owner, who controls its privacy grants.
#
# With --photoshop, build instead the attended check of the two Photoshop
# commands (crates/cerebellum/examples/photoshop_desk_check.rs) and print its
# steps. It is signed like the release module, with the same Apple Events
# entitlement, but under its own identifier, so the permission that the person
# gives belongs to the check and never to the installed module. Workers build
# it but never run it.
set -euo pipefail

desk_build() {
  local repo="$1"
  shift
  if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "usage: [CK_DESK_PIM_NO_WRITES=1] $0 <installed module directory>" >&2
    echo "       $0 --photoshop" >&2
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
  CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION="desk-check-only/$head" \
    cargo build "${cargo_args[@]}" -p cerebellum --features desk-probe --example "$example"
  # desk-probe makes these helpers accept only the desk driver's identifier,
  # never ck-cerebellum's, so the desk pair works only with each other.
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
  local desk_dir scratch="/tmp/cereb-desk/photoshop-${head:0:8}"
  desk_dir="$(cd -P -- "$HOME" >/dev/null && pwd -P)/ck-desk/photoshop-${head:0:8}"
  mkdir -p -- "$target_dir"
  built="$target_dir/$example.signed"
  desk_build_example "$repo" "$target_dir" "$example" "$built" \
    CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION || return 1
  desk_sign_and_check "$repo" "$built" ckdev-cerebellum-photoshop-desk || return 1
  desk_new_dir "$desk_dir" || return 1
  mv -- "$built" "$desk_dir/$example"

  printf '\nSigned desk check: %s\n' "$desk_dir/$example"
  desk_signature_lines "$desk_dir/$example"
  desk_note_launcher
  print_photoshop_steps "$desk_dir" "$scratch" "$example"
)

print_photoshop_steps() {
  local desk_dir="$1" scratch="$2" example="$3" run
  printf -v run 'CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME=%q %q %q' \
    "$scratch" "$DESK_DISCLAIM_LAUNCH" "$desk_dir/$example"
  printf '\nOnly with the person present and asked beforehand. Each step prints nothing,\n'
  printf 'writes a log under /tmp/cereb-desk, and exits with 0 if it passed. Read the log\n'
  printf 'before the next step: its LOOK lines are questions for the person. During a step\n'
  printf 'Photoshop must stay behind the terminal.\n'
  printf '\n1. Make the private folder, and start Photoshop without a document:\n'
  printf '  mkdir -p /tmp/cereb-desk && chmod 700 /tmp/cereb-desk && mkdir -m 700 %q\n' "$scratch"
  printf '\n2. macOS asks whether the check may control Photoshop. Nobody answers it until\n'
  printf '   this step has ended, after about 15 seconds:\n  %s question\n' "$run"
  printf '\n3. Click "Don'"'"'t Allow". If the question is gone, start the step first: it asks\n'
  printf '   again and waits two minutes for the click:\n  %s refused\n' "$run"
  printf '\n4. In System Settings > Privacy & Security > Automation, turn on Photoshop under\n'
  printf '   %s. Still without a document:\n  %s none-open\n' "$example" "$run"
  printf '\n5. Write the test documents and open them behind the other windows:\n  %s make\n' "$run"
  printf '  open -g -b com.adobe.Photoshop %q/documents/*/*.psd\n' "$scratch"
  printf '   If Photoshop asks about colour profiles, leave the documents as they are.\n'
  printf '   Then make three more in Photoshop with File > New, and don'"'"'t save them:\n'
  printf '     desk-unsaved: paint something\n'
  printf '     desk-artboards: with Artboards on, then add a second artboard\n'
  printf '     desk-slices: paint something and draw one slice in the middle\n'
  printf '  %s exports\n' "$run"
  printf '\n6. Bring one window of desk-same.psd to the front in Photoshop and run this, then\n'
  printf '   do the same with the other window:\n  %s front\n' "$run"
  printf '\n7. With desk-transparent.psd in front, open Image > Image Size and leave it open.\n'
  printf '   Run this, then cancel the dialog. Do the same once more with an unfinished\n'
  printf '   Edit > Free Transform. A step can take over a minute:\n  %s busy\n' "$run"
  printf '\n8. A read-only folder and a full disk, which is a disk image of 2 MB:\n'
  printf '  mkdir -m 700 %q/full && hdiutil create -size 2m -fs HFS+ -volname desk-full %q/full.dmg\n' \
    "$scratch" "$scratch"
  printf '  hdiutil attach -nobrowse -mountpoint %q/full %q/full.dmg\n' "$scratch" "$scratch"
  printf '  %s folders\n' "$run"
  printf '\nEvery ROW line must say "confirmed". Otherwise correct the reply table in\n'
  printf 'crates/cerebellum-macos/src/photoshop/replies.rs before the release key is bound.\n'
  printf 'Record the answers in dictionary.md beside it.\n'
  printf '\nAfterwards, close the test documents without saving. Turn Photoshop off again\n'
  printf 'under %s in the Automation settings. Then delete the check and its files,\n' "$example"
  printf 'also the folders of exports that Photoshop never answered:\n'
  printf '  hdiutil detach %q/full\n' "$scratch"
  printf '  rm -rf -- %q %q\n' "$desk_dir" "$scratch"
  printf '  find "$TMPDIR" -maxdepth 1 -name '"'"'alfonso-photoshop-export-*'"'"' -exec rm -rf -- {} +\n'
}

# Exercise the build of the Photoshop check with a pretend compiler and signer.
check_photoshop_build() (
  local root="$1/photoshop" output
  export HOME="$1/photoshop-home" CALLS="$1/photoshop-calls"
  export CEREBELLUM_APP_COMMANDS_REVIEW_REVISION=left-over
  export CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION=left-over
  DESK_DISCLAIM_LAUNCH="$HOME/disclaim_launch"
  mkdir -p "$root/scripts" "$HOME" "$1/photoshop-bin"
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
mkdir -p "$2/debug/examples" && : >"$2/debug/examples/photoshop_desk_check"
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
  # Every step of the program is printed, and in the order it needs.
  local step rest="$output"
  for step in question refused none-open make exports front busy folders; do
    if [[ "$rest" != *"photoshop_desk_check $step"$'\n'* ]]; then
      printf 'not ok - the step %s is missing or in the wrong place\n' "$step" >&2
      return 1
    fi
    rest="${rest#*"photoshop_desk_check $step"$'\n'}"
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
  mkdir -p "$root/scripts/release" "$HOME" "$installed"
  uname() { if [ "$1" = -s ]; then echo Darwin; else echo arm64; fi; }
  cargo() {
    local dir=target/desk-abilities/aarch64-apple-darwin/debug
    mkdir -p "$dir/examples"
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
)

desk_build_self_test() (
  local scratch_root scratch test_repo installed reached head binary
  mkdir -p "$1/target/scratch"
  scratch_root="$(cd -P -- "$1/target/scratch" && pwd -P)"
  scratch="$(mktemp -d "$scratch_root/desk-build-abilities.XXXXXXXX")"
  trap 'fail_closed_exit rm -rf -- "$scratch"' EXIT
  check_signing_order "$scratch"
  check_photoshop_build "$scratch"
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
