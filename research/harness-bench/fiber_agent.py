"""Harbor adapter that runs a task instruction through Fiber's Codex model.

Only the stored ``codex`` provider entry crosses the host/container seam.
The adapter's :meth:`FiberAgent.setup` moves the host file
``$FIBER_HOME/credentials/codex/<label>`` into the disposable task
container with ``environment.upload_file`` to the staging path
``/tmp/fiber-secrets/codex/<label>``, then (as root, following Harbor's
built-in codex pattern) chowns the staging copy to the agent uid:gid,
applies mode 0600, and moves it to the container path
``~/.fiber/credentials/codex/<label>`` at which ``fiber ask`` reads it
(Fiber refuses a symlinked credential, so the destination stays a
regular file)
(``docs/model-routing.md`` "Credentials": a stored credential is a file at
``credentials/<name>/<label>``; ``docs/state.md``: that file lives in Fiber
home; ``crates/config/src/credential_file.rs:70-88`` composes the same
``credentials/<provider>/<label>`` path). The label is configuration, not
a secret: setup reads it from the host's global ``config.json``
(``providers."codex".credential``) and never prints, logs, or commits its
value. Setup also uploads the branch-built static ``fiber`` and
``fiber-keeper`` binaries from the ``FIBER_BIN_DIR`` dir to
``/tmp/fiber-bin/`` (mode 0755 each) and calls that container path, so
the trial tests this branch's tree with no image change. Setup also
uploads this tree's ``providers/codex`` dir from
``FIBER_CODEX_EXTENSION_SRC`` to ``/tmp/fiber-ext/codex`` and installs
it with the uploaded binary, keeping the provider version matched to
the binary. Setup also stages the container ``config.json`` naming the
resolved label at ``providers."codex".credential`` and moves it into
place, so ``fiber ask`` finds the credential without a default.
``run()`` redirects the ``fiber ask`` event stream to
``/tmp/fiber-events/events.jsonl`` and downloads it to the host path in
``FiberOptions.events_output``, where ``read_usage.py`` reads it, and
redirects ask's stderr to ``/tmp/fiber-events/ask.stderr``, always
downloaded beside the events output. A non-zero ask exit raises with
the redacted last lines of that capture: the setup-resolved label is
replaced with a fixed marker, never echoed. Setup ends with the guarded
repo-local git identity: when the exec cwd is inside a work tree it
sets ``user.name "bench"`` and ``user.email "bench@example.invalid"``
there, otherwise it skips silently. ``run()``
opens with the allowlist probe through the uploaded binary and bash
``/dev/tcp`` HTTP HEAD replies: the regex-log image ships no scripting
runtime or download tools, so the probe uses only the already-present
binary plus bash. The probe sends an HTTP HEAD over ``/dev/tcp`` to port
80 and judges by the reply bytes, never the exit code, because Harbor's
egress sidecar transparently proxies bare TCP connects (a connect-only
probe succeeds for every host under any policy). Only at the start of
``run()`` does the probe test the agent's real network. The copies
die with their disposable task container. Credential bytes never enter a
shell command, a log line, or an error: ``upload_file`` moves the bytes;
every ``exec`` command and every raised error names paths only. Setup
hardens the container directory modes, re-applies the destination modes,
and refuses to let ``fiber ask`` start until both entries are present as
regular files; the ``run()``-start probe refuses the model call unless the
trial network is isolated to ``chatgpt.com`` (an ``HTTP/`` reply from the
allowlist host and an empty reply from the control host).
"""

from __future__ import annotations

