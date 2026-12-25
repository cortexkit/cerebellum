#!/usr/bin/env python3
"""Tests of mail_answers.py and of run-mail-answers.sh.

A stand-in for Mail and for the command answers here. It reads the originals from
the made-up server over IMAP, builds each reply with Python's own mail library and
sends it to that server, so it shares nothing with what judges the replies.

Run: python3 scripts/desk/mail-speed/test_mail_answers.py
"""

import email
import email.message
import email.policy
import html
import imaplib
import json
import os
import pathlib
import re
import shutil
import smtplib
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import unittest

# Loading the scripts as modules must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_answers  # noqa: E402
import mail_lab  # noqa: E402
from mail_answers import FAILED, PASSED, UNKNOWN  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
PROBE = ROOT / "crates/cerebellum/examples/mail_inbox_probe/answers.rs"
ADAPTER = ROOT / "crates/cerebellum/src/ability_use/host_command/mail/desk/message.rs"
SENT = {"result": {"status": "sent"}}
COPIED = {
    "result": {"status": "sent", "copy_to_sender": True},
    "message": "Mail's settings add a copy for the sender, so one also went to billing@example.com.",
}
BELOW = {"outcome": "reply_below_original", "residual_message": True}
BELOW_ARGUMENTS = "--args -SignaturePlacedAboveQuotedText NO"
CC_ARGUMENTS, BCC_ARGUMENTS = "-ReplyToSelf YES", "-BccSelf YES"


# ---------------------------------------------------------------------------
# A stand-in for Mail and the command
# ---------------------------------------------------------------------------


def text_of(mail):
    body = mail.get_body(("plain", "html"))
    if body is None or body.get_content_subtype() == "plain":
        return body.get_content() if body else ""
    # What a page shows, for the simple pages of these mails.
    return html.unescape(re.sub(r"<[^>]*>", "", body.get_content().replace("</p>", "\n")))


def reply_to(original, text):
    """A right reply, as Mail builds one."""
    old = text_of(original).rstrip("\n").splitlines()
    reply = email.message.EmailMessage(policy=email.policy.SMTP)
    reply["From"] = "Billing Example <billing@example.com>"
    reply["To"] = original["From"].addresses[0].addr_spec
    subject = str(original["Subject"] or "")
    reply["Subject"] = subject if subject.startswith("Re:") else ("Re: " + subject).strip()
    if original["Message-ID"]:
        reply["In-Reply-To"] = reply["References"] = str(original["Message-ID"])
    quote = ["> On Monday, Ada Sample wrote:", ">"] + ["> " + line for line in old]
    reply.set_content("\n".join([text, "", *quote]) + "\n")
    page = "<br>".join(html.escape(line).replace("  ", " &nbsp;") for line in text.split("\n"))
    rest = "<br>".join(html.escape(line) for line in old)
    reply.add_alternative(
        "<html><body><div>%s</div><div><blockquote type=\"cite\"><div>On Monday, Ada "
        "Sample wrote:</div><div>%s</div></blockquote></div></body></html>" % (page, rest),
        subtype="html",
    )
    return reply


