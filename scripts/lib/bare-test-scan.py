#!/usr/bin/env python3
"""Refuse a bare `[[ … ]]` or `(( … ))` that stands where a guard should.

macOS runs scripts with bash 3.2. There `set -e` ignores a false `[[ … ]]` or
`(( … ))`: the script goes on as if the check had passed. Bash 4.1 and later
stop. So the same line guards a release on the Linux build server and guards
nothing on a Mac. A guard has to say what happens: `[[ … ]] || exit 1`.

A test whose answer goes somewhere is fine: a condition, the left side of `&&`
or `||`, or the last command of a function, a subshell or a whole script, whose
status the caller sees. So is arithmetic that only assigns.

This reads every tracked shell script, the scripts that they write with a here
document, and the bash steps of the workflows. It parses the shell grammar as
far as it needs to, and refuses a file that it can't follow rather than skip it.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path
from typing import List, NamedTuple, Optional, Set, Tuple

SHEBANG = re.compile(r"#!.*\b(?:bash|sh)\b")
# A here document can also be the rest of a script whose first line comes from
# elsewhere. Then it begins with its own `set -e`.
WRITTEN_SCRIPT = re.compile(r"#!.*\b(?:bash|sh)\b|set -[a-z]*e")
# The next command passes the status on itself.
USES_STATUS = re.compile(r"""(?:exit |return |[A-Za-z_]\w*=)"?\$\?""")
# `x = 1`, `x += 1` and `x++` change something, unlike `x == 1` and `x <= 1`.
ASSIGNS = re.compile(r"(?<![=!<>])=(?!=)|\+\+|--")
OPERATORS = (";;&", ";;", ";&", "&&", "||", "|&", ";", "&", "|", "(", ")", "\n")
ENDS_COMMAND = {";;&", ";;", ";&", "&&", "||", "|&", ";", "&", "|", ")", "\n", ""}


class Unreadable(Exception):
    def __init__(self, at: int, what: str):
        super().__init__(what)
        self.at = at