import json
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

        def __init__(self, logs_dir: Path | None = None, **kwargs) -> None:
            self.logs_dir = logs_dir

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
MODEL_ID = "codex/gpt-6-luna"
CREDENTIAL_MODE = 0o600
CREDENTIAL_DIR_MODE = 0o700
# Staging dir inside the task container for the uploaded codex entry,
# following Harbor's built-in codex pattern (`/tmp/codex-secrets`).
STAGING_DIR = "/tmp/fiber-secrets/codex"
STAGING_PARENT_DIR = "/tmp/fiber-secrets"
# The trial names the dir holding the branch-built static binaries through
# the environment, so Harbor builds the agent with no kwargs.
FIBER_BIN_DIR_ENV = "FIBER_BIN_DIR"
BINARY_MODE = 0o755
FIBER_BINARY_NAME = "fiber"
FIBER_KEEPER_NAME = "fiber-keeper"
CONTAINER_BINARY_DIR = "/tmp/fiber-bin"
CONTAINER_BINARY_PATH = "/tmp/fiber-bin/fiber"
CONTAINER_KEEPER_PATH = "/tmp/fiber-bin/fiber-keeper"
# The trial names this tree's provider source through the environment.
FIBER_CODEX_EXTENSION_SRC_ENV = "FIBER_CODEX_EXTENSION_SRC"
CONTAINER_EXTENSION_DIR = "/tmp/fiber-ext"
CONTAINER_EXTENSION_PATH = "/tmp/fiber-ext/codex"
# The container config holds the codex credential label, which is
# configuration rather than a secret, so the agent user must read it.
CONFIG_MODE = 0o644
CONTAINER_CONFIG_DIR = "/tmp/fiber-config"
CONTAINER_CONFIG_STAGING = "/tmp/fiber-config/config.json"
CONTAINER_CONFIG_PATH = "~/.fiber/config.json"
EVENTS_CONTAINER_DIR = "/tmp/fiber-events"
EVENTS_CONTAINER_PATH = "/tmp/fiber-events/events.jsonl"
ASK_STDERR_CONTAINER_PATH = "/tmp/fiber-events/ask.stderr"
DEFAULT_EVENTS_OUTPUT = "events.jsonl"
ASK_STDERR_TAIL_LINES = 10
REDACTED_LABEL = "[credential label withheld]"
ALLOWLIST_HOST = "chatgpt.com"
CONTROL_HOST = "example.com"
CONFIG_KEY = 'providers."codex".credential'


@dataclass(frozen=True)
class DeclaredTransfer:
    """One declared per-trial host-to-container file transfer.

    ``source`` is the host path; ``destination`` is the container path;
    ``mode`` is the exact permission bits of the container copy. The
    stored codex entry, the branch-built fiber binary, and the
    branch-built fiber-keeper each travel as one of these, so all three
    factories build this one shape.
    """

    source: Path
    destination: str
    mode: int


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
    # `.lock`/`.tmp` are the lock and temp-file suffixes, so `x.lock`
    # would collide with `x`'s lock. The messages name the violated rule
    # only, never the label value: labels are email addresses.
    if not label:
        raise ValueError("credential label must be one file name: empty label")
    if label in (".", ".."):
        raise ValueError("credential label must be one file name: dot path")
    if "/" in label:
        raise ValueError("credential label must be one file name: contains a slash")
    if "\x00" in label:
        raise ValueError("credential label must be one file name: contains NUL")
    if label.endswith(".lock") or label.endswith(".tmp"):
        raise ValueError(
            "credential label must be one file name: reserved suffix"
        )
    return label


def codex_credential_source(
    home: str | os.PathLike[str] | None = None,
    *,
    label: str,
) -> Path:
    """The host path of one stored codex entry, never the whole store."""
    return fiber_home(home) / "credentials" / CODEX_PROVIDER / _check_label(label)


def _container_credential_dir() -> str:
    """The container directory holding the copied codex entry."""
    return f"~/.fiber/credentials/{CODEX_PROVIDER}"


def container_credential_destination(label: str) -> str:
    """The container path of one stored codex entry, shell-quoted."""
    return f"{_container_credential_dir()}/{shlex.quote(_check_label(label))}"


