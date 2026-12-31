"""Two independent loopback inboxes for the attended assigned-source check."""

import email.utils
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import re
import smtplib
import socket
import socketserver
import stat
import subprocess
import sys
import threading
import time
import uuid

HOST = "127.0.0.1"
NAMES = ("billing", "orders")
ADDRESSES = tuple(name + "@example.com" for name in NAMES)
PROFILE = "com.example.cereb.pair"


def load(index):
    # The server module keeps credentials in globals; load one copy per inbox.
    spec = importlib.util.spec_from_file_location(NAMES[index], Path(__file__).with_name("mail_lab.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    assert module.HOST == HOST
    vars(module).update(USER=NAMES[index], ADDRESS=ADDRESSES[index],
                        PROFILE_ID=PROFILE + "." + NAMES[index])
    return module


def setup_listener(lab):
    class SetupOnly(socketserver.BaseRequestHandler):
        say = lab.SmtpSession.say

        def handle(self):
            self.request.settimeout(8)
            reader = lab.Lines(self.request)
            self.say("220 setup only")
            for _ in range(10):
                try:
                    line = reader.line().decode("ascii")
                except (OSError, lab.Closed, UnicodeError):
                    return
                if line.upper().startswith("EHLO "):
                    self.say("250-127.0.0.1")
                    self.say("250 AUTH CRAM-MD5")
                elif line.upper() == "AUTH CRAM-MD5":
                    lab.SmtpSession._log_in(self, reader, line.split())
                elif line.upper() == "QUIT":
                    self.say("221 closing")
                    return
                elif line.upper() == "NOOP":
                    self.say("250 ok")
                else:
                    self.say("550 5.7.1 no message submission")
                    return

    out = lab.Tcp((HOST, 0), SetupOnly)
    out.note = lambda _: None
    return out


def verify_setup_refuses_delivery(lab, port):
    for verb in ("MAIL FROM:<sample@example.com>", "RCPT TO:<test@example.org>", "DATA"):
        with smtplib.SMTP(HOST, port, timeout=4) as client:
            assert client.login(lab.USER, lab.PASSWORD)[0] == 235
            assert client.docmd(verb)[0] == 550
            client.close()


def launch(server):
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def profile(accounts):
    payloads = []
    for i, (lab, imap, smtp) in enumerate(accounts):
        item = plistlib.loads(lab.profile(imap.server_address[1], smtp.server_address[1]))["PayloadContent"][0]
        title = "Local " + NAMES[i].title()
        item.update(PayloadDisplayName=title, EmailAccountDescription=title, EmailAccountName=title)
        assert item["EmailAddress"] == ADDRESSES[i]
        assert item["IncomingMailServerHostName"] == item["OutgoingMailServerHostName"] == HOST
        payloads.append(item)
    return plistlib.dumps(dict(PayloadType="Configuration", PayloadVersion=1,
        PayloadIdentifier=PROFILE, PayloadUUID=str(uuid.uuid4()).upper(),
        PayloadDisplayName="Two local test mailboxes", PayloadDescription="Two simulated IMAP accounts on this Mac only.",
        PayloadRemovalDisallowed=False, PayloadContent=payloads))


def add(account, tag, when, to):
    lab, imap, _ = account
    raw = "\r\n".join(("Date: " + email.utils.formatdate(when, usegmt=True),
        "Message-ID: <desk-" + tag + "@example.org>", "From: sample@example.org",
        "To: " + ", ".join(to), "Subject: desk " + tag,
        "MIME-Version: 1.0", "Content-Type: text/plain; charset=UTF-8",
        "", "Synthetic test message.", "")).encode("ascii")
    store = imap.store
    with store.lock:
        store.boxes["INBOX"].put(lab.Stored(raw=raw, date=when, flags=[]), store.changed())


def serve(home):
    accounts = []
    reserved = []
    try:
        for i in range(len(NAMES)):
            lab = load(i)
            imap = lab.Tcp((HOST, 0), lab.ImapSession)
            imap.store = lab.Store(4400 + i)
            imap.note = lambda _: None
            imap.keep_draft = lambda *_: None
            smtp = setup_listener(lab)
            accounts.append((lab, launch(imap), launch(smtp)))
            verify_setup_refuses_delivery(lab, smtp.server_address[1])
        with (home / "pair.mobileconfig").open("xb") as file:
            file.write(profile(accounts))
        setup_end = time.monotonic() + 600
        while not (home / "end-setup").exists():
            if time.monotonic() >= setup_end or mail_running():
                raise RuntimeError("setup did not end while Mail was closed")
            time.sleep(.2)
        for _, _, smtp in accounts:
            port = smtp.server_address[1]
            smtp.shutdown()
            smtp.server_close()
            # Keep Mail from reaching another program on this port.
            unused = socket.socket()
            unused.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            unused.bind((HOST, port))
            reserved.append(unused)
        activation = int(time.time()) - 1
        for i, account in enumerate(accounts):
            add(account, "before-" + NAMES[i], activation - 3600, (ADDRESSES[i],))
            add(account, "direct-" + NAMES[i], activation + 1, (ADDRESSES[i],))
            add(account, "both-" + NAMES[i], activation + 1, ADDRESSES)
        with (home / "pair-ready").open("x") as file:
            json.dump({"effective_ms": activation * 1000, "counts": [2, 2]}, file)
        end = time.monotonic() + 3600
        closed = False
        while time.monotonic() < end and not (home / "end-pair").exists():
            if not closed and (home / "arrive-while-closed").exists():
                if mail_running():
                    raise RuntimeError("Mail was not closed at receipt")
                add(accounts[0], "while-closed", int(time.time()), (ADDRESSES[0],))
                (home / "closed-ready").touch(exist_ok=False)
                closed = True
            time.sleep(.2)
    finally:
        for _, imap, smtp in accounts:
            imap.shutdown()
            imap.server_close()
            if smtp.fileno() != -1:
                smtp.shutdown()
                smtp.server_close()
        for unused in reserved:
            unused.close()


def mail_running():
    result = subprocess.run(["/usr/bin/pgrep", "-x", "Mail"], stdout=subprocess.DEVNULL, check=False)
    if result.returncode not in (0, 1):
        raise RuntimeError("cannot tell whether Mail is closed")
    return result.returncode == 0


def guarded_home():
    home = Path(os.environ.get("XDG_DATA_HOME", ""))
    root = Path("/tmp/cereb-desk")
    if (sys.platform != "darwin" or os.getuid() == 0 or home.parent != root
            or not re.fullmatch(r"[A-Za-z0-9-]+", home.name)
            or os.environ.get("CK_DESK_PROBE_APPROVED") != "1"):
        raise SystemExit(2)
    try:
        for path in (root, home):
            info = path.lstat()
            if not (stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid()
                    and stat.S_IMODE(info.st_mode) == 0o700):
                raise SystemExit(2)
        if subprocess.check_output(["/usr/sbin/sysctl", "-n", "kern.hv_vmm_present"]).strip() != b"1":
            raise SystemExit(2)
    except (OSError, subprocess.CalledProcessError):
        raise SystemExit(2) from None
    return home


if __name__ == "__main__":
    os.umask(0o077)
    folder = guarded_home()
    if mail_running():
        raise SystemExit(2)
    serve(folder)
