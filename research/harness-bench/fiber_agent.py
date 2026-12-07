import shlex

from harbor.agents.base import BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext


class FiberAgent(BaseAgent):
    @staticmethod
    def name() -> str:
        return "fiber"

    def version(self) -> str | None:
        return None

    async def setup(self, environment: BaseEnvironment) -> None:
        return None

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        command = (
            f"printf '%s' {shlex.quote(instruction)} "
            "| fiber ask --model fiber/codex/gpt-6-luna -"
        )
        result = await environment.exec(command=command)
        if result.return_code != 0:
            raise RuntimeError(f"fiber ask exited with status {result.return_code}")