class Parser:
    """One script. Positions are indexes into its text."""

    def __init__(self, text: str):
        self.text = text
        self.at = 0
        self.found: List[int] = []
        # Here documents whose bodies follow the current line.
        self.waiting: List[Tuple[str, bool, bool]] = []
        # Bodies that are scripts, with where each starts.
        self.scripts: List[Tuple[int, str]] = []

    # Characters and words

    def blanks(self) -> None:
        text = self.text
        while self.at < len(text):
            if text[self.at] in " \t\r":
                self.at += 1
            elif text.startswith("\\\n", self.at):
                self.at += 2
            elif text[self.at] == "#":
                end = text.find("\n", self.at)
                self.at = len(text) if end < 0 else end
            else:
                return

    def operator(self) -> str:
        """The operator that comes next, or an empty text."""
        self.blanks()
        for operator in OPERATORS:
            if self.text.startswith(operator, self.at):
                return operator
        return ""

    def take(self, operator: str) -> None:
        self.at += len(operator)
        if operator == "\n":
            self.here_documents()

    def newlines(self) -> None:
        while self.operator() == "\n":
            self.take("\n")

    def here_documents(self) -> None:
        for end_word, quoted, tabs in self.waiting:
            start, lines = self.at, []
            while True:
                if self.at >= len(self.text):
                    raise Unreadable(start, f"no end of the here document {end_word}")
                end = self.text.find("\n", self.at)
                end = len(self.text) if end < 0 else end
                line = self.text[self.at : end]
                self.at = min(end + 1, len(self.text))
                if (line.lstrip("\t") if tabs else line) == end_word:
                    break
                lines.append(line)
            body = "\n".join(lines) + "\n"
            if WRITTEN_SCRIPT.match(body):
                if not quoted:
                    body = re.sub(r"\\([$`\\])", r"\1", body)
                self.scripts.append((start, body))
        self.waiting = []

    def quoted(self) -> None:
        """Pass a text in double quotes; the position is on the first quote."""
        start = self.at
        self.at += 1
        while self.at < len(self.text):
            c = self.text[self.at]
            if c == '"':
                self.at += 1
                return
            if c == "\\":
                self.at += 2
            elif c in "$`":
                self.expansion(in_quotes=True)
            else:
                self.at += 1
        raise Unreadable(start, "no end of the quoted text")

    def until(self, end: str, in_quotes: bool = False) -> None:
        """Pass everything up to `end`, which quotes and brackets can hide.
        Inside double quotes a single quote is an ordinary character."""
        start = self.at
        while self.at < len(self.text):
            if self.text.startswith(end, self.at):
                self.at += len(end)
                return
            c = self.text[self.at]
            if c == "'" and not in_quotes:
                self.single()
            elif c == '"':
                self.quoted()
            elif c in "$`":
                self.expansion()
            elif c == "\\":
                self.at += 2
            elif c == "(":
                self.at += 1
                self.until(")")
            else:
                self.at += 1
        raise Unreadable(start, f"no {end}")

    def single(self) -> None:
        end = self.text.find("'", self.at + 1)
        if end < 0:
            raise Unreadable(self.at, "no end of the quoted text")
        self.at = end + 1

    def expansion(self, in_quotes: bool = False) -> None:
        """Pass `$x`, `${…}`, `$(…)`, `$((…))`, `$'…'` or a text in backquotes."""
        text, start = self.text, self.at
        if text[start] == "`":
            end = start + 1
            while end < len(text) and text[end] != "`":
                end += 2 if text[end] == "\\" else 1
            self.at = end + 1
        elif text.startswith("$((", start):
            self.at += 3
            self.until("))")
        elif text.startswith("$(", start):
            self.at += 2
            self.commands_until_bracket()
        elif text.startswith("${", start):
            self.at += 2
            self.until("}", in_quotes)
        elif text.startswith("$'", start):
            end = start + 2
            while end < len(text) and text[end] != "'":
                end += 2 if text[end] == "\\" else 1
            self.at = end + 1
        else:
            self.at += 1

    def commands_until_bracket(self) -> None:
        """Pass the commands of a subshell or a substitution. The last one's
        status is the status of the whole, which `set -e` does see."""
        start = self.at
        self.commands({")"})
        if self.operator() != ")":
            raise Unreadable(start, "no end of the commands in brackets")
        self.at += 1

    def word(self) -> str:
        """Pass one word and return it as written."""
        self.blanks()
        start = self.at
        while self.at < len(self.text):
            c = self.text[self.at]
            if c in " \t\r\n;&|)":
                break
            if c == "(":
                # The values of an array.
                if self.at > start and self.text[self.at - 1] == "=":
                    self.at += 1
                    self.newlines()
                    while self.operator() != ")":
                        self.word_or_fail()
                        self.newlines()
                    self.at += 1
                    continue
                break
            if c in "<>" and self.text.startswith("(", self.at + 1):
                self.at += 2
                self.commands_until_bracket()
            elif c in "<>":
                if self.at == start:
                    self.redirection()
                break
            elif c == "'":
                self.single()
            elif c == '"':
                self.quoted()
            elif c in "$`":
                self.expansion()
            elif c == "\\":
                self.at += 2
            else:
                self.at += 1
        return self.text[start : self.at]

    def word_or_fail(self) -> str:
        start = self.at
        word = self.word()
        if self.at == start:
            raise Unreadable(start, "expected a word")
        return word

    def redirection(self) -> None:
        text = self.text
        if text.startswith("<<", self.at) and not text.startswith("<<<", self.at):
            tabs = text.startswith("<<-", self.at)
            self.at += 3 if tabs else 2
            word = self.word_or_fail()
            end_word = re.sub(r"""['"\\]""", "", word)
            self.waiting.append((end_word, end_word != word, tabs))
            return
        while self.at < len(text) and text[self.at] in "<>&|":
            self.at += 1

    def peek_word(self) -> str:
        """The plain word that comes next, such as `then`, without passing it."""
        self.blanks()
        found = re.compile(r"[A-Za-z_][\w.:-]*|[{}!]|\[\[").match(self.text, self.at)
        if not found:
            return ""
        end = found.end()
        if end < len(self.text) and self.text[end] not in " \t\r\n;&|()<>":
            return ""
        return found[0]

    # Commands. Each of these returns the bare tests whose status is also the
    # status of what was read. Whoever comes next decides whether it is lost.

    def commands(self, ends: Set[str]) -> List[int]:
        """Read up to one of `ends`, or the whole script when there is none."""
        last: List[int] = []
        while True:
            self.newlines()
            if (self.operator() or self.peek_word() or None) in ends:
                return last
            if self.at >= len(self.text):
                if ends:
                    raise Unreadable(self.at, f"expected one of {sorted(ends)}")
                return last
            if not USES_STATUS.match(self.text, self.at):
                self.found += last
            last = self.and_or()
            operator = self.operator()
            if operator == "&":
                last = []
            if operator in (";", "&", "\n"):
                self.take(operator)
            elif operator and operator not in ends:
                raise Unreadable(self.at, f"unexpected {operator!r}")

    def and_or(self) -> List[int]:
        last = self.pipeline()
        while self.operator() in ("&&", "||"):
            self.take(self.operator())
            self.newlines()
            last = self.pipeline()
        return last

    def pipeline(self) -> List[int]:
        while self.peek_word() in ("!", "time"):
            self.word()
        last = self.command()
        while self.operator() in ("|", "|&"):
            self.take(self.operator())
            self.newlines()
            self.command()
            last = []
        return last

    def expect(self, word: str) -> None:
        self.newlines()
        if self.peek_word() != word:
            raise Unreadable(self.at, f"expected {word}")
        self.word()

    def command(self) -> List[int]:
        word, start = self.peek_word(), self.at
        if self.text.startswith("((", self.at):
            self.at += 2
            self.until("))")
            last = [] if ASSIGNS.search(self.text[start : self.at]) else [start]
        elif self.text.startswith("(", self.at):
            self.at += 1
            self.commands_until_bracket()
            last = []
        elif word == "[[":
            self.at += 2
            self.test()
            last = [start]
        elif word == "{":
            self.at += 1
            last = self.commands({"}"})
            self.at += 1
        elif word == "if":
            last = self.condition()
        elif word in ("while", "until"):
            self.word()
            self.commands({"do"})
            last = self.body()
        elif word in ("for", "select"):
            self.word()
            self.blanks()
            if self.text.startswith("((", self.at):
                self.at += 2
                self.until("))")
            while self.operator() == "":
                self.word_or_fail()
            if self.operator() == ";":
                self.take(";")
            self.newlines()
            last = self.body()
        elif word == "case":
            last = self.case()
        elif word == "function":
            self.word()
            self.word_or_fail()
            return self.function()
        else:
            return self.simple()
        # Redirections of the whole.
        while self.operator() == "":
            if self.at >= len(self.text):
                break
            self.word_or_fail()
        return last

    def test(self) -> None:
        start = self.at
        while self.at < len(self.text):
            if re.compile(r"\s\]\](?=[\s;&|)<>]|$)").match(self.text, self.at):
                self.at += 3
                return
            c = self.text[self.at]
            if c == "'":
                self.single()
            elif c == '"':
                self.quoted()
            elif c in "$`":
                self.expansion()
            elif c == "\\":
                self.at += 2
            else:
                self.at += 1
        raise Unreadable(start, "no ]]")

    def condition(self) -> List[int]:
        last: List[int] = []
        self.word()
        self.commands({"then"})
        self.expect("then")
        while True:
            last += self.commands({"elif", "else", "fi"})
            word = self.peek_word()
            self.word()
            if word == "fi":
                return last
            if word == "elif":
                self.commands({"then"})
                self.expect("then")

    def body(self) -> List[int]:
        """The body of a loop. Only the last round's status leaves the loop, so
        a test at the end of the body guards nothing either."""
        self.expect("do")
        self.found += self.commands({"done"})
        self.expect("done")
        return []

    def case(self) -> List[int]:
        last: List[int] = []
        self.word()
        self.word_or_fail()
        self.expect("in")
        while True:
            self.newlines()
            if self.peek_word() == "esac":
                self.word()
                return last
            if self.operator() == "(":
                self.take("(")
            self.word_or_fail()
            while self.operator() == "|":
                self.take("|")
                self.word_or_fail()
            if self.operator() != ")":
                raise Unreadable(self.at, "expected the end of a pattern")
            self.at += 1
            last += self.commands({";;", ";&", ";;&", "esac"})
            if self.operator() in (";;", ";&", ";;&"):
                self.take(self.operator())

    def function(self) -> List[int]:
        """The name was passed. The caller sees the status of the body."""
        if self.operator() == "(":
            self.take("(")
            if self.operator() != ")":
                raise Unreadable(self.at, "expected )")
            self.at += 1
        self.newlines()
        self.command()
        return []

    def simple(self) -> List[int]:
        start = self.at
        first = True
        while True:
            operator = self.operator()
            if operator == "(" and not first:
                return self.function()
            if operator in ENDS_COMMAND and operator:
                break
            if self.at >= len(self.text):
                break
            self.word_or_fail()
            first = False
        if self.at == start:
            raise Unreadable(start, "expected a command")
        return []


