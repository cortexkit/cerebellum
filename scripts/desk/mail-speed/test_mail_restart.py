#!/usr/bin/env python3
"""Tests of run-mail-restart.sh. What the probe judges is tested beside its code.

Run: python3 scripts/desk/mail-speed/test_mail_restart.py
"""

import os
import pathlib
import socket
import sys
import unittest

# Loading the scripts as modules must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_answers  # noqa: E402
import mail_lab  # noqa: E402
import test_mail_answers  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
PROBE = HERE.parents[2] / "crates/cerebellum/examples/mail_inbox_probe"
CASES = ["window", "front", "outbox", "works"]


def server_takes_mail():
    with socket.socket() as probe:
        return probe.connect_ex(("127.0.0.1", mail_lab.SMTP_PORT)) == 0


def stand_in(args):
    """What the script starts in place of the probe. With an unsaved message Mail
    doesn't quit when it is asked."""
    command = args[2:]
    home = pathlib.Path(os.environ["STAND_IN"])
    runs, unsaved = home / "mail-runs", home / "unsaved"
    server = "" if server_takes_mail() else " (server off)"
    with open(home / "asked", "a", encoding="utf-8") as file:
        file.write(" ".join(command) + server + "\n")
    if not runs.exists():
        return 1
    if command == ["quit-mail"]:
        if unsaved.exists():
            return 1
        runs.unlink()
        return 0
    mails = test_mail_answers.Mail(os.environ["XDG_DATA_HOME"]).inbox()
    if command[0].startswith("wait-"):
        return 0 if int(command[1]) == len(mails) else 1
    if command[0] == "restart":
        if command[2] == "window":
            unsaved.touch()
        return int(command[2] == os.environ.get("STAND_IN_WRONG"))
    return 0


class ScriptTest(test_mail_answers.ScriptTest):
    SCRIPT = "run-mail-restart.sh"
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
        self.program(self.folder / "bin" / "pkill", 'rm -f "$STAND_IN/mail-runs" "$STAND_IN/unsaved"')

    def cases(self):
        return [line for line in self.asked() if line.startswith("restart ")]

    def test_each_case_gets_a_mail_of_its_own_and_only_one_is_without_the_server(self):
        code, screen = self.start()
        self.assertEqual(code, 0, screen)
        self.assertIn("Everything was right: window front outbox works", screen)
        wanted = ["restart plain window", "restart plain front"]
        wanted += ["restart plain outbox (server off)", "restart plain works"]
        self.assertEqual(self.cases(), wanted)
        asked = self.asked()
        for case, before in zip(wanted, [None, *wanted]):
            since = asked[asked.index(before) if before else 0 : asked.index(case)]
            # Nothing is made before the check that all of it stays on this computer.
            self.assertIn("quit-mail", since)
            self.assertLess(since.index("reply-check"), since.index("answers ready"))
        self.assertFalse((self.folder / "mail-runs").exists())

    def test_a_wrong_case_fails_the_run_and_the_others_are_measured_all_the_same(self):
        code, screen = self.start(STAND_IN_WRONG="outbox")
        self.assertEqual(code, 1, screen)
        self.assertIn("NOT everything was measured and right: outbox.", screen)
        self.assertEqual(len(self.cases()), len(CASES))

    def test_one_case_can_be_chosen(self):
        code, screen = self.start("--only", "works")
        self.assertEqual(code, 0, screen)
        self.assertEqual(self.cases(), ["restart plain works"])
        self.assertEqual(self.start("--only", "other")[0], 2)

    def test_the_script_and_the_probe_use_the_same_words(self):
        self.assertIn("plain", mail_answers.CASES)
        run = (PROBE / "run.rs").read_text(encoding="utf-8")
        self.assertIn('["restart", name, case]', run)
        case = (PROBE / "restart_case.rs").read_text(encoding="utf-8")
        for name in CASES:
            self.assertIn('"%s" => Self::' % name, case)
        limit = (PROBE / "limit_case.rs").read_text(encoding="utf-8")
        self.assertIn("pub const NEARLY: u32 = 48;", limit)
        script = (HERE / self.SCRIPT).read_text(encoding="utf-8")
        self.assertIn("48 messages", script)


if __name__ == "__main__":
    if sys.argv[1:2] == ["stand-in"]:
        sys.exit(stand_in(sys.argv[2:]))
    unittest.main()
