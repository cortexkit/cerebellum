#!/usr/bin/env bash
# Exercise the live phase runner and lock boundaries with isolated fixtures.
set -uo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$repo_root/scripts/lib/fast-gate-phases.sh"
source "$repo_root/scripts/lib/gate-lock.sh"
source "$repo_root/scripts/lib/fast-gate-plan.sh"
scratch_root="${CARGO_TARGET_DIR:-$repo_root/target}/scratch"
mkdir -p "$scratch_root"
scratch="$(mktemp -d "$scratch_root/fast-gate-test.XXXXXX")"
source "$repo_root/scripts/lib/fail-closed-exit.sh"
trap 'fail_closed_exit rm -rf "$scratch"' EXIT
failures=0
checks=0

check() {
  if [ -n "${FAST_GATE_PHASE_CASE:-}" ] && [ "$1" != "$FAST_GATE_PHASE_CASE" ]; then
    return
  fi
  checks=$((checks + 1))
  if ( "$2" ) >"$scratch/output" 2>&1; then
    echo "SELF-TEST PASSED: $1"
  else
    echo "SELF-TEST FAILED: $1"
    cat "$scratch/output"
    failures=$((failures + 1))
  fi
}

setup_phases() {
  static_dir="$scratch"
  static_pids=()
  static_logs=()
  phase_failed=0
  not_verified=()
}

shell_exit_plan() {
  local plan
  plan="$(plan_for_files 'scripts/lib/new-check.sh' '{"packages": []}')" || return 1
  printf '%s\n' "$plan" | grep -Fxq 'A|shell-exit-traps' || return 1
  plan="$(plan_for_files 'README.md' '{"packages": []}')" || return 1
  if printf '%s\n' "$plan" | grep -Fxq 'A|shell-exit-traps'; then return 1; fi
}

release_script_include_plan() {
  local metadata plan
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  plan="$(cd "$repo_root" && plan_for_files 'scripts/release-build.sh' "$metadata")" || return 1
  if ! grep -Fxq 'T|cerebellum-macos|probe_release_isolation' <<< "$plan"; then
    echo 'scripts/release-build.sh did not select cerebellum-macos:probe_release_isolation'
    return 1
  fi
}

rust_include_plans() (
  local fixture="$scratch/include-plans" metadata plan selected
  mkdir -p "$fixture/fixture/src" "$fixture/fixture/tests/nested" || return 1
  cd "$fixture" && git init -q || return 1
  cat >fixture/src/lib.rs <<'RS'
/* A nested comment /* ends here */, not at include_str!(unknown!()). */
const EXAMPLE: &str = r#"include_bytes!(unknown!())"#;
const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../library.txt"));
RS
  echo 'mod check;' >fixture/tests/nested/main.rs
  cat >fixture/tests/nested/check.rs <<'RS'
const BYTES: &[u8] = include_bytes /* a comment before the bang */ ![
    r#"../../../assets/deleted data.bin"#,
];
RS
  : >fixture/tests/other.rs
  metadata="$(python3 - <<'PY'
import json
from pathlib import Path

root = Path('fixture').resolve()
print(json.dumps({'packages': [{
    'name': 'fixture',
    'manifest_path': str(root / 'Cargo.toml'),
    'targets': [
        {'name': name, 'kind': [kind], 'src_path': str(root / source)}
        for name, kind, source in [
            ('fixture', 'lib', 'src/lib.rs'),
            ('nested', 'test', 'tests/nested/main.rs'),
            ('other', 'test', 'tests/other.rs'),
        ]
    ],
}]}))
PY
)" || return 1

  # A deleted asset must still select the nested target that included it.
  plan="$(plan_for_files 'assets/deleted data.bin' "$metadata")" || return 1
  selected="$(grep -E '^[PLT]\|' <<< "$plan" || :)"
  if [ "$selected" != 'T|fixture|nested' ]; then
    printf 'Expected only the nested target; selected:\n%s\n' "$selected"
    return 1
  fi

  plan="$(plan_for_files 'library.txt' "$metadata")" || return 1
  selected="$(grep -E '^[PLT]\|' <<< "$plan" || :)"
  if [ "$selected" != $'P|fixture\nL|fixture' ]; then
    printf 'Expected only the library target; selected:\n%s\n' "$selected"
    return 1
  fi

  printf '%s\n' 'const UNKNOWN: &str = include_str!(env!("GENERATED_TEST_PATH"));' >fixture/tests/other.rs
  plan="$(plan_for_files 'possibly-generated.txt' "$metadata" 2>"$scratch/include-warning")" || return 1
  selected="$(grep -E '^[PLT]\|' <<< "$plan" || :)"
  if [ "$selected" != $'P|fixture\nL|fixture\nT|fixture|nested\nT|fixture|other' ]; then
    printf 'Expected all tests after an unresolved include; selected:\n%s\n' "$selected"
    return 1
  fi
  grep -F 'cannot resolve include path in fixture/tests/other.rs:1; selecting all tests for fixture' "$scratch/include-warning"
)

browser_source_plan() {
  local metadata plan path
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  for path in crates/cerebellum-browser/src/browser/mod.rs \
    crates/cerebellum-browser/src/browser/nested/module.rs \
    crates/cerebellum-chrome/src/user_browser.rs \
    crates/cerebellum/src/user_browser_session.rs \
    crates/cerebellum-browser/src/browser_session.rs \
    crates/cerebellum-browser/src/browser_launch_native.rs; do
    plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
    if ! grep -Fxq 'T|cerebellum|browser_session_wire' <<< "$plan"; then
      echo "$path did not select browser_session_wire"
      return 1
    fi
  done
}

expect_source_suites() {
  local path="$1" plan actual expected suite
  shift
  plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
  actual="$(grep '^T|cerebellum|' <<< "$plan" || :)"
  expected="$(for suite in "$@"; do printf 'T|cerebellum|%s\n' "$suite"; done | sort)"
  if [ "$actual" != "$expected" ]; then
    printf 'Unexpected cerebellum suites for %s\nExpected:\n%s\nActual:\n%s\n' "$path" "$expected" "$actual"
    return 1
  fi
}

