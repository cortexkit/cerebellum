#!/usr/bin/env python3
"""Tests of mail_signatures.py and of run-mail-signatures.sh.

The stand-in for Mail and for the commands is the one of test_mail_answers.py, and
here it also has a list of signatures, of which it may give one to a new message.

Run: python3 scripts/desk/mail-speed/test_mail_signatures.py
"""

import collections
import email.message
import email.policy
import html
import json
import os
import pathlib
import shutil
import sys
import tempfile
import threading
import unittest
import unittest.mock

# Loading the scripts as modules must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_answers  # noqa: E402
import mail_lab  # noqa: E402
import mail_signatures  # noqa: E402
import test_mail_answers  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
PROBE = HERE.parents[2] / "crates/cerebellum/examples/mail_inbox_probe/signatures.rs"
TEXTS = {name: text for text, name in mail_signatures.ADDED.items()}


def new_email(name, text):
    mail = email.message.EmailMessage(policy=email.policy.SMTP)
    mail["From"], mail["To"] = "billing@example.com", "ada@example.com"
    mail["Subject"] = mail_lab.product_subject(name)
    mail.set_content(text + "\n")
    page = "<br>".join(html.escape(line).replace("  ", " &nbsp;") for line in text.split("\n"))
    mail.add_alternative("<html><body><div>%s</div></body></html>" % page, subtype="html")
    return mail