class Mail:
    """Answers the mails in the inbox of the server whose private folder is given.

    If `below` is set, this Mail puts signatures below the original, and the command
    refuses each reply and leaves its draft."""

    below = False
    # Where this Mail puts the sender in every message.
    copies = ()

    def __init__(self, folder, imap_port=mail_lab.IMAP_PORT, smtp_port=mail_lab.SMTP_PORT):
        self.folder, self.imap_port, self.smtp_port = folder, imap_port, smtp_port

    def client(self):
        client = imaplib.IMAP4("127.0.0.1", self.imap_port, timeout=20)
        client.login(mail_lab.USER, mail_lab.PASSWORD)
        return client

    def inbox(self):
        client = self.client()
        try:
            count = int(client.select()[1][0])
            parts = client.uid("FETCH", "1:*", "(BODY.PEEK[])")[1] if count else []
        finally:
            client.logout()
        raws = [part[1] for part in parts if isinstance(part, tuple)]
        return [email.message_from_bytes(raw, policy=email.policy.default) for raw in raws]

    def original(self, name):
        wanted = mail_answers.sender(name)
        (found,) = [m for m in self.inbox() if m["From"].addresses[0].addr_spec == wanted]
        return found

    def read(self, name):
        with open(os.path.join(self.folder, name), encoding="utf-8") as file:
            return json.load(file)

    def keep(self, name, seen):
        with open(os.path.join(self.folder, "seen-%s.json" % name), "w", encoding="utf-8") as file:
            json.dump(seen, file)

    def send(self, reply, to=None):
        with smtplib.SMTP("127.0.0.1", self.smtp_port, timeout=20) as client:
            to = to or [reply["To"], *("billing@example.com" for _ in self.copies)]
            client.sendmail("billing@example.com", to, reply.as_bytes())

    def draft(self, reply):
        client = self.client()
        answer = client.append("Drafts", None, None, reply.as_bytes())
        client.logout()
        assert answer[0] == "OK", answer

    def answer(self, name, **more):
        """A right answer. `more` replaces what the probe writes down."""
        case = self.read("answer-%s.json" % name)
        reply = reply_to(self.original(name), case["text"])
        if "cc" in self.copies:
            reply["Cc"] = "Billing Example <Billing@example.com>"
        if self.below:
            self.draft(reply)
            more = dict({"reply": BELOW}, **more)
        else:
            self.send(reply)
        self.keep(name, dict(self.fine(name), **more))

    def fine(self, name):
        read = mail_answers.CASES[name].read
        return {
            "reply": COPIED if self.copies else SENT, "took_ms": 3200, "mail_ms": 1400, "files": 0, "kit": None,
            "read_before": read, "read_after": read,
        }

    def open(self, name):
        other = {"subject": mail_answers.OPEN, "To": "open@example.com"}
        self.answer(name, other_before=other, other_after=dict(other))

    def moved(self, name):
        message_id = self.read("answer-%s.json" % name)["message_id"]
        mail_lab.ask(self.folder, {"command": "move-out", "message_id": message_id})
        reply = {"outcome": "original_changed", "message": "It moved."}
        self.keep(name, dict(self.fine(name), reply=reply, left_inbox=True, read_after=None))

    def step(self, what, *names):
        for name in names:
            {"reply": self.answer, "open": self.open, "moved": self.moved}[what](name)

    def end(self):
        paths = pathlib.Path(self.folder).glob("seen-*.json")
        seen = [json.loads(path.read_text(encoding="utf-8")) for path in paths]
        self.keep("end", {"left": 0, "noted": sum(s.get("reply") in (SENT, COPIED) for s in seen)})


