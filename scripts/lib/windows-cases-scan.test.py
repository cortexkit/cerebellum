#!/usr/bin/env python3
"""Planted controls for windows-cases-scan.py."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCAN = Path(__file__).with_name("windows-cases-scan.py")


def scan(cases):
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        (root / ".github").mkdir()
        (root / "crates").mkdir()
        (root / ".github/windows-executed-cases.txt").write_text(cases, encoding="utf-8")
        (root / "crates/tests.rs").write_text("#[test]\nfn it_runs() {}\n", encoding="utf-8")
        return subprocess.run(
            [sys.executable, str(SCAN), str(root)], capture_output=True, text=True, check=False
        )


class WindowsCases(unittest.TestCase):
    def test_a_test_that_exists_passes(self):
        result = scan("# a comment\n\ndesk-x64 tests::it_runs\ndesk-arm64 tests::it_runs\n")
        self.assertEqual((result.returncode, result.stderr), (0, ""))

    def test_a_renamed_test_a_broken_or_doubled_line_and_an_empty_list_fail(self):
        for cases, said in [
            ("desk-x64 tests::it_ran\n", ":1: no such test in crates/: tests::it_ran"),
            ("tests::it_runs\n", ":1: expected a phase and a test name"),
            ("# only a comment\n", "names no test"),
            (
                "desk-x64 tests::it_runs\n# more\ndesk-x64 tests::it_runs\n",
                ":3: already in line 1: desk-x64 tests::it_runs",
            ),
        ]:
            with self.subTest(cases):
                result = scan(cases)
                self.assertEqual(result.returncode, 1)
                self.assertIn(said, result.stderr)


if __name__ == "__main__":
    unittest.main()
