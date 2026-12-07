"""Harbor adapter that runs a task instruction through Fiber's Codex model.

Only the stored ``codex`` provider entry crosses the host/container seam.
The adapter's :meth:`FiberAgent.setup` moves the host file
``$FIBER_HOME/credentials/codex/<label>`` into the disposable task
container with ``environment.upload_file`` to the staging path
``/tmp/fiber-secrets/codex/<label>``, then (as root, following Harbor's
built-in codex pattern) chowns the staging copy to the agent uid:gid,
applies mode 0600, and symlinks the container path
``~/.fiber/credentials/codex/<label>`` at which ``fiber ask`` reads it
(``docs/model-routing.md`` "Credentials": a stored credential is a file at
``credentials/<name>/<label>``; ``docs/state.md``: that file lives in Fiber
home; ``crates/config/src/credential_file.rs:70-88`` composes the same
``credentials/<provider>/<label>`` path). The copy dies with its disposable
task container, so no cleanup step is declared and no container image is
changed. Credential bytes never enter a shell command, a log line, or an
error: ``upload_file`` moves the bytes; every ``exec`` command and every
raised error names paths only. Setup hardens the container directory
modes, re-applies the destination mode, and refuses to let ``fiber ask``
start until the entry is present as a regular file.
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
# Staging dir inside the task container for the uploaded codex entry,
# following Harbor's built-in codex pattern (`/tmp/codex-secrets`).
STAGING_DIR = "/tmp/fiber-secrets/codex"
STAGING_PARENT_DIR = "/tmp/fiber-secrets"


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


def _staging_raw(label: str) -> str:
    """The staging file inside the container, unquoted for upload_file."""
    return f"{STAGING_DIR}/{_check_label(label)}"


def container_staging_destination(label: str = DEFAULT_CREDENTIAL_LABEL) -> str:
    """The staging path of one stored codex entry, shell-quoted for exec."""
    return shlex.quote(_staging_raw(label))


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
    The first command creates the staging and final directories and runs
    before ``upload_file`` so the upload target has parents; the rest run
    after the upload. ``chown`` takes the agent uid:gid from the owner of
    the agent-owned ``~/.fiber`` dir, following the codex pattern of
    chowning the uploaded secret to the agent user.
    """
    dest_dir = _container_credential_dir()
    staging = container_staging_destination(_check_label(copy.source.name))
    return (
        f"mkdir -p {STAGING_DIR} {dest_dir}",
        f"chmod {CREDENTIAL_DIR_MODE:o} ~/.fiber ~/.fiber/credentials {dest_dir} {STAGING_PARENT_DIR} {STAGING_DIR}",
        f"chown $(stat -c %u:%g ~/.fiber) {staging}",
        f"chmod {copy.mode:o} {staging}",
        f"ln -sf {staging} {copy.destination}",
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
        commands = credential_setup_commands(copy)
        pre_upload = tuple(
            command for command in commands if command.startswith("mkdir ")
        )
        post_upload = tuple(
            command for command in commands if not command.startswith("mkdir ")
        )
        for command in pre_upload:
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber codex credential setup failed "
                    f"with status {result.return_code}: {command}"
                )
        staging_target = _staging_raw(_check_label(copy.source.name))
        try:
            await environment.upload_file(copy.source, staging_target)
        except Exception as error:
            raise RuntimeError(
                "fiber codex credential upload failed "
                f"for {copy.source}: {type(error).__name__}"
            ) from error
        for command in post_upload:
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
