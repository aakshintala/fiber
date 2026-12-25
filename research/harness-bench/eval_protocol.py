"""The stopping rule every model, harness and tool setup shares.

A harness adapter wraps its in-container session in :class:`Session` and
hands it to :func:`drive`. The adapter never decides on its own whether to
send another turn.
"""

from __future__ import annotations

import re
import time
from collections.abc import Callable, Iterable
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


# The check command where a command starts: at the start of a line, after a
# shell separator, or opening a quoted string (a code mode script's argument).
_RUNS_CHECK = re.compile(
    r"""(?:^|[;&|({\n"'`])[ \t]*"""
    r"(?:(?:\w+=\S*|env|time|timeout[ \t]+\S+|bash|sh)[ \t]+)*"
    r"(?:[\w./-]*/)?"
    + re.escape(CHECK_COMMAND)
    + r"""(?=$|[\s;&|)}<>"'`])"""
)


@dataclass(frozen=True)
class ToolResult:
    # What the model asked the tool to run: the shell command line, or the
    # code mode script.
    call: str
    output: str


class Session(Protocol):
    async def send(self, text: str) -> None:
        """Send one user turn and return when the agent stops."""

    async def tool_results(self) -> Iterable[ToolResult]:
        """Every tool result in the session, oldest first.

        Model and user text are left out: only a tool can report a check.
        """


@dataclass(frozen=True)
class Drive:
    keep_going_turns: int
    ended_done: bool
    wall_seconds: float


def check_passed(tool_results: Iterable[ToolResult]) -> bool:
    """Whether the newest check result in the session is a pass.

    Only a call that ran the check reports a result, so the same line printed
    by another command changes nothing. Only a whole line counts.
    """
    passed = False
    for result in tool_results:
        if not _RUNS_CHECK.search(result.call):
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