class JudgeTest(unittest.TestCase):
    def setUp(self):
        # A Unix socket path must be short, so not under $TMPDIR.
        self.folder = tempfile.mkdtemp(prefix="mail-answers-", dir="/tmp")
        self.lab = mail_lab.Lab(self.folder, imap_port=0, smtp_port=0)
        self.lab.start()
        self.steering = threading.Thread(target=self.lab.steer)
        self.steering.start()
        ports = self.lab.imap.server_address[1], self.lab.smtp.server_address[1]
        self.mail = Mail(self.folder, *ports)
        mail_answers.load(self.folder)

    def tearDown(self):
        mail_lab.ask(self.folder, {"command": "stop"})
        self.steering.join(10)
        self.lab.close()
        shutil.rmtree(self.folder)

    def all_right(self):
        for step in mail_answers.STEPS:
            self.mail.step(*step)

    def judged(self, name, below=False, copied=None):
        contents = mail_lab.ask(self.folder, {"command": "contents"})
        with open(os.path.join(self.folder, "answers-after.json"), "w", encoding="utf-8") as file:
            json.dump(contents, file)
        return mail_answers.judge(mail_answers.Run(self.folder, below, copied), name)

    def check(self, name, verdict, *words, below=False, copied=None):
        found, why = self.judged(name, below, copied)
        self.assertEqual(found, verdict, why)
        for word in words:
            self.assertIn(word, why)
        return why

    def forget(self):
        mail_lab.ask(self.folder, {"command": "clear-sent"})

    # -- a run in which everything is right

    def test_right_replies_pass_every_case(self):
        self.all_right()
        self.mail.end()
        self.check(mail_answers.AFTERWARDS, PASSED, "12 replies noted")
        lines, right = mail_answers.table(mail_answers.Run(self.folder))
        self.assertTrue(right, "\n".join(lines))
        self.assertEqual(lines[0], "14 passed, 0 not passed, 0 not measured, of 14 cases.")
        row = next(line for line in lines if line.startswith("plain "))
        self.assertEqual(row.split()[:4], ["plain", "passed", "3.2", "1.4"])
        self.check("no-id", PASSED, "no In-Reply-To", "no References")
        shown = "\n".join(mail_answers.describe(mail_answers.Run(self.folder)))
        self.assertIn("Email 12 of 12", shown)
        self.assertIn("To: answer-long@example.com", shown)

    # -- a run in which Mail puts the sender into every message

    def test_replies_with_a_copy_pass_when_mail_is_set_to_add_one(self):
        for copies, asked in ((("cc",), "cc"), (("bcc",), "bcc"), (("cc", "bcc"), "both")):
            with self.subTest(asked):
                self.forget()
                self.mail.copies = copies
                self.all_right()
                self.mail.end()
                self.check("plain", PASSED, "messages.reply says so", copied=asked)
                lines, right = mail_answers.table(mail_answers.Run(self.folder, False, asked))
                self.assertTrue(right, "\n".join(lines))
                # The settings as the probe read them say the same as the option.
                with open(os.path.join(self.folder, "copies-set.json"), "w") as file:
                    json.dump({field: field in copies for field in ("cc", "bcc")}, file)
                self.check("plain", PASSED)
                os.unlink(os.path.join(self.folder, "copies-set.json"))
                self.check("plain", FAILED, "wrong about a copy for the sender")

    def test_a_missing_or_wrong_copy_is_named(self):
        self.mail.answer("plain")
        why = self.check("plain", FAILED, "no copy went to the sender", copied="bcc")
        self.assertIn("wrong about a copy for the sender", why)
        self.check("plain", FAILED, "Cc is empty, not billing@example.com", copied="cc")

        self.forget()
        self.mail.copies = ("bcc",)
        self.mail.answer("plain")
        self.check("plain", PASSED, copied="bcc")
        # Either half of what the command says alone is wrong.
        for reply in (SENT, dict(COPIED, message="Sent."), dict(SENT, message=COPIED["message"])):
            self.mail.keep("plain", dict(self.mail.fine("plain"), reply=reply))
            self.check("plain", FAILED, "wrong about a copy for the sender", copied="bcc")

        self.forget()
        original = self.mail.original("plain")
        reply = reply_to(original, mail_answers.answer("plain"))
        self.mail.send(reply, [reply["To"], "billing@example.com", "carol@example.com"])
        self.mail.keep("plain", self.mail.fine("plain"))
        words = "the recipient is answer-plain@example.com, carol@example.com"
        self.check("plain", FAILED, words, copied="bcc")

    # -- a run in which Mail puts signatures below the original

    def test_only_refused_replies_pass_when_mail_puts_them_below(self):
        self.mail.below = True
        self.all_right()
        self.mail.end()
        words = "0 replies noted, no signature, 12 drafts of the refused replies"
        self.check(mail_answers.AFTERWARDS, PASSED, words, below=True)
        self.check("plain", PASSED, "refused as reply_below_original", below=True)
        self.check("moved", PASSED, "refused as original_changed", below=True)
        self.check("open", PASSED, "the other message is as before", below=True)
        lines, right = mail_answers.table(mail_answers.Run(self.folder, True))
        self.assertTrue(right, "\n".join(lines))
        # The same run is wrong when Mail puts signatures on top.
        for name in ("plain", "reply-to", "open", "long", mail_answers.AFTERWARDS):
            self.check(name, FAILED)

        # Any other refusal, a missing one, and an email all the same.
        for name in ("plain", "reply-to"):
            fine = self.mail.fine(name)
            for reply in (
                SENT,
                {"outcome": "reply_not_checked", "residual_message": True},
                {"outcome": "content_mismatch", "cause": "recipients"},
                {"outcome": "original_changed"},
            ):
                self.mail.keep(name, dict(fine, reply=reply))
                self.check(name, FAILED, "not reply_below_original", below=True)
                self.check(mail_answers.AFTERWARDS, FAILED, below=True)
            self.mail.keep(name, dict(fine, reply=BELOW))
        self.mail.send(reply_to(self.mail.original("plain"), mail_answers.answer("plain")))
        self.check("plain", FAILED, "1 email arrived", below=True)

    def test_a_draft_that_no_refusal_explains_is_still_named(self):
        self.mail.below = True
        # It is no longer in the inbox after the run.
        moved = self.mail.original("moved")
        self.all_right()
        self.mail.end()
        self.mail.draft(reply_to(moved, "Hi"))
        self.check(mail_answers.AFTERWARDS, FAILED, "a draft is left: moved", below=True)
        self.check("moved", FAILED, "a draft of it is left", below=True)

    def test_a_run_that_never_began_measured_nothing(self):
        run = mail_answers.Run(self.folder)
        for name in [*mail_answers.CASES, mail_answers.AFTERWARDS]:
            self.assertEqual(mail_answers.judge(run, name)[0], UNKNOWN, name)
        lines, right = mail_answers.table(run)
        self.assertFalse(right)
        self.assertEqual(lines[0], "0 passed, 0 not passed, 14 not measured, of 14 cases.")

    # -- one email

    def changed(self, name, change, to=None):
        """Send a reply that is right except for `change`, and judge it."""
        self.forget()
        original = self.mail.original(name)
        reply = reply_to(original, mail_answers.answer(name))
        self.mail.send(change(reply) or reply, to)
        self.mail.keep(name, self.mail.fine(name))

    def test_everything_that_is_wrong_with_an_email_is_named(self):
        text = mail_answers.answer("plain")

        def field(name, value):
            def change(reply):
                del reply[name]
                if value:
                    reply[name] = value

            return change

        def text_in(old, new):
            """The same change in the source of both text parts."""

            def change(reply):
                for part in reply.iter_parts():
                    content = part.get_content()
                    self.assertIn(old, content)
                    kind = part.get_content_subtype()
                    part.set_content(content.replace(old, new, 1), subtype=kind)

            return change

        def plain(new):
            def change(reply):
                part = reply.get_body(("plain",))
                part.set_content(new(part.get_content()))

            return change

        def attach(data, kind, name):
            def change(reply):
                maintype, subtype = kind.split("/")
                reply.add_attachment(data, maintype=maintype, subtype=subtype, filename=name)

            return change

        first = text.split("\n")[0]
        cases = (
            (field("Subject", "AW: Invoice 3001"), "the subject is"),
            (field("Cc", "carol@example.com"), "Cc is carol@example.com, not empty"),
            (field("Bcc", "carol@example.com"), "Bcc is carol@example.com"),
            (field("To", "carol@example.com"), "To is carol@example.com"),
            (field("From", "team@example.com"), "From is team@example.com"),
            (field("In-Reply-To", None), "In-Reply-To doesn't name the original: missing"),
            (field("References", "<x@example.com>"), "References doesn't name the original"),
            (text_in("this is the answer", "this was the answer"), "our text is not on top"),
            (text_in("no", "No"), "our text is not on top"),
            (plain(lambda old: "Sent by a program.\n" + old), "plain part: our text is not on top"),
            (plain(lambda old: old.replace("Two  sp", "Two sp")), "plain part: other spaces"),
            (plain(lambda old: old.replace("\n\n", "\n", 1)), "plain part: other blank lines"),
            (
                plain(lambda old: "".join("> %s\n" % line for line in old.splitlines())),
                "plain part: our text is part of a quote",
            ),
            (attach(b"%PDF", "application/pdf", "a.pdf"), "went along: application/pdf a.pdf"),
            (attach(b"\x89PNG", "image/png", "logo.png"), "went along: image/png logo.png"),
        )
        for change, words in cases:
            with self.subTest(words):
                self.changed("plain", change)
                self.check("plain", FAILED, words)
        self.assertIn(first, text)

        self.changed("plain", lambda reply: None, to=["carol@example.com"])
        self.check("plain", FAILED, "the recipient is carol@example.com")
        self.changed("plain", lambda reply: None)
        self.check("plain", PASSED)
        self.mail.answer("plain")
        self.check("plain", FAILED, "2 emails arrived")

    def test_a_line_that_is_neither_ours_nor_the_originals_fails_the_case(self):
        for added in ("Greetings from the own signature A", "SECRET TEXT OF ANOTHER EMAIL"):

            def plain(old, new, added=added):
                def change(reply):
                    part = reply.get_body(("plain",))
                    content = part.get_content()
                    self.assertIn(old, content)
                    part.set_content(content.replace(old, new % added, 1))

                return change

            def page(old, new, added=added):
                def change(reply):
                    part = reply.get_body(("html",))
                    content = part.get_content()
                    self.assertIn(old, content)
                    part.set_content(content.replace(old, new % added, 1), subtype="html")

                return change

            for change, kind in (
                (plain("\n> On Monday", "\n%s\n> On Monday"), "plain"),
                (plain("\n> Hello,", "\n> %s\n> Hello,"), "plain"),
                (page("<div><blockquote", "<div>%s</div><div><blockquote"), "HTML"),
                (page("</div></blockquote>", "<br>%s</div></blockquote>"), "HTML"),
                (page("</body>", "%s</body>"), "HTML"),
            ):
                for name in ("plain", "long"):
                    with self.subTest(added=added, kind=kind, name=name):
                        self.changed(name, change)
                        why = self.check(name, FAILED)
                        self.assertEqual(
                            why, "additional text, %s: \u201c%s\u201d" % (kind, added)
                        )

    def test_a_page_that_names_a_picture_without_it_is_only_mentioned(self):
        def change(reply):
            page = reply.get_body(("html",))
            old = page.get_content()
            new = old.replace("</blockquote>", '<img src="cid:x@y"></blockquote>')
            page.set_content(new, subtype="html")

        self.changed("picture", change)
        self.check("picture", PASSED, "without the picture itself")

    def test_the_subject_of_each_original_becomes_the_expected_one(self):
        for name in ("subject-re", "subject-emoji", "subject-none"):
            self.changed(name, lambda reply: None)
            self.check(name, PASSED)

    # -- what the command said

    def test_a_refusal_is_a_result_with_its_reason(self):
        reply = {"outcome": "content_mismatch", "cause": "content", "residual_message": True}
        self.mail.keep("file", dict(self.mail.fine("file"), reply=reply, files=1))
        words = ("messages.reply refused: content_mismatch, content", "a draft may be left")
        self.check("file", FAILED, *words, "Mail counts 1 files in the reply")
        self.mail.answer("file", reply=reply)
        self.check("file", FAILED, "and yet 1 email arrived")

    def test_uncertain_and_nothing_arrived_do_not_pass(self):
        self.mail.keep("plain", self.mail.fine("plain"))
        self.check("plain", FAILED, "no email arrived")
        self.mail.answer("plain", reply={"result": {"status": "uncertain"}})
        self.check("plain", FAILED, "messages.reply said \u201cuncertain\u201d")

    def test_what_the_kit_could_not_do_is_not_measured(self):
        self.check("plain", UNKNOWN, "not run")
        self.mail.keep("plain", {"kit": "the reader doesn't list the mail of case plain"})
        self.check("plain", UNKNOWN, "doesn't list the mail")
        refused = {"outcome": mail_answers.KIT_REFUSED, "residual_message": True}
        self.mail.keep("plain", dict(self.mail.fine("plain"), reply=refused))
        self.check("plain", UNKNOWN, "the kit's own check")

    # -- the cases with rules of their own

    def test_a_reply_never_goes_to_reply_to(self):
        self.mail.answer("reply-to")
        self.check("reply-to", PASSED)
        reply = {"outcome": "content_mismatch", "cause": "recipients", "residual_message": True}
        self.forget()
        self.mail.keep("reply-to", dict(self.mail.fine("reply-to"), reply=reply))
        self.check("reply-to", PASSED, "content_mismatch, recipients", "nothing was sent")
        self.mail.keep("reply-to", dict(self.mail.fine("reply-to"), reply={"outcome": "expired"}))
        self.check("reply-to", FAILED, "refused: expired")
        self.changed("reply-to", lambda reply: None, to=[mail_answers.OTHER_DESK])
        self.check("reply-to", FAILED, "went to Reply-To")

    def test_a_mail_that_moved_is_not_answered(self):
        self.mail.moved("moved")
        self.check("moved", PASSED, "nothing sent, no draft")
        seen = self.mail.read("seen-moved.json")
        self.mail.keep("moved", dict(seen, left_inbox=False))
        self.check("moved", UNKNOWN, "didn't notice")
        said = dict(seen["reply"], residual_message=True)
        self.mail.keep("moved", dict(seen, reply=said))
        self.check("moved", FAILED, "a draft may be left")
        self.mail.keep("moved", dict(seen, reply=SENT))
        self.check("moved", FAILED, "not original_changed")
        draft = email.message.EmailMessage()
        draft["To"], draft["Subject"] = "answer-moved@example.com", "Re: Invoice 3011"
        self.mail.draft(draft)
        self.mail.keep("moved", seen)
        self.check("moved", FAILED, "a draft of it is left")

    def test_a_mail_that_is_still_in_the_inbox_did_not_move(self):
        reply = {"outcome": "original_changed"}
        self.mail.keep("moved", dict(self.mail.fine("moved"), reply=reply, left_inbox=True))
        self.check("moved", UNKNOWN, "isn't in the other folder")

    def test_the_other_message_must_be_as_before(self):
        self.mail.open("open")
        self.check("open", PASSED, "the other message is as before")
        seen = self.mail.read("seen-open.json")
        other = dict(seen["other_before"], To="carol@example.com")
        self.mail.keep("open", dict(seen, other_after=other))
        self.check("open", FAILED, "the other message has another To now")
        self.mail.keep("open", dict(seen, other_after=None))
        self.check("open", UNKNOWN, "could not be read")

    def test_a_long_original_that_is_not_below_the_reply_says_nothing(self):
        self.mail.answer("long")
        self.check("long", PASSED)

        def unquoted(reply):
            short = email.message.EmailMessage(policy=email.policy.SMTP)
            for name in ("From", "To", "Subject", "In-Reply-To", "References"):
                short[name] = reply[name]
            short.set_content(mail_answers.answer("long"))
            return short

        self.changed("long", unquoted)
        self.check("long", UNKNOWN, "didn't put the long original below it")

    # -- after all replies

    def test_everything_that_is_left_afterwards_is_named(self):
        self.all_right()
        self.mail.end()
        end = self.mail.read("seen-end.json")
        for change, words in (
            ({"left": 1}, "1 temporary signatures of ours"),
            ({"noted": 11}, "11 answered emails are noted, but 12 replies went out"),
            ({"noted": 0}, "0 answered emails are noted"),
        ):
            self.mail.keep("end", dict(end, **change))
            self.check(mail_answers.AFTERWARDS, FAILED, words)
        for missing in ("left", "noted"):
            self.mail.keep("end", dict(end, **{missing: None}))
            self.check(mail_answers.AFTERWARDS, UNKNOWN, "not known")
        self.mail.keep("end", end)

        plain = self.mail.read("seen-plain.json")
        self.mail.keep("plain", dict(plain, read_after=False))
        self.check(mail_answers.AFTERWARDS, FAILED, "Mail shows the original as unread now")
        self.mail.keep("plain", dict(plain, read_after=None))
        self.check(mail_answers.AFTERWARDS, UNKNOWN, "the original of plain")
        self.mail.keep("plain", plain)

        for subject in (mail_answers.OPEN, mail_answers.THROWN_AWAY):
            draft = email.message.EmailMessage()
            draft["Subject"] = subject
            self.mail.draft(draft)
        self.check(mail_answers.AFTERWARDS, PASSED)
        self.mail.draft(reply_to(self.mail.original("file"), "Hi"))
        self.check(mail_answers.AFTERWARDS, FAILED, "a draft is left: file")

    def test_a_read_mark_that_changed_on_the_server_is_named(self):
        self.all_right()
        self.mail.end()
        client = self.mail.client()
        client.select()
        for name, change, state in (("no-id", "+FLAGS", "read"), ("plain", "-FLAGS", "unread")):
            sender = mail_answers.sender(name)
            uid = client.uid("SEARCH", "FROM", sender)[1][0].decode()
            self.assertRegex(uid, r"\A\d+\Z")
            self.assertEqual(client.uid("STORE", uid, change, "(\\Seen)")[0], "OK")
            words = "%s: the original is %s on the server now" % (name, state)
            self.check(mail_answers.AFTERWARDS, FAILED, words)
        client.logout()

    def test_an_email_that_belongs_to_no_case_is_named(self):
        self.all_right()
        self.mail.end()
        stray = email.message.EmailMessage()
        stray["Subject"], stray["To"] = "A stray", "carol@example.com"
        stray.set_content("Hi")
        self.mail.send(stray)
        self.check(mail_answers.AFTERWARDS, FAILED, "belongs to no case: \u201cA stray\u201d")

    # -- the mails

    def test_the_originals_are_what_their_cases_need(self):
        mails = {m["From"].addresses[0].addr_spec: m for m in self.mail.inbox()}
        self.assertEqual(len(mails), len(mail_answers.CASES))
        originals = {name: mails[mail_answers.sender(name)] for name in mail_answers.CASES}
        for name, mail in originals.items():
            self.assertEqual(mail["To"].addresses[0].addr_spec, "billing@example.com")
            self.assertEqual(mail["Message-ID"] is None, name == "no-id")
            self.assertEqual(mail["Subject"], mail_answers.CASES[name].subject)
            self.assertIn(mail_answers.last_line(name), " ".join(text_of(mail).split()))
        self.assertGreaterEqual(len(text_of(originals["long"]).encode()), 200 * 1024)
        elsewhere = originals["reply-to"]["Reply-To"].addresses[0].addr_spec
        self.assertEqual(elsewhere, "other-desk@example.com")
        (file,) = originals["file"].iter_attachments()
        self.assertEqual(file.get_content(), mail_answers.FILE)
        page, picture = originals["picture"].iter_parts()
        self.assertIn("cid:%s" % picture["Content-ID"].strip("<>"), page.get_content())
        self.assertEqual(picture.get_content(), mail_answers.PICTURE)

    def test_the_steps_answer_every_mail_once(self):
        asked = [name for _, *names in mail_answers.STEPS for name in names]
        self.assertEqual(asked, list(mail_answers.CASES))

    def test_the_probe_uses_the_same_names(self):
        probe = PROBE.read_text(encoding="utf-8")
        for name in (mail_answers.THROWN_AWAY, mail_answers.OPEN):
            self.assertIn('"%s"' % name, probe)
        for what in {step[0] for step in mail_answers.STEPS}:
            self.assertIn('["%s", ' % what, probe)
        self.assertIn('"%s"' % mail_answers.KIT_REFUSED, ADAPTER.read_text(encoding="utf-8"))


