"""Fiber under each tool setup, through Fiber's own settings.

All tools is a fresh install: every first-party extension of this tree
(``docs/extensions.md``, "A fresh install"). The restricted setups add only
tool modes to the global config (``docs/tools.md``, "Which tools the model
sees").
"""

from __future__ import annotations

import json
import re
import shlex
import shutil
import tempfile
from collections.abc import Mapping
from pathlib import Path

from eval_container import (
    HERE,
    PROMPT,
    RUN_DIR,
    SECRET_ENV,
    Container,
    HarborHarness,
    count,
    json_lines,
    token_strings,
    total,
)
from eval_protocol import ToolResult
from fiber_agent import (
    CONTAINER_BINARY_DIR,
    CONTAINER_BINARY_PATH,
    CONTAINER_KEEPER_PATH,
    FIBER_BINARY_NAME,
    FIBER_KEEPER_NAME,
    codex_credential_source,
    container_config_text,
    resolve_credential_label,
)

REPO = HERE.parents[1]
KEY_ENV = {"openai": "OPENAI_API_KEY", "anthropic": "ANTHROPIC_API_KEY"}
# The global config keys each setup adds. `tools_default` covers built-ins
# only, so bash only switches the code mode extension's tool off by name.
TOOL_SETTINGS: dict[str, dict] = {
    "all-tools": {},
    "bash-only": {
        "tools_default": "off",
        "tools": {"shell": {"mode": "on"}, "codemode": {"mode": "off"}},
    },
    "code-mode-only": {"tools_default": "script_only"},
}
_LUA_TOKEN = (
    r"""(?P<quoted>(["'])(?:\\.|(?!\2)[^\\\n])*\2)"""
    r"""|--\[(?P<c>=*)\[.*?\](?P=c)\]"""
    r"""|(?P<comment>--[^\n]*)"""
    r"""|\[(?P<l>=*)\[(?P<long>.*?)\](?P=l)\]"""
)


def extension_sources() -> list[Path]:
    """Every first-party extension a fresh install has."""
    return sorted(
        path.parent
        for folder in ("providers", "extensions")
        for path in (REPO / folder).glob("*/extension.json")
    )


def codex_login(env: Mapping[str, str]) -> tuple[str, Path]:
    """The configured label and stored Codex credential of the host's Fiber."""
    home = env.get("FIBER_HOME")
    label = resolve_credential_label(home)
    source = codex_credential_source(home, label=label)
    if source.is_symlink() or not source.is_file():
        raise RuntimeError("Fiber has no Codex login: run `fiber login codex`")
    return label, source


def package_reviewer(provider: str) -> str:
    """The provider package's own ``reviewer_model``, with the provider prefix.

    Read from the package, never copied: a session on this model would
    otherwise select no reviewer (``docs/permissions.md``, "The reviewer").
    Naming it in ``reviewer.model`` makes the reviewer explicit, so the
    kit's runs have one even when the model under test is the same.
    """
    package = REPO / "providers" / provider / "providers" / f"{provider}.json"
    model = json.loads(package.read_text(encoding="utf-8")).get("reviewer_model")
    if not isinstance(model, str) or not model:
        raise RuntimeError(f"{package} names no reviewer_model")
    return f"{provider}/{model}"


def config_text(provider: str, label: str | None, setup: str) -> str:
    """The container's global ``config.json`` for one Fiber cell.

    The codex credential label goes in only for codex, through the shared
    ``container_config_text``; the reviewer model is set for every provider,
    and the setup's tool modes for a restricted one.
    """
    config = json.loads(container_config_text(label)) if label else {}
    config["reviewer"] = {"model": package_reviewer(provider)}
    config.update(TOOL_SETTINGS[setup])
    return json.dumps(config)


