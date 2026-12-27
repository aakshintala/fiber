"""The stopping rule every model, harness and tool setup shares.

A harness adapter wraps its in-container session in :class:`Session` and
hands it to :func:`drive`. The adapter never decides on its own whether to
send another turn.
"""

from __future__ import annotations

import re
import time
from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from typing import Protocol

# Every task's visible check is this command. It prints exactly one of the two
# lines on every exit, so the result is found even when a code mode script ran
# the check.
CHECK_COMMAND = "eval-check"
PASS_LINE = "EVAL_CHECK: PASS"
FAIL_LINE = "EVAL_CHECK: FAIL"

KEEP_GOING_TEXT = "Keep going."
MAX_KEEP_GOING = 3


# Words that may stand before the command they run.
_BEFORE_COMMAND = frozenset(
    ("!", "{", "if", "then", "elif", "else", "while", "until", "do")
    + ("env", "time", "timeout", "bash", "sh")
)
_ASSIGNMENT = re.compile(r"[A-Za-z_]\w*=")
_HEREDOC = re.compile(r"<<(?!<)-?[ \t]*([\\'\"]?)([\w.-]+)\1")
_SUBSTITUTION = re.compile(r"\$\(((?:[^()]|\([^()]*\))*)\)|`([^`]*)`")
# One piece of a shell command line: the first group that matches names it.
_SHELL = re.compile(
    r"""(?P<comment>(?<![^\s;&|()])\#[^\n]*)"""
    r"""|'(?P<single>[^']*)'"""
    r"""|"(?P<double>(?:\\.|[^"\\])*)\""""
    r"""|\\(?P<escaped>.)"""
    r"""|(?P<redirect>&>>?|[<>]+[&|]?)"""
    r"""|(?P<end>[;&|()\n`])"""
    r"""|(?P<space>[ \t\r]+)"""
    r"""|(?P<plain>.)""",
    re.DOTALL,
)
# A JavaScript comment (skipped, so its apostrophes open no string) or string.
_SCRIPT = re.compile(
    r"""//[^\n]*|/\*.*?\*/"""
    r"""|(["'`])((?:\\.|(?!\1)[^\\])*)\1""",
    re.DOTALL,
)


def _simple_commands(line: str) -> Iterator[list[str]]:
    """The words of each command the shell line runs, without redirections."""
    words: list[str] = []
    word: str | None = None
    redirected = False
    heredocs: list[str] = []
    at = 0
    while at <= len(line):
        match = _SHELL.match(line, at)
        kind = match.lastgroup if match else "end"
        text = match[kind] if match else ""
        heredoc = _HEREDOC.match(line, at) if kind == "redirect" else None
        if heredoc:
            heredocs.append(heredoc[2])
            match, text = heredoc, ""
        at = match.end() if match else at + 1
        if kind in ("single", "double", "escaped", "plain"):
            if kind == "double":
                for inner in _SUBSTITUTION.finditer(text):
                    yield from _simple_commands(inner[1] or inner[2] or "")
            word = (word or "") + text
            continue
        if word is not None:
            # A redirection's target, or the descriptor before one, is no word.
            if not redirected and not (kind == "redirect" and word.isdigit()):
                words.append(word)
            word, redirected = None, False
        if kind == "redirect":
            redirected = heredoc is None
        elif kind == "end":
            if words:
                yield words
            words, redirected = [], False
            # A here-document's body is text, not commands.
            while text == "\n" and heredocs:
                body = re.compile(
                    rf"^\t*{re.escape(heredocs.pop(0))}$", re.MULTILINE
                ).search(line, at)
                at = body.end() + 1 if body else len(line)


def _shell_runs_check(line: str) -> bool:
    """Whether the check is a command the shell line runs, not an argument."""
    for words in _simple_commands(line):
        wrapper = None
        for index, word in enumerate(words):
            name = word.rsplit("/", 1)[-1]
            if name == CHECK_COMMAND:
                return True
            if wrapper in ("bash", "sh") and re.fullmatch(r"-[a-z]*c", word):
                if any(map(_shell_runs_check, words[index + 1 : index + 2])):
                    return True
                break
            if name in _BEFORE_COMMAND:
                wrapper = name
            elif wrapper == "timeout" and re.fullmatch(r"[0-9.]+[smhd]?", word):
                continue
            elif not (_ASSIGNMENT.match(word) or (wrapper and word.startswith("-"))):
                break
    return False


def _script_runs_check(script: str) -> bool:
    """Whether a quoted string in a code mode script runs the check."""
    for match in _SCRIPT.finditer(script):
        if match[1]:
            text = re.sub(
                r"\\(.)",
                lambda m: {"n": "\n", "t": "\t"}.get(m[1], m[1]),
                match[2],
                flags=re.DOTALL,
            )
            if _shell_runs_check(text):
                return True
    return False


@dataclass(frozen=True)
class ToolResult:
    # What the model asked the tool to run: the shell command line, or the
    # code mode script.
    call: str
    output: str
    # True when `call` is a code mode script, False for a shell command.
    code_mode: bool
    # For a code mode script whose log records its inner calls: the shell
    # command lines those calls ran, empty when none ran. None when the log does
    # not record them, and the script's quoted strings are read instead.
    inner_shell: tuple[str, ...] | None = None


class Session(Protocol):
    async def send(self, text: str) -> None:
        """Send one user turn and return when the agent stops."""

    async def tool_results(self) -> Iterable[ToolResult]:
        """Every shell and code mode result in the session, oldest first.

        Results of other tools are left out.

        Model and user text are left out: only a tool can report a check.
        """


@dataclass(frozen=True)
class Drive:
    keep_going_turns: int
    ended_done: bool
    wall_seconds: float


@dataclass(frozen=True)
class CellOutcome:
    """What a finished cell measured. None means the value is unavailable."""

    drive: Drive
    input_tokens: int | None
    cache_read_tokens: int | None
    output_tokens: int | None
    requests: int | None
    tool_calls: int | None
    passed: bool
    # Every tool name the harness sent or logged as sent, never the settings
    # asked for.
    declared_tools: tuple[str, ...] | None = None


def _runs_check(result: ToolResult) -> bool:
    """Whether this result's call ran the check."""
    if result.code_mode and result.inner_shell is not None:
        return any(_shell_runs_check(line) for line in result.inner_shell)
    if result.code_mode:
        return _script_runs_check(result.call)
    return _shell_runs_check(result.call)


def check_passed(tool_results: Iterable[ToolResult]) -> bool:
    """Whether the newest check result in the session is a pass.

    Only a call that ran the check reports a result, so the same line printed
    by another command changes nothing. Only a whole line counts.
    """
    passed = False
    for result in tool_results:
        if not _runs_check(result):
            continue
        for line in result.output.splitlines():
            if line.strip() == PASS_LINE:
                passed = True
            elif line.strip() == FAIL_LINE:
                passed = False
    return passed


async def drive(
    session: Session,
    instruction: str,
    clock: Callable[[], float] = time.monotonic,
) -> Drive:
    """Send the instruction, then keep-going turns while the check is not a pass."""
    start = clock()
    await session.send(instruction)
    turns = 0
    done = check_passed(await session.tool_results())
    while not done and turns < MAX_KEEP_GOING:
        await session.send(KEEP_GOING_TEXT)
        turns += 1
        done = check_passed(await session.tool_results())
    return Drive(turns, done, clock() - start)
