"""pi under each tool setup, through pi's own settings.

Every interface used here was read from the pinned version's package: its
``docs/settings.md``, ``docs/cli.md``, ``docs/codemode.md`` and
``docs/session-format.md``, and ``dist/``.
"""

from __future__ import annotations

import json
import re
import shlex
from collections.abc import Mapping
from pathlib import Path

from eval_container import (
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

PI_VERSION = "1.11.0"
PI_PACKAGE = f"@earendil-works/pi-coding-agent@{PI_VERSION}"
AGENT_DIR = f"{RUN_DIR}/pi-agent"
SESSION_DIR = f"{RUN_DIR}/pi-sessions"
# pi's name for the ChatGPT subscription provider, in `auth.json`.
CODEX_AUTH_KEY = "openai-codex"
KEY_ENV = {"openai": "OPENAI_API_KEY", "anthropic": "ANTHROPIC_API_KEY"}
# `settings.json` per setup; None writes none, so pi runs as shipped.
SETTINGS: dict[str, dict | None] = {
    "all-tools": None,
    "bash-only": {"defaultTools": ["bash"]},
    "code-mode-only": {
        "defaultTools": ["+codemode"],
        "codemode": {"mode": "only"},
    },
}
# A declaration's heading in the `codemode` prompt section.
_HEADING = re.compile(r"^### `([^`]+)`(?: \(`([^`]+)`\))?$", re.MULTILINE)


def codex_auth(env: Mapping[str, str]) -> dict:
    """The `auth.json` holding only the host's Codex subscription login."""
    agent_dir = env.get("PI_CODING_AGENT_DIR")
    directory = (
        Path(agent_dir)
        if agent_dir
        else Path(env.get("HOME") or Path.home()) / ".pi" / "agent"
    )
    try:
        stored = json.loads((directory / "auth.json").read_text(encoding="utf-8"))
        entry = stored[CODEX_AUTH_KEY]
        if entry["type"] != "oauth":
            raise KeyError("type")
    except (OSError, ValueError, KeyError, TypeError):
        raise RuntimeError(
            f"pi has no Codex login: run `pi auth login {CODEX_AUTH_KEY}`"
        ) from None
    return {CODEX_AUTH_KEY: entry}


class PiSession:
    """pi in one container: set up, then one `pi --print` process per turn."""

    def __init__(
        self,
        container: Container,
        *,
        provider: str,
        model: str,
        setup: str,
        env: Mapping[str, str],
        node_install: str,
    ) -> None:
        self.container = container
        self.provider = provider
        self.model = model
        self.setup = setup
        self.env = env
        self.node_install = node_install
        self.turns = 0
        self.entries: list[dict] = []

    async def prepare(self) -> None:
        box = self.container
        await box.start()
        await box.run(
            "command -v curl >/dev/null || "
            "(apt-get update && apt-get install -y curl)",
            root=True,
        )
        await box.run(
            f"set -e; {self.node_install} && "
            f"npm install -g --ignore-scripts {PI_PACKAGE} && pi --version"
        )
        await box.run(f"mkdir -p {AGENT_DIR} {SESSION_DIR}")
        if SETTINGS[self.setup] is not None:
            await box.put(
                json.dumps(SETTINGS[self.setup]), f"{AGENT_DIR}/settings.json"
            )
        if self.provider == "codex":
            auth = codex_auth(self.env)
            box.secrets += tuple(token_strings(auth))
            await box.put(json.dumps(auth), f"{AGENT_DIR}/auth.json")
        await box.put_key(self.env, KEY_ENV.get(self.provider))

    def command(self) -> str:
        resume = "--continue " if self.turns > 1 else ""
        out = f"{RUN_DIR}/turn-{self.turns}"
        return (
            f'. "$HOME/.nvm/nvm.sh" && . {SECRET_ENV} && '
            f"PI_OFFLINE=1 PI_CODING_AGENT_DIR={AGENT_DIR} "
            f"pi --print --mode json --model {shlex.quote(self.model)} "
            # --no-approve: a task repository's own settings change nothing.
            f"--session-dir {SESSION_DIR} --no-approve {resume}"
            f"< {PROMPT} > {out}.events.jsonl 2> {out}.stderr"
        )

    async def send(self, text: str) -> None:
        box = self.container
        self.turns += 1
        await box.put(text, PROMPT)
        result = await box.environment.exec(command=self.command())
        if result.return_code != 0:
            name = f"turn-{self.turns}.stderr"
            tail = await box.read(f"{RUN_DIR}/{name}", name)
            raise RuntimeError(
                f"pi exited {result.return_code}\n"
                + "\n".join(tail.splitlines()[-10:])
            )
        files = (await box.run(f"ls {SESSION_DIR}/*.jsonl")).split()
        if len(files) != 1:
            raise RuntimeError(f"expected one pi session file, got {len(files)}")
        self.entries = json_lines(await box.read(files[0], "session.jsonl"))
        self._check_replies()

    def _check_replies(self) -> None:
        replies = [m for m in _messages(self.entries) if m.get("role") == "assistant"]
        if not replies or replies[-1].get("stopReason") in ("error", "aborted"):
            raise RuntimeError("pi's turn did not end with a model reply")
        # pi matches `--model` loosely, so check what really answered.
        for reply in replies:
            used = f"{reply.get('provider')}/{reply.get('model')}"
            if used != self.model:
                raise RuntimeError(f"pi ran {used}, not {self.model}")

    async def tool_results(self) -> list[ToolResult]:
        return tool_results(self.entries)

    def measures(self) -> dict:
        return measures(self.entries)


def _messages(entries: list[dict]) -> list[dict]:
    return [e["message"] for e in entries if e.get("type") == "message"]


def _blocks(message: dict, kind: str) -> list[dict]:
    content = message.get("content")
    if not isinstance(content, list):
        return []
    return [b for b in content if isinstance(b, dict) and b.get("type") == kind]


def tool_results(entries: list[dict]) -> list[ToolResult]:
    calls: dict[str, dict] = {}
    results = []
    for message in _messages(entries):
        for call in _blocks(message, "toolCall"):
            calls[call.get("id")] = call.get("arguments") or {}
        name = message.get("toolName")
        if message.get("role") != "toolResult" or name not in ("bash", "codemode"):
            continue
        arguments = calls.get(message.get("toolCallId"), {})
        code_mode = name == "codemode"
        call = arguments.get("code" if code_mode else "command")
        if isinstance(call, str):
            output = "\n".join(b.get("text", "") for b in _blocks(message, "text"))
            results.append(ToolResult(call, output, code_mode))
    return results


def declared_tools(entries: list[dict]) -> tuple[str, ...] | None:
    """Every tool declared on some request of the session.

    The session logs the active tools. Code mode's `only` mode leaves some of
    their declarations out of requests and lists those, declaration and all,
    in the logged `codemode` prompt section, so they are taken away.
    """
    active: set[str] = set()
    section = ""
    declared: set[str] = set()
    requested = False
    for entry in entries:
        if entry.get("type") == "compaction":
            message = entry.get("systemMessage") or {}
            active, section = set(), ""
        else:
            message = entry.get("message") or {}
        if message.get("role") == "system":
            active |= {t["name"] for t in message.get("toolsAdded") or []}
            active -= {t["name"] for t in message.get("toolsRemoved") or []}
            sections = message.get("sections") or {}
            if "codemode" in sections:
                section = sections["codemode"] or ""
        elif message.get("role") == "assistant":
            requested = True
            hidden = {m[2] or m[1] for m in _HEADING.finditer(section)}
            declared |= active - hidden
    if not requested or not declared:
        return None
    return tuple(sorted(declared))


def measures(entries: list[dict]) -> dict:
    """Counts over every model call the session records."""
    usages = []
    requests = 0
    tool_calls = 0
    for entry in entries:
        kind = entry.get("type")
        message = entry.get("message") or {}
        if kind == "message" and message.get("role") == "assistant":
            requests += 1
            usages.append(message.get("usage") or {})
            tool_calls += len(_blocks(message, "toolCall"))
        elif kind == "usage" or (
            kind in ("compaction", "branch_summary") and entry.get("usage")
        ):
            requests += 1
            usages.append(entry.get("usage") or {})
        elif message.get("role") == "toolResult" and message.get("usage"):
            # Model calls a tool made, such as a script's classifier calls.
            requests += 1
            usages.append(message["usage"])
    return {
        "input_tokens": total([count(u.get("input")) for u in usages]),
        "cache_read_tokens": total([count(u.get("cacheRead")) for u in usages]),
        "output_tokens": total([count(u.get("output")) for u in usages]),
        "requests": requests,
        "tool_calls": tool_calls,
        "declared_tools": declared_tools(entries),
    }


class PiHarness(HarborHarness):
    agent_class = "PiEvalAgent"
    only_tool = {"bash-only": "bash", "code-mode-only": "codemode"}

    def login_missing(self, models: list[str], env: Mapping[str, str]) -> str | None:
        if any(m.startswith("codex/") for m in models):
            try:
                codex_auth(env)
            except RuntimeError as error:
                return str(error)
        return None


PI = PiHarness()