# ---------------------------------------------------------------------------
# The script from start to end
# ---------------------------------------------------------------------------

STUBS = {
    "uname": "echo Darwin",
    "sysctl": "echo 1",
    "sw_vers": "echo 0.0",
    "id": "echo 501",
    "profiles": "exit 0",
    "xcode-select": "exit 0",
    # The script's time limit has to last longer than the run.
    "sleep": '[ "$1" -lt 600 ] || exec /bin/sleep 300; exec /bin/sleep 0.02',
    "open": 'echo "$*" >>"$STAND_IN/opened"; touch "$STAND_IN/mail-runs"',
    # Only Mail is looked for by its name.
    "pgrep": '[ "$1" = -x ] || exec /usr/bin/pgrep "$@"; [ -e "$STAND_IN/mail-runs" ]',
    "pkill": 'rm -f "$STAND_IN/mail-runs"',
}


def stand_in(args):
    """What the script starts in place of the probe. Its Mail is a file that says
    whether Mail runs."""
    command = args[2:]
    runs = os.path.join(os.environ["STAND_IN"], "mail-runs")
    with open(os.path.join(os.environ["STAND_IN"], "asked"), "a", encoding="utf-8") as file:
        file.write(" ".join(command) + "\n")
    if not os.path.exists(runs):
        return 1
    if command == ["quit-mail"]:
        os.unlink(runs)
        return 0
    mail = Mail(os.environ["XDG_DATA_HOME"])
    # As the arguments of its last start say.
    opened = pathlib.Path(os.environ["STAND_IN"], "opened").read_text(encoding="utf-8")
    mail.below = opened.splitlines()[-1].endswith(BELOW_ARGUMENTS)
    arguments = {"cc": CC_ARGUMENTS, "bcc": BCC_ARGUMENTS}
    mail.copies = [field for field, words in arguments.items() if words in opened.splitlines()[-1]]
    # A Mail that runs reads new mails from the server by itself.
    mails = mail.inbox()
    if command[0].startswith("wait-"):
        return 0 if int(command[1]) == len(mails) else 1
    if command == ["answers", "end"]:
        mail.end()
    elif command[0] == "answers" and command[1] != "ready":
        if os.environ.get("STAND_IN_FAULT") == command[2]:
            return 1
        mail.step(*command[1:])
    return 0


