#!/usr/bin/env python3
"""Judges how `messages.reply` answered made-up mails on a test Mac.

`run-mail-answers.sh` lets the finished command answer one mail after the other
in Apple Mail. Three sides are compared here:

- this file made the mails, so it knows what each of them says;
- the made-up server of `mail_lab.py` has every mail that Mail sent, and the
  folders as Mail left them;
- `mail_inbox_probe` wrote into `seen-NAME.json` what the command said, and what
  Mail itself said around it.

`load` makes the mails and fills the inbox, `steps` prints what to ask the probe
for, `after` keeps the folders after the last reply, and `mails` and `table` print
the results. A case is only ever passed when everything it looks at was measured.

With `--signature-below`, `table` judges a run in which Mail put signatures below the
quoted original. Then no reply may go out.

Mail can be set to put the sender into Cc or Bcc of every message. When the probe read
that in Mail's settings, or `--copy-to-sender` says that Mail was started so, each reply
has to go to the sender as well, and the command has to say it.

Needs Python 3.9 or later and nothing outside the standard library.
"""

import argparse
import base64
import collections
import email
import email.header
import email.utils
import json
import os
import re
import struct
import sys
import time
import zlib

import mail_lab
from mail_lab import ADDRESS

PASSED, FAILED, UNKNOWN = "passed", "not passed", "not measured"
# What Mail counts as time for one reply (`Work::BUDGET` in the module).
SECONDS_FOR_MAIL = 42
LONG_BYTES = 200 * 1024
OTHER_DESK = "other-desk@example.com"
# The kit's own messages. The probe gives them these subjects.
THROWN_AWAY = "Kit message to throw away"
OPEN = "Kit message that stays open"
KIT_REFUSED = "refused_by_the_attended_program"
BELOW_ORIGINAL = "reply_below_original"

FILE_NAME = "invoice-3006.pdf"
FILE = b"%PDF-1.4 made-up\n" + bytes(range(256)) * 80
PICTURE_NAME = "logo.png"


