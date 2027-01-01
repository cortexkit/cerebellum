#!/usr/bin/env python3
"""Exercise the call-scope scanner's CLI with isolated Rust source trees."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCANNER = Path(__file__).with_name("call-scope-scan.py")
OWNER = "crates/cerebellum/src/terminal_arbiter.rs"
LAUNCH_OWNER = "crates/cerebellum/src/terminal_arbiter/desktop_launch.rs"
READER = "crates/another-crate/src/platform/nested/reader.rs"
ABILITY = "crates/cerebellum-ability-service/src/ability/call.rs"
PERMISSIONS = "crates/cerebellum-permissions/src/grant_enforcement.rs"
MODE = "crates/cerebellum-core/src/call_context.rs"
MODE_DISPATCH = "crates/cerebellum/src/lib.rs"
MODE_BRIDGE = "crates/cerebellum-ability-service/src/ability_runtime/bridge.rs"
MODE_SCOPE = "fn install() { CALL_MODE.scope(facts.call_mode.clone(), work); }\n"
FILING_OWNER = "crates/cerebellum/src/tool_dispatch/filing_scope.rs"
FILING_MODE = """\
fn inherit_mode(task: BoxFuture<'static, ()>) -> BoxFuture<'static, ()> {
    match CALL_MODE.try_with(Clone::clone) {
        Ok(mode) => Box::pin(CALL_MODE.scope(mode, task)),
        Err(_) => task,
    }
}
"""
BROWSER_TEST = "crates/cerebellum-browser/src/test_call.rs"
BROWSER_LIB = "crates/cerebellum-browser/src/lib.rs"
BROWSER_FIXTURE_SOURCE = """\
#![cfg(test)]
pub(crate) fn scope_call_sync<T>(terminal: Arc<TestCall>, work: impl FnOnce() -> T) -> T {
    CURRENT_CALL.sync_scope(terminal, work)
}
"""

OWNER_SOURCE = """\
use cerebellum_core::call::CURRENT_CALL;
use std::sync::Arc;

pub struct TerminalArbiter;
tokio :: task_local ! { pub static CALL_TERMINAL: Arc<TerminalArbiter>; }

macro_rules! call_scope {
    ($method:ident, $terminal:ident, $work:expr) => {
        call_scope!(@nest $method, $terminal, $work;
            CALL_TERMINAL, /* keep the list together /* even here */ */ CURRENT_CALL,
            crate::computer_capability::call::DESKTOP_CALL,
            crate::user_browser::call::CHROME_CALL,
            crate :: ability :: call :: ABILITY_CALL,
            crate::grant_enforcement::PERMISSION_CALL)
    };
    (@nest $method:ident, $terminal:ident, $work:expr; $last:path) => {
        $last.$method($terminal, $work)
    };
    (@nest scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.scope($terminal.clone(), call_scope!(@nest scope, $terminal, $work; $($rest),+))
    };
    (@nest sync_scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.sync_scope($terminal.clone(), || call_scope!(@nest sync_scope, $terminal, $work; $($rest),+))
    };
}

pub(crate) fn scope_call<T>(terminal: Arc<TerminalArbiter>, future: impl std::future::Future<Output = T>)
    -> impl std::future::Future<Output = T> {
    Box::pin(call_scope! (scope, terminal, future))
}
pub(crate) fn scope_call_sync<T>(terminal: Arc<TerminalArbiter>, work: impl FnOnce() -> T) -> T {
    call_scope! /* install from the synchronous entry point */ (sync_scope, terminal, work)
}
"""


class CallScopeScanTests(unittest.TestCase):
    def test_agent_data_fixtures_need_a_test_only_condition(self):
        self.complete_tree()
        path = "crates/cerebellum-agent-data/src/lib.rs"
        self.write(path, "#[cfg(any(test, agent_data_fixtures))]\npub mod for_tests;\n")
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.write(path, "#[cfg(any(test, unix))]\npub mod for_tests;\n")
        self.assert_rejected(f"{path}:2: for_tests requires cfg(test) or cfg(agent_data_fixtures)")

    def setUp(self):
        scratch = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "scratch"
        scratch.mkdir(parents=True, exist_ok=True)
        fixture = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(fixture.cleanup)
        self.root = Path(fixture.name)

    def write(self, path, source):
        path = self.root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source, encoding="utf-8")

    def complete_tree(self):
        self.write(OWNER, OWNER_SOURCE)
        for path, name in (
            ("crates/cerebellum-core/src/call.rs", "CURRENT_CALL"),
            ("crates/cerebellum-desktop/src/computer_capability/call.rs", "DESKTOP_CALL"),
            ("crates/cerebellum-chrome/src/user_browser/call.rs", "CHROME_CALL"),
            (ABILITY, "ABILITY_CALL"),
            (PERMISSIONS, "PERMISSION_CALL"),
            (MODE, "CALL_MODE"),
        ):
            self.write(path, f"::tokio::task_local! {{ pub(crate) static {name}: usize; }}\n")
        self.write(MODE_DISPATCH, MODE_SCOPE)
        self.write(MODE_BRIDGE, MODE_SCOPE)
        self.write(FILING_OWNER, FILING_MODE)

    def scan(self):
        return subprocess.run([sys.executable, str(SCANNER), str(self.root)],
                              capture_output=True, text=True, timeout=30)

    def assert_rejected(self, message):
        result = self.scan()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(message, result.stderr)

    def test_owner_and_unaliased_reads_pass(self):
        self.complete_tree()
        self.write(READER, '''\
#[cfg(target_os = "windows")]
mod windows {
    use cerebellum_core::{call::{CURRENT_CALL,}};
    fn current() { let _ = CURRENT_CALL /* read */ . try_with(|value| *value); }
    const DOC: &str = r#" CURRENT_CALL.scope(); call_scope!() "#;
    /* DESKTOP_CALL.sync_scope(); /* nested comment */ */
}
#[cfg(test)]
mod tests {
    fn check() { cerebellum_core::call::r#CURRENT_CALL.with(|_| ()); }
    fn permission() { crate::grant_enforcement::PERMISSION_CALL.try_with(|_| ()); }
    fn mode() { cerebellum_core::call_context::CALL_MODE.try_with(|_| ()); }
}
''')
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("7 slots, 2 arbiter installers, 3 mode installers, 11 Rust source files", result.stdout)

    def test_only_the_two_mode_installers_can_scope_the_accepted_mode(self):
        self.complete_tree()
        self.write(READER, MODE_SCOPE)
        self.assert_rejected(f"{READER}:1: unexpected use of CALL_MODE")
        self.write(READER, "")
        for path in [MODE_DISPATCH, MODE_BRIDGE]:
            with self.subTest(path=path):
                self.write(path, MODE_SCOPE.replace("facts.call_mode.clone()", "default_mode()"))
                self.assert_rejected(f"{path}:1: expected one CALL_MODE scope using the accepted call mode")
                self.write(path, MODE_SCOPE)

    def test_filing_can_only_scope_the_mode_it_read(self):
        self.complete_tree()
        for source in [
            FILING_MODE.replace("scope(mode, task)", "scope(CallMode::Classic, task)"),
            FILING_MODE.replace("inherit_mode(task:", "inherit_mode(mode: CallMode, task:")
            .replace("Ok(mode)", "Ok(_)"),
            FILING_MODE.replace("try_with(Clone::clone)", "try_with(|_| CallMode::Classic)"),
            FILING_MODE.replace("Err(_) => task", "Err(_) => Box::pin(CALL_MODE.scope(fallback, task))"),
        ]:
            with self.subTest(source=source):
                self.write(FILING_OWNER, source)
                self.assert_rejected("expected inherit_mode to scope only the inherited CALL_MODE")

    def test_the_filing_form_cannot_be_a_second_installer(self):
        self.complete_tree()
        self.write(READER, FILING_MODE)
        self.assert_rejected(f"{READER}:3: unexpected use of CALL_MODE")
        self.write(READER, "")
        self.write(FILING_OWNER, FILING_MODE + FILING_MODE.replace("inherit_mode", "other"))
        self.assert_rejected(f"{FILING_OWNER}:9: unexpected use of CALL_MODE")

    def test_empty_tree_fails(self):
        self.assert_rejected("crates:1: no Rust source found")

    def test_launch_owner_can_assign_the_launch_generation(self):
        self.complete_tree()
        self.write(LAUNCH_OWNER, "fn prepare() { LaunchPermit::of_generation(1); }\n")
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_browser_unit_test_fixture_scopes_only_the_current_call(self):
        self.complete_tree()
        self.write(BROWSER_LIB, "#[cfg(test)]\nmod test_call;\n")
        self.write(BROWSER_TEST, BROWSER_FIXTURE_SOURCE)
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write(BROWSER_TEST, BROWSER_FIXTURE_SOURCE.replace("CURRENT_CALL", "CALL_MODE"))
        self.assert_rejected(f"{BROWSER_TEST}:3: unexpected use of CALL_MODE")

    def test_browser_fixture_requires_both_unit_test_conditions(self):
        self.complete_tree()
        for declaration in (
            "mod test_call;\n",
            "#[cfg(any(test, browser_fixtures))]\nmod test_call;\n",
            '#[cfg(test)]\nmod test_call;\n#[path = "test_call.rs"]\nmod alias;\n',
        ):
            with self.subTest(declaration=declaration):
                self.write(BROWSER_LIB, declaration)
                self.write(BROWSER_TEST, BROWSER_FIXTURE_SOURCE)
                self.assert_rejected(f"{BROWSER_TEST}:3: unexpected use of CURRENT_CALL")
        self.write(BROWSER_LIB, "#[cfg(test)]\nmod test_call;\n")
        self.write(BROWSER_TEST, BROWSER_FIXTURE_SOURCE.replace("#![cfg(test)]", ""))
        self.assert_rejected(f"{BROWSER_TEST}:3: unexpected use of CURRENT_CALL")

    def test_browser_fixture_exception_does_not_allow_another_sync_scope(self):
        self.complete_tree()
        self.write(BROWSER_LIB, "#[cfg(test)]\nmod test_call;\n")
        self.write(BROWSER_TEST, BROWSER_FIXTURE_SOURCE +
                   "fn other() { CURRENT_CALL.sync_scope(terminal, work); }\n")
        self.assert_rejected(f"{BROWSER_TEST}:5: unexpected use of CURRENT_CALL")

    def test_browser_fixture_exception_does_not_follow_the_call_to_another_file(self):
        self.complete_tree()
        self.write(READER, BROWSER_FIXTURE_SOURCE)
        self.assert_rejected(f"{READER}:3: unexpected use of CURRENT_CALL")

    def test_other_code_cannot_assign_the_launch_generation(self):
        self.complete_tree()
        self.write(READER, "fn prepare() { LaunchPermit /* owner only */ ::of_generation(1); }\n")
        self.assert_rejected(f"{READER}:1: only {LAUNCH_OWNER} may assign a launch permit's generation")

    def test_desktop_fixture_is_available_to_test_modules_and_test_items(self):
        self.complete_tree()
        self.write("crates/cerebellum/src/lib.rs", '''\
#[cfg(all(test, target_os = "linux"))]
mod outer;
#[cfg(any(all(test, unix), all(test, windows)))]
use cerebellum_desktop::for_tests::root;
''' + MODE_SCOPE)
        self.write("crates/cerebellum/src/outer.rs", "mod nested;\n")
        self.write("crates/cerebellum/src/outer/nested.rs",
                   "use cerebellum_desktop::for_tests::fronting;\n")
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_desktop_fixture_cannot_be_used_in_a_product_cfg_branch(self):
        self.complete_tree()
        path = "crates/cerebellum/src/lib.rs"
        self.write(path, '''\
#[cfg(any(test, windows))]
use cerebellum_desktop::{for_tests::root};
''')
        self.assert_rejected(f"{path}:2: for_tests requires cfg(test)")

    def test_module_fixtures_can_import_fixture_code(self):
        self.complete_tree()
        self.write("crates/cerebellum/src/lib.rs", '''\
#[cfg(any(test, module_fixtures))]
pub mod for_tests;
''' + MODE_SCOPE)
        self.write("crates/cerebellum/src/for_tests.rs",
                   "pub use cerebellum_desktop::for_tests::root;\n")
        result = self.scan()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_module_fixture_import_is_refused_when_a_product_branch_can_use_it(self):
        self.complete_tree()
        path = "crates/cerebellum/src/lib.rs"
        self.write(path, '''\
#[cfg(any(test, module_fixtures, windows))]
use cerebellum_desktop::for_tests::root;
''')
        self.assert_rejected(f"{path}:2: for_tests requires cfg(test) or cfg(module_fixtures)")

    def test_existing_module_fixture_conditions_apply_only_to_the_ability_service(self):
        self.complete_tree()
        self.write_ability_release_guards()
        path = "crates/cerebellum/src/fixture_reader.rs"
        for condition in ('feature = "test-support"', 'app_commands_test_support'):
            self.write(path, f"#[cfg({condition})]\nuse cerebellum_ability_service::for_tests;\n")
            result = self.scan()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.write(path, f"#[cfg(any({condition}, unix))]\nuse cerebellum_ability_service::for_tests;\n")
            self.assert_rejected("for_tests requires cfg(test) or cfg(module_fixtures)")
            self.write(path, f"#[cfg({condition})]\nuse another_provider::for_tests;\n")
            self.assert_rejected("for_tests requires cfg(test) or cfg(module_fixtures)")
        self.write(path, "use cerebellum_ability_service::for_tests;\n")
        self.assert_rejected("for_tests requires cfg(test) or cfg(module_fixtures)")

    def write_ability_release_guards(self, *, feature=True, key=True):
        feature_line = "  'cerebellum test-support'\n" if feature else ""
        key_check = """if [[ ${CEREBELLUM_APP_COMMANDS_REVIEW_REVISION:-} == app-commands-ci ]]; then
  echo 'error: the app commands test review key cannot be used for release.' >&2
  exit 1
fi
""" if key else ""
        self.write("scripts/release-build.sh", f"#!/bin/bash\nreadonly TEST_FEATURES=(\n{feature_line})\n{key_check}")

    def test_old_ability_fixture_conditions_require_their_release_refusals(self):
        self.complete_tree()
        self.write("crates/cerebellum/src/fixture_reader.rs",
                   '#[cfg(feature = "test-support")]\nuse cerebellum_ability_service::for_tests;\n')
        self.write_ability_release_guards(feature=False)
        self.assert_rejected("release must forbid cerebellum test-support")
        self.write_ability_release_guards(key=False)
        self.assert_rejected("release must refuse the app commands test review key")

    def test_desktop_fixture_file_cannot_also_be_included_as_product_code(self):
        self.complete_tree()
        self.write("crates/cerebellum/src/lib.rs", '''\
#[path = "shared.rs"]
#[cfg(test)]
mod test_reader;
#[path = "shared.rs"]
mod product_reader;
''')
        path = "crates/cerebellum/src/shared.rs"
        self.write(path, "use cerebellum_desktop::for_tests::root;\n")
        self.assert_rejected(f"{path}:1: for_tests requires cfg(test)")

    def test_omitted_slot_declaration_fails(self):
        self.complete_tree()
        (self.root / ABILITY).unlink()
        self.assert_rejected(f"{OWNER}:1: missing tokio::task_local! declaration for ABILITY_CALL")

    def test_duplicate_slot_declaration_fails(self):
        self.complete_tree()
        self.write(READER, "tokio::task_local! { static CURRENT_CALL: usize; }\n")
        self.assert_rejected("duplicate tokio::task_local! declaration for CURRENT_CALL")

    def test_omitted_permission_slot_declaration_fails(self):
        self.complete_tree()
        (self.root / PERMISSIONS).unlink()
        self.assert_rejected(f"{OWNER}:1: missing tokio::task_local! declaration for PERMISSION_CALL")

    def test_omitted_macro_slot_fails(self):
        self.complete_tree()
        self.write(OWNER, OWNER_SOURCE.replace(",\n            crate :: ability :: call :: ABILITY_CALL", ""))
        self.assert_rejected("call_scope! must nest exactly these slots in order")

    def test_aliased_import_fails(self):
        self.complete_tree()
        self.write(READER, "\nuse cerebellum_core::call::{CURRENT_CALL /* alias */ as Call};\n")
        self.assert_rejected(f"{READER}:2: unexpected use of CURRENT_CALL")

    def test_omitted_permission_macro_slot_and_direct_rescope_fail(self):
        self.complete_tree()
        self.write(OWNER, OWNER_SOURCE.replace(",\n            crate::grant_enforcement::PERMISSION_CALL", ""))
        self.assert_rejected("call_scope! must nest exactly these slots in order")
        self.write(OWNER, OWNER_SOURCE)
        self.write(READER, "fn bypass() { crate::grant_enforcement::PERMISSION_CALL.scope(call, work); }\n")
        self.assert_rejected(f"{READER}:1: unexpected use of PERMISSION_CALL")

    def test_direct_rescope_in_owner_fails(self):
        self.complete_tree()
        extra = "fn bypass(value: Arc<TerminalArbiter>) { CALL_TERMINAL.sync_scope(value, || ()); }\n"
        self.write(OWNER, OWNER_SOURCE + extra)
        line = len(OWNER_SOURCE.splitlines()) + 1
        self.assert_rejected(f"{OWNER}:{line}: unexpected use of CALL_TERMINAL")

    def test_unexpected_macro_call_in_owner_fails(self):
        self.complete_tree()
        self.write(OWNER, OWNER_SOURCE + "fn bypass() { call_scope!(sync_scope, terminal, work); }\n")
        self.assert_rejected("call_scope! is private to the two call-scope installers")

    def test_single_pair_must_use_the_corresponding_methods(self):
        self.complete_tree()
        self.write(OWNER, OWNER_SOURCE.replace("(sync_scope, terminal, work)", "(scope, terminal, work)"))
        self.assert_rejected("expected one call_scope!(sync_scope, ...) in scope_call_sync")

    def test_slot_cannot_escape_through_other_expressions(self):
        self.complete_tree()
        for statement in (
            "let alias = &cerebellum_core::call::CURRENT_CALL;",
            "cerebellum_core::call::CURRENT_CALL = value;",
            "install(cerebellum_core::call::CURRENT_CALL, value);",
            "install!(cerebellum_core::call::CURRENT_CALL, value);",
            "cerebellum_core::call::CURRENT_CALL\n    .scope(value, future);",
            "tokio::task::LocalKey::sync_scope(&cerebellum_core::call::r#CURRENT_CALL, value, work);",
        ):
            with self.subTest(statement=statement):
                self.write(READER, f"#[cfg(test)]\nfn bypass() {{\n    {statement}\n}}\n")
                self.assert_rejected(f"{READER}:3: unexpected use of CURRENT_CALL")


if __name__ == "__main__":
    unittest.main()
