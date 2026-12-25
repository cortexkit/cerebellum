#!/usr/bin/env python3
"""Judges what Mail's own signatures do to the emails that the commands send.

`run-mail-signatures.sh` chooses signatures in Mail on a test Mac. In each setting
some emails are made by script without the commands (the control) and some by the
commands' own code, new ones and replies. The made-up server of `mail_lab.py` has
every email that Mail sent.

The control says which signature Mail adds by itself. Where it adds none, right
emails of the commands prove nothing about signatures, and the table says so.

`load` makes the mails to answer, `steps` prints what to ask the probe for, and
`table` prints the results.

Needs Python 3.9 or later and nothing outside the standard library.
"""

import argparse
import collections
import email
import os
import sys

import mail_answers
import mail_lab
from mail_answers import Case

Setting = collections.namedtuple("Setting", "title choose plant count")
# `count` is how many emails of each kind are sent. Where chance decides, it is 10.
SETTINGS = {
    # Here Mail has nothing to add. It is what a person has who never made a signature,
    # and Mail then puts the text of the commands into the message in another way.
    "none": Setting("no signature", "none", False, 10),
    "own": Setting("one own signature, \u201cOwn A\u201d", "own", False, 3),
    "random": Setting("at random, with \u201cOwn A\u201d and \u201cOwn B\u201d", "random", False, 10),
    "old": Setting(
        "at random, with an old temporary signature of ours as well", "random", True, 10
    ),
}
CONTROL, OURS = "control", "ours"
NEW, REPLY = "new", "reply"
# The texts of the signatures that the probe makes.
ADDED = {
    "Greetings from the own signature A": "Own A",
    "Greetings from the own signature B": "Own B",
    "SECRET TEXT OF ANOTHER EMAIL": "old text",
}
NOTHING, OTHER = "nothing", "other text"
RIGHT, WRONG, REFUSED, UNKNOWN = "right", "wrong", "refused", "not measured"


def names(setting, maker, kind):
    return [
        "%s-%s-%s-%02d" % (setting, maker, kind, number)
        for number in range(1, SETTINGS[setting].count + 1)
    ]


def replies():
    """The mails to answer, one for each reply."""
    subject = mail_lab.product_subject
    return {
        name: Case("", subject(name), "Re: " + subject(name), True)
        for setting in SETTINGS
        for maker in (CONTROL, OURS)
        for name in names(setting, maker, REPLY)
    }


def steps():
    """What the probe is asked for. The kinds take turns, so that Mail is equally
    busy for all of them."""
    found = []
    for setting, (_, choose, plant, count) in SETTINGS.items():
        found.append("signatures choose " + choose)
        for number in range(count):
            for maker, kind, command in (
                (CONTROL, NEW, "signatures message"),
                (OURS, NEW, "product"),
                (CONTROL, REPLY, "signatures reply"),
                (OURS, REPLY, "answers reply"),
            ):
                if plant:
                    # The commands delete it, so it has to come back each time.
                    found.append("signatures plant")
                found.append("%s %s" % (command, names(setting, maker, kind)[number]))
    return found


def load(folder):
    cases = replies()
    mail_answers.load(folder, cases=cases)
    for setting in SETTINGS:
        for name in names(setting, OURS, NEW):
            path = os.path.join(folder, "text-%s.txt" % name)
            with open(path, "w", encoding="utf-8", newline="") as file:
                file.write(mail_answers.answer(name))
    return len(cases)


class Run:
    def __init__(self, folder):
        self.folder = folder
        self.sent = mail_answers.sent_mails(folder)
        paths = ("seen-%s.json", "step-failed-%s")
        self.seen_path, self.failed_path = (os.path.join(folder, path) for path in paths)

    def seen(self, name):
        return mail_answers._read(self.seen_path % name)

    def planted(self, name):
        """Whether the old temporary signature was there, where it had to be."""
        return not os.path.exists(self.failed_path % name)

    def of(self, name, kind):
        if kind == REPLY:
            to = mail_answers.sender(name)
            return [
                one.mail for one in self.sent if to in map(str.lower, one.envelope["recipients"])
            ]
        subject = mail_lab.product_subject(name)
        return [
            one.mail for one in self.sent if mail_answers.decoded(one.mail["Subject"]) == subject
        ]


def additional(name, kind, mail, wanted):
    original = mail_answers._body(name) if kind == REPLY else ()
    return mail_lab.additional_text(mail, wanted, original, "Ada Sample")