class Mail(test_mail_answers.Mail):
    """`state` is the file with Mail's settings: which signature it gives a new
    message, and whether an old temporary one is in the list."""

    def __init__(self, folder, state, **ports):
        super().__init__(folder, **ports)
        self.state = pathlib.Path(state)

    def settings(self):
        fresh = {"chosen": "Sequentially", "list": ["Work"], "number": 0}
        return json.loads(self.state.read_text()) if self.state.exists() else fresh

    def change(self, **values):
        self.state.write_text(json.dumps(dict(self.settings(), **values)))

    def signature(self):
        """What Mail gives the next message by itself. A row of numbers stands in for
        chance, so that each kind of email gets each signature."""
        now = self.settings()
        self.change(number=now["number"] + 1)
        if now["chosen"] == "random":
            return now["list"][1:][now["number"] // 3 % len(now["list"][1:])]
        return "Own A" if now["chosen"] == "own" else None

    def plain(self, name, reply, adds=True):
        given = self.signature() if adds else None
        text = TEXTS.get(given, "")
        mail = self.reply_to(name, text) if reply else new_email(name, text)
        self.send(mail)
        self.keep(name, {"signature": given, "why": None})

    def reply_to(self, name, text):
        wanted = mail_answers.sender(name)
        (found,) = [m for m in self.inbox() if m["From"].addresses[0].addr_spec == wanted]
        return test_mail_answers.reply_to(found, text)

    def ours(self, name, reply, text=None):
        """A right email of the commands. They delete the old temporary signature."""
        text = mail_answers.answer(name) if text is None else text
        self.change(list=[one for one in self.settings()["list"] if one != "old text"])
        if reply:
            self.send(self.reply_to(name, text))
            self.keep(name, {"reply": test_mail_answers.SENT, "kit": None})
        else:
            self.send(new_email(name, text))
            self.keep(name, {"why": "", "signature": "none", "left": 0})

    def step(self, *step, adds=True):
        what, name = step[:-1], step[-1]
        if what == ("signatures", "choose"):
            self.change(chosen=name)
        elif step == ("signatures", "begin"):
            before = pathlib.Path(self.folder, "signatures-before")
            before.write_text(json.dumps({"chosen": self.settings()["chosen"]}))
            self.change(list=["Work", "Own A", "Own B"])
        elif step == ("signatures", "plant"):
            self.change(list=["Work", "Own A", "Own B", "old text"])
        elif step == ("signatures", "back"):
            before = pathlib.Path(self.folder, "signatures-before")
            self.change(chosen=json.loads(before.read_text())["chosen"], list=["Work"])
            before.unlink()
        elif what[0] == "signatures":
            self.plain(name, what[1] == "reply", adds)
        else:
            self.ours(name, what[0] == "answers")


class JudgeTest(unittest.TestCase):
    def setUp(self):
        # A Unix socket path must be short, so not under $TMPDIR.
        self.folder = tempfile.mkdtemp(prefix="mail-signatures-", dir="/tmp")
        self.lab = mail_lab.Lab(self.folder, imap_port=0, smtp_port=0)
        self.lab.start()
        self.steering = threading.Thread(target=self.lab.steer)
        self.steering.start()
        ports = self.lab.imap.server_address[1], self.lab.smtp.server_address[1]
        state = os.path.join(self.folder, "mails-settings")
        self.mail = Mail(self.folder, state, imap_port=ports[0], smtp_port=ports[1])
        self.assertEqual(mail_signatures.load(self.folder), 66)

    def tearDown(self):
        mail_lab.ask(self.folder, {"command": "stop"})
        self.steering.join(10)
        self.lab.close()
        shutil.rmtree(self.folder)

    def run_all(self, adds=True):
        self.mail.step("signatures", "begin")
        for step in mail_signatures.steps():
            self.mail.step(*step.split(), adds=adds)

    def judge(self, name):
        _, maker, kind, _ = name.split("-")
        judge = mail_signatures.judge_ours if maker == "ours" else mail_signatures.judge_control
        return judge(mail_signatures.Run(self.folder), name, kind)

    def test_the_control_names_what_mail_added_and_ours_are_right(self):
        self.run_all()
        lines, right = mail_signatures.table(mail_signatures.Run(self.folder))
        shown = "\n".join(lines)
        self.assertTrue(right, shown)
        self.assertRegex(shown, r"own +new +Own A 3 +right 3\n")
        self.assertRegex(shown, r"random +reply +Own [AB] \d, Own [AB] \d +right 10\n")
        self.assertRegex(shown, r"old +new +.*old text \d.* right 10\n")
        self.assertIn("own, new emails: Mail added a signature to 3 of 3", shown)
        self.assertIn("none, replies: Mail added nothing to the 10 emails", shown)
        self.assertNotIn("NOTHING", shown)

    def test_a_control_without_any_signature_says_that_ours_prove_nothing(self):
        self.run_all(adds=False)
        lines, right = mail_signatures.table(mail_signatures.Run(self.folder))
        self.assertTrue(right, "\n".join(lines))
        proves = [line for line in lines if "Mail added NOTHING" in line]
        self.assertEqual(len(proves), 6)
        self.assertIn("prove nothing here", proves[0])

    def test_a_run_that_never_began_measured_nothing(self):
        lines, right = mail_signatures.table(mail_signatures.Run(self.folder))
        self.assertFalse(right)
        self.assertEqual(lines[0], "NOT every email was measured and right.")
        self.assertRegex("\n".join(lines), r"random +new +not measured 10 +not measured 10\n")
        self.assertIn("the control was NOT measured", "\n".join(lines))

    def test_any_line_that_is_added_makes_an_email_of_ours_wrong(self):
        for kind, reply in (("new", False), ("reply", True)):
            for number, added in enumerate(mail_signatures.ADDED, 1):
                name = "random-ours-%s-%02d" % (kind, number)
                self.mail.ours(name, reply, mail_answers.answer(name) + "\n\n" + added)
                verdict, why = self.judge(name)
                self.assertEqual(verdict, "wrong")
                self.assertIn("additional text, plain: \u201c%s\u201d" % added, why)
                self.assertIn("additional text, HTML: \u201c%s\u201d" % added, why)

    def test_a_refusal_and_what_was_not_run_are_no_right_email(self):
        refused = {"outcome": "content_mismatch", "cause": "content", "residual_message": True}
        self.mail.keep("old-ours-reply-01", {"reply": refused, "kit": None})
        verdict, why = self.judge("old-ours-reply-01")
        self.assertEqual((verdict, "content_mismatch" in why), ("refused", True))
        self.mail.keep("old-ours-new-01", {"why": "the command would refuse: mail_failed"})
        self.assertEqual(self.judge("old-ours-new-01")[0], "refused")
        self.assertEqual(self.judge("old-ours-new-02"), ("not measured", "not run"))
        # The old signature could not be put into the list before this one.
        self.mail.ours("old-ours-new-03", False)
        self.assertEqual(self.judge("old-ours-new-03"), ("right", ""))
        pathlib.Path(self.folder, "step-failed-old-ours-new-03").touch()
        self.assertEqual(self.judge("old-ours-new-03"), ("not measured", "not run"))
        self.mail.keep("own-ours-new-01", {"why": "", "left": 0})
        self.assertEqual(self.judge("own-ours-new-01"), ("wrong", "0 emails arrived"))

    def test_a_control_with_another_text_is_named(self):
        self.mail.send(new_email("own-control-new-01", "Something else"))
        self.mail.keep("own-control-new-01", {"signature": None, "why": None})
        self.assertEqual(self.judge("own-control-new-01"), ("other text", "Something else"))


class StepsTest(unittest.TestCase):
    def test_chance_gets_ten_emails_of_each_kind_and_the_old_text_comes_back_each_time(self):
        steps = mail_signatures.steps()
        chosen, seen, before = None, collections.Counter(), None
        for step in steps:
            if step.startswith("signatures choose "):
                chosen = step.split()[-1]
            elif step != "signatures plant":
                setting, maker, kind, _ = step.split()[-1].split("-")
                seen[setting, maker, kind] += 1
                self.assertEqual(chosen, "random" if setting == "old" else setting)
                self.assertEqual(before == "signatures plant", setting == "old", step)
            before = step
        kinds = [(maker, kind) for maker in ("control", "ours") for kind in ("new", "reply")]
        for setting, count in (("none", 10), ("own", 3), ("random", 10), ("old", 10)):
            self.assertEqual([seen[(setting, *kind)] for kind in kinds], [count] * 4)
        self.assertEqual(len(seen), 16)

    def test_the_probe_uses_the_same_words(self):
        probe = PROBE.read_text(encoding="utf-8")
        for text in mail_signatures.ADDED:
            self.assertIn('"%s"' % text, probe)
        for what in ("begin", "plant", "back"):
            self.assertIn('["%s"] =>' % what, probe)
        for what in ("message", "reply"):
            self.assertIn('["%s", name]' % what, probe)
        for what in {setting.choose for setting in mail_signatures.SETTINGS.values()}:
            self.assertIn('["choose", "%s"]' % what, probe)
        self.assertIn('"signatures-before"', probe)


def stand_in(args):
    """What the script starts in place of the probe."""
    command = args[2:]
    home = pathlib.Path(os.environ["STAND_IN"])
    with open(home / "asked", "a", encoding="utf-8") as file:
        file.write(" ".join(command) + "\n")
    if not (home / "mail-runs").exists():
        return 1
    made = home / "made"
    if command == ["quit-mail"]:
        (home / "mail-runs").unlink()
        made.unlink(missing_ok=True)
        return 0
    number = int(made.read_text()) if made.exists() else 0
    # The scripts must start Mail again before it made this many messages.
    limit = int(os.environ.get("STAND_IN_LIMIT", "40"))
    if command[0] == "room":
        return 4 if number + int(command[1]) >= limit else 0
    if command[0] == "product" or command[:2] in (
        ["signatures", "message"], ["signatures", "reply"], ["answers", "reply"], ["answers", "ready"]
    ):
        made.write_text(str(number + 1))
        if number + 1 >= limit:
            return 1
    mail = Mail(os.environ["XDG_DATA_HOME"], home / "mails-settings")
    # A Mail that runs reads new mails from the server by itself.
    mails = mail.inbox()
    if command[0].startswith("wait-"):
        return 0 if int(command[1]) == len(mails) else 1
    if os.environ.get("STAND_IN_FAULT") == " ".join(command):
        return 1
    if command[0] in ("signatures", "product") or command[:2] == ["answers", "reply"]:
        mail.step(*command)
    return 0


class ScriptTest(test_mail_answers.ScriptTest):
    SCRIPT = "run-mail-signatures.sh"
    FILES = ("mail_lab.py", "mail_answers.py", "mail_signatures.py", SCRIPT)
    TESTS = pathlib.Path(__file__).resolve()

    def setUp(self):
        super().setUp()
        # Two emails of each kind are enough here, and much faster.
        script = self.kit / "mail_signatures.py"
        code = script.read_text(encoding="utf-8")
        self.assertEqual((code.count(", False, 10)"), code.count(", True, 10\n")), (2, 1))
        code = code.replace(", False, 10)", ", False, 2)").replace(", True, 10\n", ", True, 2\n")
        script.write_text(code, encoding="utf-8")
        settings = mail_signatures.SETTINGS
        fewer = {name: one._replace(count=min(one.count, 2)) for name, one in settings.items()}
        fewer["own"] = settings["own"]
        patched = unittest.mock.patch.dict(settings, fewer)
        patched.start()
        self.addCleanup(patched.stop)

    # The tests of the other script don't hold for this one.
    test_the_script_takes_right_replies_through_every_case = None
    test_a_case_that_ends_early_is_not_measured_and_fails_the_run = None
    test_a_run_that_stops_early_still_ends_with_the_table = None
    test_signatures_below_the_original_are_an_argument_of_each_start_of_mail = None
    test_a_copy_for_the_sender_is_an_argument_of_each_start_of_mail = None

    def settings(self):
        settings = json.loads((self.folder / "mails-settings").read_text(encoding="utf-8"))
        return settings["chosen"], settings["list"]

    def test_the_script_runs_every_step_and_puts_the_signatures_back(self):
        code, screen = self.start()
        self.assertEqual(code, 0, screen)
        self.assertIn("Every email of ours was right.", screen)
        self.assertNotIn("ended early", screen)
        asked = [line for line in self.asked() if line.split()[0] in ("signatures", "product")
                 or line.startswith("answers reply ")]
        wanted = ["signatures begin", *mail_signatures.steps(), "signatures back"]
        self.assertEqual(asked, wanted)
        self.assertEqual(self.settings(), ("Sequentially", ["Work"]))
        (report,) = self.desk.iterdir()
        self.assertIn("What the control says:", report.read_text(encoding="utf-8"))
        self.assertFalse((self.folder / "mail-runs").exists())

    def test_mail_is_started_again_before_it_made_too_many_messages(self):
        code, screen = self.start(STAND_IN_LIMIT="10")
        self.assertEqual(code, 0, screen)
        self.assertIn("Every email of ours was right.", screen)
        self.assertGreater(screen.count("Mail is started again"), 2)
        asked = self.asked()
        self.assertGreater(asked.count("quit-mail"), 3)
        for before, after in zip(asked, asked[1:]):
            # Mail deletes an old text of ours only through the email that follows it.
            if before == "signatures plant":
                self.assertRegex(after, "^(signatures (message|reply)|product|answers reply) ")

    def test_a_setting_that_can_t_be_made_runs_none_of_its_emails(self):
        code, screen = self.start(STAND_IN_FAULT="signatures choose own")
        self.assertEqual(code, 1, screen)
        self.assertRegex(screen, r"own +new +not measured 3 +not measured 3\n")
        self.assertRegex(screen, r"random +new +Own [AB] .* right 2\n")
        self.assertFalse([line for line in self.asked() if "own-ours" in line])
        self.assertEqual(self.settings(), ("Sequentially", ["Work"]))

    def test_a_stopped_run_and_a_killed_one_before_it_are_put_right(self):
        # What a run leaves that was killed after it chose a signature.
        killed = self.desk / "mail-signatures-19990101-000000"
        killed.mkdir(parents=True)
        for folder in (self.desk, killed):
            folder.chmod(0o700)
        (killed / "signatures-before").write_text('{"chosen": "Work"}')
        (self.folder / "mails-settings").write_text(
            '{"chosen": "random", "list": ["Work", "Own A", "Own B"], "number": 0}'
        )
        code, screen = self.start(STAND_IN_FAULT="signatures begin")
        self.assertEqual(code, 1, screen)
        self.assertIn("STOPPED: the signatures for the run could not be made", screen)
        self.assertIn("NOT every email was measured and right.", screen)
        self.assertEqual(self.settings(), ("Work", ["Work"]))
        self.assertFalse((killed / "signatures-before").exists())


if __name__ == "__main__":
    if sys.argv[1:2] == ["stand-in"]:
        sys.exit(stand_in(sys.argv[2:]))
    unittest.main()
