#!/usr/bin/env python3
"""Judges what the reader for one mail address answered on a test Mac.

`run-mail-source.sh` lets the reader ask Apple Mail about made-up mails and
collects three things in the folder of the run:

- `truth-STEP.json`: what `mail_lab.py source-truth` says that a reader should
  answer. The made-up server knows it from making the mails.
- the calls: one line of JSON for each call of the reader, with its answer.
- `picks-SIZE.json`: the mails that were read one by one, and their ids.

Nothing here asks Mail or the server. An answer is only ever compared with what
the server knows, never with another answer. The one exception is the read state
in Mail, which is asked for without the reader, before and after its reading.

Needs Python 3.9 or later and nothing outside the standard library.
"""

import argparse
import json
import os
import re
import sys
import unicodedata

ADDRESS = "billing@example.com"
READS = ("messages.list", "messages.get", "mail_address_new")
# The most bytes of a text in one answer, counted as JSON writes them.
TEXT_LIMIT = 256 * 1024
# No single character takes more bytes in JSON.
LONGEST_CHARACTER = 6
FEWEST_PICKS = 20
PICKS_OF_A_KIND = 3
SHOWN_PROBLEMS = 10

# What each step of one inbox size is called in the names of its files and calls.
LIST, LIST_END = "list", "list-end"
GET, GET_END = "get", "get-end"
NEW_BEFORE, NEW_FIRST, NEW_NONE = "new-before", "new-first", "new-none"
NEW_THREE, NEW_LAST = "new-three", "new-last"
OUT, BACK, NUMBERS, CLOSED = "out", "back", "numbers", "closed"
STEPS_WITH_CALLS = (
    LIST, GET, NEW_FIRST, NEW_NONE, NEW_THREE, NEW_LAST, OUT, BACK, NUMBERS, CLOSED,
)


class NotMeasured(Exception):
    """The run says nothing about this case, which is not the same as a pass."""


# ---------------------------------------------------------------------------
# Comparing
# ---------------------------------------------------------------------------


def allowed(truth):
    """The mails that the reader may show, newest first: those in the inbox that
    aren't junk and have our address in To or Cc."""
    mails = [mail for mail in truth["mails"] if mail["ours"] and not mail["junk"]]
    return sorted(mails, key=lambda mail: mail["date"], reverse=True)


def by_number(truth):
    return {mail["number"]: mail for mail in truth["mails"]}


def number_of(item):
    """The number that each made-up mail has at the end of its subject."""
    found = re.search(r" No\. (\d{6,})\Z", item.get("subject") or "")
    return int(found.group(1)) if found else None


def named(number):
    return "mail %06d" % number


def fact_problems(mail, item, read_states=None):
    """How the facts in an answer differ from those of the mail on the server.
    `read_states` are the read states that count as right."""
    expected = {
        "date_ms": mail["date"] * 1000,
        "from": mail["from"],
        "to": mail["to"],
        "cc": mail["cc"],
        "subject": mail["subject"],
        "attachments": len(mail["files"]),
    }
    problems = [
        "%s: %s is %s, not %s"
        % (named(mail["number"]), field, brief(item.get(field)), brief(value))
        for field, value in expected.items()
        if item.get(field) != value
    ]
    states = read_states or {mail["read"]}
    # 0 and 1 are equal to False and True in Python, but aren't read states.
    if not any(item.get("read") is state for state in states):
        problems.append(
            "%s: read is %s, but not on the server" % (named(mail["number"]), item.get("read"))
        )
    return problems


def brief(value):
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= 160 else text[:157] + "..."


def json_bytes(text):
    return len(json.dumps(text, ensure_ascii=False).encode("utf-8", "surrogatepass")) - 2


