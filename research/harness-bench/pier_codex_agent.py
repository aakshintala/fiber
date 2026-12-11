"""Pier's Codex CLI agent with the benchmark git identity."""

from __future__ import annotations

from typing import TYPE_CHECKING

from fiber_agent import run_guarded_git_identity
from pier.agents.installed.codex import Codex

if TYPE_CHECKING:
    from pier.environments.base import BaseEnvironment


class PierCodexAgent(Codex):
    """Use Pier's pinned Codex behavior and set the repo-local identity."""

    SUPPORTS_ATIF = False

    async def setup(self, environment: BaseEnvironment) -> None:
        await super().setup(environment)
        await run_guarded_git_identity(environment)
