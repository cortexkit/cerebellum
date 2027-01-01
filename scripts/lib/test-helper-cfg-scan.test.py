#!/usr/bin/env python3
"""Test which Rust definitions the test-helper source scan accepts and rejects."""

import subprocess
import sys
import tempfile
from pathlib import Path
from unittest import TestCase, main

SCAN = Path(__file__).with_name("test-helper-cfg-scan.py")


class TestHelperCfgScan(TestCase):
    def check_tree(self, files, status, *diagnostics):
        with tempfile.TemporaryDirectory() as scratch:
            src = Path(scratch) / "crates/demo/src"
            src.mkdir(parents=True)
            for name, text in files.items():
                path = src / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text, encoding="utf-8")
            output = subprocess.run(
                [sys.executable, str(SCAN), scratch], capture_output=True, text=True
            )
        self.assertEqual(output.returncode, status, output.stdout + output.stderr)
        self.assertEqual(output.stderr.splitlines(), list(diagnostics))

    def test_test_only_functions_are_accepted(self):
        self.check_tree({
            "lib.rs": '''
                // fn comment_for_test() {}
                const DOC: &str = "fn string_for_test() {}";
                #[cfg(any(test, feature = "test-support"))]
                #[doc(hidden)]
                pub async fn direct_for_test() {}
                #[cfg(all(unix, any(test, module_fixtures)))]
                impl Demo { fn for_test() {} }
                #[cfg(feature = "desk-probe")]
                mod inline { pub fn probe_for_tests() {} }
                #[cfg(test)]
                mod fixtures;
                mod inner;
            ''',
            "fixtures.rs": "pub fn file_for_test() {}\nmod child;",
            "fixtures/child.rs": "fn child_for_test() {}",
            "inner.rs": "#![cfg(test)]\nfn inner_for_test() {}",
        }, 0)

    def test_one_production_branch_is_enough_to_report_a_definition(self):
        self.check_tree({"lib.rs": '''
            #[cfg(test)] fn previous_for_test() {}
            pub fn for_test() {}
            #[cfg(any(test, unix))]
            pub async fn
                reachable_for_tests() {}
            #[cfg(not(test))]
            fn release_for_test() {}
            #[cfg_attr(test, doc(hidden))]
            fn decorated_for_test() {}
        '''}, 1,
            "crates/demo/src/lib.rs:3: for_test is not behind a test switch",
            "crates/demo/src/lib.rs:6: reachable_for_tests is not behind a test switch",
            "crates/demo/src/lib.rs:8: release_for_test is not behind a test switch",
            "crates/demo/src/lib.rs:10: decorated_for_test is not behind a test switch",
        )

    def test_test_module_does_not_hide_an_ungated_import_of_the_same_file(self):
        self.check_tree({
            "lib.rs": '''
                #[cfg(test)] mod shared;
                #[path = "shared.rs"] mod active;
            ''',
            "shared.rs": "fn shared_for_test() {}",
        }, 1, "crates/demo/src/shared.rs:1: shared_for_test is not behind a test switch")

    def test_cfg_on_argument_does_not_gate_a_later_function(self):
        self.check_tree({"lib.rs": '''
            fn caller() {
                callee(#[cfg(test)] 1);
            }
            fn exposed_for_test() {}
        '''}, 1, "crates/demo/src/lib.rs:5: exposed_for_test is not behind a test switch")

    def test_empty_scan_fails_closed(self):
        self.check_tree({"lib.rs": "fn ordinary() {}"}, 2, "no test-named functions were checked")


if __name__ == "__main__":
    main()