def text_problem(mail, item):
    """What is wrong with the text of an answer, or None."""
    if item.get("body_state") != mail["state"]:
        return "body_state is %s, not %s" % (brief(item.get("body_state")), mail["state"])
    body = item.get("body")
    if not isinstance(body, str):
        return "there is no text"
    cut = "body" in (item.get("truncated") or ())
    if mail["state"] == "html":
        # Where a page breaks its lines is up to the reader. Its words aren't.
        found, wanted = body.split(), mail["text"].split()
        space, starts = " ", found == wanted[: len(found)]
    else:
        found, wanted = body.replace("\r\n", "\n"), mail["text"]
        if cut:
            # The cut may be inside a line break of two characters.
            found = found[:-1] if found.endswith("\r") else found
        else:
            # Not every way of sending a text keeps the line breaks at its end.
            found, wanted = found.rstrip("\r\n"), wanted.rstrip("\n")
        space, starts = "", wanted.startswith(found)
    if found == wanted:
        return "the text is whole but marked as cut" if cut else None
    if not starts:
        at = next(
            (i for i, pair in enumerate(zip(found, wanted)) if pair[0] != pair[1]),
            min(len(found), len(wanted)),
        )
        around = slice(max(0, at - 10), at + 20)
        return "the text differs at %d: %s instead of %s" % (
            at, brief(space.join(found[around])), brief(space.join(wanted[around])),
        )
    if not cut:
        return "the text ends after %d of %d, and isn't marked as cut" % (len(found), len(wanted))
    if json_bytes(body) <= TEXT_LIMIT - LONGEST_CHARACTER:
        return "the text was cut after only %d bytes" % json_bytes(body)
    return None


def mail_problems(mail, item, read_states=None):
    """Everything wrong with an answer to `messages.get`."""
    problems = fact_problems(mail, item, read_states)
    name = named(mail["number"])
    text = text_problem(mail, item)
    if text:
        problems.append("%s (%s): %s" % (name, mail["kind"], text))

    def files(names):
        # macOS may write an umlaut as a letter and a mark of its own.
        return [unicodedata.normalize("NFC", str(name)) for name in names]

    if files(item.get("attachment_names") or ()) != files(mail["files"]):
        problems.append(
            "%s: the files are %s, not %s"
            % (name, brief(item.get("attachment_names")), brief(mail["files"]))
        )
    others = [part for part in item.get("truncated") or () if part != "body"]
    if others:
        problems.append("%s: %s marked as cut" % (name, brief(others)))
    return problems


def list_problems(before, after, items):
    """Compare the items of all pages with the inbox that the server had before
    and after them."""
    wanted = allowed(before)
    if [mail["number"] for mail in wanted] != [mail["number"] for mail in allowed(after)]:
        raise NotMeasured("the inbox changed on the server while it was listed")
    every, later = by_number(before), by_number(after)
    problems, seen, last = [], set(), None
    for item in items:
        mail = every.get(number_of(item))
        if mail is None:
            problems.append("no mail in the server's inbox: %s" % brief(item.get("subject")))
            continue
        name = named(mail["number"])
        if mail["number"] in seen:
            problems.append("%s is listed twice" % name)
            continue
        seen.add(mail["number"])
        if not mail["ours"]:
            problems.append("%s is listed, but isn't to our address" % name)
        elif mail["junk"]:
            problems.append("%s is listed, but is junk" % name)
        if last is not None and mail["date"] > last["date"]:
            problems.append("%s is listed after the older %s" % (name, named(last["number"])))
        last = mail
        problems += fact_problems(mail, item, {mail["read"], later[mail["number"]]["read"]})
        if item.get("truncated") != []:
            problems.append("%s: something is marked as cut" % name)
    problems += [
        "%s is missing" % named(mail["number"]) for mail in wanted if mail["number"] not in seen
    ]
    return problems


def read_state_problems(before, after, mail_before, mail_after):
    """Whether reading left the read state of a mail alone. `before` and `after`
    are the mail on the server, the other two what Mail itself says."""
    name = named(before["number"])
    if not isinstance(mail_before, bool) or not isinstance(mail_after, bool):
        raise NotMeasured("Mail doesn't say whether %s is read" % name)
    problems = []
    if mail_before != mail_after:
        problems.append("%s: read in Mail was %s, is %s" % (name, mail_before, mail_after))
    if before["read"] != after["read"]:
        problems.append(
            "%s: read on the server was %s, is %s" % (name, before["read"], after["read"])
        )
    return problems


