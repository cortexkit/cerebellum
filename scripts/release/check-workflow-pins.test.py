#!/usr/bin/env python3
"""The pin scan must see every way to write an outside step."""

import contextlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("pins", HERE / "check-workflow-pins.py")
pins = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(pins)

COMMIT = "0123456789abcdef0123456789abcdef01234567"
RUST = f"      - uses: dtolnay/rust-toolchain@{COMMIT} # v1\n        with:\n"


class WorkflowPins(unittest.TestCase):
    def problems(self, text):
        return pins.check(text, "1.2.3")[1]

    def test_a_full_commit_with_its_version_passes(self):
        for step in (
            f"      - uses: actions/checkout@{COMMIT} # v5.1.0\n",
            f"        uses: owner/repo/.github/actions/one@{COMMIT} # untagged, 1 Jan 2026\n",
            "      # uses: actions/checkout@v5\n",
        ):
            self.assertEqual(self.problems(step), [], step)

    def test_anything_that_can_move_is_refused(self):
        for step in (
            "      - uses: actions/checkout@v5\n",
            "      - uses: actions/checkout@main # v5.1.0\n",
            f"      - uses: actions/checkout@{COMMIT[:7]} # v5.1.0\n",
            f"      - uses: actions/checkout@{COMMIT}\n",
            "      - uses: 'actions/checkout@v5'\n",
            '      - "uses": actions/checkout@v5\n',
            "      - {name: x, uses: actions/checkout@v5}\n",
            "      - uses: docker://alpine:3\n",
            "      - uses: ./.github/actions/local\n",
        ):
            self.assertEqual(len(self.problems(step)), 1, step)

    def test_rust_must_be_the_reviewed_version(self):
        for version in ("'1.2.3'", "1.2.3", "1.2.3-${{ matrix.target }}"):
            self.assertEqual(self.problems(f"{RUST}          toolchain: {version}\n"), [])
        for version in ("stable", "'1.2.4'", "nightly"):
            self.assertEqual(len(self.problems(f"{RUST}          toolchain: {version}\n")), 1)
        self.assertEqual(len(self.problems(RUST.partition("        with")[0])), 1)

    def scan(self, workflows):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            (root / "scripts").mkdir()
            (root / "scripts/release-build.sh").write_text("readonly REVIEWED_RUST_VERSION=1.2.3\n")
            (root / ".github/workflows").mkdir(parents=True)
            for name, text in workflows.items():
                (root / ".github/workflows" / name).write_text(text)
            output = io.StringIO()
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                status = pins.main(root)
            return status, output.getvalue()

    def test_a_workflow_that_does_release_work_is_scanned_under_any_name(self):
        good = f"      - uses: actions/checkout@{COMMIT} # v5.1.0\n"
        moving = "      - uses: actions/checkout@v5\n"
        self.assertEqual(self.scan({"release.yml": good, "tests.yml": moving})[0], 0)
        for work in (
            "        run: gh release upload v1 x\n",
            "        run: bash scripts/release/peer-signing.sh release x sign\n",
            "        env: {KEY: '${{ secrets.CEREBELLUM_RELEASE_SIGNING_KEY_PEM }}'}\n",
            f"      - uses: cortexkit/commons/.github/actions/macos-module-app@{COMMIT} # untagged\n",
        ):
            status, output = self.scan({"release.yml": good, "other.yaml": moving + work})
            self.assertEqual(status, 1, work)
            self.assertIn("other.yaml:1:", output)

    def test_an_empty_scan_is_not_a_pass(self):
        self.assertEqual(self.scan({"tests.yml": ""})[0], 1)

    def test_the_repository_passes(self):
        self.assertEqual(pins.main(HERE.parent.parent), 0)


if __name__ == "__main__":
    unittest.main()
