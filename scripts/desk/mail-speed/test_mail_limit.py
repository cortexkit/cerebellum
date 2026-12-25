#!/usr/bin/env python3
"""Tests of run-mail-limit.sh. What the probe judges is tested beside its code.

Run: python3 scripts/desk/mail-speed/test_mail_limit.py
"""

import os
import pathlib
import sys
import unittest

# Loading the scripts as modules must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_answers  # noqa: E402
import test_mail_answers  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
PROBE = HERE.parents[2] / "crates/cerebellum/examples/mail_inbox_probe"


def stand_in(args):
    """What the script starts in place of the probe. A Mail at its limit answers
    nothing, and the probe says so with status 4."""
    command = args[2:]
    home = pathlib.Path(os.environ["STAND_IN"])
    with open(home / "asked", "a", encoding="utf-8") as file:
        file.write(" ".join(command) + "\n")
    runs, used_up = home / "mail-runs", home / "used-up"
    if not runs.exists():
        return 1
    if used_up.exists():
        # The script ends Mail without asking it, which only its next start shows.
        if not (home / "ended").exists():
            return 4
        used_up.unlink()
    if command == ["quit-mail"]:
        runs.unlink()
        return 0
    mails = test_mail_answers.Mail(os.environ["XDG_DATA_HOME"]).inbox()
    if command[0].startswith("wait-"):
        return 0 if int(command[1]) == len(mails) else 1
    if command[0] == "limit":
        used_up.touch()
        return int(os.environ.get("STAND_IN_RESULT", "0"))
    return 0


class ScriptTest(test_mail_answers.ScriptTest):
    SCRIPT = "run-mail-limit.sh"
    FILES = ("mail_lab.py", "mail_answers.py", SCRIPT)
    TESTS = pathlib.Path(__file__).resolve()

    # The tests of the other script don't hold for this one.
    test_the_script_takes_right_replies_through_every_case = None
    test_a_case_that_ends_early_is_not_measured_and_fails_the_run = None
    test_a_run_that_stops_early_still_ends_with_the_table = None
    test_signatures_below_the_original_are_an_argument_of_each_start_of_mail = None
    test_a_copy_for_the_sender_is_an_argument_of_each_start_of_mail = None

    def setUp(self):
        super().setUp()
        kill = 'rm -f "$STAND_IN/mail-runs"; [ ! -e "$STAND_IN/used-up" ] || touch "$STAND_IN/ended"'
        self.program(self.folder / "bin" / "pkill", kill)

    def test_mail_is_filled_once_and_started_again_afterwards(self):
        code, screen = self.start()
        self.assertEqual(code, 0, screen)
        self.assertIn("After its restart Mail answers again", screen)
        self.assertIn("Everything was right", screen)
        asked = self.asked()
        self.assertEqual(asked.count("limit plain"), 1)
        # Nothing is made before the check that all of it stays on this computer.
        self.assertLess(asked.index("reply-check"), asked.index("answers ready"))
        self.assertLess(asked.index("answers ready"), asked.index("limit plain"))
        self.assertEqual(asked[asked.index("limit plain") + 1 :], ["accounts", "room 1", "quit-mail"])
        self.assertFalse((self.folder / "mail-runs").exists())

    def test_a_wrong_result_fails_the_run_and_mail_is_started_again_all_the_same(self):
        code, screen = self.start(STAND_IN_RESULT="1")
        self.assertEqual(code, 1, screen)
        self.assertIn("NOT everything was measured and right", screen)
        self.assertIn("After its restart Mail answers again", screen)

    def test_a_mail_that_was_already_at_its_limit_is_started_again_first(self):
        (self.folder / "used-up").touch()
        code, screen = self.start()
        self.assertEqual(code, 0, screen)
        self.assertIn("Mail answers no program after too many messages", screen)

    def test_the_script_and_the_probe_use_the_same_words(self):
        self.assertIn("plain", mail_answers.CASES)
        run = (PROBE / "run.rs").read_text(encoding="utf-8")
        for words in ('["limit", name]', '["room", count]', "const USED_UP: u8 = 4;"):
            self.assertIn(words, run)
        kit = (HERE / "mail-kit.sh").read_text(encoding="utf-8")
        self.assertIn('[ "$status" = 4 ]', kit)
        self.assertIn("40 messages", kit)
        case = (PROBE / "limit_case.rs").read_text(encoding="utf-8")
        self.assertIn("const KIT: u32 = 40;", case)


if __name__ == "__main__":
    if sys.argv[1:2] == ["stand-in"]:
        sys.exit(stand_in(sys.argv[2:]))
    unittest.main()
