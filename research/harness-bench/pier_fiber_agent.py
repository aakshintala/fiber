"""Pier adapters for the local Fiber and Codex CLI benchmark."""

from __future__ import annotations

import json
import os
import shlex
from pathlib import Path
from typing import TYPE_CHECKING

from fiber_agent import (
    ALLOWLIST_HOST,
    CONFIG_MODE,
    CONTAINER_BINARY_DIR,
    CONTAINER_BINARY_PATH,
    CONTAINER_CONFIG_DIR,
    CONTAINER_CONFIG_PATH,
    CONTAINER_CONFIG_STAGING,
    CONTAINER_EXTENSION_DIR,
    CONTAINER_EXTENSION_PATH,
    CONTROL_HOST,
    DEFAULT_EVENTS_OUTPUT,
    EVENTS_CONTAINER_DIR,
    EVENTS_CONTAINER_PATH,
    FIBER_BIN_DIR_ENV,
    FIBER_CODEX_EXTENSION_SRC_ENV,
    STAGING_DIR,
    DeclaredTransfer,
    binary_setup_commands,
    codex_credential_copy,
    container_config_text,
    credential_setup_commands,
    extension_install_command,
    host_config_staging_path,
    probe_commands,
    resolve_credential_label,
    run_guarded_git_identity,
)
from read_usage import read_usage

try:
    from pier.agents.base import BaseAgent
    from pier.models.agent.network import NetworkAllowlist
except ModuleNotFoundError as error:
    raise RuntimeError("Pier must be installed to import the Pier Fiber adapter") from error

if TYPE_CHECKING:
    from pier.environments.base import BaseEnvironment
    from pier.models.agent.context import AgentContext


FIBER_HOME_ENV = "FIBER_HOME"


def _proxy_connect_probe_command(host: str) -> str:
    """Ask Pier's authenticated egress proxy to tunnel to one host."""
    return (
        "timeout 10 bash -c '"
        "proxy=\"${HTTPS_PROXY:-${https_proxy:-}}\"; "
        "proxy=${proxy#http://}; "
        "auth=${proxy%@*}; "
        "endpoint=${proxy#*@}; "
        "proxy_host=${endpoint%:*}; "
        "proxy_port=${endpoint##*:}; "
        "auth=$(printf \"%s\" \"$auth\" | base64 | tr -d \"\\r\\n\"); "
        "exec 3<>\"/dev/tcp/$proxy_host/$proxy_port\"; "
        f"printf \"CONNECT {host}:443 HTTP/1.1\\r\\n"
        f"Host: {host}:443\\r\\n"
        "Proxy-Authorization: Basic %s\\r\\n"
        "Proxy-Connection: keep-alive\\r\\n\\r\\n\" \"$auth\" >&3; "
        "IFS= read -r response <&3; printf \"%s\" \"$response\""
        "'"
    )


