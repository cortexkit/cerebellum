#!/usr/bin/env python3
"""A made-up mail account on 127.0.0.1 for measuring Apple Mail on a test Mac.

`serve` runs a small IMAP server and an SMTP sink. The other commands talk to
that running server through a Unix socket: they fill the inbox, add one mail,
move one out and back, give every mail a new number, load the mails that Mail
is asked to reply to, or write down what a reader should say about each mail. Every name and address is invented and belongs to
example.com. The SMTP side stores what it gets in a local folder and never passes
anything on. It can refuse a recipient, and it can be switched off and on. Drafts
that Mail saves are also stored in a local folder.

The server implements the IMAP commands that Mail and Python's imaplib use, not
the whole standard. A command it refuses is written to its log by name, so a
sync that stalls can be explained.

Needs Python 3.9 or later and nothing outside the standard library.
"""

import argparse
import base64
import bisect
import binascii
import collections
import email
import email.header
import email.utils
import functools
import hashlib
import hmac
import html
import html.parser
import json
import math
import os
import plistlib
import random
import re
import select
import socket
import socketserver
import sys
import threading
import time
import uuid

HOST = "127.0.0.1"
IMAP_PORT = 11143
SMTP_PORT = 11025
ADDRESS = "billing@example.com"
USER = "billing"
# The account holds only generated mail, so its password protects nothing. It is
# fixed so that an installed profile keeps working when the server restarts.
PASSWORD = "made-up-password"
PROFILE_ID = "com.example.mail-speed"
DEFAULT_SEED = 7

# ---------------------------------------------------------------------------
# Generated mail
# ---------------------------------------------------------------------------

WORDS = (
    "invoice order account notice delivery team project meeting report update "
    "question answer contract number system payment receipt schedule review "
    "customer window planning weekly summary details change request support"
).split()
SENDERS = (
    ("Ada Sample", "ada"),
    ("Ben Sample", "ben"),
    ("=?utf-8?Q?Zo=C3=AB_Sample?=", "zoe"),
    ("Sample Shop", "shop"),
    ("", "noreply"),
)
# The same address as people and programs write it. Each must count as ours.
OURS = (
    "billing@example.com",
    "Billing <billing@example.com>",
    '"Billing, Example" <Billing@Example.COM>',
    "<BILLING@example.com>",
    "=?utf-8?Q?B=C3=BCro?= <billing@example.com>",
)
# Addresses that only look like ours, or have nothing to do with it.
OTHERS = (
    "team@example.com",
    "billing+news@example.com",
    "xbilling@example.com",
    "Billing <billing@lookalike.example.com>",
    '"billing@example.com" <list@example.com>',
)
ATTACHMENT_BYTES = 1024 * 1024
SECONDS_BETWEEN_MAILS = 26 * 60


class Plan:
    """What one generated mail is, without its text, so 30,000 stay small."""

    __slots__ = ("seed", "number", "kind", "to", "cc", "date", "flags")

    def __init__(self, seed, number, kind, to, cc, date, flags):
        self.seed = seed
        self.number = number
        self.kind = kind
        self.to = to
        self.cc = cc
        self.date = date
        self.flags = flags

    @property
    def message_id(self):
        # The probe reads the kind and the arrival number back from here.
        return "<%s.%06d.s%d@example.com>" % (self.kind, self.number, self.seed)


def plan_mail(seed, number, total, now):
    """Mail `number` of `total` (1 is the oldest), always the same for one seed."""
    rng = random.Random("%d:%d" % (seed, number))
    age = total - number
    near_top = age < 100
    if number % 100 == 7 or (near_top and number % 25 == 7):
        kind = "attach"
    elif number % 4 == 2:
        kind = "html"
    else:
        kind = "small"
    ours, others = rng.choice(OURS), rng.sample(OTHERS, 2)
    slot = rng.randrange(10)
    if slot < 2:
        to, cc = others[:1], others[1:] if slot else []
    elif slot == 2:
        to, cc = others[:1], [ours]
    elif slot == 3:
        to, cc = [others[0], ours], others[1:]
    else:
        to, cc = [ours], []
    date = now - 60 - age * SECONDS_BETWEEN_MAILS - rng.randrange(600)
    if number % 97 == 13:
        # Mail that a person filed back later: it arrived last but is dated
        # earlier. It shows whether Mail orders by arrival or by date.
        date -= 30 * 86400
    flags = set()
    if age > 20 and rng.random() < 0.9:
        flags.add("\\Seen")
    if rng.random() < 0.05:
        flags.add("\\Answered")
    if rng.random() < 0.02:
        flags.add("\\Flagged")
    if number % 40 == 11:
        flags.add("$Junk")
    return Plan(seed, number, kind, to, cc, date, flags)


def _words(rng, size):
    lines, line, written = [], [], 0
    while written < size:
        word = rng.choice(WORDS)
        line.append(word)
        written += len(word) + 1
        if len(line) == 10:
            lines.append(" ".join(line))
            line = []
    lines.append(" ".join(line) + ".")
    return "\r\n".join(lines)


def _size(rng, middle, spread, low, high):
    return int(min(high, max(low, rng.lognormvariate(math.log(middle), spread))))


@functools.lru_cache(maxsize=4)
def _attachment(seed):
    data = random.Random("%d:attachment" % seed).getrandbits(8 * ATTACHMENT_BYTES)
    encoded = base64.b64encode(data.to_bytes(ATTACHMENT_BYTES, "big"))
    return b"\r\n".join(encoded[i : i + 76] for i in range(0, len(encoded), 76))


@functools.lru_cache(maxsize=64)
def _render(seed, number, kind, to, cc, date):
    rng = random.Random("%d:%d:text" % (seed, number))
    name, local = rng.choice(SENDERS)
    sender = "%s <%s@example.com>" % (name, local) if name else local + "@example.com"
    when = email.utils.formatdate(date)
    message_id = "<%s.%06d.s%d@example.com>" % (kind, number, seed)
    head = [
        "Return-Path: <%s@example.com>" % local,
        "Received: from out.example.com (out.example.com [127.0.0.1])",
        "\tby in.example.com with ESMTP id %08x; %s" % (rng.getrandbits(32), when),
        "Authentication-Results: in.example.com; dmarc=pass header.from=example.com",
        "From: " + sender,
        "To: " + ",\r\n ".join(to),
    ]
    if cc:
        head.append("Cc: " + ", ".join(cc))
    head += [
        "Subject: " + " ".join(rng.choice(WORDS) for _ in range(rng.randrange(2, 8))),
        "Date: " + when,
        "Message-ID: " + message_id,
        "MIME-Version: 1.0",
    ]
    if kind == "html":
        size = _size(rng, 18000, 0.7, 2000, 150000)
        page = "<html><head><style>p { color: #333; margin: 8px }</style></head><body>"
        while len(page) < size:
            page += '<table width="600"><tr><td><p style="font-size:14px">'
            page += _words(rng, 200) + "</p></td></tr></table>\r\n"
        body = binascii.b2a_qp((page + "</body></html>").encode())
        head += [
            "Content-Type: text/html; charset=utf-8",
            "Content-Transfer-Encoding: quoted-printable",
        ]
        # b2a_qp's own soft breaks may be bare newlines.
        body = re.sub(rb"\r?\n", b"\r\n", body)
    else:
        text = _words(rng, _size(rng, 2500, 0.9, 300, 60000)).encode()
        if kind == "attach":
            edge = "part-%06d" % number
            head.append('Content-Type: multipart/mixed; boundary="%s"' % edge)
            body = b"".join(
                (
                    ("--%s\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n" % edge).encode(),
                    text,
                    (
                        "\r\n--%s\r\nContent-Type: application/octet-stream; "
                        'name="sample-%d.bin"\r\nContent-Disposition: attachment; '
                        'filename="sample-%d.bin"\r\nContent-Transfer-Encoding: base64\r\n\r\n'
                        % (edge, number, number)
                    ).encode(),
                    _attachment(seed),
                    ("\r\n--%s--\r\n" % edge).encode(),
                )
            )
        else:
            head.append("Content-Type: text/plain; charset=utf-8")
            body = text + b"\r\n"
    return "\r\n".join(head).encode() + b"\r\n\r\n" + body


def render(plan):
    draw = _render_source if isinstance(plan, SourcePlan) else _render
    return draw(plan.seed, plan.number, plan.kind, tuple(plan.to), tuple(plan.cc), plan.date)


# ---------------------------------------------------------------------------
# Mail for the check of the reader for one address
# ---------------------------------------------------------------------------

# `run-mail-source.sh` compares what the reader says about these mails with what
# is written down here, so each kind is one way of writing a mail that a reader
# can get wrong.
SOURCE_KINDS = (
    "plain",
    "html",
    # The same mail as plain text and as HTML, with a different text in each.
    "alternative",
    # Both of these and two files, one with an encoded name.
    "files",
    # One file of 1 MB.
    "attach",
    # A subject in UTF-8 that takes several encoded words.
    "subject",
    # More text than a reply may have.
    "long",
    # Subject and text in ISO-8859-1.
    "latin",
    # Subject and text in KOI8-R.
    "cyrillic",
    # UTF-8 sent as it is, without quoted-printable or base64.
    "eightbit",
)
SUBJECT_STARTS = {
    "subject": (
        "utf-8",
        "Pr\u00fcfung der Rechnung \U0001f9fe f\u00fcr das B\u00fcro in K\u00f6ln, bitte bis Freitag zur\u00fcck:",
    ),
    "latin": ("iso-8859-1", "Gr\u00fc\u00dfe aus K\u00f6ln:"),
    "cyrillic": ("koi8-r", "\u0421\u0447\u0451\u0442 \u0437\u0430 \u0434\u0435\u043a\u0430\u0431\u0440\u044c:"),
}
TEXT_ENDS = {
    "html": "Total: 7 < 12 & 5 \u20ac for \u00c4pfel.",
    "alternative": "This is the plain text.",
    "long": "Ende der gro\u00dfen \u00dcbersicht.",
    "latin": "Sch\u00f6ne Gr\u00fc\u00dfe, \u00c4pfel und N\u00fcsse.",
    "cyrillic": "\u041e\u043f\u043b\u0430\u0442\u0438\u0442\u0435 \u0441\u0447\u0451\u0442 \u0434\u043e \u043f\u044f\u0442\u043d\u0438\u0446\u044b.",
    "eightbit": "Zwei \u00c4pfel f\u00fcr 3 \u20ac. \u8acb\u6c42\u66f8 \U0001f9fe",
}
# A reply holds at most 256 KiB of text.
LONG_TEXT = 320 * 1024


class SourcePlan(Plan):
    __slots__ = ()


def source_kind(number):
    if number % 100 == 17:
        return "long"
    if number % 100 == 7:
        return "attach"
    others = {
        1: "alternative", 3: "files", 5: "subject", 8: "latin", 9: "cyrillic", 12: "eightbit",
        14: "html", 15: "html", 16: "html",
    }
    return others.get(number % 20, "plain")


def _unrepeated(second):
    """The same second, or two hours earlier if it is in the hour that this
    computer's clock shows twice when summer time ends.

    Mail says when a mail was received in local time only, so nobody who asks
    Mail can tell these two hours apart.
    """

    def shown(second):
        return time.localtime(second)[:6]

    twice = shown(second) in (shown(second - 3600), shown(second + 3600))
    return second - 7200 if twice else second