def _staging_raw(label: str) -> str:
    """The staging file inside the container, unquoted for upload_file."""
    return f"{STAGING_DIR}/{_check_label(label)}"


def container_staging_destination(label: str) -> str:
    """The staging path of one stored codex entry, shell-quoted for exec."""
    return shlex.quote(_staging_raw(label))


def codex_credential_copy(
    home: str | os.PathLike[str] | None = None,
    *,
    label: str,
) -> DeclaredTransfer:
    """The declared per-trial transfer of the stored codex entry."""
    return DeclaredTransfer(
        source=codex_credential_source(home, label=label),
        destination=container_credential_destination(label),
        mode=CREDENTIAL_MODE,
    )


def _config_path(home: str | os.PathLike[str] | None = None) -> Path:
    """The host's global config file, where `fiber login` writes the label."""
    return fiber_home(home) / "config.json"


def resolve_credential_label(
    home: str | os.PathLike[str] | None = None,
) -> str:
    """The configured codex label, read from the host's global config.

    The label is configuration, never a secret, so it comes from
    ``config.json`` rather than a default. Errors name only the config key
    and file, never the label value or any label-derived path.
    """
    path = _config_path(home)
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise RuntimeError(
            f"fiber codex credential label is not configured: "
            f"set {CONFIG_KEY} in {path}"
        ) from None
    providers = data.get("providers") if isinstance(data, dict) else None
    codex = providers.get("codex") if isinstance(providers, dict) else None
    label = codex.get("credential") if isinstance(codex, dict) else None
    if not isinstance(label, str):
        raise RuntimeError(
            f"fiber codex credential label is not configured: "
            f"set {CONFIG_KEY} in {path}"
        ) from None
    try:
        return _check_label(label)
    except ValueError as error:
        raise RuntimeError(
            f"fiber codex credential label in {path} is invalid ({error}); "
            f"set {CONFIG_KEY} to one file name"
        ) from error


def fiber_bin_dir() -> Path:
    """The host dir holding the branch-built static binaries."""
    raw = os.environ.get(FIBER_BIN_DIR_ENV)
    if not raw or not Path(raw).is_absolute():
        raise RuntimeError(
            f"fiber binary dir must be an absolute path: "
            f"set {FIBER_BIN_DIR_ENV} to the dir holding the branch-built "
            "static fiber and fiber-keeper"
        )
    return Path(raw)


def fiber_binary_copy() -> DeclaredTransfer:
    """The declared per-trial transfer of the branch-built fiber binary."""
    return DeclaredTransfer(
        source=fiber_bin_dir() / FIBER_BINARY_NAME,
        destination=CONTAINER_BINARY_PATH,
        mode=BINARY_MODE,
    )


def keeper_copy() -> DeclaredTransfer:
    """The declared per-trial transfer of the branch-built fiber-keeper.

    The keeper lands beside the uploaded fiber binary: Fiber resolves the
    keeper from its own exe path (``crates/main/src/keeper.rs::session``
    joins ``fiber-keeper`` onto the running binary's file name), so the
    container copy must sit in the same directory as the container copy
    of ``fiber``.
    """
    return DeclaredTransfer(
        source=fiber_bin_dir() / FIBER_KEEPER_NAME,
        destination=CONTAINER_KEEPER_PATH,
        mode=BINARY_MODE,
    )


def codex_extension_src() -> Path:
    """The host dir holding this tree's codex provider source."""
    raw = os.environ.get(FIBER_CODEX_EXTENSION_SRC_ENV)
    if not raw or not Path(raw).is_absolute():
        raise RuntimeError(
            f"fiber codex extension source must be an absolute path: "
            f"set {FIBER_CODEX_EXTENSION_SRC_ENV} to this tree's "
            "providers/codex dir"
        )
    path = Path(raw)
    if not path.is_dir():
        raise RuntimeError(
            f"fiber codex extension source is not a directory: "
            f"set {FIBER_CODEX_EXTENSION_SRC_ENV} to this tree's "
            "providers/codex dir"
        )
    return path


