#!/usr/bin/env python3
"""Exercise the boundary scan with a small Rust module tree."""

import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location(
    "ability_boundary_scan", Path(__file__).with_name("ability-boundary-scan.py")
)
BOUNDARY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BOUNDARY)


class BoundaryTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.write("lib.rs", "mod ability; mod terminal_arbiter; mod tool_dispatch;")
        self.write("tool_dispatch.rs", "mod ability_routes;")
        self.write("terminal_arbiter.rs", "impl crate::ability::CheckedMutation for Proof {}")
        self.write("tool_dispatch/ability_routes.rs", "impl BindProof for Proof {}")

    def write(self, name, source):
        file = self.root / BOUNDARY.MODULE / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(source, encoding="utf-8")

    def errors(self):
        return [name for _, _, name in BOUNDARY.scan(self.root)]

    def test_allowed_path_and_test_only_module(self):
        self.write("ability.rs", """
            use crate::{ability_use::Thing, cingulate_client::route::BoxFuture};
            #[cfg(test)] mod fixture;
            const MESSAGE: &str = "crate::tool_dispatch";
        """)
        self.write("ability/fixture.rs", "use crate::tool_dispatch;")
        self.assertEqual(self.errors(), [])

    def test_mixed_imports_and_relative_paths(self):
        self.write("ability.rs", """
            use crate::{ability_use::Thing, tool_dispatch::{self, Kind as Other}};
            mod nested { use super::super::terminal_arbiter::TerminalArbiter; }
        """)
        self.assertEqual(self.errors(), [
            "tool_dispatch", "tool_dispatch::Kind", "terminal_arbiter::TerminalArbiter"
        ])

    def test_compiling_with_a_review_key_is_not_test_only(self):
        self.write("ability.rs", """
            #[cfg(any(test, organizer_changes_reviewed))]
            fn review() { crate::tool_dispatch::work(); }
        """)
        self.assertEqual(self.errors(), ["tool_dispatch::work"])

    def test_explicit_module_path_is_still_part_of_the_cut(self):
        self.write("ability.rs", '#[path = "elsewhere.rs"] mod nested;')
        self.write("elsewhere.rs", "use super::super::tool_dispatch;")
        self.assertEqual(self.errors(), ["tool_dispatch"])

    def test_proof_implementation_counts(self):
        self.write("ability.rs", "impl BindProof for AnotherProof {}")
        self.write("terminal_arbiter.rs", "impl CheckedMutation for A {} impl CheckedMutation for B {}")
        self.assertEqual(self.errors(), [
            "only tool_dispatch/ability_routes.rs may implement BindProof",
            "expected one product implementation of CheckedMutation, got 2",
            "expected one product implementation of BindProof, got 2",
        ])


if __name__ == "__main__":
    unittest.main()