# ---------------------------------------------------------------------------
# The mails to read one by one
# ---------------------------------------------------------------------------


def pick(truth, items):
    """Choose mails of every kind: of each a read one, an unread one and one with
    our address in Cc, as far as there are such mails.

    The ids come from the list, because only the reader knows them. A mail that
    isn't in the list is chosen all the same and then counts as not measured.
    """
    ids = {number_of(item): item.get("id") for item in items}
    chosen = []
    for kind in truth["kinds"]:
        mails = [mail for mail in allowed(truth) if mail["kind"] == kind]
        tests = (
            lambda mail: mail["read"],
            lambda mail: not mail["read"],
            lambda mail: mail["cc"],
        )
        first = [next((mail for mail in mails if test(mail)), None) for test in tests]
        numbers = [mail["number"] for mail in first + mails if mail]
        chosen += list(dict.fromkeys(numbers))[:PICKS_OF_A_KIND]
    known = by_number(truth)
    return [
        {"number": number, "id": ids.get(number), "message_id": known[number]["message_id"]}
        for number in chosen
    ]


def newest(picks, truth):
    """The number of the newest of the chosen mails."""
    known = by_number(truth)
    return max((mail["number"] for mail in picks), key=lambda number: known[number]["date"])


# ---------------------------------------------------------------------------
# The cases
# ---------------------------------------------------------------------------


class Evidence:
    """What one run collected about one size of the inbox."""

    def __init__(self, size, truths, calls, picks):
        self.size = size
        self.truths = truths
        self.lines = calls
        self.picks = picks

    def truth(self, step):
        found = self.truths.get("%s-%s" % (self.size, step))
        if found is None:
            raise NotMeasured("the server's side of the step %s is missing" % step)
        return found

    def calls(self, step, *operations):
        """The calls of a step, which must have been made."""
        label = "%s-%s" % (self.size, step)
        found = [
            line
            for line in self.lines
            if line["label"] == label and line["operation"] in (operations or READS)
        ]
        if not found:
            raise NotMeasured("the step %s has no calls" % step)
        return found

    def chosen(self):
        if not self.picks:
            raise NotMeasured("no mails were chosen")
        missing = [mail["number"] for mail in self.picks if not mail["id"]]
        if missing:
            raise NotMeasured("the list has no id of %s" % named(missing[0]))
        return self.picks


def pages(calls):
    """The items of all pages, which must hang together from first to last."""
    items, cursor = [], None
    for number, call in enumerate(calls, 1):
        answer = call["answer"]
        if not isinstance(answer.get("items"), list):
            return items, ["page %d failed: %s" % (number, brief(answer))]
        if call["input"].get("cursor") != cursor:
            raise NotMeasured("page %d doesn't follow the one before" % number)
        items += answer["items"]
        cursor = answer.get("next_cursor")
        if cursor is None and number < len(calls):
            raise NotMeasured("there are calls after the last page")
    return items, [] if cursor is None else ["the last page was not reached"]


def got(calls, mail, truth, read_states=None):
    """Judge the one answer about a chosen mail. Also says if its id is new."""
    found = [call for call in calls if call["input"].get("id") == mail["id"]]
    if len(found) != 1:
        raise NotMeasured("%s was read %d times" % (named(mail["number"]), len(found)))
    expected = by_number(truth).get(mail["number"])
    if expected is None:
        raise NotMeasured("the server's inbox doesn't have %s" % named(mail["number"]))
    item = found[0]["answer"].get("item")
    if not isinstance(item, dict):
        return ["%s: %s" % (named(mail["number"]), brief(found[0]["answer"]))], False
    return mail_problems(expected, item, read_states), item.get("id") != mail["id"]


