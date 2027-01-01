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
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("could not load the ability boundary scanner")
BOUNDARY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BOUNDARY)


class BoundaryTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.write("terminal_arbiter.rs", "impl crate::ability::CheckedMutation for Proof {}")
        self.write("tool_dispatch/ability_routes.rs", "impl BindProof for Proof {}")
        self.write("lib.rs", "pub trait BindProof {}", crate=BOUNDARY.SERVICE)

    def write(self, name, source, crate=BOUNDARY.MODULE):
        file = self.root / crate / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(source, encoding="utf-8")

    def errors(self):
        return [name for _, _, name in BOUNDARY.scan(self.root)]

    def test_importing_a_proof_type_does_not_make_one(self):
        self.write("ability.rs", """
            use cerebellum_permissions::cingulate_client::live_call::LiveCall;
            const MESSAGE: &str = "LiveCall::from_inbound()";
        """, crate=BOUNDARY.SERVICE)
        self.assertEqual(self.errors(), [])

    def test_only_the_module_constructs_live_calls(self):
        self.write("consent_drain.rs", "fn live() { LiveCall::from_inbound(); }")
        self.write("ability.rs", """
            fn live() { cerebellum_permissions::cingulate_client::live_call::LiveCall::from_accepted(); }
        """, crate=BOUNDARY.SERVICE)
        self.assertEqual(self.errors(), ["only the dispatcher may build a LiveCall"])

    def test_even_test_code_does_not_construct_live_calls(self):
        self.write("ability.rs", """
            #[cfg(test)]
            fn live() { LiveCall::from_inbound(); }
        """, crate=BOUNDARY.SERVICE)
        self.assertEqual(self.errors(), ["only the dispatcher may build a LiveCall"])

    def test_empty_ability_crate_cannot_pass(self):
        (self.root / BOUNDARY.SERVICE / "lib.rs").unlink()
        self.assertEqual(self.errors(), ["no Rust sources checked"])

    def test_proof_implementation_counts(self):
        self.write("ability.rs", "impl crate::ability::routes::BindProof for AnotherProof {}", crate=BOUNDARY.SERVICE)
        self.write("terminal_arbiter.rs", "impl CheckedMutation for A {} impl CheckedMutation for B {}")
        self.assertEqual(self.errors(), [
            f"only {BOUNDARY.MODULE / 'tool_dispatch/ability_routes.rs'} may implement BindProof",
            "expected one implementation of CheckedMutation, got 2",
            "expected one implementation of BindProof, got 2",
        ])

    def test_a_proof_implementation_cannot_hide_behind_an_import_alias(self):
        self.write("ability.rs", """
            use crate::ability::routes::BindProof as Proof;
            impl Proof for AnotherProof {}
        """, crate=BOUNDARY.SERVICE)
        self.assertEqual(self.errors(), ["do not rename the BindProof proof trait"])


if __name__ == "__main__":
    unittest.main()