def _picture():
    """A small PNG picture."""

    def chunk(kind, data):
        whole = kind + data
        return struct.pack(">I", len(data)) + whole + struct.pack(">I", zlib.crc32(whole))

    rows = b"".join(
        b"\0" + b"".join(bytes((x * 8, y * 8, 90)) for x in range(32)) for y in range(32)
    )
    head = struct.pack(">IIBBBBB", 32, 32, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", head)
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


PICTURE = _picture()

Case = collections.namedtuple("Case", "title subject answer_subject read fields", defaults=({},))
# In the order of the run. `subject` is the original's, `answer_subject` the one
# that the person approves, and `read` whether the mail was read before.
CASES = {
    "plain": Case("a plain reply", "Invoice 3001", "Re: Invoice 3001", True),
    "subject-re": Case(
        "the subject has Re: already", "Re: Invoice 3002", "Re: Invoice 3002", False
    ),
    "subject-emoji": Case(
        "an umlaut and an emoji in the subject",
        "Pr\u00fcfung der Rechnung 3003 \U0001f9fe",
        "Re: Pr\u00fcfung der Rechnung 3003 \U0001f9fe",
        True,
    ),
    "subject-none": Case("no subject", None, "Re:", False),
    "two-first": Case("the first of two in a row", "Invoice 3004", "Re: Invoice 3004", True),
    "two-second": Case("the second of two in a row", "Invoice 3005", "Re: Invoice 3005", False),
    "open": Case("another message is open", "Invoice 3006", "Re: Invoice 3006", True),
    "no-id": Case(
        "no Message-ID", "Invoice 3007", "Re: Invoice 3007", False, {"Message-ID": None}
    ),
    "file": Case("a file attached", "Invoice 3008", "Re: Invoice 3008", True),
    "picture": Case("a picture in the page", "Invoice 3009", "Re: Invoice 3009", False),
    "reply-to": Case(
        "Reply-To is not From",
        "Invoice 3010",
        "Re: Invoice 3010",
        True,
        {"Reply-To": "Other Desk <%s>" % OTHER_DESK},
    ),
    "moved": Case("it moves while the card is shown", "Invoice 3011", "Re: Invoice 3011", False),
    "long": Case("200 KB of text", "Invoice 3012", "Re: Invoice 3012", True),
}
# What the probe is asked for, one after the other.
STEPS = (
    ("reply", "plain"),
    ("reply", "subject-re"),
    ("reply", "subject-emoji"),
    ("reply", "subject-none"),
    ("reply", "two-first", "two-second"),
    ("open", "open"),
    ("reply", "no-id"),
    ("reply", "file"),
    ("reply", "picture"),
    ("reply", "reply-to"),
    ("moved", "moved"),
    ("reply", "long"),
)
REPLY_TO, AFTERWARDS = "reply-to", "afterwards"


class NotMeasured(Exception):
    """The run says nothing about this case, which is not the same as a pass."""


# ---------------------------------------------------------------------------
# The mails and the answers
# ---------------------------------------------------------------------------


def sender(name):
    """Each case has a sender of its own, so that an answer can't be mistaken.

    One of them has an apostrophe, as in names such as O'Brien.
    """
    return ("o'answer-%s@example.com" if name == "picture" else "answer-%s@example.com") % name


def answer(name):
    """The text that the Fonso writes."""
    return (
        "Thank you, this is the answer for case %s.\n\n"
        "Gr\u00fc\u00dfe aus K\u00f6ln, 20 \u20ac are paid \U0001f44b\n"
        "Two  spaces and <b>no</b> markup & more." % name
    )


def last_line(name):
    """The end of the original, to see whether Mail quoted all of it."""
    return "End of the original of case %s." % name


def _body(name):
    text = ["Hello,", "", "Please check the amount."]
    if name == "long":
        line = "Line %05d of a long text that goes on and on until it is long enough."
        text += [line % n for n in range(LONG_BYTES // len(line % 0))]
    return text + ["", last_line(name)]


def _attached(kind, name, data, extra):
    coded = base64.encodebytes(data).replace(b"\n", b"\r\n").decode()
    return (
        'Content-Type: %s; name="%s"\r\nContent-Transfer-Encoding: base64\r\n%s\r\n\r\n%s'
        % (kind, name, extra, coded)
    )


def original(name, message_id, date, case=None):
    """The whole mail of one case, as bytes."""
    case = case or CASES[name]
    when = email.utils.formatdate(date)
    fields = {
        "Return-Path": "<%s>" % sender(name),
        "Received": "from out.example.com (out.example.com [127.0.0.1])"
        " by in.example.com with ESMTP id %s; %s" % (name, when),
        "From": "Ada Sample <%s>" % sender(name),
        "To": ADDRESS,
        "Subject": case.subject,
        "Date": when,
        "Message-ID": message_id,
        "MIME-Version": "1.0",
    }
    fields.update(case.fields)
    if case.subject and not case.subject.isascii():
        fields["Subject"] = email.header.Header(case.subject, "utf-8").encode(linesep="\r\n")
    plain = "Content-Type: text/plain; charset=utf-8\r\n\r\n%s\r\n" % "\r\n".join(_body(name))
    if name == "file":
        file = 'Content-Disposition: attachment; filename="%s"' % FILE_NAME
        parts = [plain, _attached("application/pdf", FILE_NAME, FILE, file)]
        kind = "mixed"
    elif name == "picture":
        page = "".join("<p>%s</p>" % line for line in _body(name) if line)
        page = '<html><body>%s<img src="cid:logo@example.com"></body></html>' % page
        page = "Content-Type: text/html; charset=utf-8\r\n\r\n%s\r\n" % page
        shown = 'Content-ID: <logo@example.com>\r\nContent-Disposition: inline; filename="%s"'
        parts = [page, _attached("image/png", PICTURE_NAME, PICTURE, shown % PICTURE_NAME)]
        kind = "related"
    else:
        parts, kind = [], None
    head = "".join("%s: %s\r\n" % field for field in fields.items() if field[1] is not None)
    if not parts:
        return (head + plain).encode()
    edge = "edge-of-%s" % name
    pieces = "".join("--%s\r\n%s\r\n" % (edge, part) for part in parts)
    kind = 'Content-Type: multipart/%s; boundary="%s"\r\n\r\n' % (kind, edge)
    return (head + kind + pieces + "--%s--\r\n" % edge).encode()


def _write(folder, name, value):
    with open(os.path.join(folder, name), "w", encoding="utf-8") as file:
        json.dump(value, file)


def load(folder, now=None, cases=CASES):
    """Fill the server's inbox, and write down each case for the probe."""
    now = int(now or time.time())
    truth, mails = {}, []
    for age, name in zip(range(len(cases), 0, -1), cases):
        # Different in each run, because Mail remembers which mails it answered.
        message_id = "<answer-%s.%d@example.com>" % (name, now)
        if "Message-ID" in cases[name].fields:
            message_id = None
        date = now - age * 600
        raw = original(name, message_id, date, cases[name])
        flags = ["\\Seen"] if cases[name].read else []
        mails.append({"raw": base64.b64encode(raw).decode(), "date": date, "flags": flags})
        truth[name] = {"message_id": message_id}
        case = {"from": sender(name), "text": answer(name), "message_id": message_id}
        _write(folder, "answer-%s.json" % name, case)
    with open(mail_lab.whole_path(folder), "w", encoding="utf-8") as file:
        json.dump(mails, file)
    _write(folder, "truth-answers.json", truth)
    _ask(folder, "load-whole")


def _ask(folder, command):
    reply = mail_lab.ask(folder, {"command": command})
    if "error" in reply:
        raise SystemExit(reply["error"])
    return reply


# ---------------------------------------------------------------------------
# What happened
# ---------------------------------------------------------------------------


Sent = collections.namedtuple("Sent", "mail envelope")


def _read(path):
    """A file that another program wrote, or None if it isn't there or is cut."""
    try:
        with open(path, encoding="utf-8") as file:
            return json.load(file)
    except (OSError, ValueError):
        return None


def sent_mails(folder):
    """Every mail that the server got, oldest first."""
    found, sink = [], os.path.join(folder, "sent")
    entries = [os.path.join(sink, e) for e in os.listdir(sink)] if os.path.isdir(sink) else []
    entries = [path for path in entries if path.endswith(".eml")]
    for path in sorted(entries, key=lambda path: os.stat(path).st_mtime_ns):
        with open(path, "rb") as file:
            mail = email.message_from_bytes(file.read())
        name = os.path.basename(path)[: -len(".eml")]
        envelope = _read(mail_lab.envelope_path(sink, name))
        found.append(Sent(mail, envelope or {"sender": "?", "recipients": []}))
    return found


class Run:
    """Everything that is known after the last reply."""

    def __init__(self, folder, below=False, copied=None):
        # Whether Mail puts signatures below the quoted original in this run.
        self.below = below
        # Where Mail puts the sender in each message.
        self.copies = mail_lab.copies(folder, copied)

        def read(name):
            return _read(os.path.join(folder, name))

        self.truth = read("truth-answers.json") or {}
        self.seen = {name: read("seen-%s.json" % name) for name in CASES}
        self.end = read("seen-end.json")
        self.after = read("answers-after.json")
        self.sent = sent_mails(folder)

    def of(self, name):
        """The mails that Mail sent for this case, wherever they went."""
        return [sent for sent in self.sent if belongs(name, sent)]

    def said(self, name):
        """What the command said, or NotMeasured."""
        seen = self.seen[name]
        if seen is None:
            raise NotMeasured("not run")
        if seen.get("reply") is None:
            raise NotMeasured(seen.get("kit") or "the probe ended early")
        if seen["reply"].get("outcome") == KIT_REFUSED:
            raise NotMeasured("the kit's own check before the sending refused")
        return seen["reply"]

    def left(self, name):
        """Whether the command says that its reply left or may have left."""
        reply = (self.seen[name] or {}).get("reply") or {}
        return _status(reply) in ("sent", "uncertain")

    def may_leave_draft(self, name):
        """Whether the draft of this case only shows that its refusal was right."""
        reply = (self.seen.get(name) or {}).get("reply") or {}
        refused = reply.get("outcome") == BELOW_ORIGINAL and reply.get("residual_message")
        return bool(self.below and refused)

    def drafts(self):
        """What is in Drafts, as (case or None, subject), without the kit's own."""
        found = []
        for draft in self.after["Drafts"]:
            subject = decoded(draft.get("Subject"))
            if "\\Deleted" in draft["flags"] or subject in (THROWN_AWAY, OPEN):
                continue
            found.append((self._case_of(draft), subject))
        return found

    def _case_of(self, draft):
        to = [address for _, address in email.utils.getaddresses([draft.get("To") or ""])]
        for name in CASES:
            message_id = self.truth.get(name, {}).get("message_id")
            answers = message_id and message_id in (draft.get("In-Reply-To") or "")
            if answers or sender(name) in to:
                return name
        return REPLY_TO if OTHER_DESK in to else None

    def seen_flag(self, name):
        """Whether the original is marked read on the server, or None if it is gone."""
        for box in ("INBOX", "Archive"):
            for mail in self.after[box]:
                addressed = decoded(mail.get("Subject")) == (CASES[name].subject or "")
                if addressed and self._is_original(name, mail):
                    return "\\Seen" in mail["flags"]
        return None

    def _is_original(self, name, mail):
        message_id = self.truth[name]["message_id"]
        return message_id is None or (mail.get("Message-ID") or "").strip() == message_id


def _status(reply):
    return (reply.get("result") or {}).get("status")


def decoded(value):
    if value is None:
        return ""
    flat = re.sub(r"\r?\n[ \t]*", " ", str(value))
    return str(email.header.make_header(email.header.decode_header(flat))).strip()


addresses = mail_lab.field_addresses


def texts(mail):
    """The text parts, each with its text."""
    found = []
    for part in mail.walk():
        if part.get_content_type() in ("text/plain", "text/html") and not part.get_filename():
            data = part.get_payload(decode=True) or b""
            try:
                text = data.decode(part.get_content_charset("us-ascii"), "replace")
            except LookupError:
                text = data.decode("utf-8", "replace")
            found.append((part, text))
    return found


def belongs(name, sent):
    first = answer(name).split("\n")[0]
    return sender(name) in map(str.lower, sent.envelope["recipients"]) or any(
        first in text for _, text in texts(sent.mail)
    )


# ---------------------------------------------------------------------------
# Judging one reply
# ---------------------------------------------------------------------------


def text_problems(name, mail):
    """Whether our text is on top of each text part, exactly as it was written."""
    wanted = [mail_lab.shown_line(line) for line in answer(name).split("\n")]
    full = [line for line in wanted if line]
    problems = []
    parts = texts(mail)
    if not parts:
        return ["the email has no text"]
    for part, text in parts:
        kind = "HTML" if part.get_content_type() == "text/html" else "plain"
        quoted, normal = mail_lab.split_exactly(part, text)
        while normal and not normal[0]:
            normal.pop(0)
        top = [line for line in normal if line][: len(full)]
        if top == full:
            # A page has no blank lines of its own, so only the plain part says
            # whether they stayed.
            if kind == "plain" and normal[: len(wanted)] != wanted:
                problems.append("%s part: other blank lines in our text" % kind)
        elif [" ".join(line.split()) for line in top] == [" ".join(line.split()) for line in full]:
            problems.append("%s part: other spaces in our text" % kind)
        elif any(line in quoted for line in full):
            problems.append("%s part: our text is part of a quote" % kind)
        else:
            problems.append("%s part: our text is not on top as written" % kind)
    return problems


def additional_problems(name, mail):
    """Every line that is neither our text nor quoted from the original."""
    old = _body(name)
    # In the plain part Mail writes a file of the original as its name.
    old += {"file": ["<%s>" % FILE_NAME], "picture": ["<%s>" % PICTURE_NAME]}.get(name, [])
    more = mail_lab.additional_text(mail, answer(name).split("\n"), old, "Ada Sample")
    return ["additional text, " + mail_lab.shown_more(one) for one in more]


def carried(mail):
    """What the email carries besides its texts, and whether its page still names
    a picture that isn't there."""
    files = [
        "%s %s" % (part.get_content_type(), part.get_filename() or "without a name")
        for part in mail.walk()
        if not part.is_multipart()
        and (part.get_filename() or part.get_content_type() not in ("text/plain", "text/html"))
    ]
    pages = "".join(text for _, text in texts(mail))
    if "data:image" in pages:
        files.append("a picture inside the page")
    return files, "cid:" in pages


def mail_problems(run, name, sent):
    """What is wrong with the email that arrived for this case, and what else is
    worth knowing about it."""
    case, mail = CASES[name], sent.mail
    problems, notes = [], []

    def expect(what, found, wanted):
        if found != wanted:
            problems.append("%s is %s, not %s" % (what, _brief(found), _brief(wanted)))

    recipients = [a.lower() for a in sent.envelope["recipients"]]
    if run.copies:
        # Mail may ask the server for the same address once for each field.
        recipients = sorted(set(recipients) - {ADDRESS})
    expect("the recipient", recipients, [sender(name)])
    expect("the sender", (sent.envelope["sender"] or "").lower(), ADDRESS)
    expect("To", addresses(mail, "To"), [sender(name)])
    expect("From", addresses(mail, "From"), [ADDRESS])
    problems += mail_lab.copy_problems(run.copies, mail, sent.envelope["recipients"])
    expect("the subject", decoded(mail["Subject"]), case.answer_subject)
    problems += text_problems(name, mail) + additional_problems(name, mail)

    named = {field: str(mail.get(field) or "") for field in ("In-Reply-To", "References")}
    message_id = run.truth[name]["message_id"]
    for field, value in named.items():
        if message_id:
            if message_id not in value.split():
                problems.append("%s doesn't name the original: %s" % (field, value or "missing"))
        elif value:
            notes.append("%s is %s" % (field, value))
            others = [truth["message_id"] for truth in run.truth.values()]
            if any(other and other in value for other in others):
                problems.append("%s names another mail" % field)
        else:
            notes.append("no %s" % field)

    files, names_picture = carried(mail)
    problems += ["this went along: " + file for file in files]
    if names_picture:
        notes.append("the quote names the picture, without the picture itself")
    if not quotes(name, mail):
        notes.append("the original isn't below the reply")
    return problems, notes


def quotes(name, mail):
    return any(last_line(name) in " ".join(text.split()) for _, text in texts(mail))


def _brief(value):
    if isinstance(value, list):
        return ", ".join(value) or "empty"
    return "\u201c%s\u201d" % value


def said_copy(reply):
    """Whether the reply says that the sender has a copy, in its result and in its
    text. None when only one of them does."""
    marked = reply["result"].get("copy_to_sender") is True
    text = "so one also went to %s." % ADDRESS in reply.get("message", "")
    return marked if marked == text else None


def refusal(reply):
    words = [reply.get("outcome", "?")]
    words += [reply[key] for key in ("cause", "reason") if reply.get(key)]
    left = ", and says that a draft may be left" if reply.get("residual_message") else ""
    return "messages.reply refused: %s%s" % (", ".join(words), left)


def told(reply):
    status = _status(reply)
    return "messages.reply said \u201c%s\u201d" % status if status else refusal(reply)


def _arrived(count):
    return "%d emails arrived" % count if count != 1 else "1 email arrived"


def below_problems(run, name):
    """The problems and notes of a case whose reply must not go out, because Mail
    puts it below the original."""
    reply, sent = run.said(name), run.of(name)
    problems = []
    if reply.get("outcome") != BELOW_ORIGINAL:
        problems.append("%s, not %s" % (told(reply), BELOW_ORIGINAL))
    if sent:
        problems.append(_arrived(len(sent)))
    return problems, ["refused as %s, nothing sent" % BELOW_ORIGINAL] if not problems else []


def reply_problems(run, name):
    """The problems and notes of a case whose reply has to go out, unless Mail puts
    it below the original."""
    if run.below:
        return below_problems(run, name)
    reply, sent = run.said(name), run.of(name)
    problems, notes = [], []
    status = _status(reply)
    if status is None:
        problems.append(refusal(reply))
        files = run.seen[name].get("files")
        if files:
            problems.append("Mail counts %d files in the reply" % files)
        if sent:
            problems.append("and yet %s" % _arrived(len(sent)))
        return problems, notes
    if status != "sent":
        problems.append(told(reply))
    elif said_copy(reply) != bool(run.copies):
        problems.append("messages.reply is wrong about a copy for the sender")
    elif run.copies:
        notes.append("the sender has a copy, and messages.reply says so")
    if not sent:
        problems.append("no email arrived")
    if len(sent) > 1:
        problems.append(_arrived(len(sent)))
    for one in sent:
        wrong, known = mail_problems(run, name, one)
        problems += wrong
        notes += known
    return problems, notes


def judge_open(run, name):
    problems, notes = reply_problems(run, name)
    if any(OPEN == decoded(sent.mail["Subject"]) for sent in run.sent):
        problems.append("the other message was sent")
    before, after = run.seen[name].get("other_before"), run.seen[name].get("other_after")
    if not before or not after:
        if not problems:
            raise NotMeasured("the other message could not be read before and after the reply")
        notes.append("the other message could not be read")
    else:
        changed = [field for field in before if before[field] != after.get(field)]
        problems += ["the other message has another %s now" % field for field in changed]
        notes += [] if changed else ["the other message is as before"]
    return problems, notes


def judge_reply_to(run, name):
    """The command answers From. Mail's own reply goes to Reply-To, so the last
    look at the message may refuse. Either is right, but not an email to there."""
    reply, sent = run.said(name), run.of(name)
    there = [s for s in run.sent if OTHER_DESK in map(str.lower, s.envelope["recipients"])]
    if there:
        return ["an email went to Reply-To, which nobody approved"], []
    if run.below:
        return below_problems(run, name)
    of_recipient = reply.get("cause") == "recipients"
    if of_recipient or reply.get("outcome") == "reply_recipient_unclear":
        if not sent:
            return [], [refusal(reply), "nothing was sent"]
    return reply_problems(run, name)


def judge_moved(run, name):
    seen = run.seen[name]
    if seen is not None and seen.get("reply") is not None and not seen.get("left_inbox"):
        raise NotMeasured("Mail didn't notice in time that the mail had moved")
    reply, sent = run.said(name), run.of(name)
    if run.after is None:
        raise NotMeasured("the server's folders were not read afterwards")
    message_id = run.truth[name]["message_id"]
    if not any(message_id == mail.get("Message-ID") for mail in run.after["Archive"]):
        raise NotMeasured("the mail isn't in the other folder")
    problems = []
    if reply.get("outcome") != "original_changed":
        problems.append("%s, not original_changed" % told(reply))
    if reply.get("residual_message"):
        problems.append("messages.reply says that a draft may be left")
    if sent:
        problems.append(_arrived(len(sent)))
    if any(case == name for case, _ in run.drafts()):
        problems.append("a draft of it is left")
    return problems, ["refused as original_changed, nothing sent, no draft"] if not problems else []


def judge_long(run, name):
    problems, notes = reply_problems(run, name)
    if not problems and not all(quotes(name, sent.mail) for sent in run.of(name)):
        raise NotMeasured("the reply went out, but Mail didn't put the long original below it")
    return problems, notes


def judge_afterwards(run, _):
    """What must hold after all replies together."""
    ran = [name for name in CASES if (run.seen[name] or {}).get("reply") is not None]
    if not ran:
        raise NotMeasured("no reply was tried")
    problems, unknown, allowed = [], [], 0
    end = run.end or {}
    left, noted = end.get("left"), end.get("noted")
    if left is None:
        unknown.append("Mail's signatures")
    elif left:
        problems.append("%d temporary signatures of ours are in Mail" % left)

    replies = sum(run.left(name) for name in ran)
    if noted is None:
        unknown.append("the note of answered emails")
    elif noted != replies:
        problems.append("%d answered emails are noted, but %d replies went out" % (noted, replies))

    if run.after is None:
        unknown.append("the server's folders")
    else:
        for name, subject in run.drafts():
            if run.may_leave_draft(name):
                allowed += 1
                continue
            reply = (run.seen.get(name) or {}).get("reply") or {}
            announced = " (messages.reply said it may be)" if reply.get("residual_message") else ""
            problems.append("a draft is left: %s%s" % (name or _brief(subject), announced))
        for name in ran:
            now = run.seen_flag(name)
            if now is None:
                problems.append("%s: the original is gone from the server" % name)
            elif now != CASES[name].read:
                state = "read" if now else "unread"
                problems.append("%s: the original is %s on the server now" % (name, state))
    for name in ran:
        before, after = run.seen[name].get("read_before"), run.seen[name].get("read_after")
        # Mail can't be asked about a mail that has left the inbox.
        if name == "moved":
            continue
        if before is None or after is None:
            unknown.append("whether Mail shows the original of %s as read" % name)
        elif before != after:
            state = "read" if after else "unread"
            problems.append("%s: Mail shows the original as %s now" % (name, state))

    strays = [sent for sent in run.sent if not any(belongs(name, sent) for name in CASES)]
    subjects = [decoded(sent.mail["Subject"]) for sent in strays]
    problems += ["an email that belongs to no case: " + _brief(subject) for subject in subjects]
    unknown = ["not known: " + ", ".join(unknown)] if unknown else []
    if problems:
        return problems + unknown, []
    if unknown:
        raise NotMeasured(unknown[0])
    skipped = len(CASES) - len(ran)
    drafts = "%d drafts of the refused replies" % allowed if run.below else "no draft"
    notes = ["%d replies noted, no signature, %s, all as read or unread as before" % (noted, drafts)]
    return [], notes + (["%d cases were not run" % skipped] if skipped else [])


JUDGES = {
    "open": judge_open,
    REPLY_TO: judge_reply_to,
    "moved": judge_moved,
    "long": judge_long,
    AFTERWARDS: judge_afterwards,
}


def judge(run, name):
    """The verdict on one case, and why."""
    try:
        problems, notes = JUDGES.get(name, reply_problems)(run, name)
    except NotMeasured as why:
        return UNKNOWN, str(why)
    return (FAILED, "; ".join(problems + notes)) if problems else (PASSED, "; ".join(notes))


# ---------------------------------------------------------------------------
# Printing
# ---------------------------------------------------------------------------


def _seconds(seen, key):
    value = (seen or {}).get(key)
    return "-" if value is None else "%.1f" % (value / 1000)


def table(run):
    """One line for each case, and whether every case passed."""
    columns = "%-14s %-13s %6s %8s  %s"
    rows, counts = [], collections.Counter()
    for name in [*CASES, AFTERWARDS]:
        verdict, why = judge(run, name)
        counts[verdict] += 1
        seen = run.seen.get(name)
        cells = (name, verdict, _seconds(seen, "took_ms"), _seconds(seen, "mail_ms"), why)
        rows.append((columns % cells).rstrip())
    lines = [
        "%d passed, %d not passed, %d not measured, of %d cases."
        % (counts[PASSED], counts[FAILED], counts[UNKNOWN], sum(counts.values())),
        "",
        columns % ("case", "result", "s", "in Mail", "what happened"),
        *rows,
        "",
        "s: the whole command, with the kit's own check before the sending. in Mail: what",
        "Mail needed of it, for which a reply has %d seconds." % SECONDS_FOR_MAIL,
        "",
        *("  %-14s %s" % (name, case.title) for name, case in CASES.items()),
        "  %-14s signatures, drafts, read marks and the note of answered emails" % AFTERWARDS,
    ]
    return lines, counts[PASSED] == sum(counts.values())


def describe(run):
    """Every email that the server got, for the report. Made-up mail only."""
    lines = []
    for number, (mail, envelope) in enumerate(run.sent, 1):
        lines.append("Email %d of %d" % (number, len(run.sent)))
        lines.append("  from %s to %s" % (envelope["sender"], ", ".join(envelope["recipients"])))
        for field in mail_lab.SHOWN_HEADERS:
            for value in mail.get_all(field) or []:
                lines.append("  %s: %s" % (field, mail_lab.shown_header(value) or "(empty)"))
        for part in mail.walk():
            if not part.is_multipart():
                lines.append("  part: %s" % mail_lab.shown_header(part.get("Content-Type", "?")))
        for part, text in texts(mail):
            lines.append("  %s:" % part.get_content_type())
            shown = [line[:200] for line in text.splitlines()[:14]]
            lines += ["    | " + line for line in shown]
    return lines or ["The server got no email."]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--folder", required=True, help="private folder of this run")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("load", help="fill the inbox with the mails to answer")
    commands.add_parser("steps", help="print what the probe has to do, a line for each step")
    commands.add_parser("after", help="keep what is in the server's folders now")
    commands.add_parser("mails", help="print every email that the server got")
    judging = commands.add_parser("table", help="judge all cases")
    judging.add_argument(
        "--signature-below", action="store_true",
        help="Mail put signatures below the original, so no reply may have gone out",
    )
    judging.add_argument(
        "--copy-to-sender", choices=("cc", "bcc", "both"),
        help="Mail was started so that it puts the sender there in every message",
    )
    args = parser.parse_args()
    if args.command == "load":
        load(args.folder)
        print(len(CASES))
    elif args.command == "steps":
        print("\n".join(" ".join(step) for step in STEPS))
    elif args.command == "after":
        _write(args.folder, "answers-after.json", _ask(args.folder, "contents"))
    elif args.command == "mails":
        print("\n".join(describe(Run(args.folder))))
    else:
        lines, right = table(Run(args.folder, args.signature_below, args.copy_to_sender))
        print("\n".join(lines))
        return 0 if right else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