def case_list(run):
    calls = run.calls(LIST, "messages.list")
    items, problems = pages(calls)
    truth = run.truth(LIST)
    problems += list_problems(truth, run.truth(LIST_END), items)
    others = len(truth["mails"]) - len(allowed(truth))
    if not allowed(truth) or not others:
        raise NotMeasured("the inbox needs mails to our address and others")
    return problems, "%d of %d mails, %d pages" % (len(items), len(truth["mails"]), len(calls)), calls


def case_get(run):
    picks, before, after = run.chosen(), run.truth(GET), run.truth(GET_END)
    calls = run.calls(GET, "messages.get")
    states = [
        run.calls(step, "read-state")[0]["answer"] for step in ("read-before", "read-after")
    ]
    old, new, problems = by_number(before), by_number(after), []
    for mail in picks:
        problems += got(calls, mail, before)[0]
        number = mail["number"]
        if number not in new:
            raise NotMeasured("%s left the server's inbox" % named(number))
        in_mail = [state.get(mail["message_id"]) for state in states]
        problems += read_state_problems(old[number], new[number], *in_mail)
    kinds = {old[mail["number"]]["kind"] for mail in picks}
    unread = sum(not old[mail["number"]]["read"] for mail in picks)
    if len(picks) < FEWEST_PICKS:
        raise NotMeasured("only %d mails were read" % len(picks))
    if kinds != set(before["kinds"]):
        raise NotMeasured("not every kind was read: %s" % ", ".join(sorted(kinds)))
    if not 0 < unread < len(picks):
        raise NotMeasured("the mails must be both read and unread")
    return problems, "%d mails, %d kinds, %d unread" % (len(picks), len(kinds), unread), calls


def counted(calls):
    """The new mails that a check found, over all calls it took."""
    problems, total, cursor = [], 0, None
    for number, call in enumerate(calls):
        answer = call["answer"]
        if number and call["input"].get("cursor") != cursor:
            raise NotMeasured("a call doesn't follow the one before")
        cursor, count = answer.get("cursor"), answer.get("count")
        if not isinstance(cursor, str) or not cursor or type(count) is not int:
            return None, None, ["a check failed: %s" % brief(answer)]
        if answer.get("address") != ADDRESS or "reset" in answer:
            problems.append("a check answered %s" % brief(answer))
        total += count
        if answer.get("more") is not (number < len(calls) - 1):
            problems.append("a check ended before everything was looked at")
    return total, cursor, problems


def case_new(run):
    before, after = by_number(run.truth(NEW_BEFORE)), by_number(run.truth(NEW_THREE))
    added = [mail for number, mail in after.items() if number not in before]
    ours = [mail for mail in added if mail["ours"] and not mail["junk"]]
    if len(added) != 3 or len(ours) != 2 or set(before) - set(after):
        raise NotMeasured("the server didn't add three mails, two of them to our address")
    problems, totals, every, last = [], [], [], None
    for step, wanted in ((NEW_FIRST, 0), (NEW_NONE, 0), (NEW_THREE, 2), (NEW_LAST, 0)):
        calls = run.calls(step, "mail_address_new")
        if calls[0]["input"].get("cursor") != last:
            raise NotMeasured("the step %s didn't begin with the cursor before" % step)
        total, last, wrong = counted(calls)
        problems += wrong
        if total != wanted:
            problems.append("%s: counted %s instead of %d" % (step, total, wanted))
        totals.append(str(total))
        every += calls
        if last is None:
            break
    return problems, "counted %s" % ", ".join(totals), every


def moved_mail(run):
    picks = run.chosen()
    number = newest(picks, run.truth(LIST))
    return next(mail for mail in picks if mail["number"] == number)