def judge_control(run, name, kind):
    """Which signature Mail added to a message without a text of ours."""
    seen, mails = run.seen(name), run.of(name, kind)
    if seen is None or not run.planted(name):
        return UNKNOWN, "not run"
    if len(mails) != 1:
        return UNKNOWN, seen.get("why") or "%d emails arrived" % len(mails)
    lines = {line for _, line in additional(name, kind, mails[0], [])}
    if not lines:
        return NOTHING, ""
    for text, signature in ADDED.items():
        if lines == {text}:
            return signature, ""
    return OTHER, "; ".join(sorted(lines))


def judge_ours(run, name, kind):
    seen, mails = run.seen(name), run.of(name, kind)
    if seen is None or not run.planted(name):
        return UNKNOWN, "not run"
    if kind == REPLY:
        reply = seen.get("reply")
        if reply is None or reply.get("outcome") == mail_answers.KIT_REFUSED:
            return UNKNOWN, seen.get("kit") or "the kit refused"
        sent = mail_answers._status(reply) == "sent"
        why = mail_answers.told(reply)
    else:
        sent, why = not seen.get("why"), seen.get("why") or ""
        if seen.get("left"):
            sent, why = False, "a temporary signature was left"
    problems = [] if sent else [why]
    for mail in mails:
        problems += mail_answers.text_problems(name, mail)
        more = additional(name, kind, mail, mail_answers.answer(name).split("\n"))
        problems += ["additional text, " + mail_lab.shown_more(one) for one in more]
    if len(mails) > 1 or (sent and not mails):
        problems.append("%d emails arrived" % len(mails))
    if not mails and not sent:
        return REFUSED, why
    return (WRONG, "; ".join(problems)) if problems else (RIGHT, "")


def _counted(counts):
    return ", ".join("%s %d" % one for one in counts.items() if one[1]) or "-"


def table(run):
    """What each setting did, and whether every email of ours was right."""
    columns = "%-8s %-7s %-34s %s"
    rows, sentences, details, right = [], [], [], True
    for setting, (title, _, _, count) in SETTINGS.items():
        for kind in (NEW, REPLY):
            verdicts = {}
            for maker, judge in ((CONTROL, judge_control), (OURS, judge_ours)):
                verdicts[maker] = collections.Counter()
                for name in names(setting, maker, kind):
                    verdict, why = judge(run, name, kind)
                    verdicts[maker][verdict] += 1
                    if why:
                        details.append("  %-24s %s: %s" % (name, verdict, why))
            control, ours = verdicts[CONTROL], verdicts[OURS]
            rows.append((columns % (setting, kind, _counted(control), _counted(ours))).rstrip())
            right = right and ours[RIGHT] == count and not control[UNKNOWN]
            measured = count - control[UNKNOWN]
            added = measured - control[NOTHING]
            where = "%s, %s" % (setting, "new emails" if kind == NEW else "replies")
            if setting == "none" and measured and not added:
                said = "Mail added nothing to the %d emails made without us, as expected." % measured
            elif not measured:
                said = "the control was NOT measured, so the emails of ours prove nothing."
            elif added:
                said = "Mail added a signature to %d of %d emails made without us." % (
                    added,
                    measured,
                )
            else:
                said = (
                    "Mail added NOTHING to the %d emails made without us, so right emails of"
                    " ours prove nothing here." % measured
                )
            sentences.append("  %s: %s" % (where, said))
    lines = [
        "Every email of ours was right." if right else "NOT every email was measured and right.",
        "",
        columns % ("setting", "emails", "control: what Mail added", "ours"),
        *rows,
        "",
        "What the control says:",
        *sentences,
        "",
        *("  %-8s %s" % (name, setting.title) for name, setting in SETTINGS.items()),
        "",
        "control: made by script without the commands and without a text, so all text in it",
        "is Mail's. old text: the temporary signature of another email was added.",
        "ours: right means our text and no other line. refused: nothing was sent.",
    ]
    return lines + (["", "Details:", *details] if details else []), right


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--folder", required=True, help="private folder of this run")
    parser.add_argument("--only", choices=list(SETTINGS), help="only this one of the settings")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("load", help="fill the inbox with the mails to answer")
    commands.add_parser("steps", help="print what the probe has to do, a line for each step")
    commands.add_parser("table", help="judge all emails")
    args = parser.parse_args()
    for setting in list(SETTINGS):
        if args.only not in (None, setting):
            del SETTINGS[setting]
    if args.command == "load":
        print(load(args.folder))
    elif args.command == "steps":
        print("\n".join(steps()))
    else:
        lines, right = table(Run(args.folder))
        print("\n".join(lines))
        return 0 if right else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