def binaries(env: Mapping[str, str]) -> list[tuple[Path, str]]:
    directory = env.get("FIBER_BIN_DIR")
    pairs = [
        (FIBER_BINARY_NAME, CONTAINER_BINARY_PATH),
        (FIBER_KEEPER_NAME, CONTAINER_KEEPER_PATH),
    ]
    if not directory or not Path(directory).is_absolute():
        raise RuntimeError(
            "set FIBER_BIN_DIR to the absolute dir holding the static fiber "
            "and fiber-keeper built from this tree"
        )
    for name, _ in pairs:
        source = Path(directory) / name
        if source.is_symlink() or not source.is_file():
            raise RuntimeError(f"{name} is not in FIBER_BIN_DIR")
    return [(Path(directory) / name, target) for name, target in pairs]


class FiberSession:
    """Fiber in one container: `fiber ask`, then `--resume` per later turn."""

    def __init__(
        self,
        container: Container,
        *,
        provider: str,
        model: str,
        setup: str,
        env: Mapping[str, str],
    ) -> None:
        self.container = container
        self.provider = provider
        self.model = model
        self.setup = setup
        self.env = env
        self.turns = 0
        self.session_id = ""
        self.events: list[dict] = []

    async def prepare(self) -> None:
        box = self.container
        uploads = binaries(self.env)
        await box.start()
        await box.run(f"mkdir -p {CONTAINER_BINARY_DIR}")
        for source, target in uploads:
            await box.environment.upload_file(source, target)
            await box.run(f"chmod 755 {target}", root=True)
        for source in extension_sources():
            target = f"{RUN_DIR}/ext/{source.parent.name}/{source.name}"
            await box.run(f"mkdir -p {target}")
            await box.environment.upload_dir(source, target)
            await box.run(f"{CONTAINER_BINARY_PATH} extension install {target}")
        await self._write_config()
        await box.put_key(self.env, KEY_ENV.get(self.provider))

    async def _write_config(self) -> None:
        """The global config every cell gets, and for codex the one login.

        The label goes into the config and the credential file only; it stays
        out of every command, as the stored entry's tokens do.
        """
        box = self.container
        label = None
        if self.provider == "codex":
            label, source = codex_login(self.env)
            stored = source.read_text(encoding="utf-8")
            try:
                tokens = token_strings(json.loads(stored))
            except ValueError:
                tokens = token_strings(stored.strip())
            box.secrets += (label, *tokens)
        with tempfile.TemporaryDirectory() as temp:
            (Path(temp) / "config.json").write_text(
                config_text(self.provider, label, self.setup), encoding="utf-8"
            )
            if label is not None:
                staged = Path(temp) / "credentials" / "codex"
                staged.mkdir(parents=True)
                shutil.copyfile(source, staged / label)
            home = shlex.quote(f"{box.home}/.fiber")
            await box.run(f"mkdir -p {home}")
            await box.environment.upload_dir(Path(temp), f"{box.home}/.fiber")
        await box.run(
            f"chown -R {box.owner} {home} && chmod -R go-rwx {home}", root=True
        )

    def command(self) -> str:
        resume = (
            f"--resume {shlex.quote(self.session_id)} " if self.session_id else ""
        )
        out = f"{RUN_DIR}/turn-{self.turns}"
        return (
            f". {SECRET_ENV} && {CONTAINER_BINARY_PATH} ask "
            f"--model {shlex.quote(self.model)} {resume}- "
            f"< {PROMPT} > {out}.events.jsonl 2> {out}.stderr"
        )

    async def send(self, text: str) -> None:
        box = self.container
        self.turns += 1
        await box.put(text, PROMPT)
        result = await box.environment.exec(command=self.command())
        name = f"turn-{self.turns}.stderr"
        errors = await box.read(f"{RUN_DIR}/{name}", name)
        if result.return_code != 0:
            raise RuntimeError(
                f"fiber ask exited {result.return_code}\n"
                + "\n".join(errors.splitlines()[-10:])
            )
        name = f"turn-{self.turns}.events.jsonl"
        self.events += json_lines(await box.read(f"{RUN_DIR}/{name}", name))
        if not self.session_id:
            self.session_id = next(
                (e["session_id"] for e in self.events if e.get("session_id")), ""
            )
            if not self.session_id:
                raise RuntimeError("fiber ask reported no session id")

    async def tool_results(self) -> list[ToolResult]:
        return tool_results(self.events)

    def measures(self) -> dict:
        return measures(self.events)