def case_out(run):
    mail, truth = moved_mail(run), run.truth(OUT)
    if mail["number"] not in by_number(run.truth(NEW_THREE)) or mail["number"] in by_number(truth):
        raise NotMeasured("the server didn't move the mail out of the inbox")
    reads, listed = run.calls(OUT, "messages.get"), run.calls(OUT, "messages.list")
    if [call["input"].get("id") for call in reads] != [mail["id"]]:
        raise NotMeasured("the moved mail was not asked for")
    problems = []
    if reads[0]["answer"] != {"outcome": "mail_not_found"}:
        problems.append("the moved mail: %s" % brief(reads[0]["answer"]))
    items, wrong = pages(listed)
    problems += wrong + list_problems(truth, truth, items)
    return problems, "%d mails, %d pages" % (len(items), len(listed)), reads + listed


def case_back(run):
    mail, truth = moved_mail(run), run.truth(BACK)
    was, now = by_number(run.truth(NEW_THREE)), by_number(truth)
    if mail["number"] not in now or now[mail["number"]]["uid"] == was[mail["number"]]["uid"]:
        raise NotMeasured("the server didn't move the mail back")
    calls = run.calls(BACK, "messages.get")
    problems, renamed = got(calls, mail, truth)
    return problems, "found by its old id" + (", has a new one" if renamed else ""), calls


def case_numbers(run):
    picks, truth = run.chosen(), run.truth(NUMBERS)
    was, now = by_number(run.truth(BACK)), by_number(truth)
    if truth["validity"] == run.truth(BACK)["validity"] or any(
        was[number]["uid"] == now[number]["uid"] for number in was if number in now
    ):
        raise NotMeasured("the server didn't give every mail a new number")
    calls = run.calls(NUMBERS, "messages.get")
    problems, renamed = [], 0
    for mail in picks:
        wrong, other = got(calls, mail, truth)
        problems += wrong
        renamed += other
    return problems, "%d old ids, %d mails have a new one" % (len(picks), renamed), calls


def case_closed(run):
    calls = run.calls(CLOSED)
    if [call["operation"] for call in calls] != list(READS):
        raise NotMeasured("not all three calls were made")
    problems = [
        "%s: %s" % (call["operation"], brief(call["answer"]))
        for call in calls
        if (call["answer"].get("outcome"), call["answer"].get("reason"))
        != ("mail_unavailable", "not_running")
    ]
    runs = run.calls(CLOSED, "mail-process")[-1]["answer"].get("runs")
    if not isinstance(runs, bool):
        raise NotMeasured("nobody looked whether Mail stayed closed")
    if runs:
        problems.append("Mail was started")
    return problems, "3 calls, Mail %s" % ("RUNS" if runs else "stayed closed"), calls


def case_pauses(run):
    calls = [call for step in STEPS_WITH_CALLS for call in run.calls(step)]
    if any(type(call.get("pauses")) is not int for call in calls):
        raise NotMeasured("a call doesn't say how many pauses there were")
    paused = [call for call in calls if call["pauses"]]
    problems = ["%s in %s: a pause" % (call["operation"], call["label"]) for call in paused]
    return problems, "%d calls" % len(calls), calls


CASES = (
    ("all pages of the list", case_list),
    ("single mails", case_get),
    ("new mail", case_new),
    ("a mail moved out", case_out),
    ("and back", case_back),
    ("new numbers on the server", case_numbers),
    ("Mail is closed", case_closed),
    ("no pause", case_pauses),
)
PASSED, FAILED, NOT_MEASURED = "passed", "FAILED", "NOT MEASURED"


def judge(run):
    """One row for each case: name, result, numbers, slowest call, problems."""
    rows = []
    for name, case in CASES:
        try:
            problems, numbers, calls = case(run)
            slowest = max(call["ms"] for call in calls) / 1000
            result = FAILED if problems else PASSED
            rows.append((name, result, numbers, "%.1f s" % slowest, problems))
        except NotMeasured as reason:
            rows.append((name, NOT_MEASURED, "-", "-", [str(reason)]))
        except (AttributeError, KeyError, TypeError, ValueError) as error:
            # An answer of another form than expected must never end the table.
            reason = "the answers can't be read: %s %s" % (type(error).__name__, error)
            rows.append((name, FAILED, "-", "-", [reason]))
    return rows


