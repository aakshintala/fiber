"""The Harbor agents the eval kit's trials load: ``eval_harbor:<class>``.

Each sets its harness up in the task container, drives it under the shared
stopping rule and writes what it measured to the host.
"""

from __future__ import annotations

import os
from dataclasses import asdict
from pathlib import Path

import eval_protocol
from eval_container import KEY_ENVS, SECRET_ENV, Container, write_outcome
from eval_fiber import FiberSession
from eval_pi import AGENT_DIR, PI_VERSION, PiSession
from fiber_agent import BaseAgent, run_guarded_git_identity

try:
    from harbor.agents.installed.node_install import nvm_node_install_snippet
except ModuleNotFoundError:

    def nvm_node_install_snippet() -> str:
        raise RuntimeError("Harbor is not installed")


class _EvalAgent(BaseAgent):
    def __init__(
        self,
        *args,
        tool_setup: str,
        provider: str,
        outcome_output: str,
        logs_output: str,
        **kwargs,
    ) -> None:
        super().__init__(*args, **kwargs)
        self.tool_setup = tool_setup
        self.provider = provider
        self.outcome_output = Path(outcome_output)
        self.logs_output = Path(logs_output)
        self._session = None

    def version(self) -> str | None:
        return None

    def _new_session(self, container: Container):
        raise NotImplementedError

    async def setup(self, environment) -> None:
        secrets = tuple(os.environ.get(name, "") for name in KEY_ENVS)
        container = Container(environment, self.logs_output, secrets)
        self._session = self._new_session(container)
        await self._session.prepare()
        await run_guarded_git_identity(environment)

    async def run(self, instruction, environment, context) -> None:
        session = self._session
        try:
            drive = await eval_protocol.drive(session, instruction)
        finally:
            # No login may outlive the turns, into the hidden tests.
            await session.container.run(
                f'rm -rf {SECRET_ENV} {AGENT_DIR}/auth.json "$HOME/.fiber/credentials"'
            )
        write_outcome(
            self.outcome_output, {"drive": asdict(drive), **session.measures()}
        )


class PiEvalAgent(_EvalAgent):
    @staticmethod
    def name() -> str:
        return "eval-pi"

    def version(self) -> str | None:
        return PI_VERSION

    def _new_session(self, container: Container):
        return PiSession(
            container,
            provider=self.provider,
            model=self.model_name,
            setup=self.tool_setup,
            env=os.environ,
            node_install=nvm_node_install_snippet(),
        )


class FiberEvalAgent(_EvalAgent):
    @staticmethod
    def name() -> str:
        return "eval-fiber"

    def _new_session(self, container: Container):
        return FiberSession(
            container,
            provider=self.provider,
            model=self.model_name,
            setup=self.tool_setup,
            env=os.environ,
        )