def container_config_text(label: str) -> str:
    """The container ``config.json`` content naming the credential label.

    The shape is exactly ``{"providers": {"codex": {"credential": ...}}}``
    (``docs/configuration.md`` "Keys": ``providers."<name>".credential`` is
    the credential label a new session uses).
    """
    return json.dumps({"providers": {"codex": {"credential": _check_label(label)}}})


def host_config_staging_path(
    home: str | os.PathLike[str] | None = None,
) -> Path:
    """The host staging file setup writes the container config through."""
    return fiber_home(home) / "config.json.upload"


def container_config_staging() -> str:
    """The staging path of the container config file.

    Setup uploads the host staging file here, then moves it to the
    container config path, so the label (an email address) never appears
    in an exec command, a log, or an error.
    """
    return CONTAINER_CONFIG_STAGING


def redact_label(text: str, label: str | None) -> str:
    """Replace the credential label with a fixed marker.

    The label is an email address, so a verbatim stderr tail would echo
    it. With no label available there is nothing to redact.
    """
    if not label:
        return text
    return text.replace(label, REDACTED_LABEL)


def ask_stderr_tail(text: str, lines: int = ASK_STDERR_TAIL_LINES) -> str:
    """The last ``lines`` lines of the captured ask stderr."""
    return "\n".join(text.splitlines()[-lines:])


GIT_IDENTITY_NAME = "bench"
GIT_IDENTITY_EMAIL = "bench@example.invalid"


def git_identity_commands() -> tuple[str, str, str]:
    """Probe plus repo-local identity commands, run in order.

    The probe runs with no cwd override: Harbor runs ``setup()`` in the
    exec cwd, the same cwd the ask command later edits, which is the
    task repo for task arms and no repo at all for regex-log (Harbor's
    own aider agent runs bare git workspace commands the same way in
    the installed Harbor source). Both set commands are repo-local:
    no ``--global``, ``--system``, ``--file``, or ``-C`` flag.
    """
    return (
        "git rev-parse --is-inside-work-tree",
        f'git config user.name "{GIT_IDENTITY_NAME}"',
        f'git config user.email "{GIT_IDENTITY_EMAIL}"',
    )


async def run_guarded_git_identity(environment: BaseEnvironment) -> None:
    """Set the repo-local bench identity when inside a work tree.

    Only when the probe succeeds do the two identity commands run, so
    arms with no repo skip silently; a failing probe never fails setup.
    Both arms share this helper: the fiber arm runs it as the final
    ``setup()`` step, and the codex arm runs it after its parent setup.
    Repos start with this identity so neither arm spends turns on a
    missing git author identity.
    """
    probe, set_name, set_email = git_identity_commands()
    probe_result = await environment.exec(command=probe)
    if probe_result.return_code != 0:
        print("fiber git identity: skipped (no work tree in exec cwd)")
        return None
    for command in (set_name, set_email):
        result = await environment.exec(command=command)
        if result.return_code != 0:
            raise RuntimeError(
                "fiber git identity setup failed "
                f"with status {result.return_code}: {command}"
            )
    print(
        "fiber git identity: set repo-local user.name bench, "
        "user.email bench@example.invalid"
    )
    return None


def extension_install_command() -> str:
    """The container command installing the uploaded provider extension."""
    return f"{CONTAINER_BINARY_PATH} extension install {CONTAINER_EXTENSION_PATH}"