class Problem(NamedTuple):
    line: int
    what: str


def check(text: str, first_line: int = 1) -> List[Problem]:
    """What is wrong with one script, whose text starts at `first_line`."""

    def line_of(at: int) -> int:
        return first_line + text.count("\n", 0, at)

    parser = Parser(text)
    try:
        parser.commands(set())
    except Unreadable as error:
        return [Problem(line_of(error.at), f"this scan can't follow the script: {error}")]
    except (IndexError, RecursionError) as error:
        return [Problem(line_of(parser.at), f"this scan can't follow the script: {error!r}")]
    lines = text.splitlines()
    problems = [
        Problem(
            line_of(at),
            "bash 3.2 on a Mac goes on when this is false; write `|| exit 1` behind it: "
            + lines[text.count("\n", 0, at)].strip(),
        )
        for at in parser.found
    ]
    for at, script in parser.scripts:
        problems += check(script, line_of(at))
    return sorted(problems)


STEP_START = re.compile(r"^(\s*)-\s")
KEY = re.compile(r"^(\s*)(?:-\s+)?(run|shell):\s*(.*)$")
RUNNER = re.compile(r"^\s+(?:- )?(?:runs-on|runner):\s*([\w.-]+)\s*$", re.MULTILINE)
DEFAULT_SHELL = re.compile(r"^(\s+)run:\s*$\n(?:\1\s+.*\n)*?\1\s+shell:\s*(\S+)", re.MULTILINE)


