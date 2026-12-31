"""Stand-ins for the native signature probe and its Mail server."""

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
import unittest

import mail_lab

HERE = pathlib.Path(__file__).resolve().parent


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

    def keep(self, name, seen):
        with open(os.path.join(self.folder, "seen-%s.json" % name), "w", encoding="utf-8") as file:
            json.dump(seen, file)

    def send(self, reply):
        with smtplib.SMTP("127.0.0.1", self.smtp_port, timeout=20) as client:
            client.sendmail("billing@example.com", [reply["To"]], reply.as_bytes())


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


class ScriptTest(unittest.TestCase):
    # The subclass supplies the script and the probe stand-in.

    def setUp(self):
        for port in (mail_lab.IMAP_PORT, mail_lab.SMTP_PORT):
            with socket.socket() as probe:
                if probe.connect_ex(("127.0.0.1", port)) == 0:
                    self.skipTest("another made-up server runs on this computer")
        # The server's Unix socket needs a short path, so not under $TMPDIR.
        self.folder = pathlib.Path(tempfile.mkdtemp(prefix="mail-signatures-", dir="/tmp"))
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
