"""Pier's Codex CLI agent with the benchmark git identity."""

from __future__ import annotations

from typing import TYPE_CHECKING

from fiber_agent import ALLOWLIST_HOST, run_guarded_git_identity
from pier.agents.installed.codex import Codex
from pier.models.agent.network import NetworkAllowlist

if TYPE_CHECKING:
    from pier.environments.base import BaseEnvironment


class PierCodexAgent(Codex):
    """Use Pier's pinned Codex behavior and set the repo-local identity."""

    SUPPORTS_ATIF = False

    def network_allowlist(self) -> NetworkAllowlist:
        return NetworkAllowlist(domains=[ALLOWLIST_HOST])

    async def setup(self, environment: BaseEnvironment) -> None:
        await super().setup(environment)
        await run_guarded_git_identity(environment)