def bash_steps(workflow: str) -> List[Tuple[int, str]]:
    """The first line and the text of each step that runs in bash.

    A step without a shell runs in the default that its job names. Without one
    it runs in bash on Linux and macOS, and in PowerShell on Windows.
    """
    lines = workflow.splitlines()
    steps: List[List[Optional[object]]] = []
    default, step = "bash", None
    index = 0
    while index < len(lines):
        line = lines[index]
        if STEP_START.match(line):
            step = [None, 0, ""]
            steps.append(step)
        elif re.match(r"^  \S.*:\s*$", line):
            # A job, or a part of the workflow above the jobs.
            step, default = None, "bash"
            job = re.split(r"(?m)^  \S", "\n".join(lines[index + 1 :]) + "\n", maxsplit=1)[0]
            named = DEFAULT_SHELL.search(job)
            runners = RUNNER.findall(job)
            if named:
                default = named[2]
            elif runners and all(runner.startswith("windows") for runner in runners):
                default = "pwsh"
        key = KEY.match(line)
        index += 1
        if step is None or not key:
            continue
        if key[2] == "shell":
            step[0] = key[3].split()[0]
            continue
        if step[0] is None:
            step[0] = default
        if not re.match(r"[|>]", key[3]):
            step[1], step[2] = index, key[3]
            continue
        inside = len(key[1]) + 1
        start = index
        while index < len(lines) and (
            not lines[index].strip() or len(lines[index]) - len(lines[index].lstrip()) >= inside
        ):
            index += 1
        step[1], step[2] = start + 1, "\n".join(lines[start:index]) + "\n"
    return [(line, text) for shell, line, text in steps if text and shell in ("bash", "sh")]


def main(root: Path) -> int:
    listed = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True,
        stdout=subprocess.PIPE,
    ).stdout.decode()
    scripts = steps = 0
    failed = False
    for name in sorted(filter(None, listed.split("\0"))):
        path = root / name
        if not path.is_file():
            continue
        workflow = name.startswith(".github/workflows/") and path.suffix in (".yml", ".yaml")
        if workflow:
            pieces = bash_steps(path.read_text("utf-8"))
            steps += len(pieces)
        else:
            if path.suffix not in ("", ".sh", ".bash"):
                continue
            text = path.read_bytes().decode("utf-8", "replace")
            if path.suffix == "" and not SHEBANG.match(text.partition("\n")[0]):
                continue
            pieces = [(1, text)]
            scripts += 1
        for first_line, text in pieces:
            for problem in check(text, first_line):
                failed = True
                print(f"{name}:{problem.line}: {problem.what}", file=sys.stderr)
    # An empty scan would look the same as a clean one.
    if not scripts:
        print("error: found no shell script to check", file=sys.stderr)
        return 1
    if failed:
        return 1
    print(f"bare tests: read {scripts} shell scripts and {steps} workflow steps")
    return 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()))