def _durable(events: list[dict]) -> list[dict]:
    """Each durable line once, in order."""
    by_position = {
        (e.get("session_id"), e["seq"]): e for e in events if "seq" in e
    }
    return list(by_position.values())


def _lua_as_script(source: str) -> str:
    """The script with comments dropped and long strings quoted.

    The done check looks for quoted strings and knows no Lua.
    """
    def replace(match: re.Match) -> str:
        if match["quoted"]:
            return match["quoted"]
        if match["long"] is not None:
            text = match["long"].replace("\\", "\\\\").replace("`", "\\`")
            return f"`{text}`"
        return " "

    return re.sub(_LUA_TOKEN, replace, source, flags=re.DOTALL)


def _arguments(call: dict) -> object:
    return call.get("repaired") or call.get("arguments")


def tool_results(events: list[dict]) -> list[ToolResult]:
    calls: dict[str, dict] = {}
    durable = _durable(events)
    # An inner call without a tool_call_started never ran (docs/events.md,
    # "What the reader can tell about work that was in flight"): a denied
    # request stays out of the record a script's output is read against.
    started = {
        e.get("action_id") for e in durable if e.get("kind") == "tool_call_started"
    }
    # The shell commands each code mode script's inner calls ran, by the
    # script's action id. The log records them, so no quoted string is read.
    inner: dict[str, list[str]] = {}
    results = []
    for event in durable:
        payload = event.get("payload") or {}
        action = event.get("action_id")
        ran_by = payload.get("ran_by")
        if event.get("kind") == "tool_call_requested" and ran_by:
            arguments = _arguments(payload)
            outer = ran_by.get("outer_action_id")
            if (
                outer
                and action in started
                and payload.get("name") == "shell"
                and isinstance(arguments, dict)
                and isinstance(arguments.get("command"), str)
            ):
                inner.setdefault(outer, []).append(arguments["command"])
        elif event.get("kind") == "tool_call_requested":
            calls[action] = payload
        elif event.get("kind") == "tool_call_completed" and action in calls:
            call = calls[action]
            arguments = _arguments(call)
            name = call.get("name")
            if name not in ("shell", "codemode") or not isinstance(arguments, dict):
                continue
            code_mode = name == "codemode"
            text = arguments.get("source" if code_mode else "command")
            if not isinstance(text, str):
                continue
            output = "\n".join(
                part.get("text", "")
                for part in payload.get("content") or []
                if part.get("type") == "text"
            )
            if code_mode:
                text = _lua_as_script(text)
            ran = tuple(inner.get(action, ())) if code_mode else None
            results.append(ToolResult(text, output, code_mode, ran))
    return results


def measures(events: list[dict]) -> dict:
    """Counts and declared tools from the event log."""
    usage: dict[str, dict] = {}
    calls: set[str] = set()
    declared: set[str] = set()
    for event in _durable(events):
        kind = event.get("kind")
        payload = event.get("payload") or {}
        if kind == "usage_recorded":
            # A generation's latest line replaces its earlier one.
            usage[payload.get("generation_id")] = payload.get("tokens") or {}
        elif kind == "tool_call_requested" and not payload.get("ran_by"):
            calls.add(event.get("action_id"))
        elif kind == "preamble_built":
            declared |= {tool["name"] for tool in payload.get("tools") or []}
    tokens = list(usage.values())
    return {
        "input_tokens": total([count(t.get("input")) for t in tokens]),
        "cache_read_tokens": total([count(t.get("cache_read")) for t in tokens]),
        "output_tokens": total([count(t.get("output")) for t in tokens]),
        "requests": len(usage),
        "tool_calls": len(calls),
        "declared_tools": tuple(sorted(declared)) or None,
    }


class FiberHarness(HarborHarness):
    agent_class = "FiberEvalAgent"
    only_tool = {"bash-only": "shell", "code-mode-only": "codemode"}

    def login_missing(self, models: list[str], env: Mapping[str, str]) -> str | None:
        try:
            binaries(env)
            if any(m.startswith("codex/") for m in models):
                codex_login(env)
        except RuntimeError as error:
            return str(error)
        return None


FIBER = FiberHarness()