standalone_source_plans() {
  local metadata
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  expect_source_suites crates/cerebellum-browser/src/browser/mod.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it || return 1
  expect_source_suites crates/cerebellum-browser/src/browser_session.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-chrome/src/user_browser_bridge/session.rs \
    bridge_peer_ci browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-ability-service/src/mail_rule_save.rs abilities conformance it || return 1
  local ability_plan path
  for path in crates/cerebellum-ability-service/src/mail_rule_save.rs \
    crates/cerebellum/ability_reviews.rs crates/windows-agent-browser-review.rs; do
    ability_plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
    grep -Fxq 'L|cerebellum-ability-service' <<< "$ability_plan" || return 1
  done
  local agent_data_plan
  for path in crates/cerebellum-agent-data/src/agent_data.rs \
    crates/cerebellum/src/agent_data_wire.rs crates/cerebellum-core/src/scope_key.rs \
    crates/cerebellum/src/agent_data/tests/fixtures/reader/unanswered-import.json; do
    agent_data_plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
    grep -Fxq 'L|cerebellum-agent-data' <<< "$agent_data_plan" || return 1
    grep -Fxq 'L|cerebellum' <<< "$agent_data_plan" || return 1
  done
  expect_source_suites crates/cerebellum/src/doctor.rs conformance doctor doctor_windows it || return 1
  expect_source_suites crates/cerebellum/src/doctor/linux/edit.rs conformance doctor it || return 1
  expect_source_suites crates/cerebellum/src/doctor/windows/manifest.rs conformance doctor_windows it || return 1
  expect_source_suites crates/cerebellum-browser/src/cdp/windows.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it windows_chrome_devtools_pipe || return 1
  expect_source_suites crates/cerebellum-windows/src/devtools_pipe/reader.rs windows_chrome_devtools_pipe || return 1
  expect_source_suites crates/cerebellum-windows/src/writability.rs doctor_windows || return 1
  expect_source_suites crates/cerebellum-windows/src/process_rights.rs windows_closed_program || return 1
  expect_source_suites crates/cerebellum-permissions/src/computer_grants.rs \
    computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it || return 1
  expect_source_suites crates/cerebellum-desktop/src/computer_capability/mod.rs \
    conformance desktop flow_live hardware_observer_health it || return 1
  expect_source_suites crates/cerebellum/src/management.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live || return 1
  expect_source_suites crates/cerebellum-desktop/src/computer_capability/apps/mod.rs \
    conformance desktop flow_live hardware_observer_health it scope_revocation_live || return 1
  expect_source_suites crates/cerebellum-desktop/src/computer_capability/restore/mod.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live hardware_observer_health it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-desktop/src/computer_capability/app_launch/mod.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live hardware_observer_health it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-desktop/src/computer_capability/permission_probe/worker.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live hardware_observer_health it || return 1
  expect_source_suites crates/cerebellum/tests/desktop/release.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live hardware_observer_health it manifest_flag scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-desktop/src/runtime/release/fixtures.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live it manifest_flag scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum/src/terminal_arbiter/desktop_launch.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live hardware_observer_health it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum/src/planes.rs \
    abilities browser_own_golden browser_session_wire browsers computer_grant_store_health conformance desktop durable_permissions flow_live format_floor hardware_observer_health it mail_privacy scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-permissions/src/website_grants/mod.rs \
    browsers conformance flow_live it scope_revocation_live || return 1
  expect_source_suites crates/cerebellum-browser/src/profile/managed/mod.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live format_floor it scope_revocation_live || return 1
  expect_source_suites crates/cerebellum-ability-service/src/ability/managed.rs \
    abilities conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live || return 1
  expect_source_suites crates/cerebellum/src/scope_watch.rs \
    browsers conformance flow_live it registration_live scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-browser/src/login_capture/vault_wire.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it vault_deposit_live || return 1
  expect_source_suites crates/cerebellum/src/manifest.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it manifest_flag registration_live vault_deposit_live || return 1
  expect_source_suites crates/cerebellum-browser/src/profile/mod.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live format_floor it || return 1
  expect_source_suites crates/cerebellum/src/content_named_fixture.rs \
    conformance flow_live it manifest_flag registration_live scope_revocation_live vault_deposit_live || return 1
  expect_source_suites crates/cerebellum/src/new_module.rs conformance it || return 1
  expect_source_suites crates/cerebellum-macos/src/event_tap.rs hardware_observer_health || return 1
  expect_source_suites crates/cerebellum-ability-service/src/ability_helper.rs abilities ability_helper_signing conformance it || return 1
  expect_source_suites crates/cerebellum-ability-service/src/ability_helper/macos.rs abilities ability_helper_signing conformance it || return 1
  expect_source_suites crates/cerebellum-ability-service/src/ability_helper/macos_tests/shared_fixture.rs \
    abilities ability_helper_signing conformance it || return 1
  expect_source_suites crates/cerebellum/tests/ability_helper_signing.rs ability_helper_signing it || return 1
  expect_source_suites crates/cerebellum-permissions/src/test_support/hang_guard.rs \
    ability_helper_signing conformance it mail_privacy photoshop_privacy || return 1
  expect_source_suites crates/cerebellum-macos/src/code_signing.rs ability_helper_signing || return 1
  expect_source_suites crates/cerebellum-macos/src/launch.rs ability_helper_signing it || return 1
  expect_source_suites crates/cerebellum-macos/src/network_sandbox.rs ability_helper_signing || return 1
  expect_source_suites crates/cerebellum-ability/src/helper_server.rs ability_helper_signing || return 1
  expect_source_suites crates/cerebellum-ability/src/helper_server/unix.rs ability_helper_signing || return 1
  expect_source_suites crates/cerebellum-ability/src/ical.rs || return 1
  expect_source_suites crates/cerebellum-core/src/private_fs.rs || return 1
  expect_source_suites crates/cerebellum-core/src/call_queue.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it || return 1
  expect_source_suites crates/cerebellum-core/src/runtime/clock.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum-core/src/thread_entry.rs \
    browser_own_golden browser_session_wire browsers conformance desktop flow_live it scope_revocation_live shutdown_endings || return 1
  expect_source_suites scripts/fast-gate.sh || return 1
  expect_source_suites crates/cerebellum/tests/browsers/person/tool_call.rs \
    browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings || return 1
  expect_source_suites crates/cerebellum/tests/browser_session_wire.rs browser_session_wire it
}

expect_permission_library() {
  if ! { grep -Fxq 'P|cerebellum-permissions' <<< "$2" && grep -Fxq 'L|cerebellum-permissions' <<< "$2" &&
    grep -Fxq 'T|cerebellum-permissions|it' <<< "$2"; }; then
    echo "$1 did not select all tests of cerebellum-permissions"
    return 1
  fi
}

# Inputs of the permission library that live in other crates.
permission_input_plans() {
  local metadata plan path
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  for path in crates/cerebellum/review_keys.rs \
    crates/cerebellum/readers_review_paths.rs \
    crates/cerebellum/resources/public-mail-domains.txt \
    crates/cerebellum/test-vectors/catalog-install-consumers-v1/consumers.json \
    crates/cerebellum/tests/fixtures/elicitation-request-v1/SHA256SUMS \
    crates/cerebellum/tests/vectors/consent-requester-v2/SHA256SUMS \
    crates/cerebellum-core/src/file_replace.rs \
    crates/cerebellum-core/src/runtime/clock.rs \
    crates/cerebellum-permissions/Cargo.toml \
    crates/cerebellum-permissions/build.rs; do
    plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
    expect_permission_library "$path" "$plan" || return 1
    if ! { grep -Fxq 'P|cerebellum' <<< "$plan" && grep -Fxq 'L|cerebellum' <<< "$plan"; }; then
      echo "$path did not select the library tests of cerebellum"
      return 1
    fi
  done
  # Its manifest decides the features of every cerebellum suite.
  plan="$(cd "$repo_root" && plan_for_files crates/cerebellum-permissions/Cargo.toml "$metadata")" || return 1
  grep -Fxq 'T|cerebellum|registration_live' <<< "$plan"
}

