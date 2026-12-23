#!/usr/bin/env python3
"""Tests of mail_source.py and of run-mail-source.sh.

A stand-in for the reader answers here. It gets each mail from the made-up server
over IMAP and reads it with Python's own mail parser, so it shares nothing with
what the server says that a reader should answer.

Run: python3 scripts/desk/mail-speed/test_mail_source.py
"""

import base64
import copy
import email
import email.policy
import html.parser
import imaplib
import json
import os
import pathlib
import re
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
import unittest

# Loading the scripts as modules must not leave generated files in the tree.
sys.dont_write_bytecode = True
import mail_lab  # noqa: E402
import mail_source  # noqa: E402

HERE = pathlib.Path(__file__).resolve().parent
NOW = 2000000000


# ---------------------------------------------------------------------------
# A stand-in for the reader
# ---------------------------------------------------------------------------


class PageReader(html.parser.HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.hidden = 0
        self.text = []

    def handle_starttag(self, tag, attrs):
        self.hidden += tag in ("title", "style")
        self.text.append("\n")

    def handle_endtag(self, tag):
        self.hidden -= tag in ("title", "style")

    def handle_data(self, data):
        if not self.hidden:
            self.text.append(data)


def people(header):
    found = header.addresses if header else ()
    return [
        {"name": one.display_name or None, "address": "%s@%s" % (one.username, one.domain)}
        for one in found
    ]


def read_mail(raw, uid, date, flags):
    """The item of `messages.get`, and what decides whether it may be shown."""
    mail = email.message_from_bytes(raw, policy=email.policy.default)
    part = mail.get_body(("plain", "html"))
    body = part.get_content()
    state = "ok"
    if part.get_content_type() == "text/html":
        page = PageReader()
        page.feed(body)
        body, state = "".join(page.text), "html"
    message_id = mail["Message-ID"].strip("<>")
    whole = body
    while len(json.dumps(body, ensure_ascii=False).encode()) - 2 > 256 * 1024:
        body = body[: len(body) - 1000]
    if body != whole:
        while len(json.dumps(whole[: len(body) + 1], ensure_ascii=False).encode()) - 2 <= 1 << 18:
            body = whole[: len(body) + 1]
    files = [part.get_filename() for part in mail.walk() if part.get_filename()]
    item = {
        "id": base64.urlsafe_b64encode(("%d %s" % (uid, message_id)).encode()).decode(),
        "date_ms": date * 1000,
        "from": people(mail["From"])[0],
        "to": people(mail["To"]),
        "cc": people(mail["Cc"]),
        "subject": str(mail["Subject"]),
        "read": "\\Seen" in flags,
        "attachments": len(files),
        "truncated": ["body"] if body != whole else [],
        "body": body,
        "body_state": state,
        "attachment_names": files,
    }
    ours = {one["address"].lower() for one in item["to"] + item["cc"]}
    return message_id, item, "$Junk" not in flags and mail_lab.ADDRESS in ours


def summary(item):
    kept = {key: value for key, value in item.items() if not key.startswith(("body", "attachment_n"))}
    return dict(kept, truncated=[])


class Reader:
    """Answers as the three operations do, about these mails."""

    def __init__(self, mails):
        self.mails = sorted(mails, key=lambda mail: mail[1]["date_ms"], reverse=True)

    def shown(self):
        return [item for _, item, allowed in self.mails if allowed]

    def list(self, cursor=None):
        start, shown = int(cursor or 0), self.shown()
        answer = {"items": [summary(item) for item in shown[start : start + 50]]}
        if start + 50 < len(shown):
            answer["next_cursor"] = str(start + 50)
        return answer

    def get(self, id):
        wanted = base64.urlsafe_b64decode(id).decode().split(" ")[1]
        for message_id, item, allowed in self.mails:
            if message_id == wanted and allowed:
                return {"item": item}
        return {"outcome": "mail_not_found"}

    def check(self, cursor=None):
        now = {base64.urlsafe_b64decode(item["id"]).decode().split(" ")[1] for item in self.shown()}
        seen = set(json.loads(base64.b64decode(cursor))) if cursor else now
        left = base64.b64encode(json.dumps(sorted(now | seen)).encode()).decode()
        count = len(now - seen)
        return {"address": mail_lab.ADDRESS, "cursor": left, "count": count, "more": False}


CLOSED = {"outcome": "mail_unavailable", "reason": "not_running", "message": "Mail is closed."}


def call(label, operation, given, answer, **more):
    line = {"label": label, "operation": operation, "input": given, "answer": answer}
    return dict(line, ms=100, pauses=0, **more)


def list_calls(label, reader):
    calls, cursor = [], None
    while True:
        given = {"limit": 50, **({"cursor": cursor} if cursor else {})}
        calls.append(call(label, "messages.list", given, reader.list(cursor)))
        cursor = calls[-1]["answer"].get("next_cursor")
        if cursor is None:
            return calls


def get_calls(label, reader, ids):
    return [call(label, "messages.get", {"id": id}, reader.get(id)) for id in ids]


def check_calls(label, reader, cursor=None):
    given = {"cursor": cursor} if cursor else {}
    return [call(label, "mail_address_new", given, reader.check(cursor))]


def closed_calls(label, id):
    given = ({"limit": 50}, {"id": id}, {})
    calls = [call(label, name, one, CLOSED) for name, one in zip(mail_source.READS, given)]
    process = {"label": label, "operation": "mail-process", "input": {}, "answer": {"runs": False}}
    return calls + [process]


def read_state_call(label, reader, wanted):
    states = {message_id: item["read"] for message_id, item, _ in reader.mails}
    answer = {one: states.get(one) for one in wanted}
    return {"label": label, "operation": "read-state", "input": {}, "answer": answer}


# ---------------------------------------------------------------------------
# The judge
# ---------------------------------------------------------------------------


def reader_of(store):
    inbox = store.boxes["INBOX"].mails.items()
    return Reader([read_mail(m.bytes(), uid, m.date, m.flags) for uid, m in inbox])


def whole_run():
    """The evidence of a run in which the reader answered everything right."""
    store = mail_lab.Store(7)
    store.load(200, now=NOW, plan_one=mail_lab.plan_source_mail)
    truths, calls = {}, []

    def truth(step, texts=()):
        truths["200-" + step] = json.loads(json.dumps(store.source_truth(set(texts))))

    truth("list")
    reader = reader_of(store)
    calls += list_calls("200-list", reader)
    truth("list-end")
    items, _ = mail_source.pages(calls)
    picks = mail_source.pick(truths["200-list"], items)
    numbers = [mail["number"] for mail in picks]
    ids = [mail["id"] for mail in picks]
    messages = [mail["message_id"] for mail in picks]

    truth("get", numbers)
    calls.append(read_state_call("200-read-before", reader, messages))
    calls += get_calls("200-get", reader, ids)
    calls.append(read_state_call("200-read-after", reader, messages))
    truth("get-end")

    truth("new-before")
    calls += check_calls("200-new-first", reader)
    calls += check_calls("200-new-none", reader, calls[-1]["answer"]["cursor"])
    store.add_three()
    truth("new-three")
    reader = reader_of(store)
    calls += check_calls("200-new-three", reader, calls[-1]["answer"]["cursor"])
    calls += check_calls("200-new-last", reader, calls[-1]["answer"]["cursor"])

    number = mail_source.newest(picks, truths["200-get"])
    moved = next(mail["id"] for mail in picks if mail["number"] == number)
    store.move_out(number)
    truth("out")
    reader = reader_of(store)
    calls += get_calls("200-out", reader, [moved]) + list_calls("200-out", reader)
    store.move_back()
    truth("back", [number])
    calls += get_calls("200-back", reader_of(store), [moved])
    store.renumber()
    truth("numbers", numbers)
    calls += get_calls("200-numbers", reader_of(store), ids)
    calls += closed_calls("200-closed", moved)
    return mail_source.Evidence("200", truths, calls, picks)


class JudgeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.right = whole_run()

    def setUp(self):
        self.run_ = copy.deepcopy(self.right)

    def results(self):
        return {name: result for name, result, *_ in mail_source.judge(self.run_)}

    def step(self, step, operation=None):
        return [
            line
            for line in self.run_.lines
            if line["label"] == "200-" + step and operation in (None, line["operation"])
        ]

    def only(self, case, result=mail_source.FAILED):
        """The case has this result, and every other case still passes."""
        rows = {row[0]: row for row in mail_source.judge(self.run_)}
        self.assertEqual(rows[case][1], result, rows[case])
        others = {name: row[4] for name, row in rows.items() if row[1] != "passed" and name != case}
        self.assertEqual(others, {})
        lines, passed = mail_source.table([self.run_])
        self.assertFalse(passed)
        return "\n".join(rows[case][4])

    def test_right_answers_pass_every_case(self):
        lines, passed = mail_source.table([self.run_])
        self.assertTrue(passed, "\n".join(lines))
        self.assertIn("8 of 8 cases passed", lines)
        self.assertIn("154 of 200 mails, 4 pages", lines[1])
        self.assertIn("28 mails, 10 kinds", lines[2])
        self.assertIn("counted 0, 0, 2, 0", lines[3])

    def test_nothing_measured_is_not_a_pass(self):
        lines, passed = mail_source.table([mail_source.Evidence("200", {}, [], None)])
        self.assertFalse(passed)
        self.assertEqual(sum(mail_source.NOT_MEASURED in line for line in lines), 8)
        self.assertFalse(mail_source.table([])[1])

    # -- all pages

    def items(self, page=1):
        return self.step("list")[page]["answer"]["items"]

    def test_a_missing_mail_fails(self):
        gone = self.items().pop(7)
        self.assertIn(gone["subject"][-6:] + " is missing", self.only("all pages of the list"))

    def test_a_mail_too_many_fails(self):
        items = self.items()
        items.insert(7, copy.deepcopy(items[7]))
        self.assertIn("listed twice", self.only("all pages of the list"))

    def test_a_mail_to_somebody_else_or_junk_fails(self):
        for unwanted, reason in (
            (lambda mail: not mail["ours"], "isn't to our address"),
            (lambda mail: mail["junk"] and mail["ours"], "is junk"),
        ):
            self.setUp()
            known = mail_source.by_number(self.run_.truths["200-list"])
            number = next(number for number, mail in known.items() if unwanted(mail))
            store = mail_lab.Store(7)
            store.load(200, now=NOW, plan_one=mail_lab.plan_source_mail)
            mail = store.boxes["INBOX"].mails[known[number]["uid"]]
            item = summary(read_mail(mail.bytes(), 1, mail.date, mail.flags)[1])
            items = [item for page in self.step("list") for item in page["answer"]["items"]]
            place = sum(one["date_ms"] > item["date_ms"] for one in items)
            self.step("list")[place // 50]["answer"]["items"].insert(place % 50, item)
            self.assertIn(reason, self.only("all pages of the list"))

    def test_a_mail_from_another_folder_fails(self):
        self.items().append(dict(self.items()[0], subject="Something else No. 1000001"))
        self.assertIn("no mail in the server's inbox", self.only("all pages of the list"))

    def test_a_wrong_order_fails(self):
        items = self.items()
        items[3], items[4] = items[4], items[3]
        self.assertIn("listed after the older", self.only("all pages of the list"))

    def test_every_wrong_fact_in_the_list_fails(self):
        for field, value in (
            ("date_ms", 0), ("from", None), ("to", []), ("cc", [{"name": None, "address": "x"}]),
            ("read", None), ("attachments", 9), ("truncated", ["to"]),
        ):
            self.setUp()
            self.items()[0][field] = value
            self.only("all pages of the list")

    def test_a_list_that_stops_early_fails(self):
        self.step("list")[-1]["answer"] = {"outcome": "mail_unavailable", "reason": "timeout"}
        rows = {row[0]: row for row in mail_source.judge(self.run_)}
        self.assertEqual(rows["all pages of the list"][1], mail_source.FAILED)
        self.assertIn("page 4 failed", rows["all pages of the list"][4][0])

    def test_an_inbox_that_changed_meanwhile_is_not_measured(self):
        truth = self.run_.truths["200-list-end"]["mails"]
        truth.remove(next(mail for mail in truth if mail["ours"] and not mail["junk"]))
        self.only("all pages of the list", mail_source.NOT_MEASURED)

    # -- single mails

    def answer_about(self, kind):
        known = mail_source.by_number(self.run_.truths["200-get"])
        number, id = next(
            (mail["number"], mail["id"]) for mail in self.run_.picks
            if known[mail["number"]]["kind"] == kind
        )
        line = next(line for line in self.step("get") if line["input"]["id"] == id)
        return number, line["answer"]["item"]

    def test_a_wrong_text_of_any_kind_fails(self):
        for kind in mail_lab.SOURCE_KINDS:
            for change in (
                lambda body: body[:40] + "x" + body[41:],
                lambda body: body[:-60],
                lambda body: "x " + body,
                lambda body: "",
            ):
                self.setUp()
                _, item = self.answer_about(kind)
                item["body"] = change(item["body"])
                self.assertIn(kind, self.only("single mails"))

    def test_a_text_in_the_wrong_character_set_fails(self):
        _, item = self.answer_about("latin")
        item["body"] = item["body"].encode("utf-8").decode("iso-8859-1")
        self.assertIn("the text differs", self.only("single mails"))

    def test_a_text_that_is_whole_or_cut_must_be_marked_so(self):
        _, item = self.answer_about("long")
        self.assertEqual(item["truncated"], ["body"])
        item["truncated"] = []
        self.assertIn("isn't marked as cut", self.only("single mails"))
        self.setUp()
        _, item = self.answer_about("plain")
        item["truncated"] = ["body"]
        self.assertIn("whole but marked as cut", self.only("single mails"))

    def test_a_cut_inside_a_line_break_is_no_other_text(self):
        line = "x" * (mail_source.TEXT_LIMIT - 4)
        mail = {"text": line + "\nmore", "state": "ok"}
        item = {"body": line + "\r", "body_state": "ok", "truncated": ["body"]}
        self.assertIsNone(mail_source.text_problem(mail, item))
        item["body"] = line[:-9]
        self.assertIn("was cut after only", mail_source.text_problem(mail, item))

    def test_the_text_of_the_page_instead_of_the_plain_one_fails(self):
        for kind in ("alternative", "files"):
            self.setUp()
            self.answer_about(kind)[1]["body"] = "This is the page, not the plain text."
            self.only("single mails")
        self.setUp()
        self.answer_about("html")[1]["body_state"] = "ok"
        self.assertIn("body_state", self.only("single mails"))

    def test_wrong_subjects_people_and_files_fail(self):
        for kind, field, value in (
            ("subject", "subject", "=?utf-8?q?Pr=C3=BCfung?="),
            ("plain", "from", {"name": None, "address": "ada@example.com"}),
            ("plain", "to", []),
            ("files", "attachments", 1),
            ("files", "attachment_names", ["report-1.pdf"]),
            ("attach", "attachment_names", []),
        ):
            self.setUp()
            self.answer_about(kind)[1][field] = value
            self.only("single mails")
        self.setUp()
        _, item = self.answer_about("files")
        item["attachment_names"].reverse()
        self.assertIn("the files are", self.only("single mails"))

    def test_an_umlaut_in_two_characters_is_the_same_file(self):
        _, item = self.answer_about("files")
        item["attachment_names"][1] = item["attachment_names"][1].replace("\u00dc", "U\u0308")
        self.assertEqual(set(self.results().values()), {"passed"})

    def test_a_changed_read_state_fails_in_mail_and_on_the_server(self):
        state = self.step("read-after")[0]["answer"]
        unread = next(name for name, read in state.items() if not read)
        state[unread] = True
        self.assertIn("read in Mail was False, is True", self.only("single mails"))
        self.setUp()
        picked = {mail["number"] for mail in self.run_.picks}
        mails = self.run_.truths["200-get-end"]["mails"]
        mail = next(m for m in mails if m["number"] in picked and not m["read"])
        mail["read"] = True
        self.assertIn("read on the server was False, is True", self.only("single mails"))

    def test_a_read_state_nobody_knows_is_not_measured(self):
        state = self.step("read-after")[0]["answer"]
        state[next(iter(state))] = None
        self.only("single mails", mail_source.NOT_MEASURED)

    def test_too_few_mails_or_kinds_are_not_measured(self):
        known = mail_source.by_number(self.run_.truths["200-get"])
        kinds = [known[mail["number"]]["kind"] for mail in self.run_.picks]
        picks = self.run_.picks
        self.run_.picks = [mail for mail, kind in zip(picks, kinds) if kind != "html"]
        self.assertIn("not every kind", self.only("single mails", mail_source.NOT_MEASURED))
        self.run_.picks = picks[:19]
        self.assertIn("only 19", self.only("single mails", mail_source.NOT_MEASURED))

    # -- new mail

    def test_a_wrong_count_in_any_check_fails(self):
        for step, count in (("new-first", 1), ("new-none", 1), ("new-three", 1), ("new-three", 3),
                            ("new-last", 2)):
            self.setUp()
            self.step(step)[0]["answer"]["count"] = count
            self.assertIn("counted %d" % count, self.only("new mail"))

    def test_a_check_may_take_several_calls_but_must_end(self):
        first = self.step("new-first")[0]
        before = copy.deepcopy(first)
        before["answer"].update(more=True, cursor="part")
        first["input"] = {"cursor": "part"}
        self.run_.lines.insert(self.run_.lines.index(first), before)
        self.assertEqual(set(self.results().values()), {"passed"})
        first["answer"]["more"] = True
        self.assertIn("before everything was looked at", self.only("new mail"))

    def test_a_refused_check_or_a_forgotten_cursor_fails(self):
        self.step("new-last")[0]["answer"]["reset"] = True
        self.only("new mail")
        self.setUp()
        self.step("new-three")[0]["answer"] = dict(CLOSED)
        self.assertIn("a check failed", self.only("new mail"))

    def test_other_mail_than_three_new_ones_is_not_measured(self):
        self.run_.truths["200-new-three"]["mails"][-1]["ours"] = False
        self.only("new mail", mail_source.NOT_MEASURED)

    # -- moving, new numbers and a closed Mail

    def test_a_moved_mail_that_is_still_found_or_listed_fails(self):
        self.step("out", "messages.get")[0]["answer"] = self.step("back")[0]["answer"]
        self.assertIn("the moved mail", self.only("a mail moved out"))
        self.setUp()
        moved = summary(self.step("back")[0]["answer"]["item"])
        self.step("out", "messages.list")[0]["answer"]["items"].insert(2, moved)
        self.assertIn("no mail in the server's inbox", self.only("a mail moved out"))

    def test_a_mail_that_is_not_found_again_fails(self):
        gone = {"outcome": "mail_not_found"}
        self.step("back")[0]["answer"] = gone
        self.assertIn("mail_not_found", self.only("and back"))
        self.setUp()
        self.step("numbers")[4]["answer"] = gone
        self.assertIn("mail_not_found", self.only("new numbers on the server"))

    def test_another_mail_under_an_old_id_fails(self):
        numbers = self.step("numbers")
        numbers[4]["answer"] = numbers[5]["answer"]
        self.assertIn("subject is", self.only("new numbers on the server"))

    def test_a_server_that_changed_nothing_measures_nothing(self):
        self.run_.truths["200-numbers"] = self.run_.truths["200-back"]
        self.only("new numbers on the server", mail_source.NOT_MEASURED)
        self.setUp()
        self.run_.truths["200-out"] = self.run_.truths["200-new-three"]
        self.only("a mail moved out", mail_source.NOT_MEASURED)

    def test_a_closed_mail_must_be_named_as_the_reason_and_stay_closed(self):
        for number in range(3):
            self.setUp()
            self.step("closed")[number]["answer"] = dict(CLOSED, reason="timeout")
            self.assertIn(mail_source.READS[number], self.only("Mail is closed"))
        self.setUp()
        self.step("closed")[3]["answer"]["runs"] = True
        self.assertIn("Mail was started", self.only("Mail is closed"))
        self.setUp()
        self.step("closed")[3]["answer"]["runs"] = None
        self.only("Mail is closed", mail_source.NOT_MEASURED)

    def test_a_pause_in_any_step_fails(self):
        self.step("numbers")[-1]["pauses"] = 1
        self.assertIn("a pause", self.only("no pause"))
        self.setUp()
        del self.step("numbers")[-1]["pauses"]
        self.only("no pause", mail_source.NOT_MEASURED)

    def test_answers_of_another_form_fail_and_never_stop_the_table(self):
        for line in self.run_.lines:
            line["answer"] = {"items": [None], "item": [], "count": "2", "cursor": 1}
        results = self.results()
        # The number of pauses isn't part of an answer.
        self.assertEqual(results.pop("no pause"), "passed")
        self.assertNotIn("passed", results.values())

    # -- choosing and files

    def test_the_chosen_mails_are_read_and_unread_and_of_every_kind(self):
        known = mail_source.by_number(self.run_.truths["200-list"])
        chosen = [known[mail["number"]] for mail in self.run_.picks]
        self.assertEqual({mail["kind"] for mail in chosen}, set(mail_lab.SOURCE_KINDS))
        self.assertEqual({mail["read"] for mail in chosen}, {True, False})
        self.assertTrue(any(mail["cc"] for mail in chosen))
        self.assertEqual(len({mail["number"] for mail in chosen}), len(chosen))

    def test_a_line_that_was_cut_off_is_left_out(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "calls")
            line = json.dumps(call("200-new-first", "mail_address_new", {}, {"cursor": "c"}))
            pathlib.Path(path).write_text(line + "\n[1]\n" + line[:40], encoding="utf-8")
            calls = mail_source.read_calls(path)
            self.assertEqual(len(calls), 1)
            self.assertEqual(mail_source.last_cursor(calls, "200-new-first"), "c")
            self.assertEqual(mail_source.last_cursor(calls, "200-new-last"), "")
            self.assertEqual(mail_source.read_calls(path + "-none"), [])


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
    "sleep": "exec /bin/sleep 0.02",
    "open": 'touch "$STAND_IN/mail-runs"',
    "pgrep": '[ -e "$STAND_IN/mail-runs" ]',
    "pkill": 'rm -f "$STAND_IN/mail-runs"',
}


def stand_in(args):
    """What the script starts in place of the probe. Its Mail is a file that says
    whether Mail runs."""
    report, command = args[1], args[2:]
    runs = os.path.join(os.environ["STAND_IN"], "mail-runs")
    calls = report[: -len(".log")] + "-calls.log"

    def keep(lines):
        with open(calls, "a", encoding="utf-8") as file:
            file.writelines(json.dumps(line) + "\n" for line in lines)

    if command[0] == "source" and command[2] == "closed":
        keep(closed_calls(command[1], command[3])[:3])
        return 1 if os.path.exists(runs) else 0
    if not os.path.exists(runs):
        return 1
    if command == ["quit-mail"]:
        os.unlink(runs)
        return 0
    client = imaplib.IMAP4("127.0.0.1", mail_lab.IMAP_PORT, timeout=20)
    client.login(mail_lab.USER, mail_lab.PASSWORD)
    count = int(client.select()[1][0])
    if command[0] == "wait-exactly":
        return 0 if int(command[1]) == count else 1
    parts = client.uid("FETCH", "1:*", "(FLAGS INTERNALDATE BODY.PEEK[])")[1] if count else []
    mails = []
    for part in parts:
        if isinstance(part, tuple):
            uid = int(re.search(rb"UID (\d+)", part[0]).group(1))
            flags = re.search(rb"FLAGS \(([^)]*)\)", part[0]).group(1).decode().split()
            date = imaplib.Internaldate2tuple(part[0])
            mails.append(read_mail(part[1], uid, int(time.mktime(date)), flags))
    client.logout()
    if command[0] != "source":
        return 0
    if os.environ.get("STAND_IN_FAULT") == command[1]:
        mails.remove(next(mail for mail in mails if mail[2]))
    reader, label, (what, *rest) = Reader(mails), command[1], command[2:]
    if what == "list":
        keep(list_calls(label, reader))
    elif what == "get":
        keep(get_calls(label, reader, rest))
    elif what == "check":
        keep(check_calls(label, reader, *rest))
    elif what == "read-states":
        keep([read_state_call(label, reader, rest)])
    return 0


class ScriptTest(unittest.TestCase):
    def setUp(self):
        for port in (mail_lab.IMAP_PORT, mail_lab.SMTP_PORT):
            with socket.socket() as probe:
                if probe.connect_ex(("127.0.0.1", port)) == 0:
                    self.skipTest("another made-up server runs on this computer")
        # The server's Unix socket needs a short path, so not under $TMPDIR.
        self.folder = pathlib.Path(tempfile.mkdtemp(prefix="mail-source-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.folder)
        self.kit = self.folder / "kit"
        self.desk = self.folder / "desk"
        for folder in (self.kit, self.folder / "bin"):
            folder.mkdir()
        for name in ("mail_lab.py", "mail_source.py", "run-mail-source.sh"):
            shutil.copy(HERE / name, self.kit)
        kit = (HERE / "mail-kit.sh").read_text(encoding="utf-8")
        self.assertEqual(kit.count("\nroot=/tmp/cereb-desk\n"), 1)
        kit = kit.replace("\nroot=/tmp/cereb-desk\n", "\nroot=%s\n" % self.desk)
        (self.kit / "mail-kit.sh").write_text(kit, encoding="utf-8")
        for name, code in STUBS.items():
            self.program(self.folder / "bin" / name, code)
        self.program(self.kit / "disclaim_launch", 'exec "$@"')
        probe = "exec '%s' '%s' stand-in \"$@\"" % (sys.executable, pathlib.Path(__file__).resolve())
        self.program(self.kit / "mail_inbox_probe", probe)

    @staticmethod
    def program(path, code):
        path.write_text("#!/bin/bash\n%s\n" % code, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def start(self, *args, **more):
        path = "%s:%s" % (self.folder / "bin", os.environ["PATH"])
        environment = dict(os.environ, PATH=path, STAND_IN=str(self.folder), **more)
        return subprocess.run(
            ["/bin/bash", str(self.kit / "run-mail-source.sh"), *args],
            env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            universal_newlines=True, timeout=600, check=False,
        )

    def test_the_script_takes_a_right_reader_through_every_case(self):
        done = self.start("--sizes", "200 300")
        self.assertEqual(done.returncode, 0, done.stdout)
        self.assertIn("16 of 16 cases passed", done.stdout)
        self.assertNotIn("ended early", done.stdout)
        self.assertNotIn("does not show all", done.stdout)
        kept = sorted(path.name[-9:] for path in self.desk.iterdir())
        # The report and the calls. The private folder of the run is gone.
        self.assertEqual(len(kept), 2, kept)
        self.assertIn("calls.log", kept)
        report = next(path for path in self.desk.iterdir() if "calls" not in path.name)
        self.assertIn("16 of 16 cases passed", report.read_text(encoding="utf-8"))
        self.assertFalse((self.folder / "mail-runs").exists())

    def test_one_mail_that_the_reader_misses_ends_with_a_failure(self):
        done = self.start("--sizes", "200", STAND_IN_FAULT="200-list")
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertRegex(done.stdout, r"all pages of the list +FAILED")
        self.assertIn("is missing", done.stdout)

    def test_a_run_that_stops_early_still_ends_with_the_table(self):
        self.program(self.folder / "bin" / "open", "exit 1")
        done = self.start("--sizes", "200")
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertIn("STOPPED: Mail could not be opened", done.stdout)
        self.assertIn("0 of 8 cases passed", done.stdout)

    def test_it_refuses_a_real_computer_and_wrong_sizes(self):
        for args in (["--sizes", "100"], ["--sizes", "5k"], ["--sizes", " "], ["--more"]):
            self.assertEqual(self.start(*args).returncode, 2, args)
        self.program(self.folder / "bin" / "sysctl", "echo 0")
        done = self.start()
        self.assertEqual(done.returncode, 2)
        self.assertIn("not a virtual machine", done.stdout)
        self.assertFalse(self.desk.exists())


if __name__ == "__main__":
    if sys.argv[1:2] == ["stand-in"]:
        sys.exit(stand_in(sys.argv[2:]))
    unittest.main()