def table(runs):
    """The lines of the table, and whether every case passed."""
    layout = "%6s  %-26s %-13s %-38s %12s"
    lines, details, rows = [layout % ("mails", "case", "result", "numbers", "slowest call")], [], []
    for run in runs:
        for name, result, numbers, slowest, problems in judge(run):
            rows.append(result)
            lines.append(layout % (run.size, name, result, numbers, slowest))
            if problems:
                details.append("%s mails, %s: %d problems" % (run.size, name, len(problems)))
                details += ["  " + problem for problem in problems[:SHOWN_PROBLEMS]]
                if len(problems) > SHOWN_PROBLEMS:
                    details.append("  and %d more" % (len(problems) - SHOWN_PROBLEMS))
    passed = rows.count(PASSED)
    lines.append("%d of %d cases passed" % (passed, len(rows)))
    return lines + ([""] + details if details else []), bool(rows) and passed == len(rows)


# ---------------------------------------------------------------------------
# Files
# ---------------------------------------------------------------------------


def read_json(path):
    try:
        with open(path, encoding="utf-8") as file:
            return json.load(file)
    except (OSError, ValueError):
        return None


def read_calls(path):
    """The calls, without a last line that was cut off when the run ended."""
    try:
        with open(path, encoding="utf-8") as file:
            lines = file.read().split("\n")
    except OSError:
        return []
    calls = []
    for line in lines:
        try:
            call = json.loads(line)
        except ValueError:
            continue
        if isinstance(call, dict) and {"label", "operation"} <= set(call):
            calls.append(call)
    return calls


def collect(folder, calls, size):
    truths = {}
    for name in os.listdir(folder):
        step = re.fullmatch(r"truth-(%s-.+)\.json" % re.escape(size), name)
        if step:
            truths[step.group(1)] = read_json(os.path.join(folder, name))
    picks = read_json(os.path.join(folder, "picks-%s.json" % size))
    return Evidence(size, truths, calls, picks)


def last_cursor(calls, label):
    """The cursor that the last check of a step left for the next one."""
    answers = [call["answer"] for call in calls if call["label"] == label]
    return (answers[-1].get("cursor") if answers else None) or ""


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--folder", required=True, help="private folder of the run")
    parser.add_argument("--calls", required=True, help="the file with the calls")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("pick", help="choose the mails to read one by one").add_argument("size")
    chosen = commands.add_parser("picked", help="print one thing of every chosen mail")
    chosen.add_argument("what", choices=("id", "number", "message_id"))
    chosen.add_argument("size")
    one = commands.add_parser("newest", help="print one thing of the newest chosen mail")
    one.add_argument("what", choices=("id", "number"))
    one.add_argument("size")
    commands.add_parser("cursor", help="print the cursor a step left").add_argument("label")
    commands.add_parser("table", help="print the table").add_argument("sizes", nargs="+")
    args = parser.parse_args()
    calls = read_calls(args.calls)
    if args.command == "cursor":
        print(last_cursor(calls, args.label))
        return 0
    if args.command == "table":
        lines, passed = table([collect(args.folder, calls, size) for size in args.sizes])
        print("\n".join(lines))
        return 0 if passed else 1
    run = collect(args.folder, calls, args.size)
    try:
        if args.command == "pick":
            picks = pick(run.truth(LIST_END), pages(run.calls(LIST, "messages.list"))[0])
            with open(
                os.path.join(args.folder, "picks-%s.json" % args.size), "w", encoding="utf-8"
            ) as file:
                json.dump(picks, file)
            return 0
        if args.command == "newest":
            print(moved_mail(run)[args.what])
        else:
            print("\n".join(str(mail[args.what]) for mail in run.chosen()))
    except NotMeasured as reason:
        print("not possible: %s" % reason, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
