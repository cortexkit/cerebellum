#!/usr/bin/env python3
"""Tests of mail_lab.py with Python's own IMAP and SMTP clients.

Run: python3 scripts/desk/mail-speed/test_mail_lab.py
"""

import email
import imaplib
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

    # -- sending

    def test_the_sink_keeps_mail_on_this_computer(self):
        with smtplib.SMTP("127.0.0.1", self.lab.smtp.server_address[1], timeout=20) as client:
            client.login(USER, PASSWORD)
            client.sendmail(ADDRESS, ["ada@example.com"], "Subject: Hi\r\n\r\n.dot\r\n")
        files = list(pathlib.Path(self.folder, "sent").iterdir())
        self.assertEqual(len(files), 1)
        self.assertEqual(files[0].read_bytes(), b"Subject: Hi\r\n\r\n.dot\r\n")

    def test_the_control_socket_reports_a_wrong_command(self):
        self.assertIn("unknown command", self.steer("other")["error"])
        with socket.socket(socket.AF_UNIX) as raw:
            raw.connect(self.lab.socket_path)
            raw.sendall(b"not json\n")
            self.assertIn(b"error", raw.recv(1000))
        self.assertEqual(self.steer("status")["inbox"], COUNT)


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

    def test_every_address_is_under_example_com(self):
        for number in range(1, 200):
            raw = mail_lab.render(mail_lab.plan_mail(7, number, 100000, 2000000000))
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