class ScriptTest(unittest.TestCase):
    SCRIPT = "run-mail-answers.sh"
    FILES = ("mail_lab.py", "mail_answers.py", SCRIPT)
    # The file whose `stand_in` the script starts in place of the probe.
    TESTS = pathlib.Path(__file__).resolve()

    def setUp(self):
        for port in (mail_lab.IMAP_PORT, mail_lab.SMTP_PORT):
            with socket.socket() as probe:
                if probe.connect_ex(("127.0.0.1", port)) == 0:
                    self.skipTest("another made-up server runs on this computer")
        # The server's Unix socket needs a short path, so not under $TMPDIR.
        self.folder = pathlib.Path(tempfile.mkdtemp(prefix="mail-answers-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.folder)
        self.kit = self.folder / "kit"
        self.desk = self.folder / "desk"
        for folder in (self.kit, self.folder / "bin"):
            folder.mkdir()
        for name in self.FILES:
            shutil.copy(HERE / name, self.kit)
        kit = (HERE / "mail-kit.sh").read_text(encoding="utf-8")
        self.assertEqual(kit.count("\nroot=/tmp/cereb-desk\n"), 1)
        kit = kit.replace("\nroot=/tmp/cereb-desk\n", "\nroot=%s\n" % self.desk)
        (self.kit / "mail-kit.sh").write_text(kit, encoding="utf-8")
        for name, code in STUBS.items():
            self.program(self.folder / "bin" / name, code)
        self.program(self.kit / "disclaim_launch", 'exec "$@"')
        probe = "exec '%s' '%s' stand-in \"$@\"" % (sys.executable, self.TESTS)
        self.program(self.kit / "mail_inbox_probe", probe)

    @staticmethod
    def program(path, code):
        path.write_text("#!/bin/bash\n%s\n" % code, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def start(self, *args, **more):
        path = "%s:%s" % (self.folder / "bin", os.environ["PATH"])
        environment = dict(os.environ, PATH=path, STAND_IN=str(self.folder), **more)
        # Into a file, because the script's time limit can outlive it with a pipe.
        with open(self.folder / "screen", "w+", encoding="utf-8") as screen:
            done = subprocess.run(
                ["/bin/bash", str(self.kit / self.SCRIPT), *args],
                env=environment, stdout=screen, stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL, timeout=600, check=False,
            )
            screen.seek(0)
            return done.returncode, screen.read()

    def asked(self):
        return (self.folder / "asked").read_text(encoding="utf-8").splitlines()

    def test_the_script_takes_right_replies_through_every_case(self):
        code, screen = self.start()
        self.assertEqual(code, 0, screen)
        self.assertIn("14 passed, 0 not passed, 0 not measured", screen)
        self.assertNotIn("ended early", screen)
        steps = ["answers " + " ".join(step) for step in mail_answers.STEPS]
        answers = [line for line in self.asked() if line.startswith("answers ")]
        self.assertEqual(answers, ["answers ready", *steps, "answers end"])
        # Whether replies stay on this computer is checked before the first message.
        self.assertLess(self.asked().index("reply-check"), self.asked().index("answers ready"))
        # Only the report is kept, and Mail is closed.
        (report,) = self.desk.iterdir()
        text = report.read_text(encoding="utf-8")
        self.assertIn("Email 12 of 12", text)
        self.assertIn("14 passed", text)
        self.assertFalse((self.folder / "mail-runs").exists())
        # Mail starts as the person has set it.
        opened = (self.folder / "opened").read_text(encoding="utf-8").splitlines()
        self.assertEqual(set(opened), {"-g -b com.apple.mail"})

    def test_signatures_below_the_original_are_an_argument_of_each_start_of_mail(self):
        code, screen = self.start("--signature-below")
        self.assertEqual(code, 0, screen)
        self.assertIn("14 passed, 0 not passed, 0 not measured", screen)
        self.assertIn("refused as reply_below_original, nothing sent", screen)
        opened = (self.folder / "opened").read_text(encoding="utf-8").splitlines()
        self.assertEqual(opened, ["-g -b com.apple.mail " + BELOW_ARGUMENTS] * 2)
        (report,) = self.desk.iterdir()
        self.assertIn("The server got no email.", report.read_text(encoding="utf-8"))

    def test_a_copy_for_the_sender_is_an_argument_of_each_start_of_mail(self):
        code, screen = self.start("--copy-to-sender", "both")
        self.assertEqual(code, 0, screen)
        self.assertIn("14 passed, 0 not passed, 0 not measured", screen)
        self.assertIn("the sender has a copy, and messages.reply says so", screen)
        opened = (self.folder / "opened").read_text(encoding="utf-8").splitlines()
        wanted = "-g -b com.apple.mail --args %s %s" % (CC_ARGUMENTS, BCC_ARGUMENTS)
        self.assertEqual(opened, [wanted] * 2)

    def test_a_case_that_ends_early_is_not_measured_and_fails_the_run(self):
        code, screen = self.start(STAND_IN_FAULT="file")
        self.assertEqual(code, 1, screen)
        self.assertRegex(screen, r"file +not measured +- +- +not run")
        self.assertIn("13 passed, 0 not passed, 1 not measured", screen)

    def test_a_run_that_stops_early_still_ends_with_the_table(self):
        probe = self.kit / "mail_inbox_probe"
        code = probe.read_text(encoding="utf-8").split("\n", 1)[1]
        self.program(probe, '[ "$3" != reply-check ] || exit 2\n' + code)
        code, screen = self.start()
        self.assertEqual(code, 1, screen)
        self.assertIn("STOPPED: replies can't be sent safely here", screen)
        self.assertIn("0 passed, 0 not passed, 14 not measured", screen)
        self.assertFalse([line for line in self.asked() if line.startswith("answers")])

    def test_it_refuses_a_real_computer_and_unknown_options(self):
        self.assertEqual(self.start("--more")[0], 2)
        self.assertEqual(self.start("--copy-to-sender")[0], 2)
        self.assertEqual(self.start("--copy-to-sender", "to")[0], 2)
        self.program(self.folder / "bin" / "sysctl", "echo 0")
        code, screen = self.start()
        self.assertEqual(code, 2)
        self.assertIn("not a virtual machine", screen)
        self.assertFalse(self.desk.exists())
        self.assertFalse((self.folder / "asked").exists())


if __name__ == "__main__":
    if sys.argv[1:2] == ["stand-in"]:
        sys.exit(stand_in(sys.argv[2:]))
    unittest.main()
