"""The stopping rule every model, harness and tool setup shares.

A harness adapter wraps its in-container session in :class:`Session` and
hands it to :func:`drive`. The adapter never decides on its own whether to
send another turn.
"""

from __future__ import annotations

import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from typing import Protocol

# A task's visible check prints exactly one of these on every exit, so the
# result is found even when a code mode script ran the check.
PASS_LINE = "EVAL_CHECK: PASS"
FAIL_LINE = "EVAL_CHECK: FAIL"

KEEP_GOING_TEXT = "Keep going."
MAX_KEEP_GOING = 3


class Session(Protocol):
    async def send(self, text: str) -> None:
        """Send one user turn and return when the agent stops."""

    async def tool_outputs(self) -> Iterable[str]:
        """The text of every tool result in the session, oldest first.

        Model and user text are left out: only a tool can report a check.
        """


@dataclass(frozen=True)
class Drive:
    keep_going_turns: int
    ended_done: bool
    wall_seconds: float


def check_passed(tool_outputs: Iterable[str]) -> bool:
    """Whether the newest check result in the session is a pass.

    Only a whole line counts, so printing the check script's source does
    not read as a result.
    """
    passed = False
    for output in tool_outputs:
        for line in output.splitlines():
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
    done = check_passed(await session.tool_outputs())
    while not done and turns < MAX_KEEP_GOING:
        await session.send(KEEP_GOING_TEXT)
        turns += 1
        done = check_passed(await session.tool_outputs())
    return Drive(turns, done, clock() - start)
