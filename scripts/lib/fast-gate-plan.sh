# Shared diff planner for the fast gate and its self-tests.
# Arguments: newline-separated changed paths and cargo metadata JSON.
plan_for_files() {
  # Neither the workspace metadata nor a rename-heavy diff fits reliably in
  # an environment variable. Use separate streams for both inputs.
  python3 - 3< <(printf '%s' "$2") 4< <(printf '%s' "$1") <<'PY'
import json
import os
from fnmatch import fnmatchcase
from pathlib import Path
import re
import subprocess
import sys

with open(3, encoding="utf-8") as metadata_input:
    metadata = json.load(metadata_input)
with open(4, encoding="utf-8", errors="surrogateescape") as diff_input:
    files = [line for line in diff_input.read().splitlines() if line]
if not files:
    print("refusing to plan an empty diff", file=sys.stderr)
    sys.exit(2)

root = Path.cwd().resolve()
packages = metadata["packages"]
changed_paths = {(root / path).resolve() for path in files}
workspace_wide = any(
    path in {"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"}
    or path.startswith(".cargo/")
    for path in files
)
selected_packages = set()
selected_suites = set()
if any(path.startswith("scripts/") for path in files):
    print("A|shell-exit-traps")

def test_suites_for(source, targets):
    return {
        name for name, entry in targets.items()
        if source == entry or (entry.name == "main.rs" and source.is_relative_to(entry.parent))
    }


package_roots = {}
test_targets = {}
for package in packages:
    name = package["name"]
    package_roots[Path(package["manifest_path"]).resolve().parent] = name
    test_targets[name] = {
        target["name"]: Path(target["src_path"]).resolve()
        for target in package["targets"] if "test" in target["kind"]
    }

for package_root, name in package_roots.items():
    if workspace_wide:
        selected_packages.add(name)
        continue
    for candidate in changed_paths:
        if not candidate.is_relative_to(package_root):
            continue
        selected_packages.add(name)
        if not candidate.is_relative_to(package_root / "tests"):
            continue
        # An unrecognized helper, fixture, or module path may be shared by
        # several test targets, so run every integration suite in its crate.
        mapped = test_suites_for(candidate, test_targets[name]) or test_targets[name]
        selected_suites.update((name, suite) for suite in mapped)

# Find macro tokens without interpreting examples inside comments or strings.
raw_string = r'r(?P<hashes>#{0,255})"(?P<raw>.*?)"(?P=hashes)'
source_tokens = re.compile(
    rf'//[^\n]*|(?P<block>/\*)|\b(?:b|c)?{raw_string}|"(?:\\.|[^"\\])*"'
    r"|'(?:[^'\\\n]|\\(?:x[0-9a-fA-F]{2}|u\{[^}]*\}|.))'"
    r'|(?P<include>\binclude_(?:str|bytes)\b)',
    re.DOTALL,
)
block_tokens = re.compile(r'/\*|\*/')
trivia = re.compile(r'\s+|//[^\n]*|(?P<block>/\*)')
literal = re.compile(rf'{raw_string}|"(?P<plain>[^"\\]*)"', re.DOTALL)
manifest_concat = re.compile(
    r'concat\s*!\s*\(\s*env\s*!\s*\(\s*"CARGO_MANIFEST_DIR"\s*,?\s*\)'
    r'\s*,\s*(?P<suffix>"[^"\\]*")\s*,?\s*\)'
)


def block_end(text, start):
    depth = 1
    for token in block_tokens.finditer(text, start):
        depth += 1 if token[0] == '/*' else -1
        if depth == 0:
            return token.end()
    return len(text)


def skip_trivia(text, start):
    while token := trivia.match(text, start):
        start = block_end(text, token.end()) if token['block'] else token.end()
    return start


def include_arguments(text):
    """Yield the macro offset and its path argument, or None for unknown expressions."""
    pos = 0
    while token := source_tokens.search(text, pos):
        pos = token.end()
        if token['block']:
            pos = block_end(text, pos)
        if not token['include']:
            continue
        bang = skip_trivia(text, pos)
        if text[bang:bang + 1] != '!':
            continue
        start = skip_trivia(text, bang + 1)
        closing = {'(': ')', '[': ']', '{': '}'}.get(text[start:start + 1])
        arg = skip_trivia(text, start + 1)
        match = literal.match(text, arg) or manifest_concat.match(text, arg)
        if closing and match:
            end = skip_trivia(text, match.end())
            if text[end:end + 1] == ',':
                end = skip_trivia(text, end + 1)
            if text[end:end + 1] == closing:
                yield token.start(), match.groupdict()
                pos = end + 1
                continue
        yield token.start(), None


def select_whole_crate(name, reason):
    print(f"fast gate: {reason}; selecting all tests for {name}", file=sys.stderr)
    selected_packages.add(name)
    selected_suites.update((name, suite) for suite in test_targets[name])


if packages:
    # Include newly added sources, but not ignored build output or local fixtures.
    rust_paths = subprocess.check_output([
        "git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.rs",
    ])
    for relative in sorted(set(rust_paths.split(b'\0')) - {b''}):
        source = root / os.fsdecode(relative)
        package_root = next((parent for parent in source.parents if parent in package_roots), None)
        if package_root is None:
            continue
        name = package_roots[package_root]
        try:
            text = source.read_text(encoding="utf-8")
        except FileNotFoundError:
            # A deleted source itself is already covered by the diff.
            if source.is_symlink() or source not in changed_paths:
                select_whole_crate(name, f"cannot read {source.relative_to(root)}")
            continue
        except (OSError, UnicodeError) as error:
            select_whole_crate(name, f"cannot read {source.relative_to(root)} ({error})")
            continue
        if "include_str" not in text and "include_bytes" not in text:
            continue
        for offset, argument in include_arguments(text):
            included = None
            if argument:
                path = argument.get('raw') or argument.get('plain')
                if 'suffix' in argument:
                    path = str(package_root) + argument['suffix'][1:-1]
                if path:
                    try:
                        # The path still compares correctly when the asset was deleted.
                        included = (source.parent / path).resolve()
                    except (OSError, RuntimeError, ValueError):
                        pass
            if included is None:
                line = text.count('\n', 0, offset) + 1
                select_whole_crate(name, f"cannot resolve include path in {source.relative_to(root)}:{line}")
                break
            if included not in changed_paths:
                continue
            mapped = test_suites_for(source, test_targets[name])
            if mapped:
                selected_suites.update((name, suite) for suite in mapped)
            elif source.is_relative_to(package_root / "src"):
                selected_packages.add(name)
            else:
                select_whole_crate(name, f"cannot map {source.relative_to(root)} to a test target")
                break

# Standalone integration binaries are not part of --lib or the consolidated
# `it` target. Select them from the shipped sources they exercise, even when
# none of their test files changed. Globs are relative to cerebellum's src/;
# fnmatch's * also covers nested modules and future files in the same area.
browser_sources = (
    "browser*", "user_browser*", "cdp/*", "classification.rs", "coordinate.rs",
    "snapshot_store.rs", "network/*", "profile/*", "profile_custody/*",
    "login*", "private_content.rs", "public_suffix.rs",
)
dispatch_sources = (
    "lib.rs", "planes.rs", "runtime/*", "wire.rs", "tool_provider.rs", "tool_result*", "flat_tools.rs",
    "manifest.rs", "authorization.rs", "agent_grants*", "grant_enforcement.rs",
    "permission*", "call_*",
    "budgets.rs", "consent*", "cingulate_client/*", "terminal_arbiter.rs", "terminal_arbiter/*",
    "tool_dispatch/plane.rs",
    "ability/budgets.rs", "user_browser/budgets.rs",
    "browser/budgets.rs", "computer_capability/budgets.rs",
    "computer_capability/restore/*", "computer_capability/app_launch/*",
    "turn_ended.rs",
)
lifecycle_sources = (
    "lib.rs", "planes.rs", "runtime/*", "main.rs", "browser_session*", "browser_launch*", "user_browser*",
    "scope_watch.rs", "consent_drain.rs", "call_record_supervisor.rs",
    "terminal_arbiter.rs", "terminal_arbiter/*", "turn_ended.rs",
    "computer_capability/restore/*", "computer_capability/app_launch/*",
)
doctor_entry_sources = ("lib.rs", "main.rs", "doctor.rs")
management_sources = (
    "management*", "computer_capability/apps/*", "website_grants/*",
    "profile/managed/*", "ability_access/*",
)
standalone_sources = {
    # The ability program drives the module's catalog, readers and command routes.
    "abilities": (
        "lib.rs", "planes.rs", "for_tests/abilities*", "ability_tests/*",
        "ability*", "mail_*", "notes_port*", "organizer_wording*", "photoshop_export*",
        "tool_dispatch/ability_calls.rs", "tool_dispatch/assigned_mail.rs",
        "module_runtime/ability_catalog_route.rs", "management_dispatch/ability_access*",
    ),
    # Compiles the macOS launcher, its path functions and the launcher fixture
    # from these library files, and runs the hardened-runtime signing cases.
    "ability_helper_signing": (
        "lib.rs", "ability_helper*", "ability_source.rs", "login_capture/mod.rs", "test_support.rs",
        "test_support/hang_guard.rs",
    ),
    "bridge_peer_ci": ("lib.rs", "main.rs", "user_browser_bridge*"),
    "browser_own_golden": browser_sources + dispatch_sources,
    "browser_session_wire": browser_sources + dispatch_sources,
    "browsers": browser_sources + dispatch_sources + (
        "for_tests/browser*", "for_tests/held_browser.rs", "isolated_grants_tests.rs",
        "management.rs", "management_dispatch/browser_detect*", "scope_watch.rs", "website_grants/*",
        "settings.rs", "egress*", "tool_dispatch.rs", "codemode*", "deleted_fonso*", "agent_data*",
    ),
    "computer_grant_store_health": ("lib.rs", "planes.rs", "computer_grants*", "durable_formats.rs"),
    # Conformance spans HELLO, manifests, binds, health, dispatch and live daemon
    # registration, so it has no single narrow source area. Its Linux run takes
    # about 7 s once built, small enough to protect every cerebellum src change.
    "conformance": ("*",),
    "desktop": (
        "lib.rs", "planes.rs", "for_tests.rs", "for_tests/*", "desktop_tests/*",
        "computer*", "tool_dispatch/*", "tool_result*", "flat_tools.rs", "budgets.rs",
        "terminal_arbiter*", "runtime/release*", "windows_desktop*", "permission_setup/*",
    ),
    "doctor": doctor_entry_sources + ("doctor/linux*",),
    "doctor_windows": doctor_entry_sources + (
        "doctor/windows*", "browser_config.rs", "browser_launch.rs", "browser_launch_shared.rs",
        "browser_launch/journal_format.rs", "browser_launch/windows_recovery*", "profile_custody/*",
        "windows_launch/data_root.rs", "windows_launch/discovery.rs", "windows_launch/writability.rs",
    ),
    # The permission stores with the identity that this computer really has.
    "durable_permissions": ("lib.rs", "agent_grants*", "computer_grants*", "durable_formats.rs"),
    "flow_live": browser_sources + dispatch_sources + management_sources + (
        "main.rs", "computer*", "scope_watch.rs",
        "launch_nonce.rs", "launch_recovery.rs", "content_named_fixture.rs",
        # A standing grant in the live module needs a real first queue read.
        "module_runtime.rs", "module_runtime/revokes.rs", "module_runtime/shared_bus.rs",
        "grant_revokes*",
    ),
    # Linux already runs format_floor unconditionally. Selecting its source
    # areas also exercises the platform-gated store tests in the Mac half.
    "format_floor": (
        "lib.rs", "planes.rs", "durable_formats.rs", "computer_grants*", "browser_standing_grants.rs",
        "profile/*", "profile_custody/*", "journal*",
    ),
    "hardware_observer_health": (
        "lib.rs", "planes.rs", "computer_capability/*",
        "terminal_arbiter/computer_stop.rs", "terminal_arbiter/desktop_*.rs",
    ),
    # Scans every tracing record of the Mail commands and their approval card
    # for draft text. It compiles to nothing without the test-support feature
    # and an app-commands review revision, which scripts/lib/test-support-gate.sh
    # supplies.
    "mail_privacy": (
        "lib.rs", "planes.rs", "email_rules*", "ability/*", "ability_use/*",
        "ability_runtime/*", "tool_dispatch/plane.rs", "tool_dispatch/inner.rs",
        "tool_dispatch/ability_calls.rs", "cingulate_client/*", "test_support*",
    ),
    # The same for the Photoshop commands, with the samples of their replies. It
    # needs only the test-support feature, and checks in each build that Mail
    # and Photoshop answer exactly with their own review key.
    "photoshop_privacy": (
        "lib.rs", "photoshop_export/*", "management_dispatch/ability_access*", "ability/*",
        "ability.rs", "ability_grants/*", "ability_use*", "cingulate_client/*", "test_support*",
    ),
    "manifest_flag": (
        "lib.rs", "runtime/release.rs", "runtime/servable.rs", "main.rs", "manifest.rs", "browser_config.rs", "flat_tools.rs",
        "content_named_fixture.rs",
    ),
    # Both registration paths of the supervised binary under the real daemon:
    # HELLO, binds and health on the module connection, and the self claims a
    # channel launch presents on its outbound connections.
    "registration_live": (
        "lib.rs", "runtime/bind_facts.rs", "main.rs", "registration*", "channel_route.rs", "launch_nonce.rs",
        "scope_watch.rs", "tool_display*", "manifest.rs", "content_named_fixture.rs",
    ),
    "scope_revocation_live": lifecycle_sources + management_sources + (
        "agent_grants*", "authorization.rs", "browser_standing_grants.rs",
        "cingulate_client/*", "content_named_fixture.rs",
    ),
    "shutdown_endings": lifecycle_sources,
    "vault_deposit_live": (
        "lib.rs", "manifest.rs", "launch_nonce.rs", "login_capture/*", "vault_transport.rs",
        "content_named_fixture.rs",
    ),
    "windows_chrome_devtools_pipe": ("lib.rs", "browser_launch_readiness.rs", "cdp/mod.rs", "cdp/windows*"),
    "windows_closed_program": ("main.rs",),
}
cerebellum = next((package for package in packages if package["name"] == "cerebellum"),
                  {"targets": []})
cerebellum_tests = {
    target["name"] for target in cerebellum["targets"] if "test" in target["kind"]
}
# cerebellum's library builds on the permission rules, so a change that can affect
# them selects the library tests of both crates.
permission_root = "crates/cerebellum-permissions/"
desktop_root = "crates/cerebellum-desktop/"
browser_root = "crates/cerebellum-browser/"
chrome_root = "crates/cerebellum-chrome/"
ability_root = "crates/cerebellum-ability-service/"
agent_data_root = "crates/cerebellum-agent-data/"


def select_module():
    selected_packages.add("cerebellum")
    if "cerebellum-permissions" in test_targets:
        selected_packages.add("cerebellum-permissions")


# Both test packages replay the same vectors. The module tests also exercise
# the live route locks and the decision that stops a checkpoint write.
if any(path.startswith((agent_data_root, "crates/cerebellum/src/agent_data",
                        "crates/cerebellum/src/private_content",
                        "crates/cerebellum/tests/vectors/agent-data-",
                        "crates/cerebellum/tests/vectors/private-content-")) or path in (
           "crates/fixture-build.rs", "crates/cerebellum-permissions/fixture_request.rs",
           "crates/release-cargo-config.rs", "crates/cerebellum-core/src/scope_key.rs",
           "crates/cerebellum-core/src/restore_note.rs", "crates/cerebellum-core/src/file_replace.rs",
       ) for path in files):
    if "cerebellum-agent-data" in test_targets:
        selected_packages.add("cerebellum-agent-data")
    if cerebellum_tests:
        select_module()


# Its build script compiles cerebellum's validators of the review keys, and its
# tests read cerebellum's vectors and fixtures where they are.
permission_inputs = tuple("crates/cerebellum/" + path for path in (
    "app_commands_review.rs", "picture_text_review.rs", "readers_review_binding.rs",
    "readers_review_paths.rs", "review_keys.rs",
    "resources/", "test-vectors/", "tests/fixtures/", "tests/vectors/",
))
if any(path.startswith(permission_inputs) or
       (path.startswith(permission_root) and not path.startswith(permission_root + "tests/"))
       for path in files) and cerebellum_tests:
    select_module()
if any(path.startswith((desktop_root, *permission_inputs)) or path in (
           "crates/fixture-build.rs", "crates/cerebellum-permissions/fixture_request.rs",
           "crates/cerebellum/review_copy_driver.rs",
       )
       for path in files):
    if "cerebellum-desktop" in test_targets:
        selected_packages.add("cerebellum-desktop")
    if cerebellum_tests:
        select_module()
if any(path.startswith((browser_root, "crates/cerebellum/tests/fixtures/",
                        "crates/cerebellum/tests/vectors/")) or path in (
           "crates/fixture-build.rs", "crates/cerebellum-permissions/fixture_request.rs",
           "crates/windows-agent-browser-review.rs",
       ) for path in files):
    if "cerebellum-browser" in test_targets:
        selected_packages.add("cerebellum-browser")
    if cerebellum_tests:
        select_module()
if any(path.startswith(chrome_root) or path in (
           "crates/fixture-build.rs", "crates/cerebellum-permissions/fixture_request.rs",
       ) for path in files):
    if "cerebellum-chrome" in test_targets:
        selected_packages.add("cerebellum-chrome")
    if cerebellum_tests:
        select_module()
if any(path.startswith((ability_root, *permission_inputs)) or path in (
           "crates/cerebellum/ability_reviews.rs", "crates/cerebellum/ability_review_agreement.rs",
           "crates/cerebellum-ability/notes-review.rs", "crates/cerebellum-ability/organizer-changes-review.rs",
           "crates/cerebellum-ability/src/package/builtin/host.rs",
           "crates/fixture-build.rs", "crates/cerebellum-permissions/fixture_request.rs",
           "crates/build-provenance.rs", "crates/release-cargo-config.rs",
           "crates/windows-agent-browser-review.rs",
       ) for path in files):
    if "cerebellum-ability-service" in test_targets:
        selected_packages.add("cerebellum-ability-service")
    if cerebellum_tests:
        select_module()
        if "abilities" in cerebellum_tests:
            selected_suites.add(("cerebellum", "abilities"))
# These common helpers also exercise cerebellum's dispatch and lifecycle suites.
core_lifecycle = {"runtime/clock.rs", "runtime/error.rs", "runtime/result_schema.rs"}
core_dispatch = core_lifecycle | {"blocking_permits.rs", "call.rs", "call_context.rs", "call_queue.rs"}
core_sources = {
    path.removeprefix("crates/cerebellum-core/src/")
    for path in files if path.startswith("crates/cerebellum-core/src/")
}
if core_sources & (core_dispatch | {"thread_entry.rs"}):
    if cerebellum_tests:
        select_module()
        selected_suites.add(("cerebellum", "conformance"))
if core_sources & core_dispatch:
    selected_suites.update(("cerebellum", suite) for suite in (
        "browser_own_golden", "browser_session_wire", "browsers", "flow_live",
    ) if suite in cerebellum_tests)
if core_sources & core_lifecycle:
    selected_suites.update(("cerebellum", suite) for suite in (
        "scope_revocation_live", "shutdown_endings",
    ) if suite in cerebellum_tests)
all_cerebellum_suites = workspace_wide or any(
    path in files for path in ("crates/cerebellum/Cargo.toml", permission_root + "Cargo.toml",
                               desktop_root + "Cargo.toml", browser_root + "Cargo.toml",
                               chrome_root + "Cargo.toml", ability_root + "Cargo.toml", agent_data_root + "Cargo.toml")
)
# Extracted sources kept their paths below src/ and their suites.
module_sources = {
    path.removeprefix(prefix) for path in files
    for prefix in ("crates/cerebellum/src/", permission_root + "src/", desktop_root + "src/",
                   browser_root + "src/", chrome_root + "src/", ability_root + "src/", agent_data_root + "src/")
    if path.startswith(prefix)
}
module_sources.update({
    path.replace("crates/cerebellum/tests/desktop/", "desktop_tests/", 1)
    for path in files if path.startswith("crates/cerebellum/tests/desktop/")
})
module_sources.update({path.replace("desktop_tests/", "computer_capability/", 1)
                       for path in module_sources if path.startswith("desktop_tests/")})
module_sources.update({
    path.replace("crates/cerebellum/tests/browsers/person/", "user_browser_tests/", 1)
    for path in files if path.startswith("crates/cerebellum/tests/browsers/person/")
})
module_sources.update({
    path.replace("crates/cerebellum/tests/browsers/own/", "browser_tests/", 1)
    for path in files if path.startswith("crates/cerebellum/tests/browsers/own/")
})
if "browser_tests/launch_nonce.rs" in module_sources:
    module_sources.add("launch_nonce.rs")
module_sources.update({
    path.replace("crates/cerebellum/tests/abilities/", "ability_tests/", 1)
    for path in files if path.startswith("crates/cerebellum/tests/abilities/")
})
module_sources.update({path.removeprefix("ability_tests/")
                       for path in module_sources if path.startswith("ability_tests/")})
ability_boundary_origins = {
    "ability/managed.rs": ("ability_access/managed.rs",),
    "bus_health.rs": ("event_publish.rs", "event_publish/health.rs"),
    "shared_bus.rs": ("module_runtime/shared_bus.rs",),
    "tool_dispatch/assigned_mail.rs": ("mail_address/source/tool.rs",),
    "tool_dispatch/filing_scope.rs": ("ability_use/filing_scope.rs",),
    "module_runtime/ability_catalog_route.rs": ("ability_catalog/route.rs",),
    "photoshop_desk.rs": ("photoshop_export/desk.rs",),
    "desk_probe/assigned_mail.rs": ("mail_address/desk/assigned/served.rs",),
}
for path in module_sources & ability_boundary_origins.keys():
    module_sources.update(ability_boundary_origins[path])
# The retained module tests still exercise the same readers and routes after
# they leave the product modules' test trees.
ability_fixture_origins = {
    "ability_tests/eds.rs": "ability/tests/eds_source_tests.rs",
    "ability_tests/outlook_guard.rs": "ability/tests/outlook_guard_tests.rs",
    "ability_tests/outlook_source.rs": "ability/tests/outlook_source_tests.rs",
    "ability_tests/retired_wire.rs": "ability/tests/retired_wire.rs",
    "ability_tests/ability/use_tool.rs": "ability/tests/use_tool.rs",
    "ability_tests/readers.rs": "ability/tests.rs",
    "ability_tests/runtime.rs": "ability_runtime/tests.rs",
    "ability_tests/runtime_bridge/mod.rs": "ability_runtime/bridge/tests.rs",
    "ability_tests/source_stop.rs": "ability_source/tests.rs",
    "ability/reader_tests.rs": "ability/tests/serving_tests.rs",
    "ability_helper/test_server.rs": "ability/tests/helper_tests/server.rs",
    "ability_helper/test_wire.rs": "ability/tests/helper_tests/wire.rs",
}
module_sources.update(ability_fixture_origins[path] for path in module_sources & ability_fixture_origins.keys())
for path in tuple(module_sources):
    for moved, previous in (
        ("ability_tests/ability/use_tool/", "ability/tests/use_tool/"),
        ("ability_tests/assigned_mail/", "mail_address/apple/tests/assigned/source/"),
        ("ability_tests/catalog/", "ability_catalog/"),
        ("ability_tests/mail_restrictions/", "mail_restrictions/reader/tests/"),
        ("ability_tests/readers/", "ability/tests/"),
        ("ability_tests/runtime/", "ability_runtime/tests/"),
        ("ability_tests/runtime_bridge/", "ability_runtime/bridge/tests/"),
        ("ability/reader_tests/", "ability/tests/"),
        ("ability_helper/test_server/", "ability/tests/helper_tests/server/"),
    ):
        if path.startswith(moved):
            module_sources.add(previous + path.removeprefix(moved))
# A change at an extracted path must still exercise the suites of its former
# module sources. Keep each origin here so their ordinary rules stay in force.
core_source_origins = {
    "action_result_line.rs": ("computer_capability/mod.rs", "browser/state_text/action_report.rs"),
    "argument_check.rs": ("tool_provider.rs", "user_browser.rs"),
    "artifact_bytes.rs": ("custody.rs",),
    "backup_exclusion.rs": ("login_capture/mod.rs",),
    "queue_refusal.rs": ("browser_queue.rs", "user_browser.rs"),
    "budgets.rs": ("budgets.rs",),
    "consent_ending.rs": ("journal/call_records/late.rs",),
    "file_replace.rs": ("private_content.rs", "private_content/format_tests.rs"),
    "flush_receipt.rs": ("egress/flush_receipt.rs", "terminal_arbiter.rs"),
    "journal/plane_storage.rs": ("planes.rs",),
    "launch_nonce.rs": ("launch_nonce.rs",),
    "peer_route.rs": ("registration.rs", "login_capture/vault.rs", "cingulate_client/route.rs"),
    "person_wait.rs": ("tool_display.rs",),
    "refusal_text.rs": ("tool_result/refusal_text.rs",),
    "reply_notes.rs": ("tool_result.rs", "browser/state_text.rs", "flat_tools.rs"),
    "thread_entry.rs": ("terminal_arbiter.rs",),
    "wall_time.rs": ("browser_session.rs",),
}
if core_sources & core_source_origins.keys() and cerebellum_tests:
    select_module()
    for path in core_sources & core_source_origins.keys():
        module_sources.update(core_source_origins[path])
desktop_source_origins = {
    "computer_order.rs": ("lib.rs", "computer_capability/serialize.rs"),
    "computer_capability/apps/windows_names.rs": ("permissions/windows_names.rs",),
    "computer_capability/cursor/turn_notice.rs": ("turn_hints/mod.rs", "turn_hints/notice.rs"),
    "computer_capability/permission_probe.rs": ("permission_setup/restart.rs",),
    "computer_capability/permission_probe/worker.rs": ("permission_setup/restart/worker.rs",),
    "computer_capability/picture_slot.rs": ("tool_result.rs",),
    "computer_capability/probe_observations.rs": ("desk_probe.rs",),
    "computer_capability/startup.rs": ("lib.rs",),
    "computer_capability/stop_reply.rs": ("terminal_arbiter.rs", "terminal_arbiter/computer_stop.rs"),
    "desktop_tests/release.rs": ("runtime/release.rs",),
    "desktop_tests/read_state/picture_text/custody_tests.rs": ("computer_capability/read_state/picture_text/tests.rs",),
    "runtime/release/fixtures.rs": ("runtime/release.rs",),
}
for path in module_sources & desktop_source_origins.keys():
    module_sources.update(desktop_source_origins[path])
if "cingulate_daemon.rs" in module_sources:
    module_sources.add("cingulate_client/route.rs")
# Moving desktop approval tests to the service must not drop any of the
# permission store, recovery or health checks that ran for them before.
if any(path.startswith("computer_consent_wire_tests/grants/") for path in module_sources):
    module_sources.add("computer_grants/tests.rs")
module_sources.update({
    path.replace("fleet_permissions_wire_tests", "fleet_permissions/tests", 1)
    for path in module_sources
    if path == "fleet_permissions_wire_tests.rs" or path.startswith("fleet_permissions_wire_tests/")
})
permission_source_origins = {
    "ability/choices.rs": ("ability_grants/card_picks.rs", "ability_grants/turn_on/settlement.rs"),
    "ability_catalog/reader.rs": ("ability_catalog/mod.rs", "ability_catalog/route.rs"),
    "ability_catalog/test_packages.rs": ("ability_catalog/check_tests.rs", "ability_tests/catalog/check_tests.rs", "ability_catalog/tests.rs"),
    "ability_catalog/reconcile/mod.rs": ("ability_catalog/mod.rs", "ability_grants/mod.rs", "runtime/release.rs"),
    "ability_catalog/reconcile/resolve.rs": ("ability_catalog/lookup.rs", "ability.rs"),
    "ability_catalog/reconcile/resolve/packaged.rs": ("ability_catalog/lookup/packaged.rs",),
    "ability_grants/invocation/commit.rs": ("tool_dispatch/plane.rs",),
    "agent_grants/agent_names.rs": ("computer_capability/cursor/agent_names.rs",),
    "agent_grants/frame_samples.rs": ("user_browser_tests.rs", "user_browser_tests/frame_privacy.rs",
                                     "user_browser_tests/website_reader/image_permission.rs"),
    "agent_grants/listing.rs": ("permissions/tests.rs", "permissions/tests/app_names.rs", "permissions/tests/labels.rs", "permissions/tests/retained.rs"),
    "agent_grants/app_use_approval.rs": ("computer_capability/operator_confirm.rs", "computer_capability/app_use_approval.rs"),
    "agent_grants/app_use_approval/operator_confirm.rs": ("computer_capability/operator_confirm.rs",),
    "agent_grants/app_use_approval/operator_confirm/tests.rs": ("computer_capability/operator_confirm_tests.rs",),
    "agent_grants/older_domains.rs": ("user_browser_tests/worker.rs",
                                     "user_browser_tests/permission_cards.rs",
                                     "management/retained_browser_ops_tests.rs"),
    "agent_grants/browser_files.rs": ("browser_consent.rs", "user_browser_tests/website_reader.rs", "user_browser_tests/agent_enforcement.rs"),
    "agent_grants/enforcement/classification.rs": ("user_browser_tests/website_reader.rs",),
    "ability_access/managed.rs": ("email_rules/computer.rs",),
    "authorization/address_policy.rs": ("network/address_policy.rs", "browser/document_network.rs"),
    "authorization/declined_sites.rs": ("browser/login_press.rs",),
    "authorization/keys.rs": ("browser/keys.rs",),
    "card_recordings.rs": ("consent_card.rs",),
    "card_recordings/every_card_kind.rs": ("consent_card.rs",),
    "card_recordings/samples.rs": ("consent_card/samples.rs",),
    "card_recordings/samples/abilities.rs": ("consent_card/samples/abilities.rs",),
    "card_recordings/samples/websites.rs": ("consent_card/samples/websites.rs",),
    "card_recordings/words.rs": ("consent_card/words/tests.rs",),
    "cingulate_client/desk/test_support.rs": ("cingulate_client/tests.rs", "cingulate_client/tests/no_expiry.rs"),
    "cingulate_client/desk/tests.rs": ("cingulate_client/tests.rs", "cingulate_client/tests/features.rs", "cingulate_client/tests/no_expiry.rs"),
    "cingulate_client/desk/website/effect.rs": ("browser_consent.rs",),
    "cingulate_client/live_call.rs": ("lib.rs", "browser_consent.rs", "consent_drain.rs"),
    "computer_capability/hidden_apps.rs": ("computer_grants.rs",),
    "computer_grants/approval_settings.rs": ("settings.rs",),
    "consent_drain/answers.rs": ("consent_drain.rs",),
    "consent_drain/answers/own_cards.rs": ("consent_drain.rs", "consent_drain/own_cards.rs"),
    "consent_drain/tests/passes.rs": ("consent_drain.rs", "consent_drain/own_cards.rs"),
    "consent_card/offer.rs": ("management.rs",),
    "deleted_fonso/ended.rs": ("deleted_fonso.rs",),
    "durable_formats.rs": ("agent_grants/tests.rs", "ability_grants/tests/app_commands.rs"),
    "email_rules.rs": ("permissions.rs",),
    "email_rules/mail_threads.rs": ("mail_threads.rs",),
    "fleet_permissions/budgets.rs": ("budgets.rs",),
    "fleet_permissions/display_samples.rs": ("permissions/tests/samples.rs",),
    "fleet_permissions/route.rs": ("fleet_permissions/operations.rs",),
    "fleet_permissions/tests/choice.rs": ("fleet_permissions/tests/cards.rs", "fleet_permissions/tests/cards/stand_in.rs"),
    "restored/mail_tests.rs": ("fleet_permissions/tests/mail.rs", "fleet_permissions/tests.rs"),
    "control/health_tests.rs": ("health_sentences/tests.rs",),
    "health_sentences.rs": ("deleted_fonso.rs", "control.rs"),
    "tests/grant_recovery.rs": ("agent_grants/tests/pending_write.rs",),
    "management.rs": ("browser_consent.rs",),
    "isolated_grants_tests.rs": ("browser/agent_enforcement_tests.rs", "browser_consent/tests/website_reader.rs", "browser_consent/tests/website_writer.rs", "user_browser_tests/permission_cards.rs", "user_browser_tests/codemode.rs", "user_browser_tests/codemode/replay_release.rs", "website_access/acceptance_tests.rs"),
    "permission_cards.rs": ("user_browser.rs",),
    "permission_scope/dispatch.rs": ("permission_scope.rs",),
    "permission_scope/dispatch_tests.rs": ("permission_scope/prefrontal_alias_tests.rs",),
    "permission_scope/key.rs": ("scope_watch.rs",),
    "permission_scope/correlations.rs": ("scope_watch.rs", "wire.rs"),
    "permissions/revoke.rs": ("permissions.rs",),
    "planes.rs": ("agent_grants.rs", "fleet_permissions/tests.rs"),
    "retained_browser_ops.rs": ("management/retained_browser_ops_tests.rs", "user_browser.rs"),
    "terminal_arbiter/permission_tests.rs": ("computer_grants/tests.rs", "ability_grants/tests/invocation.rs", "agent_grants/enforcement_tests.rs"),
    "ability_grants/tests/invocation.rs": ("grant_enforcement.rs",),
    "test_support/live_call.rs": ("ability/tests/helper_tests/offers.rs", "profile/managed/windows_rebind_pending.rs",
                                  "management_dispatch/ability_access/tests.rs", "held_browser_press_key_tests.rs"),
    "test_support/permission.rs": ("test_support.rs",),
    "website_grants/mod.rs": ("management.rs", "tool_dispatch.rs"),
    "website_access_tests.rs": ("website_access/acceptance_tests.rs",),
    "website_access_tests/removed.rs": ("website_access/acceptance_tests/removed.rs",),
    "website_grants/website_offer.rs": ("browser_consent.rs",),
}
for path in module_sources & permission_source_origins.keys():
    module_sources.update(permission_source_origins[path])
for suite, patterns in standalone_sources.items():
    if suite in cerebellum_tests and (all_cerebellum_suites or any(
        fnmatchcase(path, pattern) for path in module_sources for pattern in patterns
    )):
        selected_suites.add(("cerebellum", suite))

# The Windows suites exercise the platform crate's install checks and pipe
# implementation as well as the cerebellum code that calls them.
windows_dependency_sources = {
    "doctor_windows": ("identity.rs", "profile_fs*", "writability*"),
    "windows_chrome_devtools_pipe": ("devtools_pipe*", "spawn*"),
    "windows_closed_program": ("process_rights*", "image_file_facts.rs"),
}
for suite, patterns in windows_dependency_sources.items():
    if suite in cerebellum_tests and any(
        path.startswith("crates/cerebellum-windows/src/")
        and any(fnmatchcase(path.removeprefix("crates/cerebellum-windows/src/"), pattern)
                for pattern in patterns)
        for path in files
    ):
        selected_suites.add(("cerebellum", suite))

# The signing suite runs the real macOS launch, code-signing, sandbox, socket
# and peer checks and the real helper server. A change to one of those alone
# must still run it on the Mac.
signing_dependency_sources = {
    "crates/cerebellum-macos/src/": (
        "lib.rs", "launch.rs", "code_signing.rs", "network_sandbox.rs", "inherited_socket.rs",
        "peer_attestation.rs", "process_table.rs",
    ),
    "crates/cerebellum-ability/src/": ("lib.rs", "helper_server*"),
}
if "ability_helper_signing" in cerebellum_tests and any(
    path.startswith(prefix)
    and any(fnmatchcase(path.removeprefix(prefix), pattern) for pattern in patterns)
    for path in files
    for prefix, patterns in signing_dependency_sources.items()
):
    selected_suites.add(("cerebellum", "ability_helper_signing"))

# The browser's native launch adapter also uses this entry point. Its old
# module source selected the consolidated checks when this dependency changed.
if "crates/cerebellum-macos/src/launch.rs" in files and cerebellum_tests:
    select_module()

# The observer gauge is implemented in the macOS dependency, not in its
# cerebellum consumer. A dependency-only change must still exercise that gauge.
if "hardware_observer_health" in cerebellum_tests and any(
    path in {"crates/cerebellum-macos/src/event_tap.rs", "crates/cerebellum-macos/src/lib.rs"}
    for path in files
):
    selected_suites.add(("cerebellum", "hardware_observer_health"))

# The agent cursor's drawing, timing and window following live in these
# cerebellum-macos sources, and only the two harness-less desk tests watch the
# helper's real loop draw them: a geometry or schedule change can pass every
# unit test while the badge stops following a window or never hides. So a change
# to any of them selects both desk tests, not only a change to the test files.
cursor_sources = (
    "crates/cerebellum-macos/src/cursor_geometry.rs",
    "crates/cerebellum-macos/src/cursor_overlay.rs",
    "crates/cerebellum-macos/src/cursor_schedule.rs",
    "crates/cerebellum-macos/src/window_follow.rs",
)
if any(path in cursor_sources or path.startswith("crates/cerebellum-macos/src/cursor_overlay/")
       for path in files):
    selected_suites.add(("cerebellum-macos", "cursor_motion"))
    selected_suites.add(("cerebellum-macos", "cursor_hide"))

# source_rect_pattern imports this helper by path, so a package-only plan would
# compile its changed guard without ever running the integration target.
if "crates/cerebellum-macos/src/test_support.rs" in files:
    selected_suites.add(("cerebellum-macos", "source_rect_pattern"))

# Each crate's consolidated `it` target holds the source scans over that crate's
# shipped code. cerebellum's covers the single launch-secret reader, zero
# runtime prints, declared launch-path outcome words, the one lease clock,
# private file writes and more; cerebellum-core's keeps the crate free of plane
# identifiers. Each scan reads files under src/, so a change there can break one
# while no test file changed, and a hand-picked subset of modules misses
# whichever scan reads the changed file. So whenever a package is selected, run
# its whole `it` target. cerebellum's takes about 15 s once built, and the gate
# builds it either way.
for name in selected_packages:
    package = next(package for package in packages if package["name"] == name)
    if any(
        target["name"] == "it" and "test" in target["kind"]
        for target in package["targets"]
    ):
        selected_suites.add((name, "it"))

for name in sorted(selected_packages):
    print(f"P|{name}")
    package = next(package for package in packages if package["name"] == name)
    if any("lib" in target["kind"] for target in package["targets"]):
        print(f"L|{name}")
for package, suite in sorted(selected_suites):
    print(f"T|{package}|{suite}")
for package in packages:
    for target in package["targets"]:
        if "test" in target["kind"]:
            print(f"S|{package['name']}|{target['name']}")
for required in (
    "tool-catalog-and-schema-bytes",
    "flat-tools-fingerprints",
    "format-floor-and-journal-formats",
    "launch-secret-single-reader",
    "zero-prints",
    "module-wiring",
):
    print(f"A|{required}")
PY
}