extracted_source_plans() {
  local metadata plan row path
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  while read -r path row; do
    expect_source_suites "$path" $row || return 1
    plan="$(cd "$repo_root" && plan_for_files "$path" "$metadata")" || return 1
    grep -Fxq 'P|cerebellum' <<< "$plan" && grep -Fxq 'L|cerebellum' <<< "$plan" || return 1
    if [[ "$path" = crates/cerebellum-core/* ]]; then
      grep -Fxq 'P|cerebellum-core' <<< "$plan" && grep -Fxq 'L|cerebellum-core' <<< "$plan" &&
        grep -Fxq 'T|cerebellum-core|it' <<< "$plan" || return 1
    fi
    if [[ "$path" = crates/cerebellum-permissions/* ]]; then
      expect_permission_library "$path" "$plan" || return 1
    fi
    if [[ "$path" = crates/cerebellum-desktop/* ]]; then
      grep -Fxq 'P|cerebellum-desktop' <<< "$plan" &&
        grep -Fxq 'L|cerebellum-desktop' <<< "$plan" || return 1
    fi
  done <<'EOF'
crates/cerebellum-core/src/artifact_bytes.rs conformance it
crates/cerebellum-core/src/backup_exclusion.rs ability_helper_signing browser_own_golden browser_session_wire browsers conformance flow_live it vault_deposit_live
crates/cerebellum-core/src/consent_ending.rs conformance format_floor it
crates/cerebellum-core/src/file_replace.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum-core/src/peer_route.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy photoshop_privacy registration_live scope_revocation_live vault_deposit_live
crates/cerebellum-core/src/person_wait.rs conformance it registration_live
crates/cerebellum-core/src/wall_time.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings
crates/cerebellum/src/cingulate_daemon.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-ability-service/src/ability/choices.rs abilities conformance it mail_privacy photoshop_privacy
crates/cerebellum-permissions/src/ability_catalog/reader.rs abilities conformance it
crates/cerebellum/src/ability_tests/catalog/service_fixture.rs abilities conformance it
crates/cerebellum-permissions/src/ability_catalog/test_packages.rs abilities conformance it
crates/cerebellum-permissions/src/ability_catalog/reconcile/mod.rs abilities browser_own_golden browser_session_wire browsers conformance desktop flow_live it manifest_flag photoshop_privacy scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/ability_catalog/reconcile/resolve.rs abilities conformance it photoshop_privacy
crates/cerebellum-permissions/src/ability_catalog/reconcile/resolve/packaged.rs abilities conformance it
crates/cerebellum-permissions/src/ability_grants/invocation/commit.rs abilities browser_own_golden browser_session_wire browsers conformance desktop flow_live it mail_privacy photoshop_privacy
crates/cerebellum-permissions/src/ability_grants/tests/invocation.rs abilities browser_own_golden browser_session_wire browsers conformance flow_live it photoshop_privacy
crates/cerebellum-ability-service/src/ability/managed.rs abilities conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-permissions/src/agent_grants/agent_names.rs browser_own_golden browser_session_wire browsers conformance desktop durable_permissions flow_live hardware_observer_health it scope_revocation_live
crates/cerebellum-permissions/src/agent_grants/app_use_approval.rs browser_own_golden browser_session_wire browsers conformance desktop durable_permissions flow_live hardware_observer_health it scope_revocation_live
crates/cerebellum-permissions/src/agent_grants/app_use_approval/operator_confirm.rs browser_own_golden browser_session_wire browsers conformance desktop durable_permissions flow_live hardware_observer_health it scope_revocation_live
crates/cerebellum-permissions/src/agent_grants/app_use_approval/operator_confirm/tests.rs browser_own_golden browser_session_wire browsers conformance desktop durable_permissions flow_live hardware_observer_health it scope_revocation_live
crates/cerebellum-permissions/src/authorization/address_policy.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum-permissions/src/authorization/declined_sites.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum-permissions/src/authorization/keys.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings/every_card_kind.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings/samples.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings/samples/abilities.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings/samples/websites.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/card_recordings/words.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum-permissions/src/cingulate_client/desk/test_support.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-permissions/src/cingulate_client/desk/tests.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-permissions/src/cingulate_client/desk/website/effect.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-permissions/src/cingulate_client/live_call.rs abilities ability_helper_signing bridge_peer_ci browser_own_golden browser_session_wire browsers computer_grant_store_health conformance desktop doctor doctor_windows durable_permissions flow_live format_floor hardware_observer_health it mail_privacy photoshop_privacy manifest_flag registration_live scope_revocation_live shutdown_endings vault_deposit_live windows_chrome_devtools_pipe
crates/cerebellum-permissions/src/computer_grants/approval_settings.rs browsers computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it
crates/cerebellum/src/computer_consent_wire_tests/grants/mod.rs computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it
crates/cerebellum/src/computer_consent_wire_tests/grants/process.rs computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it
crates/cerebellum/src/computer_consent_wire_tests/grants/windows_package_signer.rs computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it
crates/cerebellum-desktop/src/computer_capability/hidden_apps.rs computer_grant_store_health conformance desktop durable_permissions flow_live format_floor hardware_observer_health it
crates/cerebellum-permissions/src/consent_card/offer.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live
crates/cerebellum-permissions/src/consent_drain/answers.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/consent_drain/answers/own_cards.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings
crates/cerebellum/src/consent_drain/tests/passes.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/deleted_fonso/ended.rs browsers conformance it
crates/cerebellum-permissions/src/email_rules.rs browser_own_golden browser_session_wire browsers conformance flow_live it mail_privacy
crates/cerebellum-permissions/src/email_rules/mail_threads.rs abilities conformance it mail_privacy
crates/cerebellum-permissions/src/fleet_permissions/budgets.rs browser_own_golden browser_session_wire browsers conformance desktop flow_live it
crates/cerebellum-permissions/src/fleet_permissions/operations.rs conformance it
crates/cerebellum/src/fleet_permissions/route.rs conformance it
crates/cerebellum-permissions/src/fleet_permissions/tests/choice.rs conformance it
crates/cerebellum/src/fleet_permissions_wire_tests.rs conformance it
crates/cerebellum/src/fleet_permissions_wire_tests/cards/settling.rs conformance it
crates/cerebellum/src/fleet_permissions_wire_tests/operations.rs conformance it
crates/cerebellum/src/restored/mail_tests.rs conformance it
crates/cerebellum-permissions/src/grant_revokes.rs conformance flow_live it
crates/cerebellum-permissions/src/grant_revokes/tests.rs conformance flow_live it
crates/cerebellum-permissions/src/permission_cards.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/grant_revokes/transport.rs conformance flow_live it
crates/cerebellum/src/control/health_tests.rs conformance it
crates/cerebellum-permissions/src/health_sentences.rs browsers conformance it
crates/cerebellum/src/tests/grant_recovery.rs browser_own_golden browser_session_wire browsers conformance durable_permissions flow_live it scope_revocation_live
crates/cerebellum/src/management.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live
crates/cerebellum/src/module_runtime.rs abilities conformance flow_live it
crates/cerebellum/src/module_runtime/revokes.rs conformance flow_live it
crates/cerebellum/src/module_runtime/shared_bus.rs conformance flow_live it
crates/cerebellum-permissions/src/shared_bus.rs conformance flow_live it
crates/cerebellum/src/permission_scope/dispatch.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/permission_scope/dispatch_tests.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/website_access_tests.rs conformance it
crates/cerebellum/src/website_access_tests/removed.rs conformance it
crates/cerebellum-permissions/src/permission_scope/correlations.rs browser_own_golden browser_session_wire browsers conformance flow_live it registration_live scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/permission_scope/key.rs browser_own_golden browser_session_wire browsers conformance flow_live it registration_live scope_revocation_live shutdown_endings
crates/cerebellum-permissions/src/permissions/revoke.rs browser_own_golden browser_session_wire browsers conformance flow_live it
crates/cerebellum/src/terminal_arbiter/permission_tests.rs abilities browser_own_golden browser_session_wire browsers computer_grant_store_health conformance desktop durable_permissions flow_live format_floor it photoshop_privacy scope_revocation_live shutdown_endings
crates/cerebellum/src/durable_formats.rs abilities browser_own_golden browser_session_wire browsers computer_grant_store_health conformance durable_permissions flow_live format_floor it photoshop_privacy scope_revocation_live
crates/cerebellum/src/test_support/live_call.rs abilities browser_own_golden browser_session_wire browsers conformance flow_live format_floor it mail_privacy photoshop_privacy scope_revocation_live
crates/cerebellum-permissions/src/test_support/permission.rs ability_helper_signing conformance it mail_privacy photoshop_privacy
crates/cerebellum-permissions/src/website_grants/mod.rs browsers conformance flow_live it scope_revocation_live
crates/cerebellum-permissions/src/website_grants/website_offer.rs browser_own_golden browser_session_wire browsers conformance flow_live it scope_revocation_live
EOF
  # A core file without a module origin must not select module tests.
  expect_source_suites crates/cerebellum-core/src/private_fs.rs
}

standalone_source_coverage() {
  local metadata plan sources
  metadata="$(cd "$repo_root" && cargo metadata --locked --format-version 1 --no-deps)" || return 1
  sources="$(cd "$repo_root" && git ls-files 'crates/cerebellum/src/*' 'crates/cerebellum-desktop/src/*')" || return 1
  plan="$(cd "$repo_root" && plan_for_files "$sources" "$metadata")" || return 1
  FAST_GATE_PLAN="$plan" python3 - 3< <(printf '%s' "$metadata") <<'PY'
import json
import os
from pathlib import Path

with open(3, encoding='utf-8') as metadata:
    package = next(p for p in json.load(metadata)['packages'] if p['name'] == 'cerebellum')
tests = Path(package['manifest_path']).parent / 'tests'
standalone = {t['name'] for t in package['targets']
              if 'test' in t['kind'] and Path(t['src_path']).parent == tests}
selected = {line.split('|')[2] for line in os.environ['FAST_GATE_PLAN'].splitlines()
            if line.startswith('T|cerebellum|')}
# format_floor already runs unconditionally in the Linux half.
missing = standalone - selected - {'format_floor'}
assert not missing, f'standalone binaries without a source-area rule: {sorted(missing)}'
PY
}

reused_pid_lock() {
  local lock="$scratch/reused-pid.lock"
  mkdir "$lock" || return 1
  printf '%s\n' "$$" > "$lock/holder"
  printf '%s\n' 'unrelated-process-start' > "$lock/start-time"
  acquire_gate_lock "$lock" || return 1
  [ "$(cat "$lock/holder")" = "$$" ]
}

live_pid_lock() {
  local lock="$scratch/live-pid.lock" status
  acquire_gate_lock "$lock" || return 1
  bash -c 'source "$1"; acquire_gate_lock "$2"' _ \
    "$repo_root/scripts/lib/gate-lock.sh" "$lock" 9>&-
  status=$?
  [ "$status" -eq 2 ] &&
    [ "$(cat "$lock/holder")" = "$$" ]
}

concurrent_gate_lock() {
  local lock="$scratch/concurrent.lock" holder_pid ready status
  mkfifo "$scratch/lock-ready" "$scratch/lock-hold" || return 1
  bash -c 'source "$1"; acquire_gate_lock "$2" || { echo failed >"$3"; exit 1; }; echo ready >"$3"; read -r line <"$4"' _ \
    "$repo_root/scripts/lib/gate-lock.sh" "$lock" "$scratch/lock-ready" "$scratch/lock-hold" &
  holder_pid=$!
  trap "kill -KILL $holder_pid 2>/dev/null; wait $holder_pid 2>/dev/null" EXIT
  read -r ready <"$scratch/lock-ready"
  [ "$ready" = ready ] || return 1
  acquire_gate_lock "$lock"
  status=$?
  [ "$status" -eq 2 ] || return 1
  kill -KILL "$holder_pid" || return 1
  wait "$holder_pid" 2>/dev/null || true
  trap - EXIT
  # No cleanup ran in the killed gate, and its pid record remains on disk.
  [ "$(cat "$lock/holder")" = "$holder_pid" ] || return 1
  acquire_gate_lock "$lock"
}

inherited_gate_lock() {
  local lock="$scratch/inherited.lock" child_pid ready status
  acquire_gate_lock "$lock" || return 1
  mkfifo "$scratch/child-ready" "$scratch/child-hold" || return 1
  bash -c 'echo ready >"$1"; read -r line <"$2"' _ \
    "$scratch/child-ready" "$scratch/child-hold" &
  child_pid=$!
  trap "kill -KILL $child_pid 2>/dev/null; wait $child_pid 2>/dev/null" EXIT
  read -r ready <"$scratch/child-ready"
  [ "$ready" = ready ] || return 1
  exec 9>&-
  acquire_gate_lock "$lock"
  status=$?
  [ "$status" -eq 2 ] || return 1
  kill -KILL "$child_pid" || return 1
  wait "$child_pid" 2>/dev/null || true
  trap - EXIT
  acquire_gate_lock "$lock"
}

leaked_test_descendant_lock() {
  local lock="$scratch/leaked-test.lock" fixture="$scratch/leaked-test" child_pid ready status
  mkdir -p "$fixture/src" || return 1
  mkfifo "$fixture/ready" "$fixture/hold" || return 1
  cat >"$fixture/Cargo.toml" <<'TOML'
[package]
name = "gate-lock-fixture"
version = "0.0.0"
edition = "2021"
[workspace]
[lib]
doctest = false
TOML
  cat >"$fixture/src/lib.rs" <<'RS'
#[test]
fn leave_a_descendant() {
    use std::process::{Command, Stdio};
    let child = Command::new("bash")
        .args(["-c", "echo ready >\"$DESCENDANT_READY\"; read -r line <\"$DESCENDANT_HOLD\""])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().unwrap();
    std::fs::write(std::env::var("DESCENDANT_PID").unwrap(), child.id().to_string()).unwrap();
}
RS
  acquire_gate_lock "$lock" || return 1
  DESCENDANT_PID="$fixture/pid" DESCENDANT_READY="$fixture/ready" DESCENDANT_HOLD="$fixture/hold" \
    "$repo_root/scripts/lib/gate-cargo-test.sh" --offline --manifest-path "$fixture/Cargo.toml" \
      --target-dir "$fixture/target"
  status=$?
  child_pid="$(cat "$fixture/pid")" || return 1
  trap "kill -KILL $child_pid 2>/dev/null || true" EXIT
  [ "$status" -eq 0 ] || return 1
  read -r ready <"$fixture/ready"
  [ "$ready" = ready ] && kill -0 "$child_pid" || return 1
  exec 9>&-
  # Cargo has exited, but the deliberately leaked test descendant is alive.
  # It must not prevent the next gate from acquiring the same lease.
  acquire_gate_lock "$lock"
}

failing_concurrent_phase() {
  setup_phases
  fail() { echo 'whole failing output'; return 19; }
  pass() { echo 'whole passing output'; }
  start_static_phase 'planted failing concurrent phase' fail
  start_static_phase 'passing concurrent control' pass
  run_serial_phase 'passing serial control' pass
  wait_static_phases >"$scratch/joined"
  if finish_gate >"$scratch/verdict" 2>&1; then return 1; fi
  grep -Fxq '==> FAIL: planted failing concurrent phase (exit 19)' "$scratch/joined" &&
    grep -Fxq 'whole failing output' "$scratch/joined" &&
    grep -Fq '==> PASS: passing concurrent control' "$scratch/joined" &&
    grep -Fq 'FAST GATE FAILED:' "$scratch/verdict"
}

concurrent_order() {
  setup_phases
  mkfifo "$scratch/ready" "$scratch/ack"
  static_work() {
    echo ready >"$scratch/ready"
    read -r reply <"$scratch/ack"
    echo "static $reply"
  }
  serial_work() {
    read -r ready <"$scratch/ready"
    echo "$ready" >"$scratch/ack"
    echo 'serial complete'
  }
  start_static_phase 'static rendezvous' static_work
  run_serial_phase 'serial rendezvous' serial_work >"$scratch/serial"
  wait_static_phases >"$scratch/joined"
  grep -Fxq 'serial complete' "$scratch/serial" &&
    grep -Fxq 'static ready' "$scratch/joined" &&
    ! grep -q 'static rendezvous' "$scratch/serial" &&
    finish_gate
}

unreadable_process_table() {
  setup_phases
  uname() { echo Darwin; }
  process_table_readable() { return 1; }
  configure_lib_tests
  [ "${lib_test_options[*]}" = '-- --skip launch_recovery_clear' ] || return 1
  finish_gate >"$scratch/verdict"
  [ "$(head -n 1 "$scratch/verdict")" = 'NOT VERIFIED: launch_recovery_clear (process table unreadable here)' ] &&
    [ "$(tail -n 1 "$scratch/verdict")" = 'FAST GATE PASSED: every selected phase that ran is green; see the NOT VERIFIED lines above' ]
}

readable_process_table() {
  setup_phases
  uname() { echo Darwin; }
  process_table_readable() { return 0; }
  configure_lib_tests
  [ "${#lib_test_options[@]}" -eq 0 ] && [ "${#not_verified[@]}" -eq 0 ]
}

linux_mode() {
  uname() { echo Linux; }
  require_part_host linux && ! require_part_host mac || return 1
  base=fixture
  ck() { printf '%s\n' "$@" >"$scratch/argv"; }
  run_linux_part
  grep -Fxq linux "$scratch/argv" && grep -Fxq -- --part "$scratch/argv" &&
    grep -Fxq fixture "$scratch/argv"
}

windows_clippy_targets() {
  # Execute fast-gate.sh's Linux block with Cargo recorded, not run, so the
  # assertion checks dispatched arguments rather than printed phase labels.
  python3 - "$repo_root/scripts/fast-gate.sh" "$scratch/windows-clippy-calls" <<'PY'
from pathlib import Path
import subprocess
import sys

source = Path(sys.argv[1]).read_text()
start = source.index('if [ "$part" = linux ]; then\n')
end = source.index('\nif [ "$part" = mac ]', start)
fixture = r'''
set -eu
part=linux
packages=(cerebellum)
not_verified=()
start_static_phase() { :; }
run_serial_phase() { shift; if [ "$1" = cargo ]; then "$@"; fi; }
cargo() { printf '%s\n' "$*" >>"$CALL_LOG"; }
rustc() { printf '%s\n' "$ARM_LIBDIR"; }
'''
subprocess.run(['bash', '-c', 'CALL_LOG="$1"\nARM_LIBDIR="$2"\n' + fixture + source[start:end],
                'windows-clippy-fixture', sys.argv[2], str(Path(sys.argv[2]).parent)], check=True)
calls = Path(sys.argv[2]).read_text().splitlines()
assert 'clippy --locked --workspace --all-targets --target x86_64-pc-windows-gnu --quiet -- -D warnings' in calls, calls
assert 'clippy --locked --workspace --target aarch64-pc-windows-gnullvm --quiet -- -D warnings' in calls, calls
Path(sys.argv[2]).unlink()
missing = subprocess.run(['bash', '-c', 'CALL_LOG="$1"\nARM_LIBDIR="$2"\n' + fixture + source[start:end] + '\nprintf "SUMMARY %s\\n" "${not_verified[@]}"',
                         'windows-clippy-fixture', sys.argv[2], str(Path(sys.argv[2]).parent / 'not-installed')],
                         check=True, text=True, capture_output=True)
calls = Path(sys.argv[2]).read_text().splitlines()
assert any('--target x86_64-pc-windows-gnu ' in call for call in calls), calls
assert not any('aarch64' in call for call in calls), calls
assert 'NOT VERIFIED: aarch64-pc-windows-gnullvm not installed' in missing.stdout, missing.stdout
assert 'SUMMARY aarch64-pc-windows-gnullvm not installed' in missing.stdout, missing.stdout
PY
}

mac_mode() {
  uname() { echo Darwin; }
  require_part_host mac && ! require_part_host linux || return 1
  packages=(cerebellum cerebellum-ability cerebellum-ability-service cerebellum-agent-data cerebellum-core cerebellum-computer cerebellum-desktop cerebellum-macos cerebellum-native-host cerebellum-permissions)
  lib_packages=(cerebellum cerebellum-ability cerebellum-ability-service cerebellum-agent-data cerebellum-core cerebellum-computer cerebellum-desktop cerebellum-macos cerebellum-permissions)
  suites=(cerebellum-core:it cerebellum:it cerebellum-ability:model cerebellum-macos:preview_hide)
  select_mac_plan
  [ "${packages[*]}" = 'cerebellum cerebellum-ability cerebellum-ability-service cerebellum-agent-data cerebellum-computer cerebellum-desktop cerebellum-macos cerebellum-native-host cerebellum-permissions' ] || return 1
  [ "${lib_packages[*]}" = 'cerebellum cerebellum-ability cerebellum-ability-service cerebellum-agent-data cerebellum-computer cerebellum-desktop cerebellum-macos cerebellum-permissions' ] || return 1
  [ "${suites[*]}" = 'cerebellum:it cerebellum-ability:model cerebellum-macos:preview_hide' ] || return 1
  packages=(cerebellum-linux)
  lib_packages=(cerebellum-core)
  suites=(cerebellum-core:it)
  select_mac_plan
  [ "${#packages[@]}" -eq 0 ] && [ "${#lib_packages[@]}" -eq 0 ] && [ "${#suites[@]}" -eq 0 ]
}

mac_remote_dispatch() {
  base=fixture
  repo_root="$scratch/fake-root"
  ck() { printf '%s\n' "$@" >"$scratch/argv"; }
  run_mac_remote_part
  # The VM is fixed-size and offline: platform macos, a 60 min timeout to fit
  # a cold full-half run, no --vcpus, no --net.
  grep -Fxq -- --platform "$scratch/argv" && grep -Fxq macos "$scratch/argv" && \
    grep -Fxq -- --timeout "$scratch/argv" && grep -Fxq 3600 "$scratch/argv" && \
    grep -Fxq -- --part "$scratch/argv" && grep -Fxq mac "$scratch/argv" && \
    grep -Fxq -- --vm "$scratch/argv" && grep -Fxq fixture "$scratch/argv" && \
    ! grep -Fxq -- --vcpus "$scratch/argv" && ! grep -Fxq -- --net "$scratch/argv"
}

mac_remote_queue() {
  local expected actual
  base=fixture
  repo_root="$scratch/fake root"
  ck() {
    printf '%s\n' "$@" >>"$scratch/mac-queue"
    return "$expected"
  }
  # A previous dispatcher slept between submissions. Keep this test local
  # and immediate even if that retry loop returns.
  sleep() { echo 'unexpected retry' >>"$scratch/mac-queue"; }
  for expected in 0 101 200 201 202 203 204; do
    : >"$scratch/mac-queue"
    actual=0
    run_mac_remote_part || actual=$?
    if [ "$actual" != "$expected" ]; then
      echo "Mac job exit $expected became $actual"
      return 1
    fi
    python3 - "$scratch/mac-queue" "$repo_root" <<'PY' || return 1
from pathlib import Path
import sys

args = Path(sys.argv[1]).read_text().splitlines()
assert args == ["motor", "run", "--platform", "macos", "--queue-wait", "10800",
                "--timeout", "3600", "--cwd", sys.argv[2], "--",
                "./scripts/fast-gate.sh", "--part", "mac", "--vm", "--base", "fixture"], args
PY
  done
}

remote_vm_arg_validation() {
  local args status
  for args in '--part linux --vm' '--part linux --remote' '--remote' '--vm' '--part mac --remote --vm'; do
    # shellcheck disable=SC2086
    "$repo_root/scripts/fast-gate.sh" $args --base HEAD >"$scratch/argv" 2>&1
    status=$?
    [ "$status" -eq 2 ] || { echo "wrong exit $status for: $args"; return 1; }
    grep -Fq 'usage:' "$scratch/argv" || { echo "no usage for: $args"; return 1; }
  done
}

vm_local_only_predicate() {
  local suite
  for suite in cerebellum-macos:preview_hide cerebellum-macos:cursor_hide \
      cerebellum-macos:cursor_motion cerebellum-macos:source_rect_pattern; do
    is_vm_local_only_suite "$suite" || { echo "not deferred: $suite"; return 1; }
  done
  ! is_vm_local_only_suite cerebellum-macos:it || return 1
  ! is_vm_local_only_suite cerebellum:it || return 1
  ! is_vm_local_only_suite cerebellum-computer:it || return 1
}

combined_mode() {
  uname() { echo Darwin; }
  base=HEAD
  run_linux_part() { echo 'linux whole log'; return 200; }
  run_mac_part() { echo 'mac whole log'; }
  if run_combined_gate >"$scratch/combined" 2>&1; then return 1; fi
  python3 - "$scratch/combined" <<'PY'
from pathlib import Path
import sys
log = Path(sys.argv[1]).read_text()
assert log.index('linux whole log') < log.index('mac whole log')
assert '==> FAIL: Linux half (ck motor run) (exit 200)' in log
assert '==> PASS: macOS half (local)' in log
assert "git rev-parse origin/main" in log and "--part linux --base <commit>" in log
assert 'FAST GATE FAILED:' in log
PY
}

combined_skip() {
  uname() { echo Darwin; }
  base=HEAD
  run_linux_part() { fixture_fingerprint a; echo linux; }
  run_mac_part() { fixture_fingerprint a; echo 'NOT VERIFIED: launch_recovery_clear (process table unreadable here)'; }
  run_combined_gate >"$scratch/combined" 2>&1 || return 1
  [ "$(tail -n 1 "$scratch/combined")" = 'FAST GATE PASSED: every selected phase that ran is green; see the NOT VERIFIED lines above' ]
}

fixture_fingerprint() {
  python3 - "$1" <<'PY'
import sys
print('FAST GATE FINGERPRINT: head=' + '0' * 40 + ' base=' + '1' * 40 +
      ' diff=' + sys.argv[1] * 64 + ' untracked=' + '2' * 64)
PY
}

# These fixtures check macOS phase order and the exclusion of window-server
# tests in a VM. Test-support filtering and the file-size scan need a real workspace.
stub_workspace_checks() {
  local script
  printf '%s\n' 'run_test_support_checks() { return 0; }' >"$1/scripts/lib/test-support-gate.sh" || return 1
  for script in file-size-check.test.sh file-size-check.sh; do
    printf '#!/usr/bin/env bash\nexit 0\n' >"$1/scripts/$script" &&
      chmod +x "$1/scripts/$script" || return 1
  done
}

mac_clippy_pipeline() (
  local fixture="$scratch/mac-fixture" calls="$scratch/mac-cargo.calls"
  local phase log gate_status reply
  parser_pipes_open=0 parser_release_sent=0

  close_parser_pipes() {
    exec 6>&- 7>&-
    parser_pipes_open=0
  }

  cleanup_skip_parser() {
    if [ "$parser_pipes_open" -eq 1 ]; then
      # On failure, a single line fits in the otherwise empty release pipe.
      # Do not wait for a reply: the parser's own read also has a deadline.
      if [ "$parser_release_sent" -eq 0 ]; then
        printf 'abort\n' >&6 || true
      fi
      close_parser_pipes
    fi
  }
  trap 'fail_closed_exit cleanup_skip_parser' EXIT

  pipeline_failure() {
    printf 'mac_clippy_pipeline: %s: %s (check status %s; gate status %s)\n' \
      "$phase" "$2" "$1" "$gate_status" >&2
    # Show the start and end of fixture-only files, escaping terminal controls.
    python3 - "$calls" "$log" >&2 <<'PY'
import sys

for label, path in zip(('stub Cargo calls', 'fixture output'), sys.argv[1:]):
    print(f'{label}:')
    try:
        with open(path, 'rb') as file:
            data = file.read(1537)
            if len(data) > 1536:
                file.seek(-1024, 2)
                data = data[:512] + b'\n[... truncated ...]\n' + file.read(1024)
    except OSError as error:
        print(f'  unavailable (errno {error.errno})')
        continue
    lines = data.splitlines() or [b'<empty>']
    if len(lines) > 20:
        lines = lines[:8] + [b'[... lines omitted ...]'] + lines[-12:]
    for line in lines:
        print(f'  {line!r}')
PY
    exit 1
  }

  prepare_fixture_phase() {
    phase="$1" log="$scratch/$2"
    gate_status=not-run
    : >"$log" || pipeline_failure "$?" 'open the fixture output log'
    : >"$calls" || pipeline_failure "$?" 'reset the Cargo call log'
  }

  run_fixture_gate() {
    gate_status=0
    FIXTURE_CLIPPY_STATUS="${1:-0}" ./scripts/fast-gate.sh --part mac --base HEAD >"$log" 2>&1 || gate_status=$?
  }

  expect_metadata_only() {
    cmp -s "$calls" - <<< 'metadata --locked --format-version 1 --no-deps' ||
      pipeline_failure "$?" 'expected exactly one Cargo metadata call'
  }

  prepare_fixture_phase 'fixture setup' mac-setup
  {
    mkdir -p "$fixture/scripts/lib" "$fixture/bin" \
      "$fixture/crates/cerebellum/src" "$fixture/crates/cerebellum/tests" \
      "$fixture/crates/cerebellum-linux/src" "$fixture/crates/cerebellum-linux/tests" &&
    cp "$repo_root/scripts/fast-gate.sh" "$fixture/scripts/" &&
    cp "$repo_root/scripts/lib/fast-gate-phases.sh" \
      "$repo_root/scripts/lib/fast-gate-plan.sh" \
      "$repo_root/scripts/lib/desk-test-report.sh" \
      "$repo_root/scripts/lib/gate-lock.sh" \
      "$repo_root/scripts/lib/fail-closed-exit.sh" \
      "$repo_root/scripts/lib/fail-closed-exit.test.sh" \
      "$repo_root/scripts/lib/fail-closed-exit-scan.py" \
      "$repo_root/scripts/lib/gate-cargo-test.sh" \
      "$repo_root/scripts/lib/fast-gate-fingerprint.py" \
      "$repo_root/scripts/lib/process-table-probe.py" "$fixture/scripts/lib/" &&
    stub_workspace_checks "$fixture" &&
    printf '#!/usr/bin/env bash\necho Darwin\n' >"$fixture/bin/uname" &&
    cat >"$fixture/bin/cargo" <<'SH' &&
#!/usr/bin/env bash
if [ "${1:-}" = --config ]; then shift 2; fi
printf '%s\n' "$*" >>"$CALL_LOG"
case "$1" in
  metadata) printf '%s\n' "$FIXTURE_METADATA" ;;
  clippy) exit "${FIXTURE_CLIPPY_STATUS:-0}" ;;
  test)
    case " $* " in
      ' test --locked -p cerebellum --lib '*) echo 'test planted_skip ... SKIPPED: fixture reason' ;;
      # Live desk checks write directly to stderr to bypass libtest's capture.
      *' --test it '*) echo 'test fixture_window ... SKIPPED: no display' >&2 ;;
    esac
    echo 'test result: ok. 1 passed; 0 failed' ;;
esac
SH
    cat >>"$fixture/scripts/lib/desk-test-report.sh" <<'SH' &&

# Keep the first parser alive after the gate sees EOF. Only this invocation
# can acknowledge the release; subsequent calls only run the real parser.
eval "fixture_$(declare -f desk_skip_lines)"
desk_skip_lines() {
  fixture_desk_skip_lines "$@" || return
  [ ! -e "$MAC_SKIP_READY" ] || return 0
  local request
  : >"$MAC_SKIP_READY" || return
  exec 1>&-
  IFS= read -r -t 60 request <&6 || return
  case "$request" in
    release) printf 'released\n' >&7 ;;
    abort) return 0 ;;
    *) return 1 ;;
  esac
}
SH
    chmod +x "$fixture/bin/cargo" "$fixture/bin/uname" &&
    printf 'fixture\n' >"$fixture/crates/cerebellum/src/lib.rs" &&
    printf 'fixture\n' >"$fixture/crates/cerebellum-linux/src/lib.rs" &&
    : >"$fixture/crates/cerebellum/tests/it.rs" &&
    : >"$fixture/crates/cerebellum-linux/tests/it.rs" &&
    cd "$fixture" && git init -q && git config user.email fixture@example.invalid &&
    git config user.name fixture && git add . && git -c commit.gpgsign=false commit -qm fixture
  } >"$log" 2>&1 || pipeline_failure "$?" 'prepare the stub workspace'

  export CALL_LOG="$calls" PATH="$fixture/bin:$PATH" CARGO_TARGET_DIR="$scratch/mac-fixture-target"
  FIXTURE_METADATA="$(python3 - 2>>"$log" <<'PY'
from pathlib import Path
import json

def package(name):
    root = Path('crates', name).resolve()
    return {'name': name, 'manifest_path': str(root / 'Cargo.toml'), 'targets': [
        {'name': name, 'kind': ['lib'], 'src_path': str(root / 'src/lib.rs')},
        {'name': 'it', 'kind': ['test'], 'src_path': str(root / 'tests/it.rs')},
    ]}

print(json.dumps({'packages': [
    package(name) for name in ('cerebellum', 'cerebellum-linux')]}))
PY
)" || pipeline_failure "$?" 'generate stub Cargo metadata'
  export FIXTURE_METADATA

  prepare_fixture_phase 'Mac lint/build/test order' mac-pipeline
  { printf 'changed\n' >crates/cerebellum/src/lib.rs &&
    printf 'changed\n' >crates/cerebellum/tests/it.rs; } 2>>"$log" || pipeline_failure "$?" 'plant shared Rust edits'
  export MAC_SKIP_READY="$scratch/mac-skip-ready"
  mkfifo "$scratch/mac-skip-release" "$scratch/mac-skip-ack" 2>>"$log" ||
    pipeline_failure "$?" 'create the skip parser handshake pipes'
  # Reserve fds 6 and 7 for the mock gate and its parser. Neither gate helper
  # uses them, and fd 9 remains exclusively the real Cargo target lock.
  { exec 6<>"$scratch/mac-skip-release" 7<>"$scratch/mac-skip-ack"; } 2>>"$log" ||
    pipeline_failure "$?" 'open the skip parser handshake pipes'
  parser_pipes_open=1
  run_fixture_gate
  [ "$gate_status" -eq 0 ] || pipeline_failure 1 'expected the gate to pass'
  [ -f "$MAC_SKIP_READY" ] || pipeline_failure 1 'skip parser did not enter the pause'
  grep -Fxq 'NOT VERIFIED: library tests: test planted_skip ... SKIPPED: fixture reason' "$log" ||
    pipeline_failure "$?" 'missing planted library skip'
  python3 - "$log" 2>>"$log" <<'PY' || pipeline_failure "$?" 'integration test skip lost from summary'
from pathlib import Path
import sys
log = Path(sys.argv[1]).read_text().splitlines()
skip = 'test fixture_window ... SKIPPED: no display'
assert log.count(skip) == 1, 'fixture did not emit the integration test skip'
assert log.count('NOT VERIFIED: cerebellum:it: ' + skip) == 1, 'integration test skip lost from summary'
assert log[-1].startswith('FAST GATE PASSED: every selected phase that ran is green;')
PY
  python3 - "$calls" >>"$log" 2>&1 <<'PY' || pipeline_failure "$?" 'expected Mac Clippy, probe Clippy, probe build, then library tests'
from pathlib import Path
import sys
calls = Path(sys.argv[1]).read_text().splitlines()
lint = calls.index('clippy --locked -p cerebellum --all-targets -- -D warnings')
probe = calls.index('clippy --locked -p cerebellum --example app_use_desk_probe --features desk-probe -- -D warnings')
probe_lib = calls.index('test --locked -p cerebellum --features desk-probe --lib --no-run')
probe_rules = calls.index('test --locked -p cerebellum-permissions --features desk-probe --lib --no-run')
probe_desktop = calls.index('test --locked -p cerebellum-desktop --features desk-probe --lib --no-run')
tests = next(i for i, line in enumerate(calls) if line.startswith('test --locked -p cerebellum --lib'))
if not lint < probe < probe_lib < probe_rules < probe_desktop < tests:
    sys.exit(f'Cargo call indexes: Mac Clippy={lint}, probe Clippy={probe}, probe build={probe_lib}, rules probe build={probe_rules}, desktop probe build={probe_desktop}, tests={tests}')
PY

  prepare_fixture_phase 'Linux-only exclusion' mac-linux-only
  { printf 'fixture\n' >crates/cerebellum/src/lib.rs &&
    : >crates/cerebellum/tests/it.rs &&
    printf 'changed\n' >crates/cerebellum-linux/src/lib.rs; } 2>>"$log" || pipeline_failure "$?" 'plant a Linux-only Rust edit'
  run_fixture_gate
  [ "$gate_status" -eq 0 ] || pipeline_failure 1 'expected the gate to pass'
  expect_metadata_only
  printf 'release\n' >&6 || pipeline_failure "$?" 'release the first skip parser'
  parser_release_sent=1
  IFS= read -r -t 5 reply <&7 || pipeline_failure "$?" 'did not receive the skip parser acknowledgement'
  [ "$reply" = released ] || pipeline_failure 1 'unexpected skip parser acknowledgement'
  close_parser_pipes

  prepare_fixture_phase 'scripts-only EXIT scan' mac-script-check
  { printf 'fixture\n' >crates/cerebellum-linux/src/lib.rs &&
    printf '# scripts-only change\n' >scripts/new.sh; } 2>>"$log" || pipeline_failure "$?" 'plant a clean script edit'
  run_fixture_gate
  [ "$gate_status" -eq 0 ] || pipeline_failure 1 'expected the gate to pass'
  grep -Fq 'PASS: nounset scripts fail closed on EXIT' "$log" || pipeline_failure "$?" 'missing EXIT scan pass'
  expect_metadata_only

  prepare_fixture_phase 'unguarded EXIT refusal' mac-script-refusal
  printf 'set -u\ntrap ":" EXIT\n' 2>>"$log" >scripts/new.sh || pipeline_failure "$?" 'plant an unguarded EXIT trap'
  run_fixture_gate
  [ "$gate_status" -ne 0 ] || pipeline_failure 1 'expected the gate to refuse the script'
  grep -Fq 'scripts/new.sh:' "$log" || pipeline_failure "$?" 'refusal did not name scripts/new.sh'

  prepare_fixture_phase 'Mac lint refusal' mac-lint-failure
  { rm scripts/new.sh &&
    printf 'changed\n' >crates/cerebellum/src/lib.rs; } 2>>"$log" || pipeline_failure "$?" 'restore the shared Rust edit'
  run_fixture_gate 31
  [ "$gate_status" -ne 0 ] || pipeline_failure 1 'expected the gate to fail on Clippy'
  local match_status=0
  grep -q -e '^test ' -e 'desk-probe' "$calls" || match_status=$?
  [ "$match_status" -eq 1 ] || pipeline_failure "$match_status" 'expected no Cargo test or desk-probe call after Clippy failed'
  grep -Fq '(macOS) (exit 31)' "$log" || pipeline_failure "$?" 'Clippy exit 31 was not reported'
  finished=1
)

mac_vm_pipeline() {
  local fixture="$scratch/mac-vm-fixture" calls="$scratch/mac-vm-calls" status
  mkdir -p "$fixture/scripts/lib" "$fixture/bin" \
    "$fixture/crates/cerebellum-macos/src" "$fixture/crates/cerebellum-macos/tests"
  cp "$repo_root/scripts/fast-gate.sh" "$fixture/scripts/"
  cp "$repo_root/scripts/lib/fast-gate-phases.sh" \
    "$repo_root/scripts/lib/fast-gate-plan.sh" \
    "$repo_root/scripts/lib/desk-test-report.sh" \
    "$repo_root/scripts/lib/gate-lock.sh" \
    "$repo_root/scripts/lib/fail-closed-exit.sh" \
    "$repo_root/scripts/lib/gate-cargo-test.sh" \
    "$repo_root/scripts/lib/fast-gate-fingerprint.py" \
    "$repo_root/scripts/lib/process-table-probe.py" "$fixture/scripts/lib/"
  stub_workspace_checks "$fixture" || return 1
  printf '#!/usr/bin/env bash\necho Darwin\n' >"$fixture/bin/uname"
  cat >"$fixture/bin/cargo" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = --config ]; then shift 2; fi
printf '%s\n' "$*" >>"$CALL_LOG"
case "$1" in
  metadata) printf '%s\n' "$FIXTURE_METADATA" ;;
  clippy) exit "${FIXTURE_CLIPPY_STATUS:-0}" ;;
  test) echo 'test result: ok. 1 passed; 0 failed' ;;
esac
SH
  chmod +x "$fixture/bin/cargo" "$fixture/bin/uname"
  printf 'fixture\n' >"$fixture/crates/cerebellum-macos/src/lib.rs"
  printf 'fixture\n' >"$fixture/crates/cerebellum-macos/tests/preview_hide.rs"
  (
    cd "$fixture" || exit 1
    git init -q && git config user.email fixture@example.invalid && git config user.name fixture || exit 1
    git add . && git -c commit.gpgsign=false commit -qm fixture || exit 1
    export CALL_LOG="$calls" PATH="$fixture/bin:$PATH" CARGO_TARGET_DIR="$scratch/mac-vm-fixture-target"
    FIXTURE_METADATA="$(python3 - <<'PY'
from pathlib import Path
import json
root = Path('crates', 'cerebellum-macos')
print(json.dumps({'packages': [{
    'name': 'cerebellum-macos',
    'manifest_path': str((root / 'Cargo.toml').resolve()),
    'targets': [
        {'name': 'cerebellum-macos', 'kind': ['lib'],
         'src_path': str((root / 'src' / 'lib.rs').resolve())},
        {'name': 'preview_hide', 'kind': ['test'],
         'src_path': str((root / 'tests' / 'preview_hide.rs').resolve())},
    ]}]}))
PY
)"
    export FIXTURE_METADATA
    printf 'changed\n' >crates/cerebellum-macos/tests/preview_hide.rs
    # Control: the local form runs the desk suite and builds the desk probe.
    : >"$CALL_LOG"
    ./scripts/fast-gate.sh --part mac --base HEAD >"$scratch/mac-vm-local" 2>&1 || { cat "$scratch/mac-vm-local"; exit 1; }
    grep -Fq 'test --locked -p cerebellum-macos --test preview_hide' "$CALL_LOG" || exit 1
    grep -Fq 'desk-probe' "$CALL_LOG" || exit 1
    grep -Fxq 'test --locked -p cerebellum-permissions --features desk-probe --lib --no-run' "$CALL_LOG" || exit 1
    # VM form: the same diff skips the desk suite and the probe example
    # build with NOT VERIFIED, never silently, but still compiles the
    # desk-probe lib tests, which need no signing identity or desk.
    : >"$CALL_LOG"
    ./scripts/fast-gate.sh --part mac --vm --base HEAD >"$scratch/mac-vm-remote" 2>&1 || exit 1
    ! grep -Fq -- '--test preview_hide' "$CALL_LOG" || exit 1
    ! grep -Fq 'app_use_desk_probe' "$CALL_LOG" || exit 1
    grep -Fq 'test --locked -p cerebellum --features desk-probe --lib --no-run' "$CALL_LOG" || exit 1
    grep -Fxq 'test --locked -p cerebellum-permissions --features desk-probe --lib --no-run' "$CALL_LOG" || exit 1
    grep -Fq 'clippy --locked -p cerebellum-macos --all-targets -- -D warnings' "$CALL_LOG" || exit 1
    grep -Fq 'test --locked -p cerebellum-macos --lib' "$CALL_LOG" || exit 1
    grep -Fq '==> SKIP: cerebellum-macos:preview_hide (no window-server session in the macOS VM; local only)' "$scratch/mac-vm-remote" || exit 1
    grep -Fq 'NOT VERIFIED: cerebellum-macos:preview_hide not executed in the macOS VM' "$scratch/mac-vm-remote" || exit 1
    grep -Fq 'NOT VERIFIED: desk-probe example clippy not run in the macOS VM' "$scratch/mac-vm-remote" || exit 1
    grep -Fq 'FAST GATE FINGERPRINT: ' "$scratch/mac-vm-remote" || exit 1
    [ "$(tail -n 1 "$scratch/mac-vm-remote")" = 'FAST GATE PASSED: every selected phase that ran is green; see the NOT VERIFIED lines above' ] || exit 1
  )
}

# Two small libraries with the names and features of the real ones, listed and run by
# real Cargo. The scripts run from a copy of their folder, which is how they find the
# workspace.
module_switch_tests() (
  local fixture="$scratch/module-switch" package feature
  mkdir -p "$fixture/scripts/lib" || return 1
  cp "$repo_root"/scripts/lib/{test-support-filters.py,test-support-gate.sh,gate-cargo-test.sh} \
    "$fixture/scripts/lib/" || return 1
  cd "$fixture" || return 1
  unset CARGO_TARGET_DIR CARGO_BUILD_BUILD_DIR
  printf '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n' >Cargo.toml
  for package in cerebellum cerebellum-permissions; do
    feature=test-support
    [ "$package" = cerebellum ] || feature=module-test-support
    mkdir -p "crates/$package/src"
    printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2021"\n[features]\n%s = []\n' \
      "$package" "$feature" >"crates/$package/Cargo.toml"
  done
  # Both have shared::same_name. Only the permission rules have it behind the switch.
  local gated_module='#[cfg(all(test, feature = "test-support"))]
mod gated { #[test] fn only_with_the_switch() {} }'
  local plain_module='#[cfg(test)]
mod shared { #[test] fn same_name() {} }'
  local gated_rules='#[cfg(test)]
mod shared {
    #[test] fn always() {}
    #[cfg(feature = "module-test-support")]
    #[test] fn same_name() { assert_eq!(env!("CARGO_PKG_NAME"), "cerebellum-permissions"); }
}'
  write_libraries() {
    printf '%s\n' "$1" >crates/cerebellum/src/lib.rs
    printf '%s\n' "$2" >crates/cerebellum-permissions/src/lib.rs
  }
  derive_filters() { python3 scripts/lib/test-support-filters.py >filters 2>errors; }

  write_libraries "$plain_module
$gated_module" "$gated_rules"
  cargo generate-lockfile --offline || return 1
  derive_filters || { cat errors; return 1; }
  diff - filters <<'EOF' || return 1
cerebellum test-support gated::only_with_the_switch
cerebellum-permissions module-test-support shared::same_name
EOF
  # Each runs in its own library, the second one with that library's feature.
  local root="$fixture" gated_tests=0
  source scripts/lib/test-support-gate.sh
  run_gated_library_tests cerebellum test-support "$fixture/module.log" filters || return 1
  run_gated_library_tests cerebellum-permissions module-test-support "$fixture/rules.log" filters || return 1
  [ "$gated_tests" -eq 2 ] || return 1
  grep -q '^test gated::only_with_the_switch \.\.\. .*ok' module.log || return 1
  grep -q '^test shared::same_name \.\.\. .*ok' rules.log || return 1
  if grep -q '^test shared::' module.log; then return 1; fi

  # One library without such a test is fine.
  write_libraries "$plain_module
$gated_module" "$plain_module"
  derive_filters && [ "$(<filters)" = 'cerebellum test-support gated::only_with_the_switch' ] || return 1
  # No such test at all, or a library that lists nothing, is a broken listing.
  write_libraries "$plain_module" "$plain_module"
  if derive_filters; then return 1; fi
  grep -Fq 'refusing to pass nothing' errors || return 1
  write_libraries "$plain_module
$gated_module" ''
  if derive_filters; then return 1; fi
  grep -Fq 'no tests listed by: cargo test --locked -p cerebellum-permissions --lib' errors
)

combined_mismatch() {
  uname() { echo Darwin; }
  base=HEAD
  run_linux_part() { fixture_fingerprint a; }
  run_mac_part() { fixture_fingerprint b; }
  if run_combined_gate >"$scratch/mismatch" 2>&1; then return 1; fi
  grep -Fq 'mismatched tree fingerprints' "$scratch/mismatch" &&
    grep -Fq 'Linux fingerprint: FAST GATE FINGERPRINT:' "$scratch/mismatch" &&
    grep -Fq 'Mac fingerprint: FAST GATE FINGERPRINT:' "$scratch/mismatch" &&
    [ "$(tail -n 1 "$scratch/mismatch")" = 'FAST GATE FAILED: one or more selected phases failed' ]
}

combined_missing() {
  uname() { echo Darwin; }
  base=HEAD
  run_linux_part() { echo 'no fingerprint'; }
  run_mac_part() { fixture_fingerprint a; }
  if run_combined_gate >"$scratch/missing" 2>&1; then return 1; fi
  grep -Fxq 'Linux fingerprint: <missing>' "$scratch/missing"
}

check 'a browser-only source diff selects browser_session_wire' browser_source_plan
check 'every scripts change selects the fail-closed EXIT source check' shell_exit_plan
check 'a release-build.sh change selects probe_release_isolation' release_script_include_plan
check 'Rust includes select their targets and unknown paths select the whole crate' rust_include_plans
check 'standalone source areas select their binaries without unrelated suites' standalone_source_plans
check 'each extracted source retains the libraries and suites of its origins' extracted_source_plans
check 'the inputs of the permission rules select their library and cerebellum' permission_input_plans
check 'every standalone cerebellum binary has source coverage or an unconditional phase' standalone_source_coverage
check 'a stale lock naming a reused live pid is not refused' reused_pid_lock
check 'a live holder keeps its advisory lock after the helper exits' live_pid_lock
check 'a concurrent gate is refused until the holder is killed' concurrent_gate_lock
check 'an inherited descriptor keeps the target locked until the child exits' inherited_gate_lock
check 'a leaked test descendant does not hold the target lock after Cargo exits' leaked_test_descendant_lock
check 'a failing concurrent phase still fails the gate' failing_concurrent_phase
check 'source checks overlap serial work with whole, ordered logs' concurrent_order
check 'the sandbox skip prints NOT VERIFIED before the verdict' unreadable_process_table
check 'a readable process table leaves library tests unchanged' readable_process_table
check '--part linux selects the remote Linux lane' linux_mode
check 'Linux cross-checks every x86_64 Windows target and keeps ARM64 default checks' windows_clippy_targets
check '--part mac keeps platform binaries and excludes Linux-only checks' mac_mode
check '--part mac --vm defers desk phases with NOT VERIFIED; --remote/--vm reject anything but --part mac' remote_vm_arg_validation
check '--part mac --remote dispatches to the macOS VM with a 60 min timeout, without vcpus or net' mac_remote_dispatch
check 'one Mac submission waits for capacity and preserves the exact result' mac_remote_queue
check '--vm defers exactly the window-server desk suites' vm_local_only_predicate
check 'Mac lint and desk-probe builds precede tests; a lint failure stops both; integration skips reach the summary' mac_clippy_pipeline
check 'the VM form builds and unit-tests but defers the desk suite and probe example build as NOT VERIFIED' mac_vm_pipeline
check 'a module-switch test is found and run in its own library, whatever the other one names' module_switch_tests
check 'default mode collects both halves and reports a runner connection failure' combined_mode
check 'default mode preserves NOT VERIFIED from the Mac half' combined_skip
check 'default mode refuses mismatched tree fingerprints and names both' combined_mismatch
check 'default mode refuses a missing tree fingerprint' combined_missing
echo "fast-gate phase tests: $checks checks, $failures failures"
[ "$failures" -eq 0 ] || exit 1
finished=1