def plan_source_mail(seed, number, total, now):
    """Mail `number` with the addresses, the age and the flags of plan_mail()."""
    plan = plan_mail(seed, number, total, now)
    kind, to, cc = source_kind(number), plan.to, plan.cc
    if kind in ("long", "attach"):
        # There are few of these, so none may be lost to another address.
        to, cc = [OURS[number // 100 % len(OURS)]], []
    date = _unrepeated(plan.date)
    return SourcePlan(seed, number, kind, to, cc, date, plan.flags)


def source_subject(seed, number, kind):
    """The number at the end tells which mail a reader is talking about."""
    rng = random.Random("%d:%d:subject" % (seed, number))
    words = [rng.choice(WORDS) for _ in range(rng.randrange(2, 8))]
    if kind in SUBJECT_STARTS:
        words.insert(0, SUBJECT_STARTS[kind][1])
    return "%s No. %06d" % (" ".join(words), number)


def source_sender(seed, number):
    return random.Random("%d:%d:sender" % (seed, number)).choice(SENDERS)


@functools.lru_cache(maxsize=64)
def source_text(seed, number, kind):
    """The text a reader should show, with one line break between lines."""
    rng = random.Random("%d:%d:body" % (seed, number))
    size = LONG_TEXT if kind == "long" else _size(rng, 2500, 0.9, 300, 60000)
    lines = _words(rng, size).split("\r\n")
    if kind == "long":
        # Wherever the text is cut, a character of two bytes is near.
        lines = [line + " \u00fc\u00fc\u00fc" for line in lines]
    if kind in TEXT_ENDS:
        lines.append(TEXT_ENDS[kind])
    return "\n".join(lines)


def source_files(number, kind):
    return {
        "attach": ["sample-%d.bin" % number],
        "files": ["report-%d.pdf" % number, "\u00dcbersicht %d.txt" % number],
    }.get(kind, [])


def _page(text):
    """An HTML page that shows `text`, and hides a title and a style."""
    rows = "".join(
        '<tr><td><p style="font-size:14px">%s</p></td></tr>\r\n' % html.escape(line)
        for line in text.split("\n")
    )
    page = (
        "<html><head><title>Hidden title</title><style>p { color: #333; margin: 8px }</style>"
        '</head><body><table width="600">\r\n%s</table></body></html>' % rows
    )
    return page.encode("ascii", "xmlcharrefreplace")


def _source_part(kind, data, encoding, extra=""):
    if encoding == "base64":
        data = base64.encodebytes(data)
    elif encoding == "quoted-printable":
        data = binascii.b2a_qp(data)
    data = re.sub(rb"\r?\n", b"\r\n", data)
    head = "Content-Type: %s\r\nContent-Transfer-Encoding: %s\r\n%s\r\n" % (kind, encoding, extra)
    return head.encode() + data


def _joined(kind, edge, parts):
    head = 'Content-Type: multipart/%s; boundary="%s"\r\n\r\n' % (kind, edge)
    body = b"".join(b"--%s\r\n%s\r\n" % (edge.encode(), part) for part in parts)
    return head.encode() + body + b"--%s--\r\n" % edge.encode()


def _source_file(name, data):
    if not name.isascii():
        name = email.header.Header(name, "utf-8").encode()
    where = 'Content-Disposition: attachment; filename="%s"\r\n' % name
    return _source_part('application/octet-stream; name="%s"' % name, data, "base64", where)


def _source_body(seed, number, kind):
    """Everything from the Content-Type on."""
    text = source_text(seed, number, kind)
    names = source_files(number, kind)
    if kind == "html":
        return _source_part("text/html; charset=utf-8", _page(text), "quoted-printable")
    if kind == "latin":
        data = text.encode("iso-8859-1")
        return _source_part("text/plain; charset=iso-8859-1", data, "quoted-printable")
    if kind == "cyrillic":
        return _source_part("text/plain; charset=koi8-r", text.encode("koi8-r"), "base64")
    encoding = {"eightbit": "8bit", "long": "base64"}.get(kind, "7bit")
    plain = _source_part("text/plain; charset=utf-8", text.encode(), encoding)
    if kind in ("alternative", "files"):
        page = _page("This is the page, not the plain text.")
        page = _source_part("text/html; charset=utf-8", page, "quoted-printable")
        plain = _joined("alternative", "texts-%06d" % number, [plain, page])
    if kind == "files":
        files = [_source_file(name, b"Made-up file.\n" * 50) for name in names]
        return _joined("mixed", "parts-%06d" % number, [plain] + files)
    if kind == "attach":
        # The data of the other generated mails, which is already encoded.
        head = _source_file(names[0], b"")
        return _joined("mixed", "parts-%06d" % number, [plain, head + _attachment(seed)])
    return plain


@functools.lru_cache(maxsize=64)
def _render_source(seed, number, kind, to, cc, date):
    name, local = source_sender(seed, number)
    when = email.utils.formatdate(date)
    subject = source_subject(seed, number, kind)
    if kind in SUBJECT_STARTS:
        subject = email.header.Header(subject, SUBJECT_STARTS[kind][0], header_name="Subject")
        subject = subject.encode(linesep="\r\n")
    head = [
        "Return-Path: <%s@example.com>" % local,
        "Received: from out.example.com (out.example.com [127.0.0.1])",
        "\tby in.example.com with ESMTP id %08x; %s" % (number, when),
        "From: %s" % ("%s <%s@example.com>" % (name, local) if name else local + "@example.com"),
        "To: " + ",\r\n ".join(to),
    ]
    if cc:
        head.append("Cc: " + ", ".join(cc))
    head += [
        "Subject: " + subject,
        "Date: " + when,
        "Message-ID: <%s.%06d.s%d@example.com>" % (kind, number, seed),
        "MIME-Version: 1.0\r\n",
    ]
    return "\r\n".join(head).encode() + _source_body(seed, number, kind)


def _person(entry):
    """The name and the address of one entry as a person reads them."""
    ((name, address),) = email.utils.getaddresses([entry])
    name = str(email.header.make_header(email.header.decode_header(name)))
    return {"name": name or None, "address": address}


def source_facts(uid, mail, with_text):
    """What a reader should say about a mail in the inbox, from how it was made
    and from the flags it has on the server now."""
    plan = mail.plan
    name, local = source_sender(plan.seed, plan.number)
    facts = {
        "number": plan.number,
        "uid": uid,
        "message_id": plan.message_id.strip("<>"),
        "kind": plan.kind,
        "date": plan.date,
        "from": _person("%s <%s@example.com>" % (name, local) if name else local + "@example.com"),
        "to": [_person(entry) for entry in plan.to],
        "cc": [_person(entry) for entry in plan.cc],
        # Known from how the mail was made, not worked out from its addresses.
        "ours": any(entry in OURS for entry in plan.to + plan.cc),
        "junk": "$Junk" in mail.flags,
        "read": "\\Seen" in mail.flags,
        "subject": source_subject(plan.seed, plan.number, plan.kind),
        "files": source_files(plan.number, plan.kind),
        "state": "html" if plan.kind == "html" else "ok",
    }
    if with_text:
        facts["text"] = source_text(plan.seed, plan.number, plan.kind)
    return facts


# ---------------------------------------------------------------------------
# Mails to reply to
# ---------------------------------------------------------------------------

REFUSED = "refused@example.com"
# One mail for each case of `mail_inbox_probe reply`, under the name of its case
# and in the order of the run. Each case has its own mail, because Mail remembers
# for each mail whether it was answered. Fields a case doesn't name come from
# reply_mail().
REPLY_MAILS = {
    "1": {"Subject": "Invoice 1001", "References": "<earlier-1@example.com>"},
    "2a": {"Subject": "Invoice 1002"},
    "2b": {"Subject": "Invoice 1003"},
    "2c": {"Subject": "Invoice 1004"},
    "3a": {"Subject": "Invoice 1005", "Reply-To": "Front Desk <desk@example.com>"},
    "3b": {"Subject": "Invoice 1006", "Reply-To": "Front Desk <desk@example.com>"},
    "3c": {"Subject": "Invoice 1007", "Reply-To": "Front Desk <desk@example.com>"},
    "4": {
        "Subject": "Invoice 1008",
        "To": "billing@example.com, Ben Sample <ben@example.com>",
        "Cc": "Carol Sample <carol@example.com>",
    },
    "5a": {"Subject": "Invoice 1009"},
    "5b": {"Subject": "Invoice 1010"},
    "5c": {"Subject": "Invoice 1011", "To": "old-office@example.com"},
    "6a": {"Subject": "Invoice 1012"},
    "6b": {"Subject": "Invoice 1013"},
    "7a": {"Subject": "Re: Invoice 1014"},
    "7b": {"Subject": "AW: Rechnung 1015"},
    "7c": {"Subject": ""},
    "7d": {"Subject": "Pr\u00fcfung der Rechnung 1016 \U0001f9fe"},
    "10": {"Subject": "Invoice 1017"},
    "8a": {"Subject": "Invoice 1018", "From": "Refused Sample <%s>" % REFUSED},
    "8b": {"Subject": "Invoice 1019"},
}

# The cases of `mail_inbox_probe text` in the order of the run, each with the mail
# it answers or None when it starts a new message.
TEXT_CASES = {
    "product": None,
    "product-draft": None,
    "mailto": None,
    "mailto-draft": None,
    "geturl": None,
    "geturl-draft": None,
    "mailto-wait": None,
    "reply-paragraph": {"Subject": "Invoice 2001"},
    "reply-window-paragraph": {"Subject": "Invoice 2002"},
    "reply-wait-paragraph": {"Subject": "Invoice 2003"},
    "reply-window-wait-paragraph": {"Subject": "Invoice 2004"},
    "reply-word": {"Subject": "Invoice 2005"},
    "reply-window-word": {"Subject": "Invoice 2006"},
    "reply-character": {"Subject": "Invoice 2007"},
    "reply-window-character": {"Subject": "Invoice 2008"},
    "reply-window-content": {"Subject": "Invoice 2009"},
    "make-hidden": None,
    "make-hidden-draft": None,
    "make-visible": None,
    "make-visible-draft": None,
    "paragraph": None,
    "paragraph-draft": None,
    "word": None,
    "word-draft": None,
    "character": None,
    "character-draft": None,
    "set-paragraph": None,
    "set-characters": None,
    "replace-paragraph": None,
    "replace-paragraph-draft": None,
    "replace-characters": None,
    "replace-characters-draft": None,
    "replace-content": None,
    "replace-content-draft": None,
    "mailto-thread": {"Subject": "Invoice 2010"},
    "mailto-thread-draft": {"Subject": "Invoice 2011"},
    "geturl-thread": {"Subject": "Invoice 2012"},
    "geturl-thread-draft": {"Subject": "Invoice 2013"},
    "front-product": None,
    "front-mailto": None,
    "front-reply": {"Subject": "Invoice 2014"},
    "plain-product": None,
    "plain-product-draft": None,
}
TEXT_MAILS = {name: mail for name, mail in TEXT_CASES.items() if mail}


def reply_message_id(name, seed):
    # The probe finds the mail of its case by this.
    return "<reply-%s.s%d@example.com>" % (name, seed)


def original_marker(name):
    return "Original text for case %s." % name


def answer_marker(name):
    """The line that the probe puts into its reply text."""
    return "Answer for case %s." % name


def reply_mail(name, seed, date):
    when = email.utils.formatdate(date)
    fields = {
        "Return-Path": "<ada@example.com>",
        "Received": "from out.example.com (out.example.com [127.0.0.1])"
        " by in.example.com with ESMTP id %s; %s" % (name, when),
        "From": "Ada Sample <ada@example.com>",
        "To": "billing@example.com",
        "Subject": "",
        "Date": when,
        "Message-ID": reply_message_id(name, seed),
        "MIME-Version": "1.0",
        "Content-Type": "text/plain; charset=utf-8",
    }
    fields.update(REPLY_MAILS[name] if name in REPLY_MAILS else TEXT_MAILS[name])
    if not fields["Subject"].isascii():
        fields["Subject"] = email.header.Header(fields["Subject"], "utf-8").encode()
    head = "".join("%s: %s\r\n" % field for field in fields.items())
    return (head + "\r\n" + "\r\n".join(original_lines(name)) + "\r\n").encode()


def original_lines(name):
    """The text of the mail that this case answers."""
    return ["Hello,", "", original_marker(name), "Please check the amount.", "", "Ada"]


def shown_header(value):
    """One header value on one line, also decoded when it was encoded."""
    flat = re.sub(r"\r?\n[ \t]*", " ", str(value)).strip()
    decoded = str(email.header.make_header(email.header.decode_header(flat)))
    return flat if decoded == flat else "%s  (reads: %s)" % (flat, decoded)


SHOWN_HEADERS = (
    "From", "Sender", "To", "Cc", "Reply-To", "Subject", "Message-ID", "In-Reply-To",
    "References", "Date", "Auto-Submitted", "Content-Type",
)


def describe_received(name, raw, envelope, state):
    """What the server got, as lines for the report. Made-up mail only."""
    mail = email.message_from_bytes(raw)
    lines = [
        "    envelope sender: %s" % envelope["sender"],
        "    envelope recipients: %s" % (", ".join(envelope["recipients"]) or "none"),
    ]
    for field in SHOWN_HEADERS:
        values = mail.get_all(field) or []
        shown = " | ".join(shown_header(value) or "(empty)" for value in values)
        lines.append("    %s: %s" % (field, shown if values else "(no such header)"))
    others = [key for key in mail.keys() if key.lower() not in map(str.lower, SHOWN_HEADERS)]
    lines.append("    other headers: %s" % (", ".join(others) or "none"))
    texts = []
    for part in mail.walk():
        if part.is_multipart():
            continue
        if part is not mail:
            lines.append("    part: %s" % shown_header(part.get("Content-Type", "(no type)")))
        if part.get_content_maintype() == "text":
            data = part.get_payload(decode=True) or b""
            try:
                text = data.decode(part.get_content_charset("us-ascii"), "replace")
            except LookupError:
                text = data.decode("utf-8", "replace")
            texts.append((part.get_content_type(), text))
    for kind, text in texts:
        lines.append("    text body (%s):" % kind)
        lines += ["      | " + line for line in text.splitlines()[:60]]
    # Line breaks may move when a text is wrapped for sending.
    everything = " ".join(" ".join(text for _, text in texts).split())

    def yes(value):
        return "yes" if value else "no"

    copy = mail.get("Message-ID", "").strip() in state["sent"]
    lines += [
        "    carries the text of this case: %s" % yes(answer_marker(name) in everything),
        "    quotes the original's text: %s" % yes(original_marker(name) in everything),
        "    the server's Sent folder has a copy with this Message-ID: %s" % yes(copy),
    ]
    more = more_text(name, mail)
    lines.append("    additional text: %s" % ("none" if not more else "%d lines" % len(more)))
    lines += ["      " + shown_more(one) for one in more]
    return lines


# ---------------------------------------------------------------------------
# How a text arrived
# ---------------------------------------------------------------------------


def text_lines(name):
    """The lines that the probe puts into the message of this case."""
    return ("Thank you for the invoice.", "Second line with \u00fc and \u20ac.", answer_marker(name))


class QuoteReader(html.parser.HTMLParser):
    """Splits a page's text into what is inside a <blockquote> and what is not."""

    INLINE = {"a", "b", "em", "font", "i", "span", "strong", "u"}
    SKIPPED = {"head", "script", "style", "title"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.quotes = 0
        self.skipped = 0
        self.text = {True: [], False: []}

    def handle_starttag(self, tag, attrs):
        if tag not in self.INLINE:
            self._write("\n")
        self.quotes += tag == "blockquote"
        self.skipped += tag in self.SKIPPED

    def handle_endtag(self, tag):
        if tag not in self.INLINE:
            self._write("\n")
        self.quotes -= tag == "blockquote" and self.quotes > 0
        self.skipped -= tag in self.SKIPPED and self.skipped > 0

    def handle_data(self, data):
        if not self.skipped:
            self._write(data)

    def _write(self, data):
        self.text[self.quotes > 0].append(data)

    def lines(self, quoted):
        return {_flat(line) for line in "".join(self.text[quoted]).split("\n")}


def _flat(line):
    return " ".join(line.replace("\u00a0", " ").split())


def split_plain(text):
    """The lines behind a quote mark, and the others."""
    quoted, normal = set(), set()
    for line in text.splitlines():
        line = _flat(line)
        if line.startswith(">"):
            quoted.add(_flat(line.lstrip("> ")))
        else:
            normal.add(line)
    return quoted, normal


def split_html(text):
    reader = QuoteReader()
    # A line break in the source is a space on the page.
    reader.feed(re.sub(r"\r?\n", " ", text))
    reader.close()
    return reader.lines(True), reader.lines(False)


# Mail's own line above a quoted original, for example
# "On 22 Dec 2026, at 18:40, Ada Sample <ada@example.com> wrote:".
QUOTED_BY = re.compile(r"On .+ wrote:")


def additional_text(mail, wanted, original=(), by=None):
    """Every line in the text parts of a mail that nobody asked for, as pairs of
    the part's type and the line. Asked for are the lines of the text, each once,
    and in a reply also what Mail quotes from the `original` and its line that says
    who wrote that, with the name `by`."""
    whole = " %s " % _flat(" ".join(original))
    whole_lines = {_flat(line) for line in original}
    left, introduced, found = {}, set(), []

    def expected(kind, line):
        if left[kind][line] > 0:
            left[kind][line] -= 1
            return True
        return False

    def quotes(kind, line):
        if not original:
            return False
        if by and by in line and QUOTED_BY.fullmatch(line) and kind not in introduced:
            introduced.add(kind)
            return True
        return False

    for part in mail.walk():
        if part.get_content_maintype() != "text":
            continue
        kind = part.get_content_type()
        # Two parts of one type are shown one after the other, so what one has
        # is no longer missing in the other.
        if kind not in left:
            left[kind] = collections.Counter(_flat(line) for line in wanted if line.strip())
        data = part.get_payload(decode=True) or b""
        try:
            text = data.decode(part.get_content_charset("us-ascii"), "replace")
        except LookupError:
            text = data.decode("utf-8", "replace")
        behind, normal = split_exactly(part, text)
        if kind != "text/html":
            normal = [line for line in normal if not line.startswith(">")]
            # A line of the text itself may begin with the mark.
            marked = _flat(">") + " "
            behind = [line for line in behind if not expected(kind, _flat(marked + line))]
        for line in map(_flat, normal):
            if line and not expected(kind, line) and not quotes(kind, line):
                found.append((kind, line))
        for line in map(_flat, behind):
            # Mail may break a long line of the original in two.
            old = bool(original) and (line in whole_lines or " %s " % line in whole)
            if line and not old and not expected(kind, line) and not quotes(kind, line):
                found.append((kind, line))
    return found


def shown_more(one):
    """One additional line, for a report."""
    kind, line = one
    part = {"text/plain": "plain", "text/html": "HTML"}.get(kind, kind)
    return "%s: \u201c%s\u201d" % (part, line if len(line) <= 100 else line[:100] + "\u2026")


def more_text(name, mail):
    """Additional text in the mail of one case of `reply` or `text`."""
    answers = name in REPLY_MAILS or name in TEXT_MAILS
    original = original_lines(name) if answers else ()
    return additional_text(mail, text_lines(name), original, "Ada Sample")


def text_state(name, mail):
    """For each text part of a mail: how many lines of the case's text it has as
    normal text, how many as a quote, and how many are missing."""
    found = []
    for part in mail.walk():
        kind = part.get_content_type()
        if kind not in ("text/plain", "text/html"):
            continue
        data = part.get_payload(decode=True) or b""
        try:
            text = data.decode(part.get_content_charset("us-ascii"), "replace")
        except LookupError:
            text = data.decode("utf-8", "replace")
        quoted, normal = split_plain(text) if kind == "text/plain" else split_html(text)
        lines = text_lines(name)
        state = {
            "kind": kind,
            "normal": sum(line in normal for line in lines),
            "quoted": sum(line in quoted and line not in normal for line in lines),
        }
        state["missing"] = len(lines) - state["normal"] - state["quoted"]
        found.append(state)
    return found


def text_verdict(states):
    """Whether the text arrived, and whether the recipient sees it as a quote."""
    if not states or all(state["normal"] + state["quoted"] == 0 for state in states):
        return "no", "-"
    arrived = "yes" if all(state["missing"] == 0 for state in states) else "partly"
    quoting = [state["kind"] for state in states if state["quoted"]]
    if not quoting:
        return arrived, "no"
    if len(quoting) == len(states):
        return arrived, "yes"
    return arrived, "HTML only" if quoting == ["text/html"] else "plain only"


# ---------------------------------------------------------------------------
# What the commands sent and saved
# ---------------------------------------------------------------------------

# Each text goes out in one email and into one draft. `mail_inbox_probe product`
# reads them from the folder of the run.
PRODUCT_TEXTS = {
    "umlauts": "Gr\u00fc\u00dfe aus K\u00f6ln,\n\u00c4pfel, \u00d6l und s\u00fc\u00dfe N\u00fcsse.",
    "euro": "The total is 1.234,56 \u20ac.\nPlease pay \u20ac 20 today.",
    "emoji": "The test is done \U0001f9ea\U0001f680.\nSee you \U0001f44b",
    "tab": "Name\tAmount\nInvoice 7\t42",
    "spaces": "Two  spaces  here.\nAnd one here.",
    "markup": 'Use <b>bold</b> & "quotes".\nIs 1 < 2 > 0?',
    "quote-mark": "You wrote:\n> Please check the amount.\nIt is right.",
    "link": "Here is the page:\nhttps://example.com/invoice?id=7&lang=de\nIt opens in a browser.",
    "long": "\n".join("Line %d of 200, with some words." % n for n in range(1, 201)),
    "line-break": "This text ends\nwith a line break.\n",
}
PRODUCT_CASES = ["new-" + name for name in PRODUCT_TEXTS]
PRODUCT_DRAFTS = [name + "-draft" for name in PRODUCT_CASES]


def product_text(case):
    return PRODUCT_TEXTS[re.sub(r"\Anew-|-draft\Z", "", case)]


def product_subject(case):
    """The subject that the probe gives the message of this case."""
    return "Invoice for " + case


class ExactReader(QuoteReader):
    """Keeps the spaces that a browser would show."""

    EMPTY = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "wbr"}

    def __init__(self):
        super().__init__()
        self.open = []

    def handle_starttag(self, tag, attrs):
        super().handle_starttag(tag, attrs)
        if tag not in self.EMPTY:
            style = (dict(attrs).get("style") or "").replace(" ", "").lower()
            inherits = bool(self.open) and self.open[-1][1]
            self.open.append((tag, inherits or tag == "pre" or "white-space:pre" in style))

    def handle_endtag(self, tag):
        super().handle_endtag(tag)
        if any(tag == name for name, _ in self.open):
            while self.open.pop()[0] != tag:
                pass

    def handle_data(self, data):
        if not (self.open and self.open[-1][1]):
            data = re.sub(r"[ \t\r\n]+", " ", data)
        super().handle_data(data)

    def shown(self, quoted):
        return [shown_line(line) for line in "".join(self.text[quoted]).split("\n")]


def shown_line(line):
    return line.replace("\u00a0", " ").strip(" ")


def _unwrapped(text, delsp):
    """The lines of a text with `format=flowed`, as RFC 3676 reads them. A line
    never goes on in one with another number of quote marks."""
    lines, before, depth = [], None, 0
    for line in text.splitlines():
        marks = len(line) - len(line.lstrip(">"))
        rest = line[marks:]
        rest = rest[1:] if rest.startswith(" ") else rest
        soft = rest.endswith(" ") and rest != "-- "
        rest = rest[:-1] if soft and delsp else rest
        if before is not None and marks != depth:
            lines.append(before)
            before = None
        if before is None:
            before = ">" * marks + " " * bool(marks) + rest
        else:
            before += rest
        depth = marks
        if not soft:
            lines.append(before)
            before = None
    return lines + ([before] if before is not None else [])


def split_exactly(part, text):
    """The lines a reader sees behind a quote mark or bar, and all others."""
    if part.get_content_type() == "text/html":
        reader = ExactReader()
        reader.feed(text)
        reader.close()
        return reader.shown(True), reader.shown(False)
    if str(part.get_param("format", "")).lower() == "flowed":
        lines = _unwrapped(text, str(part.get_param("delsp", "")).lower() == "yes")
    else:
        lines = text.splitlines()
    # A line of the text itself may begin with the mark, so a line counts as
    # quoted only without the first one.
    quoted = [shown_line(line[1:]) for line in lines if line.startswith(">")]
    return quoted, [shown_line(line) for line in lines]


def product_parts(case, mail):
    """For each text part: how many lines of the text are there as normal text,
    how many as a quote, how many of the normal ones have other spaces, and how
    many are missing."""
    wanted = [shown_line(line) for line in product_text(case).split("\n") if line.strip()]
    found = {}
    for part in mail.walk():
        kind = part.get_content_type()
        if kind not in ("text/plain", "text/html"):
            continue
        data = part.get_payload(decode=True) or b""
        try:
            text = data.decode(part.get_content_charset("us-ascii"), "replace")
        except LookupError:
            text = data.decode("utf-8", "replace")
        quoted, normal = split_exactly(part, text)
        flat = {_flat(line) for line in normal}
        flat_quoted = {_flat(line) for line in quoted}
        state = {"normal": 0, "quoted": 0, "spaces": 0, "missing": 0}
        for line in wanted:
            if _flat(line) in flat:
                state["normal"] += 1
                state["spaces"] += line not in normal
            else:
                state["quoted" if _flat(line) in flat_quoted else "missing"] += 1
        # Mail wraps a text in this class when it treats it as shared content.
        state["wrapped"] = "URLShareWrapperClass" in text
        found.setdefault(kind, state)
    return len(wanted), found


def product_problems(case, mail):
    """What is wrong with the mail of this case, and the cells of its row. Mail
    leaves the plain part of a draft empty, so only its HTML part counts."""
    lines, found = product_parts(case, mail)
    problems, cells = [], []
    for kind, name in (("text/plain", "plain"), ("text/html", "HTML")):
        if kind == "text/plain" and case.endswith("-draft"):
            cells.append("-")
            continue
        state = found.get(kind)
        if state is None:
            problems.append("no %s part" % name)
            cells.append("none")
            continue
        cells.append("%d of %d" % (state["normal"], lines))
        for key, text in (
            ("quoted", "%d lines as a quote"),
            ("missing", "%d lines missing"),
            ("spaces", "other spaces in %d lines"),
        ):
            if state[key]:
                problems.append("%s: %s" % (name, text % state[key]))
        if state["wrapped"]:
            problems.append("%s: wrapped as shared content" % name)
    more = additional_text(mail, product_text(case).split("\n"))
    problems += ["additional text, " + shown_more(one) for one in more]
    return problems, cells


def copies(folder, asked=None):
    """In which of Cc and Bcc Mail puts the sender of every message: where its
    settings say so, as the probe read them, and where the script started Mail so."""
    found = _read_json(os.path.join(folder, "copies-set.json"), {})
    return [field for field in ("cc", "bcc") if found.get(field) or asked in (field, "both")]


def field_addresses(mail, field):
    """Every address in a field, in small letters."""
    values = [str(value) for value in mail.get_all(field) or []]
    return [address.lower() for _, address in email.utils.getaddresses(values)]


def copy_problems(wanted, mail, recipients):
    """What is wrong with Cc and Bcc of a mail that Mail was to copy as `wanted`, a
    result of `copies`, says. `recipients` is whom the server was asked to give it to,
    or None for a draft. When `wanted` names both fields, Mail uses only Cc."""
    problems = []
    for field in ("Cc", "Bcc"):
        there = field_addresses(mail, field)
        right = [[ADDRESS] if field.lower() in wanted else []]
        if field == "Bcc" and (recipients is not None or "cc" in wanted):
            # A sent mail needn't name them. That it goes to them is what counts.
            right.append([])
        if there not in right:
            names = [", ".join(one) or "empty" for one in (there, right[0])]
            problems.append("%s is %s, not %s" % (field, *names))
    if wanted and recipients is not None and ADDRESS not in map(str.lower, recipients):
        problems.append("no copy went to the sender")
    return problems


def product_mails(folder, name):
    """The mails in one of the server's folders, by subject, oldest first, each with
    its recipients. They are None for a draft."""
    path, found = os.path.join(folder, name), {}
    entries = [e for e in os.listdir(path) if e.endswith(".eml")] if os.path.isdir(path) else []
    for entry in sorted(entries, key=lambda e: (os.stat(os.path.join(path, e)).st_mtime_ns, e)):
        with open(os.path.join(path, entry), "rb") as file:
            mail = email.message_from_bytes(file.read())
        recipients = None
        if name == "sent":
            envelope = _read_json(envelope_path(path, entry[: -len(".eml")]), {})
            recipients = envelope.get("recipients", [])
        found.setdefault(str(mail["Subject"]).strip(), []).append((mail, recipients))
    return found


# ---------------------------------------------------------------------------
# MIME structure
# ---------------------------------------------------------------------------


class Part:
    """One MIME part with the exact bytes IMAP has to report."""

    def __init__(self, raw):
        end = raw.find(b"\r\n\r\n")
        if raw.startswith(b"\r\n"):
            self.header, self.body = b"\r\n", raw[2:]
        elif end < 0:
            self.header, self.body = raw, b""
        else:
            self.header, self.body = raw[: end + 4], raw[end + 4 :]
        self.raw = raw
        self.fields = email.message_from_bytes(self.header)
        kind = self.fields.get_content_type()
        self.parts = []
        edge = self.fields.get_boundary()
        if kind.startswith("multipart/") and edge:
            self.parts = [Part(piece) for piece in self._split(edge.encode())]
        if kind.startswith("message/") or (kind.startswith("multipart/") and not self.parts):
            # A forwarded mail would need its own envelope here. Reporting it
            # as a plain file is valid and enough for Mail to store it.
            kind = "application/octet-stream"
        self.type, self.subtype = kind.upper().split("/", 1)

    def _split(self, edge):
        line = re.compile(rb"(?:\A|\r\n)--" + re.escape(edge) + rb"(--)?[ \t]*(?=\r\n|\Z)")
        start = None
        for match in line.finditer(self.body):
            if start is not None:
                yield self.body[start : match.start()]
            start = match.end() + 2
            if match.group(1):
                return
        if start is not None:
            yield self.body[start:]

    def structure(self, extended):
        if self.parts:
            inner = "".join(part.structure(extended) for part in self.parts)
            tail = " %s NIL NIL" % self._params() if extended else ""
            return "(%s %s%s)" % (inner, quoted(self.subtype), tail)
        encoding = (self.fields.get("Content-Transfer-Encoding") or "7BIT").strip().upper()
        out = "%s %s %s NIL NIL %s %d" % (
            quoted(self.type),
            quoted(self.subtype),
            self._params(),
            quoted(encoding),
            len(self.body),
        )
        if self.type == "TEXT":
            out += " %d" % self.body.count(b"\r\n")
        if extended:
            disposition = self.fields.get_content_disposition()
            shown = "NIL"
            if disposition:
                name = self.fields.get_filename()
                extra = '("FILENAME" %s)' % quoted(name) if name else "NIL"
                shown = "(%s %s)" % (quoted(disposition.upper()), extra)
            out += " NIL %s NIL" % shown
        return "(%s)" % out

    def _params(self):
        found = self.fields.get_params() or []
        pairs = ["%s %s" % (quoted(k.upper()), quoted(v)) for k, v in found[1:]]
        return "(%s)" % " ".join(pairs) if pairs else "NIL"

    def section(self, name):
        """The bytes of BODY[name], or None when the mail has no such part."""
        fields = re.match(r"(?i)((?:\d+\.)*)HEADER\.FIELDS(\.NOT)?\s*\((.*)\)\Z", name)
        path = fields.group(1) if fields else name
        part, numbers = self, []
        while True:
            step = re.match(r"(\d+)(?:\.|\Z)", path)
            if not step:
                break
            numbers.append(int(step.group(1)))
            path = path[step.end() :]
        for index in numbers:
            if part.parts:
                if not 1 <= index <= len(part.parts):
                    return None
                part = part.parts[index - 1]
            elif index != 1:
                return None
        if fields:
            wanted = {field.strip('"').lower() for field in fields.group(3).split()}
            return part._some_fields(wanted, bool(fields.group(2)))
        path = path.upper()
        if path in ("HEADER", "MIME"):
            return part.header
        if path == "TEXT":
            return part.body
        if path == "":
            return part.body if numbers else part.raw
        return None

    def _some_fields(self, wanted, invert):
        kept = []
        for line in re.findall(rb"[^\r\n]+:[^\r\n]*\r\n(?:[ \t][^\r\n]*\r\n)*", self.header):
            name = line.split(b":", 1)[0].strip().lower().decode("ascii", "replace")
            if (name in wanted) != invert:
                kept.append(line)
        return b"".join(kept) + b"\r\n"

    def envelope(self):
        def one(name):
            value = self.fields.get(name)
            return quoted(re.sub(r"\r?\n[ \t]*", " ", str(value))) if value else "NIL"

        def people(name, fallback=None):
            values = [re.sub(r"\r?\n[ \t]*", " ", str(v)) for v in self.fields.get_all(name, [])]
            found = [(n, a) for n, a in email.utils.getaddresses(values) if a]
            if not found:
                return people(fallback) if fallback else "NIL"
            out = ""
            for shown, address in found:
                local, _, domain = address.partition("@")
                out += "(%s NIL %s %s)" % (
                    quoted(shown) if shown else "NIL",
                    quoted(local),
                    quoted(domain),
                )
            return "(%s)" % out

        return "(%s)" % " ".join(
            (
                one("Date"),
                one("Subject"),
                people("From"),
                people("Sender", "From"),
                people("Reply-To", "From"),
                people("To"),
                people("Cc"),
                people("Bcc"),
                one("In-Reply-To"),
                one("Message-ID"),
            )
        )


def quoted(text):
    text = str(text).replace("\r", "").replace("\n", "")
    return '"%s"' % text.replace("\\", "\\\\").replace('"', '\\"')


# ---------------------------------------------------------------------------
# The store
# ---------------------------------------------------------------------------


class Stored:
    __slots__ = ("plan", "raw", "date", "flags", "version", "fetched", "_size")

    def __init__(self, plan=None, raw=None, date=None, flags=()):
        self.plan = plan
        self.raw = raw
        self.date = plan.date if plan else date
        self.flags = set(plan.flags if plan else flags)
        self.version = 0
        self.fetched = False
        self._size = None

    def bytes(self):
        return render(self.plan) if self.plan else self.raw

    def size(self):
        if self._size is None:
            self._size = len(self.bytes())
        return self._size

    def copy(self):
        twin = Stored(self.plan, self.raw, self.date)
        twin.flags = set(self.flags)
        twin._size = self._size
        return twin


class Box:
    def __init__(self, name, use, validity):
        self.name = name
        self.use = use
        self.validity = validity
        self.next_uid = 1
        self.mails = {}

    def put(self, mail, version):
        uid = self.next_uid
        self.next_uid += 1
        mail.version = version
        self.mails[uid] = mail
        return uid


FOLDERS = (
    ("INBOX", None),
    ("Archive", "\\Archive"),
    ("Drafts", "\\Drafts"),
    ("Junk", "\\Junk"),
    ("Sent", "\\Sent"),
    ("Trash", "\\Trash"),
)


def unused_number(now):
    """The first mail's number for a server that starts now. The new validity alone
    isn't enough: Mail on macOS 15 and 26 kept the mails it had cached under the
    same numbers. Every ten seconds have a thousand numbers of their own, and it
    takes months until they come again."""
    return int(now) // 10 * 1000 % 2_000_000_000 + 1


class Store:
    """All folders. Every method expects the caller to hold `lock`."""

    def __init__(self, seed, now=None, first_number=1):
        self.lock = threading.RLock()
        self.seed = seed
        # Later than any value an earlier run used, which tells Mail that a new
        # inbox isn't the one it has cached.
        self.validity = int(time.time())
        self.first_number = first_number
        self.version = 1
        self.boxes = {}
        # Raised when the folders were replaced: every connection must end,
        # because IMAP can't tell a connected client that numbers changed.
        self.generation = 0
        self.last_number = 0
        self.moved = None
        self.load(0, now)

    def changed(self):
        self.version += 1
        return self.version

    def _next_validity(self):
        self.validity += 1
        return self.validity

    def load(self, count, now=None, plan_one=plan_mail):
        now = int(now or time.time())
        version = self.changed()
        self.generation += 1
        self.moved = None
        first = self.boxes["INBOX"].next_uid if self.boxes else self.first_number
        self.boxes = {name: Box(name, use, self._next_validity()) for name, use in FOLDERS}
        inbox = self.boxes["INBOX"]
        inbox.next_uid = first
        for number in range(1, count + 1):
            inbox.put(Stored(plan_one(self.seed, number, count, now)), version)
        # Unwanted mail that is already in its own folder and must never show
        # up in an answer about the inbox.
        for extra in range(count // 50):
            plan = plan_one(self.seed, count + 1000000 + extra, count + 1000000, now)
            plan.date = now - extra * 3600
            plan.flags.add("$Junk")
            self.boxes["Junk"].put(Stored(plan), version)
        self.last_number = count
        self.mark()

    def load_replies(self, mails=REPLY_MAILS):
        """Replace the inbox with the mails to reply to, the first one oldest."""
        now = int(time.time())
        ages = zip(range(len(mails), 0, -1), mails)
        dated = [(name, now - age * 600) for age, name in ages]
        self.load_whole((reply_mail(name, self.seed, date), date, ()) for name, date in dated)

    def load_whole(self, mails):
        """Replace the inbox with these mails: the bytes, date and flags of each."""
        self.load(0)
        for raw, date, flags in mails:
            self.boxes["INBOX"].put(Stored(raw=raw, date=date, flags=flags), self.version)

    def mark(self):
        """From here on, `after_reply` counts what Mail puts into its folders."""
        self.marks = {name: self.boxes[name].next_uid for name in ("Sent", "Drafts")}

    def after_reply(self, name):
        def message_id(mail):
            return Part(mail.bytes()).fields.get("Message-ID", "").strip()

        def new(folder):
            mails = self.boxes[folder].mails.items()
            return [message_id(mail) for uid, mail in mails if uid >= self.marks[folder]]

        wanted = reply_message_id(name, self.seed)
        original = [m for m in self.boxes["INBOX"].mails.values() if message_id(m) == wanted]
        return {
            "original": sorted(original[0].flags) if original else None,
            "sent": new("Sent"),
            "drafts": new("Drafts"),
            "drafts_made": self.boxes["Drafts"].next_uid - self.marks["Drafts"],
        }

    def drafts_now(self):
        """The subjects of the drafts that Mail has put here and not removed."""
        drafts = [m for m in self.boxes["Drafts"].mails.values() if "\\Deleted" not in m.flags]
        return [str(Part(m.bytes()).fields.get("Subject", "")).strip() for m in drafts]

    def add(self, kind="small"):
        self.last_number += 1
        plan = plan_mail(self.seed, self.last_number, self.last_number, time.time() + 60)
        plan.kind = kind
        plan.to, plan.cc = [ADDRESS], []
        plan.date = int(time.time())
        plan.flags = set()
        self.boxes["INBOX"].put(Stored(plan), self.changed())
        return plan.message_id

    def add_three(self):
        """Two mails to our address, once in Cc, and one to somebody else."""
        for to, cc in (([OURS[2]], []), ([OTHERS[0]], []), ([OTHERS[1]], [OURS[1]])):
            self.last_number += 1
            now = int(time.time())
            plan = SourcePlan(self.seed, self.last_number, "plain", to, cc, now, set())
            self.boxes["INBOX"].put(Stored(plan), self.changed())

    def source_truth(self, with_text=()):
        """What a reader should say about each mail of load_source() in the inbox."""
        inbox = self.boxes["INBOX"]
        plans = [(uid, mail) for uid, mail in inbox.mails.items() if mail.plan]
        return {
            "validity": inbox.validity,
            "kinds": SOURCE_KINDS,
            "mails": [source_facts(uid, m, m.plan.number in with_text) for uid, m in plans],
        }

    def contents(self):
        """What is in each folder, without the texts."""

        def shown(mail):
            fields = Part(mail.bytes()).fields
            names = ("Message-ID", "In-Reply-To", "To", "Subject")
            heads = {name: str(fields[name]) for name in names if name in fields}
            return {"flags": sorted(mail.flags), **heads}

        return {
            name: [shown(mail) for mail in box.mails.values()] for name, box in self.boxes.items()
        }

    def move_out(self, number=None, message_id=None):
        inbox = self.boxes["INBOX"]
        if message_id is not None:
            found = [
                uid
                for uid, mail in inbox.mails.items()
                if Part(mail.bytes()).fields.get("Message-ID", "").strip() == message_id
            ]
        else:
            generated = {uid: mail.plan.number for uid, mail in inbox.mails.items() if mail.plan}
            found = [uid for uid in generated if number in (None, generated[uid])]
        self.moved = self.boxes["Archive"].put(inbox.mails.pop(max(found)), self.changed())

    def move_back(self):
        mail = self.boxes["Archive"].mails.pop(self.moved)
        self.moved = None
        self.boxes["INBOX"].put(mail, self.changed())
        return mail.plan.message_id

    def renumber(self):
        """What a mail provider does when it rebuilds a mailbox."""
        version = self.changed()
        self.generation += 1
        old = self.boxes["INBOX"]
        # Start well above the old numbers so that no mail keeps its own.
        fresh = Box("INBOX", None, self._next_validity())
        fresh.next_uid = old.next_uid + 500
        for mail in old.mails.values():
            mail.fetched = False
            fresh.put(mail, version)
        self.boxes["INBOX"] = fresh

    def status(self):
        inbox = self.boxes["INBOX"]
        return {
            "inbox": len(inbox.mails),
            "fetched": sum(mail.fetched for mail in inbox.mails.values()),
            "validity": inbox.validity,
            "folders": {name: len(box.mails) for name, box in self.boxes.items()},
        }


# ---------------------------------------------------------------------------
# IMAP
# ---------------------------------------------------------------------------


class Text(str):
    """A quoted string or literal. It is never a keyword."""


class Refused(Exception):
    def __init__(self, text, word="BAD"):
        super().__init__(text)
        self.word = word


class Closed(Exception):
    pass


def tokens(data):
    """Parse one command, given as its text with each literal as a Text item."""
    stack = [[]]
    for piece in data:
        if isinstance(piece, Text):
            stack[-1].append(piece)
            continue
        i = 0
        while i < len(piece):
            char = piece[i]
            if char == " ":
                i += 1
            elif char == "(":
                stack.append([])
                i += 1
            elif char == ")":
                if len(stack) == 1:
                    raise Refused("unbalanced parenthesis")
                done = stack.pop()
                stack[-1].append(done)
                i += 1
            elif char == '"':
                out = []
                i += 1
                while i < len(piece) and piece[i] != '"':
                    if piece[i] == "\\":
                        i += 1
                    out.append(piece[i : i + 1])
                    i += 1
                stack[-1].append(Text("".join(out)))
                i += 1
            else:
                start = i
                depth = 0
                while i < len(piece) and (depth or piece[i] not in " ()"):
                    depth += {"[": 1, "]": -1}.get(piece[i], 0)
                    i += 1
                stack[-1].append(piece[start:i])
    if len(stack) != 1:
        raise Refused("unbalanced parenthesis")
    return stack[0]


class Lines:
    """Buffered reading that can also report whether input is waiting.

    `flush` sends what is still unsent before a read can block, or both sides
    would wait for each other.
    """

    def __init__(self, sock, flush=lambda: None):
        self.sock = sock
        self.buffer = b""
        self.flush = flush

    def _more(self):
        self.flush()
        data = self.sock.recv(65536)
        if not data:
            raise Closed()
        self.buffer += data

    def line(self):
        while b"\n" not in self.buffer:
            if len(self.buffer) > 1 << 20:
                raise Closed()
            self._more()
        line, self.buffer = self.buffer.split(b"\n", 1)
        return line.rstrip(b"\r")

    def exactly(self, count):
        while len(self.buffer) < count:
            self._more()
        data, self.buffer = self.buffer[:count], self.buffer[count:]
        return data

    def waiting(self, seconds):
        self.flush()
        return bool(self.buffer) or bool(select.select([self.sock], [], [], seconds)[0])


def cram_md5_ok(challenge, answer):
    user, _, digest = answer.decode("utf-8", "replace").rpartition(" ")
    wanted = hmac.new(PASSWORD.encode(), challenge, hashlib.md5).hexdigest()
    return user in (USER, ADDRESS) and hmac.compare_digest(digest, wanted)


def plain_ok(answer):
    fields = answer.decode("utf-8", "replace").split("\0")
    return len(fields) == 3 and fields[1] in (USER, ADDRESS) and fields[2] == PASSWORD


def new_challenge():
    return ("<%s@example.com>" % uuid.uuid4().hex).encode()


CAPABILITIES = (
    "IMAP4rev1 AUTH=CRAM-MD5 AUTH=PLAIN SASL-IR LITERAL+ ID IDLE NAMESPACE "
    "CHILDREN SPECIAL-USE UIDPLUS MOVE UNSELECT"
)
KEEPS_FLAGS = "\\Answered \\Flagged \\Deleted \\Seen \\Draft $Junk $NotJunk $Forwarded"


class ImapSession(socketserver.BaseRequestHandler):
    def setup(self):
        self.store = self.server.store
        self.input = Lines(self.request, self.flush)
        self.unsent = bytearray()
        self.logged_in = False
        self.box = None
        self.read_only = False
        self.view = []
        self.seen_version = 0
        self.generation = self.store.generation

    def handle(self):
        try:
            self.say("* OK [CAPABILITY %s] made-up mail ready" % CAPABILITIES)
            while True:
                # Wake regularly, so that a connection doesn't outlive a
                # replaced inbox when its client is quiet.
                while not self.input.waiting(0.5):
                    self.check_generation()
                if not self.one_command():
                    self.flush()
                    return
        except (Closed, OSError):
            return

    def say(self, *pieces):
        for piece in pieces:
            self.unsent += piece if isinstance(piece, bytes) else piece.encode("utf-8", "replace")
        self.unsent += b"\r\n"
        # One system call per line would make the listing of 30,000 mails slow
        # for a reason that has nothing to do with Mail.
        if len(self.unsent) > 1 << 16:
            self.flush()

    def flush(self):
        data, self.unsent = self.unsent, bytearray()
        if data:
            self.request.sendall(data)

    def check_generation(self):
        if self.generation != self.store.generation:
            self.say("* BYE the mailbox was replaced")
            self.flush()
            raise Closed()

    def one_command(self):
        pieces = []
        while True:
            line = self.input.line().decode("utf-8", "replace")
            literal = re.search(r"\{(\d+)(\+?)\}\Z", line)
            if not literal:
                pieces.append(line)
                break
            size = int(literal.group(1))
            if size > 64 << 20:
                raise Closed()
            pieces.append(line[: literal.start()])
            if not literal.group(2):
                self.say("+ go on")
            pieces.append(Text(self.input.exactly(size).decode("latin-1")))
        self.check_generation()
        words = pieces[0].split(None, 2)
        tag = words[0] if words else "*"
        name = words[1].upper() if len(words) > 1 else ""
        try:
            args = tokens(pieces)[2:]
            by_uid = name == "UID"
            if by_uid:
                if not args or args[0].upper() not in (
                    "FETCH", "STORE", "SEARCH", "COPY", "MOVE", "EXPUNGE",
                ):
                    raise Refused("unknown UID command")
                name, args = args[0].upper(), args[1:]
            method = getattr(self, "do_" + name.lower(), None)
            if method is None or not name.isalpha():
                raise Refused("unknown command")
            if not self.logged_in and name not in (
                "CAPABILITY", "NOOP", "LOGOUT", "ID", "LOGIN", "AUTHENTICATE",
            ):
                raise Refused("log in first", "NO")
            needs_box = (
                "FETCH", "STORE", "SEARCH", "COPY", "MOVE", "EXPUNGE",
                "CLOSE", "UNSELECT", "CHECK",
            )
            if name in needs_box and self.box is None:
                raise Refused("select a folder first")
            if name in ("FETCH", "STORE", "SEARCH", "COPY", "MOVE", "EXPUNGE"):
                done = method(args, by_uid)
            else:
                done = method(args)
        except Refused as refusal:
            self.server.note("%s %s: %s" % (refusal.word, name or "?", refusal))
            self.say("%s %s %s" % (tag, refusal.word, refusal))
            return True
        except (IndexError, ValueError, TypeError, AttributeError, KeyError) as error:
            # Badly formed arguments must not end the server.
            self.server.note("BAD %s: %s" % (name or "?", type(error).__name__))
            self.say("%s BAD arguments not understood" % tag)
            return True
        if self.box is not None and name not in ("FETCH", "STORE", "SEARCH", "SELECT", "EXAMINE"):
            # Numbers may not shift while a client still counts on them, so
            # other people's changes are told only after the other commands.
            self.report_changes()
        self.say("%s OK %s" % (tag, done or "done"))
        return name != "LOGOUT"

    # -- logging in

    def do_capability(self, args):
        self.say("* CAPABILITY " + CAPABILITIES)

    def do_id(self, args):
        self.say('* ID ("name" "made-up mail")')

    def do_noop(self, args):
        pass

    def do_check(self, args):
        pass

    def do_logout(self, args):
        self.say("* BYE")

    def do_login(self, args):
        if args[0] not in (USER, ADDRESS) or args[1] != PASSWORD:
            raise Refused("wrong name or password", "NO")
        self.logged_in = True

    def do_authenticate(self, args):
        method = args[0].upper()
        if method == "CRAM-MD5":
            challenge = new_challenge()
            self.say("+ ", base64.b64encode(challenge))
            passed = cram_md5_ok(challenge, self._decoded(self.input.line()))
        elif method == "PLAIN":
            if len(args) > 1:
                answer = args[1].encode()
            else:
                self.say("+ ")
                answer = self.input.line()
            passed = plain_ok(self._decoded(answer))
        else:
            raise Refused("unknown way to log in", "NO")
        if not passed:
            raise Refused("wrong name or password", "NO")
        self.logged_in = True

    @staticmethod
    def _decoded(data):
        try:
            return base64.b64decode(data)
        except binascii.Error:
            raise Refused("answer is not base64") from None

    # -- folders

    def do_namespace(self, args):
        self.say('* NAMESPACE (("" "/")) NIL NIL')

    def do_list(self, args):
        # The first and last items may be the option lists of RFC 5258.
        args = [arg for arg in args if not isinstance(arg, list) and arg.upper() != "RETURN"]
        self._list("LIST", args[0], args[1])

    def do_lsub(self, args):
        self._list("LSUB", args[0], args[1])

    def _list(self, word, root, pattern):
        if pattern == "":
            self.say('* %s (\\Noselect) "/" ""' % word)
            return
        wanted = "".join(
            ".*" if c == "*" else "[^/]*" if c == "%" else re.escape(c) for c in root + pattern
        )
        with self.store.lock:
            boxes = list(self.store.boxes.values())
        for box in boxes:
            if re.fullmatch(wanted, box.name, re.I if box.name == "INBOX" else 0):
                marks = "\\HasNoChildren" + (" " + box.use if box.use else "")
                self.say('* %s (%s) "/" %s' % (word, marks, quoted(box.name)))

    def _find(self, name):
        name = "INBOX" if name.upper() == "INBOX" else name
        box = self.store.boxes.get(name)
        if box is None:
            raise Refused("[TRYCREATE] no such folder", "NO")
        return box

    def do_create(self, args):
        name = args[0].rstrip("/")
        with self.store.lock:
            if name in self.store.boxes:
                raise Refused("folder exists", "NO")
            self.store.boxes[name] = Box(name, None, self.store._next_validity())

    def do_delete(self, args):
        with self.store.lock:
            box = self._find(args[0])
            if box.name in dict(FOLDERS):
                raise Refused("this folder stays", "NO")
            del self.store.boxes[box.name]

    def do_rename(self, args):
        with self.store.lock:
            box = self._find(args[0])
            if box.name in dict(FOLDERS) or args[1] in self.store.boxes:
                raise Refused("this folder keeps its name", "NO")
            del self.store.boxes[box.name]
            box.name = str(args[1])
            self.store.boxes[box.name] = box

    def do_subscribe(self, args):
        pass

    def do_unsubscribe(self, args):
        pass

    def do_status(self, args):
        with self.store.lock:
            box = self._find(args[0])
            values = {
                "MESSAGES": len(box.mails),
                "RECENT": 0,
                "UIDNEXT": box.next_uid,
                "UIDVALIDITY": box.validity,
                "UNSEEN": sum("\\Seen" not in m.flags for m in box.mails.values()),
            }
        shown = " ".join("%s %d" % (i.upper(), values[i.upper()]) for i in args[1])
        self.say("* STATUS %s (%s)" % (quoted(box.name), shown))

    def do_select(self, args, read_only=False):
        self.box = None
        with self.store.lock:
            box = self._find(args[0])
            self.box, self.read_only = box, read_only
            self.view = list(box.mails)
            self.seen_version = self.store.version
            unseen = next(
                (i for i, m in enumerate(box.mails.values(), 1) if "\\Seen" not in m.flags), None
            )
            validity, next_uid = box.validity, box.next_uid
        self.say("* %d EXISTS" % len(self.view))
        self.say("* 0 RECENT")
        self.say("* FLAGS (%s)" % KEEPS_FLAGS)
        self.say("* OK [PERMANENTFLAGS (%s \\*)] kept" % KEEPS_FLAGS)
        if unseen:
            self.say("* OK [UNSEEN %d] first unread" % unseen)
        self.say("* OK [UIDVALIDITY %d] numbers valid" % validity)
        self.say("* OK [UIDNEXT %d] next number" % next_uid)
        return "[READ-ONLY] opened" if read_only else "[READ-WRITE] opened"

    def do_examine(self, args):
        return self.do_select(args, True)

    def do_unselect(self, args):
        self.box = None

    def do_close(self, args):
        if not self.read_only:
            with self.store.lock:
                self._remove(self._deleted(None))
        self.box = None

    def report_changes(self):
        with self.store.lock:
            if self.store.version == self.seen_version:
                return
            mails = self.box.mails
            known = self.view
            gone = [i for i, uid in enumerate(known, 1) if uid not in mails]
            kept = [uid for uid in known if uid in mails]
            last = known[-1] if known else 0
            new = [uid for uid in mails if uid > last]
            flags = [
                (i, uid, sorted(mails[uid].flags))
                for i, uid in enumerate(kept, 1)
                if mails[uid].version > self.seen_version
            ]
            self.view = kept + new
            self.seen_version = self.store.version
        for index in reversed(gone):
            self.say("* %d EXPUNGE" % index)
        if new:
            self.say("* %d EXISTS" % len(self.view))
        for index, uid, shown in flags:
            self.say("* %d FETCH (UID %d FLAGS (%s))" % (index, uid, " ".join(shown)))

    def do_idle(self, args):
        self.say("+ waiting")
        while not self.input.waiting(0.5):
            self.check_generation()
            if self.box is not None:
                self.report_changes()
        if self.input.line().upper() != b"DONE":
            raise Refused("expected DONE")

    # -- mails

    def _chosen(self, text, by_uid):
        """The (sequence number, uid) pairs a message set names, in order."""
        if not self.view:
            return []
        top = self.view[-1] if by_uid else len(self.view)
        found = set()
        for piece in text.split(","):
            low, _, high = piece.partition(":")
            low = top if low == "*" else int(low)
            high = low if not high else top if high == "*" else int(high)
            low, high = min(low, high), max(low, high)
            if by_uid:
                found.update(
                    range(bisect.bisect_left(self.view, low), bisect.bisect_right(self.view, high))
                )
            else:
                found.update(range(max(low, 1) - 1, min(high, len(self.view))))
        return [(index + 1, self.view[index]) for index in sorted(found)]

    def do_fetch(self, args, by_uid):
        wanted = args[1]
        if not isinstance(wanted, list):
            wanted = {
                "ALL": ["FLAGS", "INTERNALDATE", "RFC822.SIZE", "ENVELOPE"],
                "FAST": ["FLAGS", "INTERNALDATE", "RFC822.SIZE"],
                "FULL": ["FLAGS", "INTERNALDATE", "RFC822.SIZE", "ENVELOPE", "BODY"],
            }.get(wanted.upper(), args[1:])
        items = [str(item) for item in wanted]
        if by_uid and "UID" not in (item.upper() for item in items):
            items.insert(0, "UID")
        for index, uid in self._chosen(args[0], by_uid):
            with self.store.lock:
                mail = self.box.mails.get(uid)
                if mail is None:
                    continue
                pieces = self._answer(mail, uid, items)
            self.say("* %d FETCH (" % index, *(pieces + [")"]))

    def _answer(self, mail, uid, items):
        out, marked_read, part = [], False, None

        def add(name, value):
            if out:
                out.append(" ")
            out.append(name + " ")
            out.append(value)

        def literal(data):
            return b"{%d}\r\n" % len(data) + data

        for item in items:
            upper = item.upper()
            if upper == "UID":
                add("UID", str(uid))
                continue
            if upper == "FLAGS":
                add("FLAGS", "(%s)" % " ".join(sorted(mail.flags)))
                continue
            if upper == "INTERNALDATE":
                when = time.strftime("%d-%b-%Y %H:%M:%S +0000", time.gmtime(mail.date))
                add("INTERNALDATE", '"%s"' % when)
                continue
            if upper == "RFC822.SIZE":
                add("RFC822.SIZE", str(mail.size()))
                continue
            part = part or Part(mail.bytes())
            mail.fetched = True
            if upper == "ENVELOPE":
                add("ENVELOPE", part.envelope())
            elif upper in ("BODY", "BODYSTRUCTURE"):
                add(upper, part.structure(upper == "BODYSTRUCTURE"))
            elif upper in ("RFC822", "RFC822.HEADER", "RFC822.TEXT"):
                section = {"RFC822": "", "RFC822.HEADER": "HEADER"}.get(upper, "TEXT")
                add(upper, literal(part.section(section)))
                marked_read |= upper != "RFC822.HEADER"
            else:
                match = re.fullmatch(r"(?i)BODY(\.PEEK)?\[(.*)\](?:<(\d+)\.(\d+)>)?", item)
                if not match:
                    raise Refused("unknown FETCH item")
                data = part.section(match.group(2))
                name = "BODY[%s]" % match.group(2)
                if match.group(3) is not None:
                    start = int(match.group(3))
                    name += "<%d>" % start
                    data = data[start : start + int(match.group(4))] if data is not None else None
                add(name, literal(data) if data is not None else "NIL")
                marked_read |= not match.group(1)
        if marked_read and not self.read_only and "\\Seen" not in mail.flags:
            mail.flags.add("\\Seen")
            mail.version = self.store.changed()
            add("FLAGS", "(%s)" % " ".join(sorted(mail.flags)))
        return out

    def _writable(self):
        if self.read_only:
            raise Refused("opened for reading only", "NO")

    def do_store(self, args, by_uid):
        self._writable()
        how = args[1].upper()
        if how.replace(".SILENT", "") not in ("FLAGS", "+FLAGS", "-FLAGS"):
            raise Refused("unknown STORE item")
        given = args[2] if isinstance(args[2], list) else args[2:]
        given = {self._flag(flag) for flag in given}
        for index, uid in self._chosen(args[0], by_uid):
            with self.store.lock:
                mail = self.box.mails.get(uid)
                if mail is None:
                    continue
                if how[0] == "+":
                    mail.flags |= given
                elif how[0] == "-":
                    mail.flags -= given
                else:
                    mail.flags = set(given)
                mail.version = self.store.changed()
                shown = " ".join(sorted(mail.flags))
            if not how.endswith(".SILENT"):
                extra = " UID %d" % uid if by_uid else ""
                self.say("* %d FETCH (FLAGS (%s)%s)" % (index, shown, extra))

    @staticmethod
    def _flag(flag):
        return "\\" + flag[1:].capitalize() if flag.startswith("\\") else str(flag)

    def _copy(self, args, by_uid):
        with self.store.lock:
            target = self._find(args[1])
            old, new = [], []
            for _, uid in self._chosen(args[0], by_uid):
                mail = self.box.mails.get(uid)
                if mail is not None:
                    old.append(uid)
                    new.append(target.put(mail.copy(), self.store.changed()))
        code = "[COPYUID %d %s %s]" % (
            target.validity, ",".join(map(str, old)), ",".join(map(str, new)),
        )
        return old, code if old else ""

    def do_copy(self, args, by_uid):
        return self._copy(args, by_uid)[1] + " copied"

    def do_move(self, args, by_uid):
        self._writable()
        old, code = self._copy(args, by_uid)
        if code:
            self.say("* OK %s moved" % code)
        with self.store.lock:
            self._remove(old)

    def _deleted(self, chosen):
        return [
            uid
            for uid, mail in self.box.mails.items()
            if "\\Deleted" in mail.flags and (chosen is None or uid in chosen)
        ]

    def _remove(self, uids):
        for uid in uids:
            self.box.mails.pop(uid, None)
        if uids:
            self.store.changed()

    def do_expunge(self, args, by_uid):
        self._writable()
        chosen = {uid for _, uid in self._chosen(args[0], True)} if by_uid else None
        with self.store.lock:
            self._remove(self._deleted(chosen))

    def do_append(self, args):
        flags, when = set(), time.time()
        for extra in args[1:-1]:
            if isinstance(extra, list):
                flags = {self._flag(flag) for flag in extra}
            else:
                parsed = email.utils.parsedate_tz(extra.replace("-", " "))
                when = email.utils.mktime_tz(parsed) if parsed else when
        raw = args[-1].encode("latin-1")
        with self.store.lock:
            box = self._find(args[0])
            uid = box.put(Stored(raw=raw, date=when, flags=flags), self.store.changed())
            if box.use == "\\Drafts":
                self.server.keep_draft(uid, raw)
            return "[APPENDUID %d %d] stored" % (box.validity, uid)

    # -- searching

    def do_search(self, args, by_uid):
        args = list(args)
        if args and isinstance(args[0], str) and args[0].upper() == "CHARSET":
            args = args[2:]
        tests = []
        while args:
            tests.append(self._test(args))
        found = []
        with self.store.lock:
            for index, uid in enumerate(self.view, 1):
                mail = self.box.mails.get(uid)
                if mail is not None and all(test(index, uid, mail) for test in tests):
                    found.append(uid if by_uid else index)
        self.say("* SEARCH" + "".join(" %d" % number for number in found))

    def _test(self, args):
        """Take one search key off the front of `args` and return its test."""
        key = args.pop(0)
        if isinstance(key, list):
            inner = []
            key = list(key)
            while key:
                inner.append(self._test(key))
            return lambda *mail: all(test(*mail) for test in inner)
        word = key.upper()
        flags = {
            "ANSWERED": "\\Answered", "DELETED": "\\Deleted", "DRAFT": "\\Draft",
            "FLAGGED": "\\Flagged", "SEEN": "\\Seen",
        }
        if word == "ALL":
            return lambda i, uid, mail: True
        if word in flags:
            return lambda i, uid, mail: flags[word] in mail.flags
        if word.startswith("UN") and word[2:] in flags:
            return lambda i, uid, mail: flags[word[2:]] not in mail.flags
        if word in ("NEW", "RECENT"):
            return lambda i, uid, mail: False
        if word == "OLD":
            return lambda i, uid, mail: True
        if word in ("KEYWORD", "UNKEYWORD"):
            flag = args.pop(0)
            return lambda i, uid, mail: (flag in mail.flags) == (word == "KEYWORD")
        if word == "NOT":
            inner = self._test(args)
            return lambda *mail: not inner(*mail)
        if word == "OR":
            one, two = self._test(args), self._test(args)
            return lambda *mail: one(*mail) or two(*mail)
        if word in ("LARGER", "SMALLER"):
            limit = int(args.pop(0))
            if word == "LARGER":
                return lambda i, uid, mail: mail.size() > limit
            return lambda i, uid, mail: mail.size() < limit
        if word in ("SINCE", "BEFORE", "ON", "SENTSINCE", "SENTBEFORE", "SENTON"):
            day = time.strptime(args.pop(0), "%d-%b-%Y")[:3]
            compare = {
                "SINCE": lambda a: a >= day, "BEFORE": lambda a: a < day, "ON": lambda a: a == day,
            }[word.replace("SENT", "")]
            return lambda i, uid, mail: compare(time.gmtime(mail.date)[:3])
        if word in ("SUBJECT", "FROM", "TO", "CC", "BCC", "HEADER"):
            name = args.pop(0) if word == "HEADER" else word
            text = args.pop(0).lower()

            def in_header(i, uid, mail):
                values = Part(mail.bytes()).fields.get_all(name, [])
                return any(text in str(value).lower() for value in values)

            return in_header
        if word in ("BODY", "TEXT"):
            text = args.pop(0).lower().encode("latin-1", "replace")
            if word == "TEXT":
                return lambda i, uid, mail: text in mail.bytes().lower()
            return lambda i, uid, mail: text in Part(mail.bytes()).body.lower()
        if word == "UID":
            chosen = {uid for _, uid in self._chosen(args.pop(0), True)}
            return lambda i, uid, mail: uid in chosen
        if re.fullmatch(r"[\d:*,]+", key):
            chosen = {uid for _, uid in self._chosen(key, False)}
            return lambda i, uid, mail: uid in chosen
        raise Refused("unknown SEARCH key")


# ---------------------------------------------------------------------------
# SMTP: stores what it accepts in a folder
# ---------------------------------------------------------------------------


def envelope_path(sink, name):
    """Where the envelope of the stored mail `name` is kept, outside its folder."""
    return os.path.join(os.path.dirname(sink), "envelopes", name + ".json")


class SmtpSession(socketserver.BaseRequestHandler):
    def setup(self):
        self.sender = None
        self.recipients = []
        self.server.live.add(self.request)

    def finish(self):
        self.server.live.discard(self.request)

    def say(self, text):
        self.request.sendall(text.encode() + b"\r\n")

    def handle(self):
        lines = Lines(self.request)
        self.say("220 made-up mail sink")
        try:
            while self._command(lines):
                pass
        except (Closed, OSError, binascii.Error):
            return

    def _command(self, lines):
        line = lines.line().decode("utf-8", "replace")
        word = line.split(" ", 1)[0].upper()
        if word == "EHLO":
            self.say("250-in.example.com")
            self.say("250-AUTH CRAM-MD5 PLAIN")
            self.say("250-8BITMIME")
            self.say("250 SIZE 67108864")
        elif word == "AUTH":
            self._log_in(lines, line.split())
        elif word in ("HELO", "MAIL", "RSET", "NOOP"):
            if word != "NOOP":
                self.recipients = []
                self.sender = self._address(line) if word == "MAIL" else None
            self.say("250 fine")
        elif word == "RCPT":
            address = self._address(line)
            if address.lower() in self.server.refused:
                self.server.note("550 RCPT: refused as asked")
                self.say("550 5.1.1 this made-up recipient is refused")
            else:
                self.recipients.append(address)
                self.say("250 fine")
        elif word == "DATA" and not self.recipients:
            self.say("503 5.5.1 no recipient")
        elif word == "DATA":
            self.say("354 end with a single dot")
            body = []
            while True:
                part = lines.line()
                if part == b".":
                    break
                body.append(part[1:] if part.startswith(b"..") else part)
            name = uuid.uuid4().hex
            # The envelope comes first, and the mail gets its name when it is
            # whole, because others watch for new mails while this writes.
            envelope = {"sender": self.sender, "recipients": self.recipients}
            with open(envelope_path(self.server.folder, name), "x", encoding="utf-8") as file:
                json.dump(envelope, file)
            path = os.path.join(self.server.folder, name)
            with open(path + ".part", "xb") as file:
                file.write(b"\r\n".join(body) + b"\r\n")
            os.rename(path + ".part", path + ".eml")
            self.say("250 stored here and sent nowhere")
        elif word == "QUIT":
            self.say("221 bye")
            return False
        else:
            self.say("502 not known")
        return True

    @staticmethod
    def _address(line):
        found = re.search(r":\s*<([^>]*)>", line)
        return found.group(1) if found else line.partition(":")[2].strip()

    def _log_in(self, lines, words):
        method = words[1].upper() if len(words) > 1 else ""
        passed = False
        if method == "CRAM-MD5":
            challenge = new_challenge()
            self.say("334 " + base64.b64encode(challenge).decode())
            passed = cram_md5_ok(challenge, base64.b64decode(lines.line()))
        elif method == "PLAIN":
            if len(words) < 3:
                self.say("334 ")
            answer = words[2] if len(words) > 2 else lines.line()
            passed = plain_ok(base64.b64decode(answer))
        self.say("235 welcome" if passed else "535 wrong name or password")


# ---------------------------------------------------------------------------
# Running and steering the server
# ---------------------------------------------------------------------------


class Tcp(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def handle_error(self, request, client_address):
        self.note("ERROR %s" % type(sys.exc_info()[1]).__name__)


class Lab:
    """Both servers and the control socket. Port 0 picks a free port."""

    def __init__(
        self,
        folder,
        seed=DEFAULT_SEED,
        imap_port=IMAP_PORT,
        smtp_port=SMTP_PORT,
        first_number=1,
    ):
        self.folder = folder
        self.log = os.path.join(folder, "server.log")
        self.store = Store(seed, first_number=first_number)
        self.sink = os.path.join(folder, "sent")
        self.drafts = os.path.join(folder, "drafts")
        for path in (self.sink, self.drafts, os.path.join(folder, "envelopes")):
            os.makedirs(path, mode=0o700, exist_ok=True)
        self.imap = Tcp((HOST, imap_port), ImapSession)
        self.imap.store = self.store
        self.imap.note = self.note
        self.imap.keep_draft = self.keep_draft
        self.refused = set()
        self._open_smtp(smtp_port)
        self.socket_path = os.path.join(folder, "control")
        self.control = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.control.bind(self.socket_path)
        os.chmod(self.socket_path, 0o600)
        self.control.listen(4)

    def note(self, text):
        # Command names and reasons only. Nothing a mail contains is written.
        with open(self.log, "a", encoding="utf-8") as log:
            log.write(text + "\n")

    def keep_draft(self, uid, raw):
        # The probe watches this folder to learn when a draft has arrived.
        path = os.path.join(self.drafts, "%08d" % uid)
        with open(path + ".part", "wb") as file:
            file.write(raw)
        os.rename(path + ".part", path + ".eml")

    def _open_smtp(self, port):
        self.smtp = Tcp((HOST, port), SmtpSession)
        self.smtp.folder = self.sink
        self.smtp.note = self.note
        self.smtp.refused = self.refused
        self.smtp.live = set()
        self.smtp_port = self.smtp.server_address[1]

    def _close_smtp(self):
        server, self.smtp = self.smtp, None
        server.shutdown()
        server.server_close()
        # A client may keep its connection for the next mail.
        for connection in list(server.live):
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def switch_smtp(self, state, address=None):
        if state == "off" and self.smtp:
            self._close_smtp()
        elif state == "on" and not self.smtp:
            self._open_smtp(self.smtp_port)
            threading.Thread(target=self.smtp.serve_forever, daemon=True).start()
        elif state == "refuse":
            if not address:
                raise ValueError("an address is missing")
            self.refused.add(address.lower())
        elif state == "accept":
            self.refused.clear()
        elif state not in ("on", "off"):
            raise ValueError("unknown state")

    def clear_sent(self):
        """Forget what was sent and saved. Returns how many mails were sent."""
        mails = [name for name in os.listdir(self.sink) if name.endswith(".eml")]
        for name in mails:
            os.unlink(os.path.join(self.sink, name))
            os.unlink(envelope_path(self.sink, name[: -len(".eml")]))
        for name in os.listdir(self.drafts):
            os.unlink(os.path.join(self.drafts, name))
        self.store.mark()
        return len(mails)

    def start(self):
        for server in (self.imap, self.smtp):
            threading.Thread(target=server.serve_forever, daemon=True).start()

    def steer(self):
        """Answer control commands until one of them is `stop`."""
        running = True
        while running:
            connection, _ = self.control.accept()
            with connection:
                try:
                    request = json.loads(Lines(connection).line())
                    running = request["command"] != "stop"
                    answer = self.act(request)
                except (Closed, ValueError, KeyError) as error:
                    answer = {"error": "%s: %s" % (type(error).__name__, error)}
                try:
                    connection.sendall(json.dumps(answer).encode() + b"\n")
                except OSError:
                    pass

    def act(self, request):
        command = request["command"]
        with self.store.lock:
            if command == "load":
                self.store.load(int(request["count"]))
            elif command == "add":
                self.store.add(request.get("kind", "small"))
            elif command == "load-source":
                self.store.load(int(request["count"]), plan_one=plan_source_mail)
            elif command == "add-three":
                self.store.add_three()
            elif command == "source-truth":
                # As a file, because it can be larger than an answer may be.
                truth = self.store.source_truth(set(request.get("texts") or ()))
                path = truth_path(self.folder, request["name"])
                with open(path, "w", encoding="utf-8") as file:
                    json.dump(truth, file)
            elif command == "move-out":
                self.store.move_out(request.get("number"), request.get("message_id"))
            elif command == "move-back":
                self.store.move_back()
            elif command == "renumber":
                self.store.renumber()
            elif command == "load-replies":
                self.store.load_replies()
            elif command == "load-whole":
                # As a file, because a mail can be larger than a line may be.
                with open(whole_path(self.folder), encoding="utf-8") as file:
                    mails = json.load(file)
                self.store.load_whole(
                    (base64.b64decode(mail["raw"]), mail["date"], mail["flags"]) for mail in mails
                )
            elif command == "contents":
                return self.store.contents()
            elif command == "load-texts":
                self.store.load_replies(TEXT_MAILS)
            elif command == "smtp":
                self.switch_smtp(request["state"], request.get("address"))
            elif command == "clear-sent":
                return {"removed": self.clear_sent()}
            elif command == "drafts-now":
                return {"subjects": self.store.drafts_now()}
            elif command == "after-reply":
                return self.store.after_reply(request["name"])
            elif command not in ("status", "stop"):
                raise ValueError("unknown command")
            return self.store.status()

    def close(self):
        self.imap.shutdown()
        self.imap.server_close()
        if self.smtp:
            self._close_smtp()
        self.control.close()
        os.unlink(self.socket_path)


def truth_path(folder, name):
    if not re.fullmatch(r"[a-z0-9-]+", name):
        raise ValueError("a name has only small letters, digits and hyphens")
    return os.path.join(folder, "truth-%s.json" % name)


def whole_path(folder):
    """Where the mails for `load-whole` lie, each with its bytes in base64."""
    return os.path.join(folder, "whole-mails.json")


def ask(folder, request):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        # Filling the inbox with 30,000 mails takes a while.
        connection.settimeout(120)
        connection.connect(os.path.join(folder, "control"))
        connection.sendall(json.dumps(request).encode() + b"\n")
        return json.loads(Lines(connection).line())


def received(folder, name, wait=10):
    """What arrived for the case `name`, and what Mail did to its folders.

    Mail files its copy and marks the original only after the sending, so with
    a mail in the folder this waits up to `wait` seconds for both.
    """
    sink = os.path.join(folder, "sent")
    mails = sorted(entry for entry in os.listdir(sink) if entry.endswith(".eml"))
    end = time.monotonic() + (wait if mails else 0)
    while True:
        state = ask(folder, {"command": "after-reply", "name": name})
        if state["sent"] and "\\Answered" in (state["original"] or ()):
            break
        if time.monotonic() >= end:
            break
        time.sleep(0.5)
    lines = [] if mails else ["  the server received NOTHING"]
    for number, entry in enumerate(mails, 1):
        lines.append("  received by the server, mail %d of %d:" % (number, len(mails)))
        with open(os.path.join(sink, entry), "rb") as file:
            raw = file.read()
        with open(envelope_path(sink, entry[: -len(".eml")]), encoding="utf-8") as file:
            envelope = json.load(file)
        lines += describe_received(name, raw, envelope, state)
    flags = state["original"]
    lines += [
        "  on the server, the original has the flags: %s"
        % ("(the original is gone)" if flags is None else " ".join(flags) or "none"),
        "  on the server, new in Sent: %d; saved to Drafts: %d, of which %d are still there"
        % (len(state["sent"]), state["drafts_made"], len(state["drafts"])),
    ]
    return lines


# What the probe saw of one case, in the file `seen-NAME.json` of this folder.
UNSEEN = {"title": "", "ended": "?", "why": "", "window_ms": None, "front": "?"}


def _read_json(path, otherwise):
    try:
        with open(path, encoding="utf-8") as file:
            return json.load(file)
    except (OSError, ValueError):
        return otherwise


def threading_state(name, mail, seed):
    """Whether In-Reply-To names the mail this case answers."""
    value = mail.get("In-Reply-To")
    if value is None:
        return "no"
    return "yes" if name in TEXT_MAILS and reply_message_id(name, seed) in value else "other"


def text_result(folder, name, wait=10, seed=DEFAULT_SEED):
    """Lines for the report about one case of the text measurement, and its row.

    Mail files its copy only after the sending, so with a mail in the folder this
    waits up to `wait` seconds for the copy.
    """
    seen = dict(UNSEEN, **_read_json(os.path.join(folder, "seen-%s.json" % name), {}))
    row = dict(seen, name=name, arrived="no", quoted="-", thread="-", more=0)
    drafts = sorted(e for e in os.listdir(os.path.join(folder, "drafts")) if e.endswith(".eml"))
    sent = sorted(e for e in os.listdir(os.path.join(folder, "sent")) if e.endswith(".eml"))
    end = time.monotonic() + (wait if sent else 0)
    while True:
        state = ask(folder, {"command": "after-reply", "name": name})
        if state["sent"] or time.monotonic() >= end:
            break
        time.sleep(0.5)
    lines = ["  the server received %d mails and %d drafts" % (len(sent), len(drafts))]
    chosen = []
    for number, entry in enumerate(sent, 1):
        path = os.path.join(folder, "sent", entry)
        envelope = _read_json(
            envelope_path(os.path.join(folder, "sent"), entry[: -len(".eml")]),
            {"sender": "?", "recipients": []},
        )
        chosen.append(("mail %d of %d" % (number, len(sent)), path, envelope))
    if drafts and not sent:
        # Mail may save several times. The last one is what the person finds.
        path = os.path.join(folder, "drafts", drafts[-1])
        chosen.append(("the last draft", path, {"sender": "a draft has none", "recipients": []}))
    for label, path, envelope in chosen:
        with open(path, "rb") as file:
            raw = file.read()
        mail = email.message_from_bytes(raw)
        lines.append("  received by the server, %s:" % label)
        lines += describe_received(name, raw, envelope, state)
        states = text_state(name, mail)
        lines += [
            "    %s: %d lines of the text as normal text, %d as a quote, %d missing"
            % (part["kind"], part["normal"], part["quoted"], part["missing"])
            for part in states
        ]
        row["arrived"], row["quoted"] = text_verdict(states)
        row["more"] = max(row["more"], len(more_text(name, mail)))
        row["thread"] = threading_state(name, mail, seed)
    if state["original"] is not None:
        flags = " ".join(state["original"]) or "none"
        lines.append("  on the server, the mail to answer has the flags: %s" % flags)
    return lines, row


def text_table(folder):
    """The first screen of the report: one line for each case, done or not."""
    columns = "%-28s %-7s %-10s %-11s %-9s %-10s %s"
    lines = [
        columns % ("form", "arrived", "as a quote", "In-Reply-To", "window ms", "took front", "note")
    ]
    titles = []
    try:
        # The run script keeps the name of a case here while the case runs.
        with open(os.path.join(folder, "case-running"), encoding="utf-8") as file:
            interrupted = file.read()
    except OSError:
        interrupted = None
    for name in TEXT_CASES:
        row = _read_json(os.path.join(folder, "row-%s.json" % name), None)
        if row is None:
            note = "interrupted" if name == interrupted else "not run"
            lines.append(columns % (name, "-", "-", "-", "-", "-", note))
            continue
        window = "?" if row["window_ms"] is None else row["window_ms"] or "none"
        note = row["ended"] + (": " + row["why"] if row["why"] else "")
        if row.get("more"):
            note = "FAILED: %d lines of additional text; %s" % (row["more"], note)
        cells = (name, row["arrived"], row["quoted"], row["thread"], window, row["front"], note)
        lines.append((columns % cells).rstrip())
        titles.append("  %s: %s" % (name, row["title"]))
    lines += [
        "",
        "arrived: all lines of the text are in every text part of what the server got.",
        "additional text: neither ours nor quoted from the answered mail; see the details.",
        "Names ending in -draft were saved and not sent; their line describes the draft.",
        "took front: yes = Mail became the active app; on top = only its window came above the",
        "others; already = Mail was in front before.",
    ]
    return lines + (["", "The forms:"] + titles if titles else [])


def write_product_texts(folder):
    for case in PRODUCT_CASES + PRODUCT_DRAFTS:
        path = os.path.join(folder, "text-%s.txt" % case)
        with open(path, "w", encoding="utf-8", newline="") as file:
            file.write(product_text(case))


def product_left(folder):
    """Note which sent emails still have a draft now."""
    sent = {product_subject(case) for case in PRODUCT_CASES}
    left = [s for s in ask(folder, {"command": "drafts-now"})["subjects"] if s in sent]
    with open(os.path.join(folder, "product-left.json"), "w", encoding="utf-8") as file:
        json.dump(left, file)
    return left


def product_table(folder, asked=None):
    """The first screen of the report: one line for each email and draft. `asked` is
    where the script started Mail to put the sender."""
    wanted = copies(folder, asked)
    columns = "%-24s %-7s %-12s %-12s %-10s %-5s %s"
    rows, right = [], 0
    for cases, box in ((PRODUCT_CASES, "sent"), (PRODUCT_DRAFTS, "drafts")):
        mails = product_mails(folder, box)
        for case in cases:
            seen = _read_json(os.path.join(folder, "seen-%s.json" % case), None)
            found = mails.get(product_subject(case), [])
            if found:
                # Mail may save a draft several times. The last one counts.
                mail, recipients = found[-1]
                problems, cells = product_problems(case, mail)
                problems += copy_problems(wanted, mail, recipients)
                if (seen or {}).get("copy_to_sender", False) != bool(wanted):
                    problems.append("the command's reply is wrong about a copy for the sender")
                if box == "sent" and len(found) > 1:
                    problems.append("%d emails arrived" % len(found))
            else:
                problems, cells = ["nothing arrived" if seen else "not run"], ["-", "-"]
            if seen and seen["why"]:
                problems.append("the command: " + seen["why"])
            signature = (seen or {}).get("signature", "-")
            if signature.startswith("OTHER: "):
                problems.append("the message named the signature " + signature[len("OTHER: ") :])
                signature = "OTHER"
            left_over = (seen or {}).get("left")
            if left_over:
                problems.append("a temporary signature was left")
            left_over = {None: "?" if seen else "-", 0: "no"}.get(left_over, "YES")
            right += not problems
            verdict = "no" if problems else "yes"
            cells = (*cells, signature, left_over)
            rows.append((columns % (case, verdict, *cells, "; ".join(problems))).rstrip())
    fields = " and ".join(field.title() for field in wanted)
    left = _read_json(os.path.join(folder, "product-left.json"), None)
    if left is None:
        drafts = "Drafts left from the sent emails: not looked"
    else:
        drafts = "Drafts left from the sent emails 40 seconds after the last one: %d" % len(left)
        drafts += "".join("\n  " + subject for subject in left)
    return [
        "%d of %d texts arrived as normal text, unchanged and alone." % (right, len(rows)),
        drafts,
        *(["Mail puts the sender into %s of each." % fields] if wanted else []),
        "",
        columns % ("text", "right", "plain part", "HTML part", "signature", "left", "what is wrong"),
        *rows,
        "",
        "The parts show how many lines are there as normal text. Names ending in -draft were",
        "saved and not sent. Mail leaves the plain part of a draft empty.",
        "signature: what the message named after ours was deleted: none, temporary (still ours)",
        "or OTHER. left: whether a temporary signature was in Mail's list when the case ended.",
    ]


def profile(imap_port=IMAP_PORT, smtp_port=SMTP_PORT):
    """The configuration profile that gives Mail the made-up account.

    The login uses CRAM-MD5, because Mail may refuse to send a plain password
    over a connection without TLS.
    """
    account = {
        "PayloadType": "com.apple.mail.managed",
        "PayloadVersion": 1,
        "PayloadIdentifier": PROFILE_ID + ".account",
        "PayloadUUID": str(uuid.uuid5(uuid.NAMESPACE_DNS, "account." + PROFILE_ID)).upper(),
        "PayloadDisplayName": "Made-up mail account",
        "EmailAccountDescription": "Made-up mail",
        "EmailAccountName": "Billing Example",
        "EmailAccountType": "EmailTypeIMAP",
        "EmailAddress": ADDRESS,
        "OutgoingPasswordSameAsIncomingPassword": True,
        "IncomingPassword": PASSWORD,
        "OutgoingPassword": PASSWORD,
    }
    for side, port in (("Incoming", imap_port), ("Outgoing", smtp_port)):
        account.update(
            {
                side + "MailServerAuthentication": "EmailAuthCRAMMD5",
                side + "MailServerHostName": HOST,
                side + "MailServerPortNumber": port,
                side + "MailServerUseSSL": False,
                side + "MailServerUsername": USER,
            }
        )
    return plistlib.dumps(
        {
            "PayloadType": "Configuration",
            "PayloadVersion": 1,
            "PayloadIdentifier": PROFILE_ID,
            "PayloadUUID": str(uuid.uuid5(uuid.NAMESPACE_DNS, PROFILE_ID)).upper(),
            "PayloadDisplayName": "Mail speed test (made-up account)",
            "PayloadDescription": "One mail account on this Mac itself, with generated mail only.",
            "PayloadRemovalDisallowed": False,
            "PayloadContent": [account],
        }
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--folder", required=True, help="private folder of this run")
    commands = parser.add_subparsers(dest="command", required=True)
    serve = commands.add_parser("serve", help="run the servers until `stop`")
    serve.add_argument("--count", type=int, default=0)
    serve.add_argument("--seed", type=int, default=DEFAULT_SEED)
    load = commands.add_parser("load", help="replace the inbox with COUNT mails")
    load.add_argument("count", type=int)
    add = commands.add_parser("add", help="let one new mail arrive")
    add.add_argument("--kind", choices=("small", "html", "attach"), default="small")
    out = commands.add_parser("move-out", help="move the newest mail to Archive")
    out.add_argument("--number", type=int, help="move the mail with this number instead")
    commands.add_parser("move-back", help="move that mail back to the inbox")
    commands.add_parser("renumber", help="give every mail in the inbox a new number")
    source = commands.add_parser(
        "load-source", help="replace the inbox with COUNT mails for run-mail-source.sh"
    )
    source.add_argument("count", type=int)
    commands.add_parser("add-three", help="let two mails to our address and another one arrive")
    truth = commands.add_parser(
        "source-truth", help="write what a reader should say into truth-NAME.json"
    )
    truth.add_argument("name")
    truth.add_argument("--texts", type=int, nargs="*", help="numbers of mails to add the text of")
    commands.add_parser("load-replies", help="replace the inbox with the mails to reply to")
    commands.add_parser("reply-names", help="print the names of these mails")
    commands.add_parser("load-texts", help="replace the inbox with the mails the texts answer")
    commands.add_parser("text-names", help="print the names of the text cases")
    commands.add_parser("text-mails", help="print how many mails they answer")
    text = commands.add_parser("text-result", help="describe what came of one text case")
    text.add_argument("name", choices=tuple(TEXT_CASES))
    commands.add_parser("text-table", help="print the table of all text cases")
    commands.add_parser("product-cases", help="print the names of the emails the commands send")
    commands.add_parser("product-drafts", help="print the names of the drafts they save")
    commands.add_parser("product-texts", help="write the texts of both into the folder")
    commands.add_parser("product-left", help="note which sent emails still have a draft")
    judging = commands.add_parser("product-table", help="print the table of what the commands did")
    judging.add_argument(
        "--copy-to-sender", choices=("cc", "bcc", "both"),
        help="Mail was started so that it puts the sender there in every message",
    )
    commands.add_parser("clear-sent", help="empty the folder of sent mails")
    smtp = commands.add_parser("smtp", help="switch the SMTP side, or refuse a recipient")
    smtp.add_argument("state", choices=("on", "off", "refuse", "accept"))
    smtp.add_argument("address", nargs="?", default=REFUSED)
    got = commands.add_parser("received", help="describe what was sent for one case")
    got.add_argument("name", choices=tuple(REPLY_MAILS))
    commands.add_parser("stop", help="end the server")
    status = commands.add_parser("status", help="print how many mails there are")
    status.add_argument("--field", choices=("inbox", "fetched", "validity"))
    commands.add_parser("profile", help="write the profile for Mail into the folder")
    args = parser.parse_args()
    if args.command == "serve":
        os.umask(0o077)
        lab = Lab(args.folder, args.seed, first_number=unused_number(time.time()))
        with lab.store.lock:
            lab.store.load(args.count)
        lab.start()
        lab.steer()
        lab.close()
        return 0
    if args.command == "profile":
        path = os.path.join(args.folder, "made-up-account.mobileconfig")
        with open(path, "wb") as file:
            file.write(profile())
        print(path)
        return 0
    if args.command == "reply-names":
        print("\n".join(REPLY_MAILS))
        return 0
    if args.command == "text-names":
        print("\n".join(TEXT_CASES))
        return 0
    if args.command == "text-mails":
        print(len(TEXT_MAILS))
        return 0
    if args.command == "text-table":
        print("\n".join(text_table(args.folder)))
        return 0
    if args.command in ("product-cases", "product-drafts"):
        print("\n".join(PRODUCT_CASES if args.command == "product-cases" else PRODUCT_DRAFTS))
        return 0
    if args.command == "product-texts":
        write_product_texts(args.folder)
        return 0
    if args.command == "product-left":
        product_left(args.folder)
        return 0
    if args.command == "product-table":
        print("\n".join(product_table(args.folder, args.copy_to_sender)))
        return 0
    if args.command == "text-result":
        lines, row = text_result(args.folder, args.name)
        with open(os.path.join(args.folder, "row-%s.json" % args.name), "w", encoding="utf-8") as file:
            json.dump(row, file)
        print("\n".join(lines))
        return 0
    if args.command == "received":
        print("\n".join(received(args.folder, args.name)))
        return 0
    request = {
        key: value
        for key, value in vars(args).items()
        if key in ("command", "count", "kind", "state", "address", "number", "name", "texts")
    }
    answer = ask(args.folder, request)
    if "error" in answer:
        print(answer["error"], file=sys.stderr)
        return 1
    field = getattr(args, "field", None)
    print(answer[field] if field else json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main())
