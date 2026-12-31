"""Synthetic mail for the native signature comparison."""

import base64
import collections
import email
import email.header
import email.utils
import json
import os
import re
import time

import mail_lab


def sender(name):
    return "answer-%s@example.com" % name


def _body(name):
    return ["Hello,", "", "Please check the amount.", "", last_line(name)]


def load(folder, subjects):
    """Set up one synthetic original for each native control reply."""
    now = int(time.time())
    mails = []
    for age, (name, subject) in enumerate(subjects.items(), 1):
        fields = {
            "From": "Ada Sample <%s>" % sender(name),
            "To": "billing@example.com",
            "Subject": subject,
            "Date": email.utils.formatdate(now - age * 600),
            "Message-ID": "<answer-%s.%d@example.com>" % (name, now),
            "MIME-Version": "1.0",
            "Content-Type": "text/plain; charset=utf-8",
        }
        head = "".join("%s: %s\r\n" % item for item in fields.items())
        raw = (head + "\r\n" + "\r\n".join(_body(name)) + "\r\n").encode()
        mails.append({"raw": base64.b64encode(raw).decode(), "date": now - age * 600, "flags": ["\\Seen"]})
        with open(os.path.join(folder, "answer-%s.json" % name), "w", encoding="utf-8") as file:
            json.dump({"message_id": fields["Message-ID"]}, file)
    with open(mail_lab.whole_path(folder), "w", encoding="utf-8") as file:
        json.dump(mails, file)
    _ask(folder, "load-whole")


def answer(name):
    """The text used for a synthetic outgoing message."""
    return (
        "Thank you, this is the answer for case %s.\n\n"
        "Gr\u00fc\u00dfe aus K\u00f6ln, 20 \u20ac are paid \U0001f44b\n"
        "Two  spaces and <b>no</b> markup & more." % name
    )


def last_line(name):
    """The end of the original, to see whether Mail quoted all of it."""
    return "End of the original of case %s." % name


def _ask(folder, command):
    reply = mail_lab.ask(folder, {"command": command})
    if "error" in reply:
        raise SystemExit(reply["error"])
    return reply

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

def decoded(value):
    if value is None:
        return ""
    flat = re.sub(r"\r?\n[ \t]*", " ", str(value))
    return str(email.header.make_header(email.header.decode_header(flat))).strip()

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
