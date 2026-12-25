#!/usr/bin/env python3
"""Tests of mail_lab.py with Python's own IMAP and SMTP clients.

Run: python3 scripts/desk/mail-speed/test_mail_lab.py
"""

import email
import email.policy
import email.utils
import html
import imaplib
import json
import os
import pathlib
import plistlib
import re
import shutil
import smtplib
import socket
import sys
import tempfile
import threading
import time
import unittest

# Loading the server as a module must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_lab  # noqa: E402
from mail_lab import ADDRESS, PASSWORD, USER  # noqa: E402

COUNT = 200

# What Mail makes of a text that a program set as the content: a quote.
QUOTED = (
    "From: Billing Example <billing@example.com>\r\n"
    "To: ada@example.com\r\n"
    "Subject: Invoice for %(name)s\r\n"
    "Message-ID: <quoted@example.com>\r\n"
    "%(extra)s"
    'Content-Type: multipart/alternative; boundary="edge"\r\n\r\n'
    "--edge\r\n"
    "Content-Type: text/plain; charset=utf-8\r\n\r\n"
    "> Thank you for the invoice.\r\n"
    "> Second line with \u00fc and \u20ac.\r\n"
    ">\r\n"
    "> Answer for case %(name)s.\r\n\r\n"
    "--edge\r\n"
    "Content-Type: text/html; charset=utf-8\r\n\r\n"
    "<html><head><title>Answer for case %(name)s.</title></head><body>"
    '<div class="Apple-Mail-URLShareWrapperClass"><blockquote type="cite">'
    "Thank you for the\r\ninvoice.<br>Second line with \u00fc and &euro;.<br><br>"
    "Answer&nbsp;for case <b>%(name)s</b>.</blockquote></div></body></html>\r\n"
    "--edge--\r\n"
)
# The same text as normal text above a mail that is really quoted.
NORMAL = (
    "From: Billing Example <billing@example.com>\r\n"
    "To: ada@example.com\r\n"
    "Subject: Re: Invoice\r\n"
    "Message-ID: <normal@example.com>\r\n"
    "%(extra)s"
    'Content-Type: multipart/alternative; boundary="edge"\r\n\r\n'
    "--edge\r\n"
    "Content-Type: text/plain; charset=utf-8\r\n\r\n"
    "Thank you for the invoice.\r\n"
    "Second line with \u00fc and \u20ac.\r\n\r\n"
    "Answer for case %(name)s.\r\n\r\n"
    "> Original text for case %(name)s.\r\n\r\n"
    "--edge\r\n"
    "Content-Type: text/html; charset=utf-8\r\n\r\n"
    "<html><body><div>Thank you for the invoice.</div>"
    "<div>Second line with \u00fc and \u20ac.</div><div><br></div>"
    "<div>Answer for case %(name)s.</div>"
    '<blockquote type="cite"><div>Original text for case %(name)s.</div></blockquote>'
    "</body></html>\r\n"
    "--edge--\r\n"
)


