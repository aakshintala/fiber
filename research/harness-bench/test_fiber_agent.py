import asyncio
import importlib.util
import sys
from pathlib import Path
from typing import Literal, get_args, get_origin, get_type_hints
from types import SimpleNamespace


def load_adapter():
    path = Path(__file__).with_name("fiber_agent.py")
    spec = importlib.util.spec_from_file_location("fiber_agent_tested", path)
    if spec is None or spec.loader is None:
        raise AssertionError("could not load the Fiber adapter module")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def literal_choices(annotation):
    annotated_type = get_args(annotation)[0]
    literal = next(
        option for option in get_args(annotated_type) if get_origin(option) is Literal
    )
    return get_args(literal)


class FakeEnvironment:
    def __init__(self, return_code):
        self.return_code = return_code
        self.command = None

    async def exec(self, *, command):
        self.command = command
        return SimpleNamespace(return_code=self.return_code)


def check_run(adapter, return_code):
    environment = FakeEnvironment(return_code)
    prompt = "fix file; do not run shell"
    expected = (
        "printf '%s' 'fix file; do not run shell' "
        "| fiber ask --model fiber/codex/gpt-6-luna -"
    )

    async def run():
        agent = adapter.FiberAgent()
        if return_code == 0:
            await agent.run(prompt, environment, None)
            return
        try:
            await agent.run(prompt, environment, None)
        except RuntimeError as error:
            assert str(error) == f"fiber ask exited with status {return_code}"
        else:
            raise AssertionError("a failed fiber ask must fail the Harbor agent")

    asyncio.run(run())
    assert environment.command == expected


def main():
    adapter = load_adapter()
    assert not any(
        name == "harbor" or name.startswith("harbor.") for name in sys.modules
    )

    options = adapter.FiberAgent.options_model
    assert options.__name__ == "FiberOptions"
    assert options.__bases__[0].__name__ == "InstalledAgentOptions"
    assert set(options.__annotations__) == {
        "reasoning_effort",
        "reasoning_summary",
        "web_search",
        "dangerously_bypass_hook_trust",
    }
    assert options.reasoning_effort is None
    assert options.reasoning_summary is None
    assert options.web_search is None
    assert options.dangerously_bypass_hook_trust is False

    fields = get_type_hints(options, include_extras=True)
    assert literal_choices(fields["reasoning_effort"]) == (
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
    )
    assert literal_choices(fields["reasoning_summary"]) == (
        "auto",
        "concise",
        "detailed",
        "none",
    )
    assert literal_choices(fields["web_search"]) == ("disabled", "cached", "live")

    command = adapter.FiberAgent.command_for("don't run shell")
    assert command == (
        "printf '%s' 'don'\"'\"'t run shell' "
        "| fiber ask --model fiber/codex/gpt-6-luna -"
    )
    for return_code in (-1, 0, 1):
        check_run(adapter, return_code)


if __name__ == "__main__":
    main()
