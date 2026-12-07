"""Harbor adapter that runs a task instruction through Fiber's Codex model.

Only the stored ``codex`` provider entry crosses the host/container seam.
The per-trial copy moves the host file
``$FIBER_HOME/credentials/codex/<label>`` to the container path
``~/.fiber/credentials/codex/<label>`` with mode 0600, and the copy dies
with its disposable task container, so no cleanup step is declared and no
container image is changed. Credential bytes never enter a shell command,
a log line, or an error: the adapter moves no bytes itself. The trial-time
copy step performs the bytes move from :func:`codex_credential_copy`
before :meth:`FiberAgent.setup` runs; setup then hardens the container
directory modes, re-applies the destination mode, and refuses to let
``fiber ask`` start until the entry is present as a regular file.
"""

from __future__ import annotations

import os
import shlex
from dataclasses import dataclass
from pathlib import Path
from typing import Annotated, ClassVar, Literal, TYPE_CHECKING

if TYPE_CHECKING:
    from harbor.environments.base import BaseEnvironment
    from harbor.models.agent.context import AgentContext


try:
    from harbor.agents.base import BaseAgent
    from harbor.agents.options import Cli, InstalledAgentOptions
    from pydantic import Field
except ModuleNotFoundError:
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


CODEX_PROVIDER = "codex"
DEFAULT_CREDENTIAL_LABEL = "default"
CREDENTIAL_MODE = 0o600
CREDENTIAL_DIR_MODE = 0o700


@dataclass(frozen=True)
class CodexCredentialCopy:
    """The declared per-trial transfer of the stored codex entry.

    ``source`` is the host path in the active Fiber home;
    ``destination`` is the container path where the task's ``fiber ask``
    reads it; ``mode`` is the exact permission bits of the container copy.
    """

    source: Path
    destination: str
    mode: int = CREDENTIAL_MODE


def fiber_home(home: str | os.PathLike[str] | None = None) -> Path:
    """The active Fiber home: ``FIBER_HOME`` when set, else ``~/.fiber``."""
    if home is not None:
        if not os.fspath(home) or not Path(home).is_absolute():
            raise ValueError("FIBER_HOME must be an absolute path")
        return Path(home)
    raw = os.environ.get("FIBER_HOME")
    if raw is None:
        return Path.home() / ".fiber"
    if not raw or not Path(raw).is_absolute():
        raise ValueError("FIBER_HOME must be an absolute path")
    return Path(raw)


def _check_label(label: str) -> str:
    # `.lock`/`.tmp` are the lock and temp-file suffixes, so `x.lock` would collide with `x`'s lock.
    if (
        not label
        or label in (".", "..")
        or "/" in label
        or "\x00" in label
        or label.endswith(".lock")
        or label.endswith(".tmp")
    ):
        raise ValueError(f"credential label must be one file name, got {label!r}")
    return label


def codex_credential_source(
    home: str | os.PathLike[str] | None = None,
    label: str = DEFAULT_CREDENTIAL_LABEL,
) -> Path:
    """The host path of one stored codex entry, never the whole store."""
    return fiber_home(home) / "credentials" / CODEX_PROVIDER / _check_label(label)


def _container_credential_dir() -> str:
    """The container directory holding the copied codex entry."""
    return f"~/.fiber/credentials/{CODEX_PROVIDER}"


def container_credential_destination(label: str = DEFAULT_CREDENTIAL_LABEL) -> str:
    """The container path of one stored codex entry, shell-quoted."""
    return f"{_container_credential_dir()}/{shlex.quote(_check_label(label))}"


def codex_credential_copy(
    home: str | os.PathLike[str] | None = None,
    label: str = DEFAULT_CREDENTIAL_LABEL,
) -> CodexCredentialCopy:
    """The declared per-trial transfer of the stored codex entry."""
    return CodexCredentialCopy(
        source=codex_credential_source(home, label),
        destination=container_credential_destination(label),
        mode=CREDENTIAL_MODE,
    )


def credential_setup_commands(copy: CodexCredentialCopy) -> tuple[str, ...]:
    """Runtime container commands that prepare and verify the copy.

    Every command names paths only; credential bytes never appear in one.
    """
    dest_dir = _container_credential_dir()
    return (
        f"mkdir -p {dest_dir}",
        f"chmod {CREDENTIAL_DIR_MODE:o} ~/.fiber ~/.fiber/credentials {dest_dir}",
        f"chmod {copy.mode:o} {copy.destination}",
        f"test -f {copy.destination}",
    )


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

    @staticmethod
    def _ensure_host_credential(copy: CodexCredentialCopy) -> None:
        source = copy.source
        if source.is_symlink() or not source.is_file():
            raise RuntimeError(
                f"fiber codex credential is not stored at {source}; "
                "log in with `fiber login codex` before the trial"
            )

    async def setup(self, environment: BaseEnvironment) -> None:
        copy = codex_credential_copy()
        self._ensure_host_credential(copy)
        for command in credential_setup_commands(copy):
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber codex credential setup failed "
                    f"with status {result.return_code}: {command}"
                )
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