class PierFiberAgent(BaseAgent):
    """Run the branch-built Fiber binary in a Pier task container."""

    def __init__(self, *args, extra_env: dict[str, str] | None = None, **kwargs):
        super().__init__(*args, extra_env=extra_env, **kwargs)
        self._agent_env = dict(extra_env or {})

    @staticmethod
    def name() -> str:
        return "fiber"

    def version(self) -> str | None:
        return None

    def _host_env(self, key: str) -> str | None:
        if key in self._agent_env:
            return self._agent_env[key]
        return os.environ.get(key)

    def _host_directory(self, key: str) -> Path:
        raw = self._host_env(key)
        if not raw or not Path(raw).is_absolute():
            raise RuntimeError(f"{key} must name an absolute host directory")
        path = Path(raw)
        if not path.is_dir():
            raise RuntimeError(f"{key} does not name a host directory")
        return path

    @staticmethod
    def _checked(result, command: str, operation: str) -> None:
        if result.return_code != 0:
            raise RuntimeError(
                f"fiber {operation} failed with status {result.return_code}: {command}"
            )

    async def _upload_file(self, environment, source: Path, target: str, label: str):
        try:
            await environment.upload_file(source, target)
        except Exception as error:
            raise RuntimeError(
                f"fiber {label} upload failed ({type(error).__name__})"
            ) from None

    async def setup(self, environment: BaseEnvironment) -> None:
        home_value = self._host_env(FIBER_HOME_ENV)
        home = Path(home_value) if home_value is not None else None
        label = resolve_credential_label(home)
        credential = codex_credential_copy(home, label=label)
        if credential.source.is_symlink() or not credential.source.is_file():
            raise RuntimeError("fiber codex credential is not a regular host file")

        binary_dir = self._host_directory(FIBER_BIN_DIR_ENV)
        binary = DeclaredTransfer(
            source=binary_dir / "fiber",
            destination=CONTAINER_BINARY_PATH,
            mode=0o755,
        )
        keeper = DeclaredTransfer(
            source=binary_dir / "fiber-keeper",
            destination=f"{CONTAINER_BINARY_DIR}/fiber-keeper",
            mode=0o755,
        )
        for copy, leaf in ((binary, "fiber"), (keeper, "fiber-keeper")):
            if copy.source.is_symlink() or not copy.source.is_file():
                raise RuntimeError(f"fiber {leaf} is not a regular host file")

        extension = self._host_directory(FIBER_CODEX_EXTENSION_SRC_ENV)
        credential_pre, credential_post = credential_setup_commands(credential)
        binary_pre, binary_post = binary_setup_commands(binary, keeper)
        pre_upload = credential_pre + binary_pre + (
            f"mkdir -p {CONTAINER_EXTENSION_DIR}",
            f"mkdir -p {CONTAINER_CONFIG_DIR}",
        )
        for command in pre_upload:
            result = await environment.exec(command=command)
            self._checked(result, command, "container setup")

        await self._upload_file(
            environment,
            credential.source,
            f"{STAGING_DIR}/{credential.source.name}",
            "codex credential",
        )
        await self._upload_file(environment, binary.source, binary.destination, "binary")
        await self._upload_file(environment, keeper.source, keeper.destination, "keeper")
        try:
            await environment.upload_dir(extension, CONTAINER_EXTENSION_PATH)
        except Exception as error:
            raise RuntimeError(
                f"fiber provider upload failed ({type(error).__name__})"
            ) from None

        host_config = host_config_staging_path(home)
        try:
            host_config.write_text(container_config_text(label), encoding="utf-8")
        except OSError as error:
            raise RuntimeError(
                f"fiber config staging failed ({type(error).__name__})"
            ) from None
        await self._upload_file(
            environment,
            host_config,
            CONTAINER_CONFIG_STAGING,
            "config",
        )

        for command in credential_post + binary_post:
            result = await environment.exec(command=command)
            self._checked(result, command, "container setup")
        command = extension_install_command()
        result = await environment.exec(command=command)
        self._checked(result, command, "provider install")

        config_post = (
            f"mv {CONTAINER_CONFIG_STAGING} {CONTAINER_CONFIG_PATH}",
            f"chmod {CONFIG_MODE:o} {CONTAINER_CONFIG_PATH}",
            f"test -f {CONTAINER_CONFIG_PATH}",
        )
        for command in config_post:
            result = await environment.exec(command=command)
            self._checked(result, command, "container setup")

        await run_guarded_git_identity(environment)

    def network_allowlist(self) -> NetworkAllowlist:
        return NetworkAllowlist(domains=[ALLOWLIST_HOST])

    def _events_output(self) -> Path:
        return Path(self.logs_dir) / DEFAULT_EVENTS_OUTPUT

    @staticmethod
    def command_for(instruction: str, model_name: str) -> str:
        # Every cell runs at thinking high so Fiber matches the Codex CLI arm's effort.
        return (
            f"printf '%s' {shlex.quote(instruction)} "
            f"| {CONTAINER_BINARY_PATH} ask --model {shlex.quote(model_name)} "
            f"-c model_reasoning_effort=high - "
            f"> {EVENTS_CONTAINER_PATH}"
        )

    async def _check_allowlist(
        self, environment: BaseEnvironment
    ) -> dict[str, str] | None:
        agent_env = environment.agent_process_env(None)
        for command in probe_commands()[:2]:
            result = await environment.exec(command=command, env=agent_env)
            if result.return_code != 0:
                raise RuntimeError("fiber allowlist probe failed before the model call")

        allow_result = await environment.exec(
            command=_proxy_connect_probe_command(ALLOWLIST_HOST), env=agent_env
        )
        allow_reply = getattr(allow_result, "stdout", None) or ""
        control_result = await environment.exec(
            command=_proxy_connect_probe_command(CONTROL_HOST), env=agent_env
        )
        control_reply = getattr(control_result, "stdout", None) or ""
        if not isinstance(allow_reply, str):
            allow_reply = str(allow_reply)
        if not isinstance(control_reply, str):
            control_reply = str(control_reply)
        if not allow_reply.lstrip().startswith("HTTP/1.1 200 "):
            raise RuntimeError(
                f"fiber allowlist probe received no allowed CONNECT reply from {ALLOWLIST_HOST}"
            )
        if not control_reply.lstrip().startswith("HTTP/1.1 403 "):
            raise RuntimeError(
                f"fiber allowlist probe did not block control host {CONTROL_HOST}"
            )
        return agent_env

    async def _capture_usage(self, environment, context) -> None:
        events_output = self._events_output()
        try:
            await environment.download_file(EVENTS_CONTAINER_PATH, events_output)
            totals, _diagnostics = read_usage(events_output)
        except Exception as error:
            raise RuntimeError(
                f"fiber usage capture failed ({type(error).__name__})"
            ) from None

        input_tokens = totals["input"]
        cache_tokens = totals["cache_read"]
        context.n_input_tokens = (
            input_tokens + cache_tokens
            if input_tokens is not None and cache_tokens is not None
            else None
        )
        context.n_cache_tokens = cache_tokens
        context.n_output_tokens = totals["output"]

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        if not self.model_name:
            raise RuntimeError("Fiber model name is required")
        agent_env = await self._check_allowlist(environment)
        try:
            result = await environment.exec(
                command=self.command_for(instruction, self.model_name),
                env=agent_env,
            )
        except Exception:
            try:
                await self._capture_usage(environment, context)
            except RuntimeError:
                pass
            raise

        await self._capture_usage(environment, context)
        if result.return_code != 0:
            raise RuntimeError(f"fiber ask exited with status {result.return_code}")