def binary_setup_commands(
    fiber: DeclaredTransfer,
    keeper: DeclaredTransfer,
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Runtime container commands that prepare and verify the binary copies.

    Returns ``(pre_upload, post_upload)``: ``pre_upload`` runs before
    ``upload_file`` so the upload targets have parents; ``post_upload``
    runs after. Mode 0755 leaves each copy executable by the agent user
    with no ownership change.
    """
    pre_upload = (f"mkdir -p {CONTAINER_BINARY_DIR} {EVENTS_CONTAINER_DIR}",)
    post_upload = (
        f"chmod {fiber.mode:o} {fiber.destination}",
        f"test -f {fiber.destination}",
        f"chmod {keeper.mode:o} {keeper.destination}",
        f"test -f {keeper.destination}",
    )
    return pre_upload, post_upload


def probe_commands() -> tuple[str, ...]:
    """Allowlist probe commands, run at the start of run().

    The regex-log image ships no scripting runtime or download tools, so
    the probe uses only the uploaded binary and bash: first prove ``bash``
    exists (POSIX shell has no TCP primitive and the image's shell is
    unknown), then prove the branch-built binary runs, then send an HTTP
    HEAD to the allowlist host over ``/dev/tcp`` port 80 and print the
    first reply line. A bare connect is not judged: Harbor's egress
    sidecar transparently proxies every TCP connect, so only the reply
    bytes tell an allowlisted host from a blocked one. No model call,
    login, or credential read.
    """
    return (
        "command -v bash",
        f"{CONTAINER_BINARY_PATH} --version",
        (
            f"timeout 10 bash -c 'exec 3<>/dev/tcp/{ALLOWLIST_HOST}/80; "
            f"printf \"HEAD / HTTP/1.0\\r\\nHost: {ALLOWLIST_HOST}\\r\\n"
            "Connection: close\\r\\n\\r\\n\" >&3; "
            "IFS= read -r line <&3; printf \"%s\" \"$line\"'"
        ),
    )


def probe_control_command() -> str:
    """The negative allowlist check: the control host must reply empty.

    The caller sends the same HTTP HEAD to the control host and judges by
    the reply bytes, never the exit code: an empty reply is the passing
    case, and any ``HTTP/`` (or other) reply means the trial network is
    wide open.
    """
    return (
        f"timeout 10 bash -c 'exec 3<>/dev/tcp/{CONTROL_HOST}/80; "
        f"printf \"HEAD / HTTP/1.0\\r\\nHost: {CONTROL_HOST}\\r\\n"
        "Connection: close\\r\\n\\r\\n\" >&3; "
        "IFS= read -r line <&3; printf \"%s\" \"$line\"'"
    )


def credential_setup_commands(
    copy: DeclaredTransfer,
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Runtime container commands that prepare and verify the copy.

    Every command names paths only; credential bytes never appear in one.
    Returns ``(pre_upload, post_upload)``: ``pre_upload`` creates the
    staging and final directories and runs before ``upload_file`` so the
    upload target has parents; ``post_upload`` runs after the upload.
    ``chown`` takes the agent uid:gid from the owner of the agent-owned
    ``~/.fiber`` dir, following the codex pattern of chowning the
    uploaded secret to the agent user. The final step moves the staging
    copy to the destination instead of symlinking it: Fiber refuses a
    credential that is a symlink, so the destination must be a regular
    file.
    """
    dest_dir = _container_credential_dir()
    staging = container_staging_destination(_check_label(copy.source.name))
    pre_upload = (f"mkdir -p {STAGING_DIR} {dest_dir}",)
    post_upload = (
        f"chmod {CREDENTIAL_DIR_MODE:o} ~/.fiber ~/.fiber/credentials {dest_dir} {STAGING_PARENT_DIR} {STAGING_DIR}",
        f"chown $(stat -c %u:%g ~/.fiber) {staging}",
        f"chmod {copy.mode:o} {staging}",
        f"mv {staging} {copy.destination}",
        f"chmod {copy.mode:o} {copy.destination}",
        f"test -f {copy.destination}",
    )
    return pre_upload, post_upload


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
    events_output: str = Field(
        default=DEFAULT_EVENTS_OUTPUT,
        description=(
            "Host path receiving the downloaded Fiber event log, "
            "which read_usage.py reads."
        ),
    )


class FiberAgent(BaseAgent):
    options_model = FiberOptions
    options: FiberOptions
    _credential_label: str | None = None

    @staticmethod
    def name() -> str:
        return "fiber"

    def version(self) -> str | None:
        return None

    @staticmethod
    def _ensure_host_credential(copy: DeclaredTransfer) -> None:
        source = copy.source
        if source.is_symlink() or not source.is_file():
            raise RuntimeError(
                f"fiber codex credential is not stored under {source.parent}; "
                "log in with `fiber login codex` before the trial"
            )

    @staticmethod
    def _ensure_host_binary_file(copy: DeclaredTransfer, *, leaf: str) -> None:
        source = copy.source
        if source.is_symlink() or not source.is_file():
            raise RuntimeError(
                f"fiber {leaf} is not stored in {source.parent}; "
                f"set {FIBER_BIN_DIR_ENV} to the dir holding the "
                "branch-built static fiber and fiber-keeper"
            )

    def _events_output(self) -> str:
        options = getattr(self, "options", None)
        value = getattr(options, "events_output", None)
        if isinstance(value, str) and value:
            return value
        return DEFAULT_EVENTS_OUTPUT

    def _ask_stderr_output(self) -> str:
        return str(Path(self._events_output()).parent / "ask.stderr")

    def _redaction_label(self) -> str | None:
        label = getattr(self, "_credential_label", None)
        if label:
            return label
        try:
            return resolve_credential_label()
        except RuntimeError:
            return None

    async def setup(self, environment: BaseEnvironment) -> None:
        label = resolve_credential_label()
        self._credential_label = label
        credential = codex_credential_copy(label=label)
        self._ensure_host_credential(credential)
        binary = fiber_binary_copy()
        self._ensure_host_binary_file(binary, leaf=FIBER_BINARY_NAME)
        keeper = keeper_copy()
        self._ensure_host_binary_file(keeper, leaf=FIBER_KEEPER_NAME)
        extension_src = codex_extension_src()
        credential_pre, credential_post = credential_setup_commands(credential)
        binary_pre, binary_post = binary_setup_commands(binary, keeper)
        pre_upload = (
            credential_pre
            + binary_pre
            + (
                f"mkdir -p {CONTAINER_EXTENSION_DIR}",
                f"mkdir -p {CONTAINER_CONFIG_DIR}",
            )
        )
        post_upload = credential_post + binary_post
        for command in pre_upload:
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber container setup failed "
                    f"with status {result.return_code}: {command}"
                )
        staging_target = _staging_raw(_check_label(credential.source.name))
        try:
            await environment.upload_file(credential.source, staging_target)
        except Exception as error:
            raise RuntimeError(
                "fiber codex credential upload failed "
                f"for {credential.source.parent}: {type(error).__name__}"
            ) from error
        try:
            await environment.upload_file(binary.source, binary.destination)
        except Exception as error:
            raise RuntimeError(
                "fiber binary upload failed "
                f"for {binary.source}: {type(error).__name__}"
            ) from error
        try:
            await environment.upload_file(keeper.source, keeper.destination)
        except Exception as error:
            raise RuntimeError(
                "fiber keeper upload failed "
                f"for {keeper.source}: {type(error).__name__}"
            ) from error
        try:
            await environment.upload_dir(extension_src, CONTAINER_EXTENSION_PATH)
        except Exception as error:
            raise RuntimeError(
                "fiber provider upload failed "
                f"for {extension_src}: {type(error).__name__}"
            ) from error
        host_staging = host_config_staging_path()
        host_staging.write_text(container_config_text(label), encoding="utf-8")
        try:
            await environment.upload_file(host_staging, container_config_staging())
        except Exception as error:
            raise RuntimeError(
                "fiber config upload failed "
                f"for {host_staging}: {type(error).__name__}"
            ) from error
        for command in post_upload:
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber container setup failed "
                    f"with status {result.return_code}: {command}"
                )
        install_command = extension_install_command()
        install_result = await environment.exec(command=install_command)
        if install_result.return_code != 0:
            raise RuntimeError(
                "fiber extension install failed "
                f"with status {install_result.return_code}: {install_command}"
            )
        config_post_upload = (
            f"mv {container_config_staging()} {CONTAINER_CONFIG_PATH}",
            f"chmod {CONFIG_MODE:o} {CONTAINER_CONFIG_PATH}",
            f"test -f {CONTAINER_CONFIG_PATH}",
        )
        for command in config_post_upload:
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber container setup failed "
                    f"with status {result.return_code}: {command}"
                )
        await run_guarded_git_identity(environment)
        return None

    async def check_allowlist(self, environment: BaseEnvironment) -> None:
        """Probe the trial network through the uploaded binary and bash.

        The first two probe commands (``bash`` presence, binary
        ``--version``) are judged by exit status. The two HTTP HEAD
        probes are judged by their reply bytes, never the exit code: the
        allowlist host must reply with a line starting ``HTTP/`` and the
        control host must reply empty. Any other combination raises
        before any model call, naming the host and what came back.
        """
        for command in probe_commands()[:2]:
            result = await environment.exec(command=command)
            if result.return_code != 0:
                raise RuntimeError(
                    "fiber allowlist probe failed "
                    f"with status {result.return_code}: {command}"
                )
        allow_command = probe_commands()[2]
        allow_result = await environment.exec(command=allow_command)
        allow_reply = getattr(allow_result, "stdout", None) or ""
        if not isinstance(allow_reply, str):
            allow_reply = str(allow_reply)
        control = probe_control_command()
        control_result = await environment.exec(command=control)
        control_reply = getattr(control_result, "stdout", None) or ""
        if not isinstance(control_reply, str):
            control_reply = str(control_reply)
        if not allow_reply.lstrip().startswith("HTTP/"):
            raise RuntimeError(
                "fiber allowlist probe failed for "
                f"{ALLOWLIST_HOST}: expected a reply starting with "
                f"'HTTP/', got {allow_reply!r}"
            )
        if control_reply.strip() != "":
            raise RuntimeError(
                "fiber allowlist probe reached the control host "
                f"{CONTROL_HOST}: expected an empty reply, got "
                f"{control_reply!r}; the trial network is not isolated "
                f"to {ALLOWLIST_HOST}"
            )

    @staticmethod
    def command_for(instruction: str) -> str:
        return (
            f"printf '%s' {shlex.quote(instruction)} "
            f"| {CONTAINER_BINARY_PATH} ask --model {MODEL_ID} - "
            f"> {EVENTS_CONTAINER_PATH} 2> {ASK_STDERR_CONTAINER_PATH}"
        )

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        await self.check_allowlist(environment)
        result = await environment.exec(command=self.command_for(instruction))
        stderr_output = self._ask_stderr_output()
        if result.return_code == 0:
            events_output = self._events_output()
            try:
                await environment.download_file(EVENTS_CONTAINER_PATH, events_output)
            except Exception as error:
                raise RuntimeError(
                    "fiber events download failed "
                    f"for {EVENTS_CONTAINER_PATH} to {events_output}: "
                    f"{type(error).__name__}"
                ) from error
        try:
            await environment.download_file(ASK_STDERR_CONTAINER_PATH, stderr_output)
        except Exception as error:
            raise RuntimeError(
                "fiber ask stderr download failed "
                f"for {ASK_STDERR_CONTAINER_PATH} to {stderr_output}: "
                f"{type(error).__name__}"
            ) from error
        if result.return_code != 0:
            tail = ask_stderr_tail(
                redact_label(
                    Path(stderr_output).read_text(encoding="utf-8"),
                    self._redaction_label(),
                )
            )
            message = f"fiber ask exited with status {result.return_code}"
            if tail:
                message += f"\n{tail}"
            raise RuntimeError(message)