class LabTest(unittest.TestCase):
    def setUp(self):
        # A Unix socket path must be short, so not under $TMPDIR.
        self.folder = tempfile.mkdtemp(prefix="mail-lab-", dir="/tmp")
        self.lab = mail_lab.Lab(self.folder, imap_port=0, smtp_port=0)
        self.lab.store.load(COUNT)
        self.lab.start()
        self.steering = threading.Thread(target=self.lab.steer)
        self.steering.start()
        self.clients = []

    def tearDown(self):
        for client in self.clients:
            client.shutdown()
        self.steer("stop")
        self.steering.join(10)
        self.lab.close()
        shutil.rmtree(self.folder)

    def steer(self, command, **extra):
        return mail_lab.ask(self.folder, dict(command=command, **extra))

    def client(self, select=True):
        client = imaplib.IMAP4("127.0.0.1", self.lab.imap.server_address[1], timeout=20)
        self.clients.append(client)
        self.assertEqual(client.login_cram_md5(USER, PASSWORD)[0], "OK")
        if select:
            self.assertEqual(client.select()[0], "OK")
        return client

    def ok(self, answer):
        self.assertEqual(answer[0], "OK", answer)
        return answer[1]

    def uids(self, client, *keys):
        return self.ok(client.uid("SEARCH", *(keys or ("ALL",))))[0].split()

    # -- the servers

    def test_only_this_computer_can_reach_the_servers(self):
        self.assertEqual(self.lab.imap.server_address[0], "127.0.0.1")
        self.assertEqual(self.lab.smtp.server_address[0], "127.0.0.1")

    def test_login_needs_the_password_and_comes_first(self):
        port = self.lab.imap.server_address[1]
        client = imaplib.IMAP4("127.0.0.1", port, timeout=20)
        self.clients.append(client)
        with self.assertRaises(imaplib.IMAP4.error):
            client.login(USER, "wrong")
        with self.assertRaises(imaplib.IMAP4.error):
            client.login_cram_md5(USER, "wrong")
        # imaplib itself refuses commands before the login, so write this one.
        client.send(b'x1 LIST "" "*"\r\n')
        self.assertTrue(client.readline().startswith(b"x1 NO"))
        self.assertEqual(client.login(ADDRESS, PASSWORD)[0], "OK")
        plain = imaplib.IMAP4("127.0.0.1", port, timeout=20)
        self.clients.append(plain)
        secret = ("\0%s\0%s" % (USER, PASSWORD)).encode()
        self.ok(plain.authenticate("PLAIN", lambda _: secret))

    def test_folders_are_listed_with_their_use(self):
        client = self.client(select=False)
        listed = b"\n".join(self.ok(client.list()))
        for name, use in mail_lab.FOLDERS:
            self.assertIn(name.encode(), listed)
            self.assertIn((use or "").encode(), listed)
        self.assertEqual(len(self.ok(client.list('""', "J%"))), 1)
        self.assertEqual(self.ok(client.select()), [str(COUNT).encode()])
        status = self.ok(client.status("Junk", "(MESSAGES UIDNEXT)"))[0]
        self.assertIn(b"MESSAGES %d" % (COUNT // 50), status)

    def test_a_folder_can_be_made_renamed_and_removed(self):
        client = self.client()
        self.ok(client.create("Projects"))
        self.assertEqual(client.create("Projects")[0], "NO")
        self.ok(client.rename("Projects", '"Old projects"'))
        self.assertIn(b"Old projects", b"".join(self.ok(client.list())))
        self.ok(client.delete('"Old projects"'))
        self.assertEqual(client.delete("INBOX")[0], "NO")

    # -- reading

    def test_fetch_returns_flags_envelope_headers_structure_and_body(self):
        client = self.client()
        uid = self.uids(client)[-1].decode()
        plan = list(self.lab.store.boxes["INBOX"].mails.values())[-1].plan
        raw = mail_lab.render(plan)
        parts = self.ok(
            client.uid(
                "FETCH", uid,
                "(UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)",
            )
        )
        line = parts[0].decode()
        self.assertIn("UID " + uid, line)
        self.assertIn("RFC822.SIZE %d" % len(raw), line)
        self.assertIn('"%s"' % plan.message_id, line)
        self.assertIn('"TEXT" "PLAIN" ("CHARSET" "utf-8")', line)
        fetched = self.ok(
            client.uid("FETCH", uid, "(BODY.PEEK[HEADER.FIELDS (To MESSAGE-ID)] BODY.PEEK[]<5.20>)")
        )
        self.assertRegex(fetched[0][1], rb"\ATo: [^\r]*\r\nMessage-ID: [^\r]*\r\n\r\n\Z")
        self.assertIn(b"<5>", fetched[1][0])
        self.assertEqual(fetched[1][1], raw[5:25])
        # Peeking leaves a mail unread, and reading it in full marks it read.
        self.assertNotIn(b"Seen", self.ok(client.uid("FETCH", uid, "FLAGS"))[0])
        self.assertEqual(self.ok(client.uid("FETCH", uid, "(BODY[])"))[0][1], raw)
        self.assertIn(b"Seen", self.ok(client.uid("FETCH", uid, "FLAGS"))[0])

    def test_an_attachment_arrives_whole_and_its_parts_match_the_mail(self):
        client = self.client()
        newest = list(self.lab.store.boxes["INBOX"].mails.items())[::-1]
        uid, stored = next(item for item in newest if item[1].plan.kind == "attach")
        raw = mail_lab.render(stored.plan)
        mail = email.message_from_bytes(raw)
        text, file = mail.get_payload()
        self.assertEqual(len(file.get_payload(decode=True)), 1024 * 1024)
        wanted = "(BODY.PEEK[1] BODY.PEEK[2] BODY.PEEK[2.MIME])"
        fetched = self.ok(client.uid("FETCH", str(uid), wanted))
        self.assertEqual(fetched[0][1].decode(), text.get_payload())
        self.assertEqual(fetched[1][1].decode().split(), file.get_payload().split())
        self.assertIn(b"Content-Disposition: attachment", fetched[2][1])
        shape = self.ok(client.uid("FETCH", str(uid), "BODYSTRUCTURE"))[0].decode()
        self.assertIn('"APPLICATION" "OCTET-STREAM"', shape)
        self.assertIn("BASE64\" %d" % len(fetched[1][1]), shape)
        self.assertIn('("ATTACHMENT" ("FILENAME"', shape)
        self.assertIn('"MIXED"', shape)

    def test_search_by_flag_header_date_and_number(self):
        client = self.client()
        everything = self.uids(client)
        self.assertEqual(len(everything), COUNT)
        unread = self.uids(client, "UNSEEN")
        self.assertEqual(self.uids(client, "NOT", "SEEN"), unread)
        self.assertEqual(self.uids(client, "OR", "SEEN", "UNSEEN"), everything)
        self.assertEqual(self.uids(client, "UID", "3:5"), [b"3", b"4", b"5"])
        plan = self.lab.store.boxes["INBOX"].mails[4].plan
        self.assertEqual(
            self.uids(client, "HEADER", "Message-ID", '"%s"' % plan.message_id), [b"4"]
        )
        day = time.strftime("%d-%b-%Y", time.gmtime(time.time() - 86400))
        recent = self.uids(client, "SINCE", day)
        self.assertTrue(recent and len(recent) < COUNT)
        junk = self.uids(client, "KEYWORD", "$Junk")
        self.assertEqual(len(junk), COUNT // 40)
        self.assertTrue(set(self.uids(client, "(KEYWORD", "$Junk", "SEEN)")) <= set(junk))

    def test_an_unknown_command_is_refused_and_named_in_the_log(self):
        client = self.client()
        typ, _ = client.uid("SEARCH", "ALL")
        self.assertEqual(typ, "OK")
        with self.assertRaises(imaplib.IMAP4.error):
            client._simple_command("UID", "SORT", "ALL")
        self.assertEqual(self.uids(client)[0], b"1")
        with open(self.lab.log, encoding="utf-8") as log:
            self.assertIn("BAD UID: unknown UID command", log.read())

    # -- changing

    def test_flags_copy_move_delete_and_append(self):
        client = self.client()
        self.ok(client.uid("STORE", "2", "+FLAGS", "(\\Flagged)"))
        self.assertIn(b"Flagged", self.ok(client.uid("FETCH", "2", "FLAGS"))[0])
        self.ok(client.uid("STORE", "2", "-FLAGS.SILENT", "(\\Flagged)"))
        self.assertNotIn(b"Flagged", self.ok(client.uid("FETCH", "2", "FLAGS"))[0])
        self.ok(client.uid("COPY", "2", "Archive"))
        self.ok(client._simple_command("UID", "MOVE", "3", "Archive"))
        self.ok(client.uid("STORE", "4", "+FLAGS", "(\\Deleted)"))
        self.ok(client.uid("EXPUNGE", "5"))
        self.assertIn(b"4", self.uids(client))
        self.ok(client.expunge())
        left = self.uids(client)
        self.assertEqual(left[:3], [b"1", b"2", b"5"])
        counts = self.steer("status")
        self.assertEqual(counts["inbox"], COUNT - 2)
        self.assertEqual(counts["folders"]["Archive"], 2)
        raw = b"From: ada@example.com\r\nSubject: Kept\r\n\r\nLine\r\n"
        self.ok(client.append("Sent", "(\\Seen)", time.time() - 9000, raw))
        self.ok(client.select("Sent"))
        self.assertEqual(self.ok(client.fetch("1", "(RFC822)"))[0][1], raw)

    # -- steering while a client is connected

    def test_a_new_mail_reaches_a_client_that_waits(self):
        client = self.client()
        client.send(b"x1 IDLE\r\n")
        self.assertTrue(client.readline().startswith(b"+"))
        self.steer("add", kind="html")
        self.assertEqual(client.readline(), b"* %d EXISTS\r\n" % (COUNT + 1))
        client.send(b"DONE\r\n")
        while not client.readline().startswith(b"x1 OK"):
            pass
        newest = self.uids(client)[-1].decode()
        head = self.ok(client.uid("FETCH", newest, "(BODY.PEEK[HEADER])"))[0][1]
        self.assertIn(b"To: billing@example.com", head)
        self.assertRegex(head, rb"Message-ID: <html\.%06d\." % (COUNT + 1))

    def test_a_mail_that_moves_out_and_back_gets_a_new_number(self):
        client = self.client()
        before = self.uids(client)
        self.assertEqual(self.steer("move-out")["inbox"], COUNT - 1)
        self.ok(client.noop())
        self.assertEqual(self.uids(client), before[:-1])
        self.assertEqual(self.steer("move-back")["inbox"], COUNT)
        self.ok(client.noop())
        self.assertEqual(self.uids(client)[:-1], before[:-1])
        self.assertGreater(int(self.uids(client)[-1]), int(before[-1]))

    def test_new_numbers_end_the_connection_and_change_the_validity(self):
        client = self.client()
        validity = self.steer("status")["validity"]
        ids = self.message_ids(client)
        self.assertEqual(self.steer("status")["fetched"], COUNT)
        answer = self.steer("renumber")
        self.assertGreater(answer["validity"], validity)
        self.assertEqual(answer["fetched"], 0)
        with self.assertRaises((imaplib.IMAP4.abort, OSError)):
            client.noop()
            client.noop()
        again = self.message_ids(self.client())
        self.assertEqual(list(again.values()), list(ids.values()))
        self.assertFalse(set(again) & set(ids))

    def message_ids(self, client):
        found = {}
        for part in self.ok(client.uid("FETCH", "1:*", "(BODY.PEEK[HEADER.FIELDS (Message-ID)])")):
            if isinstance(part, tuple):
                uid = re.search(rb"UID (\d+)", part[0]).group(1)
                found[uid] = part[1].strip()
        return found

    # -- mail for the reader of one address

    def truth(self, name, **extra):
        self.steer("source-truth", name=name, **extra)
        with open(os.path.join(self.folder, "truth-%s.json" % name), encoding="utf-8") as file:
            return json.load(file)

    def test_the_server_says_what_a_reader_should_answer_now(self):
        self.steer("load-source", count=COUNT)
        truth = self.truth("first", texts=[COUNT])
        self.assertEqual(truth["kinds"], list(mail_lab.SOURCE_KINDS))
        mails = {mail["number"]: mail for mail in truth["mails"]}
        self.assertEqual(sorted(mails), list(range(1, COUNT + 1)))
        self.assertEqual([number for number, mail in mails.items() if "text" in mail], [COUNT])
        unread = next(mail for mail in mails.values() if not mail["read"])
        client = self.client()
        self.ok(client.uid("STORE", str(unread["uid"]), "+FLAGS", "(\\Seen $Junk)"))
        now = {mail["number"]: mail for mail in self.truth("second")["mails"]}
        self.assertEqual(now[unread["number"]], dict(unread, read=True, junk=True))
        self.assertIn("error", self.steer("source-truth", name="../other"))

    def test_three_mails_arrive_two_of_them_to_our_address(self):
        self.steer("load-source", count=COUNT)
        self.assertEqual(self.steer("add-three")["inbox"], COUNT + 3)
        added = self.truth("three")["mails"][-3:]
        self.assertEqual([mail["number"] for mail in added], [COUNT + 1, COUNT + 2, COUNT + 3])
        self.assertEqual([mail["ours"] for mail in added], [True, False, True])
        self.assertEqual([len(mail["cc"]) for mail in added], [0, 0, 1])
        self.assertFalse(any(mail["read"] or mail["junk"] for mail in added))

    def test_a_named_mail_moves_out_and_back(self):
        self.steer("load-source", count=COUNT)
        before = {mail["number"]: mail["uid"] for mail in self.truth("before")["mails"]}
        self.steer("move-out", number=150)
        out = {mail["number"]: mail["uid"] for mail in self.truth("out")["mails"]}
        self.assertEqual(set(before) - set(out), {150})
        self.steer("move-back")
        back = {mail["number"]: mail["uid"] for mail in self.truth("back")["mails"]}
        self.assertEqual(set(back), set(before))
        self.assertGreater(back[150], max(before.values()))
        self.assertIn("error", self.steer("move-out", number=COUNT + 9))

    # -- sending

    def test_the_sink_keeps_mail_on_this_computer(self):
        with smtplib.SMTP("127.0.0.1", self.lab.smtp.server_address[1], timeout=20) as client:
            client.login(USER, PASSWORD)
            client.sendmail(ADDRESS, ["ada@example.com"], "Subject: Hi\r\n\r\n.dot\r\n")
        files = list(pathlib.Path(self.folder, "sent").iterdir())
        self.assertEqual(len(files), 1)
        self.assertEqual(files[0].read_bytes(), b"Subject: Hi\r\n\r\n.dot\r\n")

    def send(self, name, recipients, text, port=None):
        port = port or self.lab.smtp.server_address[1]
        with smtplib.SMTP("127.0.0.1", port, timeout=20) as client:
            client.sendmail(ADDRESS, recipients, text.encode())

    def test_a_reply_is_described_with_its_envelope_headers_and_text(self):
        self.steer("load-replies")
        self.assertEqual(self.steer("status")["inbox"], len(mail_lab.REPLY_MAILS))
        raw = (
            "From: Billing Example <billing@example.com>\r\n"
            "To: =?utf-8?Q?B=C3=BCro?= <ada@example.com>\r\n"
            "Subject: Re: Invoice\r\n 1001\r\n"
            "Message-ID: <answer@example.com>\r\n"
            "In-Reply-To: <reply-1.s7@example.com>\r\n"
            "X-Mailer: test\r\n"
            "Content-Type: text/plain; charset=utf-8\r\n"
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n"
            "Gr=C3=BC=C3=9Fe\r\n\r\nAnswer for=\r\n case 1.\r\n"
        )
        self.send("1", ["ada@example.com", "ben@example.com"], raw)
        client = self.client()
        found = self.uids(client, "HEADER", "Message-ID", '"<reply-1.s7@example.com>"')
        self.ok(client.uid("STORE", found[0].decode(), "+FLAGS", "(\\Answered)"))
        self.ok(client.append("Sent", "(\\Seen)", time.time(), raw.encode()))
        lines = "\n".join(mail_lab.received(self.folder, "1", wait=0))
        for wanted in (
            "mail 1 of 1",
            "envelope sender: billing@example.com",
            "envelope recipients: ada@example.com, ben@example.com",
            "To: =?utf-8?Q?B=C3=BCro?= <ada@example.com>  (reads: B\u00fcro <ada@example.com>)",
            "Subject: Re: Invoice 1001\n",
            "In-Reply-To: <reply-1.s7@example.com>",
            "References: (no such header)",
            "Auto-Submitted: (no such header)",
            "other headers: X-Mailer, Content-Transfer-Encoding",
            "| Gr\u00fc\u00dfe",
            "carries the text of this case: yes",
            "quotes the original's text: no",
            "copy with this Message-ID: yes",
            "the original has the flags: \\Answered",
            "new in Sent: 1; saved to Drafts: 0",
        ):
            self.assertIn(wanted, lines)
        self.assertEqual(self.steer("clear-sent"), {"removed": 1})
        self.assertEqual(list(pathlib.Path(self.folder, "envelopes").iterdir()), [])
        after = "\n".join(mail_lab.received(self.folder, "2a", wait=0))
        self.assertIn("received NOTHING", after)
        self.assertIn("flags: none", after)
        self.assertIn("new in Sent: 0", after)

    def test_a_recipient_is_refused_on_request_and_only_then(self):
        self.steer("smtp", state="refuse", address=mail_lab.REFUSED)
        with self.assertRaises(smtplib.SMTPRecipientsRefused) as refusal:
            self.send("8a", [mail_lab.REFUSED.upper()], "Subject: No\r\n\r\nText\r\n")
        self.assertEqual(list(refusal.exception.recipients.values())[0][0], 550)
        self.assertEqual(self.steer("clear-sent"), {"removed": 0})
        self.send("8a", ["ada@example.com"], "Subject: Yes\r\n\r\nText\r\n")
        self.steer("smtp", state="accept")
        self.send("8a", [mail_lab.REFUSED], "Subject: Yes\r\n\r\nText\r\n")
        self.assertEqual(self.steer("clear-sent"), {"removed": 2})

    def test_the_smtp_side_goes_off_with_its_connections_and_comes_back(self):
        port = self.lab.smtp.server_address[1]
        kept = smtplib.SMTP("127.0.0.1", port, timeout=20)
        kept.ehlo()
        self.assertNotIn("error", self.steer("smtp", state="off"))
        with self.assertRaises((smtplib.SMTPServerDisconnected, OSError)):
            kept.docmd("NOOP")
            kept.docmd("NOOP")
        kept.close()
        with self.assertRaises(ConnectionRefusedError):
            smtplib.SMTP("127.0.0.1", port, timeout=20)
        self.steer("smtp", state="off")
        # Reading mail goes on meanwhile.
        self.assertEqual(len(self.uids(self.client())), COUNT)
        self.steer("smtp", state="on")
        self.send("8b", ["ada@example.com"], "Subject: Back\r\n\r\nText\r\n", port)
        self.assertEqual(self.steer("clear-sent"), {"removed": 1})

    def seen(self, name, **values):
        facts = dict({"title": "a way", "ended": "sent", "window_ms": 0, "front": "no"}, **values)
        path = pathlib.Path(self.folder, "seen-%s.json" % name)
        path.write_text(json.dumps(facts), encoding="utf-8")

    def keep_row(self, name):
        lines, row = mail_lab.text_result(self.folder, name, wait=0)
        path = pathlib.Path(self.folder, "row-%s.json" % name)
        path.write_text(json.dumps(row), encoding="utf-8")
        return "\n".join(lines), row

    def test_a_text_that_was_sent_becomes_a_row_of_the_table(self):
        self.steer("load-texts")
        self.assertEqual(self.steer("status")["inbox"], len(mail_lab.TEXT_MAILS))
        self.seen("product", window_ms=120, front="on top")
        self.send("product", ["ada@example.com"], QUOTED % {"name": "product", "extra": ""})
        lines, row = self.keep_row("product")
        self.assertIn("received 1 mails and 0 drafts", lines)
        self.assertIn("text/plain: 0 lines of the text as normal text, 3 as a quote", lines)
        self.assertIn("In-Reply-To: (no such header)", lines)
        self.assertEqual((row["arrived"], row["quoted"], row["thread"]), ("yes", "yes", "no"))
        self.steer("clear-sent")

        name = "reply-paragraph"
        extra = "In-Reply-To: %s\r\n" % mail_lab.reply_message_id(name, 7)
        self.seen(name)
        self.send(name, ["ada@example.com"], NORMAL % {"name": name, "extra": extra})
        lines, row = self.keep_row(name)
        self.assertIn("the mail to answer has the flags: none", lines)
        self.assertEqual((row["arrived"], row["quoted"], row["thread"]), ("yes", "no", "yes"))
        self.steer("clear-sent")

        self.send(name, ["ada@example.com"],
                  (NORMAL % {"name": name, "extra": extra}).replace("\r\n--edge--", "Own A\r\n--edge--"))
        lines, row = self.keep_row(name)
        self.assertIn("additional text: 1 lines\n      HTML: \u201cOwn A\u201d", lines)
        table = [line for line in mail_lab.text_table(self.folder) if line.startswith(name)]
        self.assertIn("FAILED: 1 lines of additional text; sent", table[0])
        self.steer("clear-sent")
        self.send(name, ["ada@example.com"], NORMAL % {"name": name, "extra": extra})
        self.keep_row(name)
        self.steer("clear-sent")

        self.seen("word", ended="stopped", why="make the element: Reply(-1708)")
        self.keep_row("word")
        pathlib.Path(self.folder, "case-running").write_text("character", encoding="utf-8")
        table = mail_lab.text_table(self.folder)
        self.assertEqual(len([line for line in table if line.endswith("not run")]),
                         len(mail_lab.TEXT_CASES) - 4)
        rows = {line.split()[0]: line.split() for line in table if line}
        self.assertEqual(rows["product"][1:], ["yes", "yes", "no", "120", "on", "top", "sent"])
        self.assertEqual(rows["reply-paragraph"][1:], ["yes", "no", "yes", "none", "no", "sent"])
        self.assertEqual(rows["word"][1:6], ["no", "-", "-", "none", "no"])
        self.assertIn("Reply(-1708)", " ".join(rows["word"]))
        self.assertEqual(rows["character"][-1], "interrupted")

    def test_a_saved_draft_is_kept_for_the_probe_and_the_last_one_counts(self):
        name = "product-draft"
        self.seen(name, ended="saved")
        client = self.client()
        first = (QUOTED % {"name": name, "extra": ""}).encode()
        last = (NORMAL % {"name": name, "extra": ""}).encode()
        for raw in (first, last):
            self.ok(client.append("Drafts", "(\\Draft)", time.time(), raw))
        kept = sorted(pathlib.Path(self.folder, "drafts").iterdir())
        self.assertEqual([path.read_bytes() for path in kept], [first, last])
        lines, row = self.keep_row(name)
        self.assertIn("received 0 mails and 2 drafts", lines)
        self.assertIn("the last draft", lines)
        self.assertEqual((row["arrived"], row["quoted"]), ("yes", "no"))
        self.assertEqual(self.steer("clear-sent"), {"removed": 0})
        self.assertEqual(list(pathlib.Path(self.folder, "drafts").iterdir()), [])

    def test_drafts_left_from_sent_emails_are_told_from_the_saved_ones(self):
        client = self.client()
        subjects = ["Invoice for new-tab", "Invoice for new-tab-draft", "Invoice for new-euro"]
        for subject in subjects:
            raw = ("Subject: %s\r\n\r\nText\r\n" % subject).encode()
            self.ok(client.append("Drafts", "(\\Draft)", time.time(), raw))
        self.assertEqual(mail_lab.product_left(self.folder), subjects[::2])
        # Mail marks a draft it no longer needs before it removes it.
        self.ok(client.select("Drafts"))
        self.ok(client.store("1", "+FLAGS", "(\\Deleted)"))
        self.assertEqual(mail_lab.product_left(self.folder), [subjects[2]])

    def test_the_control_socket_reports_a_wrong_command(self):
        self.assertIn("unknown command", self.steer("other")["error"])
        with socket.socket(socket.AF_UNIX) as raw:
            raw.connect(self.lab.socket_path)
            raw.sendall(b"not json\n")
            self.assertIn(b"error", raw.recv(1000))
        self.assertEqual(self.steer("status")["inbox"], COUNT)


class TextTest(unittest.TestCase):
    def verdict(self, name, text):
        mail = email.message_from_bytes(text.encode())
        return mail_lab.text_verdict(mail_lab.text_state(name, mail))

    def test_a_text_inside_a_quote_is_told_from_one_above_a_quote(self):
        values = {"name": "product", "extra": ""}
        self.assertEqual(self.verdict("product", QUOTED % values), ("yes", "yes"))
        self.assertEqual(self.verdict("product", NORMAL % values), ("yes", "no"))

    def test_a_quote_in_only_one_part_is_named(self):
        values = {"name": "product", "extra": ""}
        head, plain, page = (NORMAL % values).split("--edge\r\n")
        quoted_page = (QUOTED % values).split("--edge\r\n")[2]
        self.assertEqual(
            self.verdict("product", "--edge\r\n".join((head, plain, quoted_page))),
            ("yes", "HTML only"),
        )
        quoted_plain = (QUOTED % values).split("--edge\r\n")[1]
        self.assertEqual(
            self.verdict("product", "--edge\r\n".join((head, quoted_plain, page))),
            ("yes", "plain only"),
        )

    def more(self, name, text):
        mail = email.message_from_bytes(text.encode())
        return [line for _, line in mail_lab.more_text(name, mail)]

    def test_only_ours_and_the_answered_mail_are_no_additional_text(self):
        values = {"name": "reply-word", "extra": ""}
        self.assertEqual(self.more("reply-word", NORMAL % values), [])
        self.assertEqual(self.more("reply-word", QUOTED % values), [])
        # A new message answers nothing, so it can't quote anything.
        old = "".join("> %s\r\n" % line for line in mail_lab.original_lines("reply-word"))
        by = "On 22 Dec 2026, at 18:40, Ada Sample <ada@example.com> wrote:"
        head = "Content-Type: text/plain; charset=utf-8\r\n\r\n"
        text = head + "\r\n".join(mail_lab.text_lines("reply-word")) + "\r\n\r\n"
        self.assertEqual(self.more("reply-word", text + "> %s\r\n>\r\n" % by + old), [])
        self.assertEqual(self.more("reply-word", text + by + "\r\n\r\n" + old), [])
        added = "Greetings from the own signature A"
        for mail in (text + added + "\r\n" + old, text + old + "> %s\r\n" % added):
            self.assertEqual(self.more("reply-word", mail), [added])
        other = by.replace("Ada Sample", "Carol Sample")
        self.assertEqual(self.more("reply-word", text + other + "\r\n" + old), [other])
        self.assertEqual(self.more("reply-word", text + by + "\r\n" + by + "\r\n"), [by])
        new = text.replace("reply-word", "word")
        self.assertIn(by, self.more("word", new + by + "\r\n" + old))

    def test_a_missing_text_is_not_a_quote(self):
        head = "Subject: Hi\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
        self.assertEqual(self.verdict("product", head), ("no", "-"))
        self.assertEqual(self.verdict("product", head + "Other text\r\n"), ("no", "-"))
        some = head + "Thank you for the invoice.\r\n"
        self.assertEqual(self.verdict("product", some), ("partly", "no"))
        # The text of another case has the same first lines, but not the last.
        other = NORMAL % {"name": "mailto", "extra": ""}
        self.assertEqual(self.verdict("product", other), ("partly", "no"))


def product_mail(case, plain=None, page=None, flowed=False):
    """A mail as Mail writes it for a text that was set as the signature."""
    text = mail_lab.product_text(case)
    if plain is None:
        plain = text
    if page is None:
        page = "".join(
            "<div>%s</div>" % html.escape(line)
            .replace("  ", "&nbsp; ")
            .replace("\t", '<span style="white-space: pre;">\t</span>')
            for line in text.split("\n")
        )
    kind = "text/plain; charset=utf-8" + ("; format=flowed; delsp=yes" if flowed else "")
    part = "--edge\r\nContent-Type: %s\r\n\r\n%s\r\n"
    return (
        "Subject: %s\r\nContent-Type: multipart/alternative; boundary=edge\r\n\r\n"
        % mail_lab.product_subject(case)
        + part % (kind, plain)
        + part % ("text/html; charset=utf-8", "<html><body>%s</body></html>" % page)
        + "--edge--\r\n"
    ).encode()


def product_problems(case, raw):
    return mail_lab.product_problems(case, email.message_from_bytes(raw))[0]


class ProductTest(unittest.TestCase):
    def test_ten_different_texts_hold_what_can_go_wrong(self):
        texts = mail_lab.PRODUCT_TEXTS
        self.assertEqual((len(texts), len(set(texts.values()))), (10, 10))
        whole = "\n".join(texts.values())
        for wanted in ("\u00fc", "\u20ac", "\U0001f680", "\t", "  ", "<b>", "\n> ", "https://"):
            self.assertIn(wanted, whole)
        self.assertEqual(texts["long"].count("\n"), 199)
        self.assertEqual([name for name in texts if texts[name].endswith("\n")], ["line-break"])

    def test_every_text_is_right_when_it_arrives_unchanged(self):
        for case in mail_lab.PRODUCT_CASES + mail_lab.PRODUCT_DRAFTS:
            self.assertEqual(product_problems(case, product_mail(case)), [], case)

    def test_a_draft_needs_no_plain_part_and_an_email_does(self):
        self.assertEqual(product_problems("new-tab-draft", product_mail("new-tab-draft", "")), [])
        self.assertEqual(
            product_problems("new-tab", product_mail("new-tab", "")), ["plain: 2 lines missing"]
        )
        only = b"Content-Type: text/plain; charset=utf-8\r\n\r\nName\tAmount\r\nInvoice 7\t42\r\n"
        self.assertEqual(product_problems("new-tab", only), ["no HTML part"])
        self.assertEqual(product_problems("new-tab-draft", only), ["no HTML part"])

    def test_a_quote_is_found_also_around_a_line_that_begins_with_the_mark(self):
        for case in mail_lab.PRODUCT_CASES:
            text = mail_lab.product_text(case)
            lines = len([line for line in text.split("\n") if line])
            plain = "".join("> %s\r\n" % line for line in text.split("\n"))
            page = '<blockquote type="cite">%s</blockquote>' % html.escape(text).replace(
                "\n", "<br>"
            )
            self.assertEqual(
                product_problems(case, product_mail(case, plain, page)),
                ["plain: %d lines as a quote" % lines, "HTML: %d lines as a quote" % lines],
                case,
            )

    def test_lost_spaces_and_tabs_and_the_wrapper_of_shared_content_are_named(self):
        page = "<div>Two  spaces  here.</div><div>And one here.</div>"
        self.assertEqual(
            product_problems("new-spaces", product_mail("new-spaces", page=page)),
            ["HTML: other spaces in 1 lines"],
        )
        page = "<div>Name\tAmount</div><div>Invoice 7\t42</div>"
        self.assertEqual(
            product_problems("new-tab", product_mail("new-tab", page=page)),
            ["HTML: other spaces in 2 lines"],
        )
        page = '<div class="URLShareWrapperClass">Here is the page:<br>It opens in a browser.</div>'
        self.assertEqual(
            product_problems("new-link", product_mail("new-link", page=page)),
            ["HTML: 1 lines missing", "HTML: wrapped as shared content"],
        )

    def test_every_additional_line_is_reported_in_either_part(self):
        own = "Greetings from the own signature A"
        other = "SECRET TEXT OF ANOTHER EMAIL"
        for case in mail_lab.PRODUCT_CASES + mail_lab.PRODUCT_DRAFTS:
            text = mail_lab.product_text(case)
            right = product_mail(case).decode()
            for added in (own, other):
                mail = product_mail(case, plain=text + "\n\n" + added)
                wanted = "additional text, plain: \u201c%s\u201d" % added
                self.assertEqual(product_problems(case, mail), [wanted], case)
                for place in ("<body>", "</body>"):
                    page = "<div>%s</div>" % added
                    page = place + page if place == "<body>" else page + place
                    mail = right.replace(place, page).encode()
                    wanted = "additional text, HTML: \u201c%s\u201d" % added
                    self.assertEqual(product_problems(case, mail), [wanted], case)

    def test_additional_text_is_found_wherever_it_hides(self):
        case, text = "new-tab", mail_lab.product_text("new-tab")
        # The same line twice, a line behind a quote mark, and one that only a
        # wrong reading of the soft breaks would hide in the quoted one before it.
        for plain, added, flowed in (
            (text + "\nInvoice 7\t42", ["Invoice 7 42"], False),
            (text + "\n> Quoted by nobody", ["Quoted by nobody"], False),
            (text + "\n> One \nTwo", ["Two", "One"], True),
        ):
            problems = product_problems(case, product_mail(case, plain, flowed=flowed))
            shown = ["additional text, plain: \u201c%s\u201d" % line for line in added]
            self.assertEqual(problems, shown)
        page = "<div>%s</div>" % text.replace("\n", "</div><div>")
        page = page.replace("\t", '<span style="white-space: pre;">\t</span>')
        quoted = page + '<blockquote type="cite">Quoted by nobody</blockquote>'
        self.assertEqual(
            product_problems(case, product_mail(case, page=quoted)),
            ["additional text, HTML: \u201cQuoted by nobody\u201d"],
        )
        # A part of its own, and one of another type.
        for kind in ("text/plain", "text/html", "text/rtf"):
            more = "--edge\r\nContent-Type: %s\r\n\r\nA part more\r\n--edge--" % kind
            mail = product_mail(case).decode().replace("--edge--", more).encode()
            (problem,) = product_problems(case, mail)
            self.assertIn("A part more", problem)

    def test_a_flowed_text_is_read_without_its_soft_breaks(self):
        # Mail wraps long lines this way and marks lines that begin with `>`.
        plain = "You \r\nwrote:\r\n > Please check  \r\nthe amount.\r\nIt is right.\r\n"
        raw = product_mail("new-quote-mark", plain.replace("You ", "You  "), flowed=True)
        self.assertEqual(product_problems("new-quote-mark", raw), [])

    def test_the_table_counts_what_is_right_and_names_the_rest(self):
        with tempfile.TemporaryDirectory() as folder:
            for box in ("sent", "drafts"):
                os.mkdir(os.path.join(folder, box))
            mail_lab.write_product_texts(folder)
            path = pathlib.Path(folder, "text-new-line-break-draft.txt")
            self.assertEqual(path.read_bytes(), b"This text ends\nwith a line break.\n")
            for case in mail_lab.PRODUCT_CASES + mail_lab.PRODUCT_DRAFTS:
                box = "drafts" if case.endswith("-draft") else "sent"
                pathlib.Path(folder, box, case + ".eml").write_bytes(product_mail(case))
                pathlib.Path(folder, "seen-%s.json" % case).write_text(
                    '{"why": "", "signature": "none", "left": 0}'
                )
            table = mail_lab.product_table(folder)
            self.assertEqual(table[0], "20 of 20 texts arrived as normal text, unchanged and alone.")
            self.assertIn("not looked", table[1])

            # With a copy for the sender every line is wrong, until it is there and
            # the command says so.
            for asked in ("cc", "bcc", "both"):
                self.assertIn("0 of 20", mail_lab.product_table(folder, asked)[0])
            copied = b"Cc: Billing <Billing@example.com>\r\nBcc: billing@example.com\r\n"
            os.mkdir(os.path.join(folder, "envelopes"))
            for case in mail_lab.PRODUCT_CASES + mail_lab.PRODUCT_DRAFTS:
                box = "drafts" if case.endswith("-draft") else "sent"
                head = copied if box == "drafts" else copied.split(b"\r\n")[0] + b"\r\n"
                mail = pathlib.Path(folder, box, case + ".eml")
                mail.write_bytes(head + mail.read_bytes())
                envelope = {"recipients": ["ada@example.com", "billing@example.com"]}
                pathlib.Path(folder, "envelopes", case + ".json").write_text(json.dumps(envelope))
                pathlib.Path(folder, "seen-%s.json" % case).write_text(
                    '{"why": "", "signature": "none", "left": 0, "copy_to_sender": true}'
                )
            table = mail_lab.product_table(folder, "both")
            self.assertIn("20 of 20", table[0], "\n".join(table))
            self.assertEqual(table[2], "Mail puts the sender into Cc and Bcc of each.")
            # With one setting on, the sender may not be in the other field as well. The
            # sent mails name Cc only.
            self.assertIn("10 of 20", mail_lab.product_table(folder, "cc")[0])
            self.assertIn("0 of 20", mail_lab.product_table(folder, "bcc")[0])
            # With both on, Mail uses only Cc. With Bcc alone a draft must have it there.
            drafts = pathlib.Path(folder, "drafts")
            for path in drafts.iterdir():
                path.write_bytes(path.read_bytes().replace(b"Bcc: billing@example.com\r\n", b""))
            self.assertIn("20 of 20", mail_lab.product_table(folder, "both")[0])
            self.assertIn("20 of 20", mail_lab.product_table(folder, "cc")[0])
            for path in drafts.iterdir():
                path.write_bytes(path.read_bytes().replace(b"Cc:", b"X-Cc:"))
            for asked, words in (
                ("both", "Cc is empty, not billing@example.com"),
                ("bcc", "Bcc is empty, not billing@example.com"),
            ):
                rows = mail_lab.product_table(folder, asked)
                self.assertTrue(any(words in row for row in rows if "-draft" in row), asked)
            pathlib.Path(folder, "copies-set.json").write_text('{"cc": true, "bcc": true}')
            table = mail_lab.product_table(folder, "both")
            self.assertEqual(mail_lab.product_table(folder), table)
            pathlib.Path(folder, "copies-set.json").unlink()
            self.assertIn("0 of 20", mail_lab.product_table(folder)[0])
            for case in mail_lab.PRODUCT_CASES + mail_lab.PRODUCT_DRAFTS:
                box = "drafts" if case.endswith("-draft") else "sent"
                pathlib.Path(folder, box, case + ".eml").write_bytes(product_mail(case))
                pathlib.Path(folder, "seen-%s.json" % case).write_text(
                    '{"why": "", "signature": "none", "left": 0}'
                )

            pathlib.Path(folder, "sent", "new-tab.eml").unlink()
            pathlib.Path(folder, "sent", "twice.eml").write_bytes(product_mail("new-euro"))
            seen = pathlib.Path(folder, "seen-new-emoji-draft.json")
            seen.write_text('{"why": "save: mail_failed"}')
            pathlib.Path(folder, "seen-new-tab-draft.json").unlink()
            pathlib.Path(folder, "drafts", "new-tab-draft.eml").unlink()
            pathlib.Path(folder, "seen-new-link.json").write_text(
                '{"why": "", "signature": "OTHER: Work", "left": 0}'
            )
            pathlib.Path(folder, "seen-new-spaces.json").write_text(
                '{"why": "", "signature": "temporary", "left": 1}'
            )
            left = pathlib.Path(folder, "product-left.json")
            left.write_text(json.dumps(["Invoice for new-euro"]))
            table = mail_lab.product_table(folder)
            self.assertEqual(table[0], "14 of 20 texts arrived as normal text, unchanged and alone.")
            self.assertTrue(table[1].endswith("the last one: 1\n  Invoice for new-euro"))
            rows = {line.split()[0]: line for line in table if line.startswith("new-")}
            self.assertEqual(len(rows), 20)
            self.assertIn("nothing arrived", rows["new-tab"])
            self.assertIn("not run", rows["new-tab-draft"])
            self.assertIn("2 emails arrived", rows["new-euro"])
            self.assertIn("the command: save: mail_failed", rows["new-emoji-draft"])
            self.assertRegex(rows["new-link"], r" OTHER +no +the message named the signature Work$")
            self.assertRegex(rows["new-spaces"], r" temporary +YES +a temporary signature was left$")
            self.assertRegex(rows["new-emoji-draft"], r" - +\? ")


class GeneratorTest(unittest.TestCase):
    def test_the_same_seed_makes_the_same_mail(self):
        def made(seed):
            plans = [mail_lab.plan_mail(seed, n, 300, 1000000000) for n in range(1, 301)]
            return [mail_lab.render(plan) for plan in plans if plan.kind != "attach"]

        self.assertEqual(made(7), made(7))
        self.assertNotEqual(made(7), made(8))

    def test_the_newest_hundred_hold_every_kind(self):
        for total in (200, 5000, 30000):
            newest = [
                mail_lab.plan_mail(7, number, total, 2000000000)
                for number in range(total - 99, total + 1)
            ]
            kinds = [plan.kind for plan in newest]
            self.assertGreaterEqual(kinds.count("attach"), 4)
            self.assertGreaterEqual(kinds.count("html"), 20)
            self.assertTrue(any("$Junk" in plan.flags for plan in newest))
            ours = [plan for plan in newest if set(plan.to + plan.cc) & set(mail_lab.OURS)]
            self.assertTrue(60 <= len(ours) <= 95, len(ours))
            self.assertTrue(any(set(plan.cc) & set(mail_lab.OURS) for plan in newest))

    def test_the_mails_to_reply_to_are_what_their_cases_need(self):
        def mail(name):
            return email.message_from_bytes(mail_lab.reply_mail(name, 7, 1000000000))

        names = list(mail_lab.REPLY_MAILS) + list(mail_lab.TEXT_MAILS)
        self.assertEqual(len({mail(name)["Message-ID"] for name in names}), len(names))
        for name in names:
            self.assertIn(mail_lab.original_marker(name), mail(name).get_payload())
        self.assertIn("desk@example.com", mail("3a")["Reply-To"])
        self.assertIn("ada@example.com", mail("3a")["From"])
        self.assertEqual(len(email.utils.getaddresses([mail("4")["To"]])), 2)
        self.assertIn("carol@example.com", mail("4")["Cc"])
        self.assertNotIn(ADDRESS, mail("5c")["To"])
        self.assertEqual(mail("7c")["Subject"], "")
        self.assertTrue(mail("7d")["Subject"].isascii())
        self.assertIn("Pr\u00fcfung", mail_lab.shown_header(mail("7d")["Subject"]))
        self.assertIn(mail_lab.REFUSED, mail("8a")["From"])

    def source(self, count, now=2000000000):
        plans = [mail_lab.plan_source_mail(7, number, count, now) for number in range(1, count + 1)]
        return [(plan, mail_lab.source_facts(1, mail_lab.Stored(plan), True)) for plan in plans]

    def test_the_smallest_inbox_has_mails_of_every_kind_to_our_address(self):
        kinds = {}
        for plan, facts in self.source(200):
            if facts["ours"] and not facts["junk"]:
                kinds.setdefault(facts["kind"], []).append(facts["read"])
        self.assertEqual(set(kinds), set(mail_lab.SOURCE_KINDS))
        for kind, states in kinds.items():
            self.assertGreaterEqual(len(states), 2, kind)
        self.assertEqual({state for states in kinds.values() for state in states}, {True, False})

    def test_what_a_reader_should_say_is_in_the_mail_that_was_sent(self):
        for plan, facts in self.source(200):
            mail = email.message_from_bytes(mail_lab.render(plan), policy=email.policy.default)
            self.assertEqual(mail.defects, [])
            self.assertEqual(str(mail["Subject"]), facts["subject"])
            self.assertEqual(mail["Message-ID"], "<%s>" % facts["message_id"])
            sent = email.utils.mktime_tz(email.utils.parsedate_tz(mail["Date"]))
            self.assertEqual(sent, facts["date"])
            for field in ("to", "cc"):
                sent = mail[field].addresses if mail[field] else ()
                sent = [(one.display_name or None, one.addr_spec) for one in sent]
                self.assertEqual(sent, [(one["name"], one["address"]) for one in facts[field]])
            self.assertEqual(facts["ours"], self.to_us(facts))
            body = mail.get_body(("plain", "html"))
            text = body.get_content().replace("\r\n", "\n")
            if facts["state"] == "html":
                self.assertEqual(body.get_content_type(), "text/html")
                shown = re.sub(r"<title>.*</title>|<style>.*</style>|<[^>]*>", " ", text)
                self.assertEqual(html.unescape(shown).split(), facts["text"].split())
            else:
                self.assertEqual(text.rstrip("\n"), facts["text"])
            names = [part.get_filename() for part in mail.walk() if part.get_filename()]
            self.assertEqual(names, facts["files"])
            if facts["kind"] == "long":
                self.assertGreater(len(facts["text"]), 256 * 1024)

    @staticmethod
    def to_us(facts):
        return any(one["address"].lower() == ADDRESS for one in facts["to"] + facts["cc"])

    def test_no_mail_is_dated_in_an_hour_that_the_clock_shows_twice(self):
        before = os.environ.get("TZ")
        self.addCleanup(self.time_zone, before)
        self.time_zone("CET-1CEST,M3.5.0,M10.5.0/3")
        end_of_summer = 1445734800  # 25 October 2015, 01:00 UTC, when 3:00 became 2:00
        for second in (end_of_summer - 3600, end_of_summer - 1, end_of_summer, end_of_summer + 3599):
            self.assertEqual(mail_lab._unrepeated(second), second - 7200)
        for second in (end_of_summer - 3601, end_of_summer + 3600, end_of_summer + 86400):
            self.assertEqual(mail_lab._unrepeated(second), second)

    @staticmethod
    def time_zone(name):
        if name is None:
            os.environ.pop("TZ", None)
        else:
            os.environ["TZ"] = name
        time.tzset()

    def test_every_address_is_under_example_com(self):
        generated = [
            mail_lab.render(mail_lab.plan_mail(7, number, 100000, 2000000000))
            for number in range(1, 200)
        ]
        generated += [mail_lab.reply_mail(name, 7, 1000000000) for name in mail_lab.REPLY_MAILS]
        generated += [mail_lab.reply_mail(name, 7, 1000000000) for name in mail_lab.TEXT_MAILS]
        generated += [mail_lab.render(plan) for plan, _ in self.source(200)]
        for raw in generated:
            header = raw.split(b"\r\n\r\n", 1)[0]
            for address in re.findall(rb"@([\w.-]+)", header):
                self.assertTrue((b"." + address).lower().endswith(b".example.com"), address)

    def test_the_profile_holds_only_the_local_account(self):
        account = plistlib.loads(mail_lab.profile())["PayloadContent"][0]
        self.assertEqual(account["EmailAddress"], ADDRESS)
        for side in ("Incoming", "Outgoing"):
            self.assertEqual(account[side + "MailServerHostName"], "127.0.0.1")
            self.assertEqual(account[side + "MailServerAuthentication"], "EmailAuthCRAMMD5")


if __name__ == "__main__":
    unittest.main()
