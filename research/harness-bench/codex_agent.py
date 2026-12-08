"""Harbor codex arm: the built-in codex agent plus the shared git identity.

:class:`CodexBenchIdentity` subclasses Harbor's built-in codex agent
(``harbor/agents/installed/codex.py:181`` ``Codex``) and overrides only
``setup`` (``harbor/agents/installed/base.py:1183``
``BaseInstalledAgent.setup``): the parent setup runs first (root mkdir,
install unless skipped, configure), then the shared guarded helper
from ``fiber_agent`` sets the repo-local bench identity when the exec
cwd is inside a work tree. No install or run logic is copied: ``Codex``
defines neither ``setup`` nor ``configure`` of its own, so the subclass inherits the install and
run behavior unchanged (its ``__init__`` passes ``*args, **kwargs``
through). Harbor loads it by
import path the way ``fiber_agent:FiberAgent`` loads
(``codex_agent:CodexBenchIdentity``); with no Harbor importable the
module falls back to a stand-in base so ``python3 -I`` tests exercise
the setup order with no Harbor.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

from fiber_agent import run_guarded_git_identity

if TYPE_CHECKING:
    from harbor.environments.base import BaseEnvironment

try:
    from harbor.agents.installed.codex import Codex as _HarborCodex
except ModuleNotFoundError:
    _HarborCodex = None

if _HarborCodex is not None:
    _CodexBase = _HarborCodex
else:

    class _CodexBase:
        """Stand-in base so ``python3 -I`` tests import no Harbor.

        Records each parent-setup entry with the exec count at entry,
        so a test pins that the parent setup ran before the helper.
        """

        def __init__(self, *args: object, **kwargs: object) -> None:
            self.setup_calls: list[object] = []
            self.setup_command_count = 0

        async def setup(self, environment: BaseEnvironment) -> None:
            self.setup_calls.append(environment)
            self.setup_command_count = len(environment.commands)


class CodexBenchIdentity(_CodexBase):
    """Harbor's codex agent with the shared guarded git-identity step."""

    async def setup(self, environment: BaseEnvironment) -> None:
        await super().setup(environment)
        await run_guarded_git_identity(environment)
