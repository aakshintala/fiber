from __future__ import annotations

import shlex
from typing import Annotated, ClassVar, Literal, TYPE_CHECKING

if TYPE_CHECKING:
    from harbor.environments.base import BaseEnvironment
    from harbor.models.agent.context import AgentContext


try:
    from harbor.agents.base import BaseAgent
    from harbor.agents.options import Cli, InstalledAgentOptions
    from pydantic import Field
except ModuleNotFoundError as error:
    if error.name != "harbor":
        raise

    class BaseAgent:
        options_model: ClassVar[type | None] = None

    class Cli:
        def __init__(self, flag: str, *, format: str | None = None) -> None:
            self.flag = flag
            self.format = format

    class InstalledAgentOptions:
        base_url: str | None = None
        disable_web_search: bool = False
        reasoning_effort: str | None = None
        version: str | None = None
        skip_install: bool = False
        prompt_template_path: str | None = None
        config: object | None = None

    def Field(*, default: object, description: str) -> object:
        return default


class FiberOptions(InstalledAgentOptions):
    reasoning_effort: Annotated[
        Literal["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        | None,
        Cli("-c", format="-c model_reasoning_effort={value}"),
    ] = Field(default=None, description="Model reasoning effort.")
    reasoning_summary: Annotated[
        Literal["auto", "concise", "detailed", "none"] | None,
        Cli("-c", format="-c model_reasoning_summary={value}"),
    ] = Field(default=None, description="How model reasoning is summarized.")
    web_search: Annotated[
        Literal["disabled", "cached", "live"] | None,
        Cli("-c", format="-c web_search={value}"),
    ] = Field(default=None, description="Web search mode.")
    dangerously_bypass_hook_trust: Annotated[
        bool, Cli("--dangerously-bypass-hook-trust")
    ] = Field(
        default=False,
        description=(
            "Run enabled Codex hooks without persisted trust; use only with vetted "
            "hook sources."
        ),
    )


class FiberAgent(BaseAgent):
    options_model = FiberOptions
    options: FiberOptions

    @staticmethod
    def name() -> str:
        return "fiber"

    def version(self) -> str | None:
        return None

    async def setup(self, environment: BaseEnvironment) -> None:
        return None

    @staticmethod
    def command_for(instruction: str) -> str:
        return (
            f"printf '%s' {shlex.quote(instruction)} "
            "| fiber ask --model fiber/codex/gpt-6-luna -"
        )

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        result = await environment.exec(command=self.command_for(instruction))
        if result.return_code != 0:
            raise RuntimeError(f"fiber ask exited with status {result.return_code}")
