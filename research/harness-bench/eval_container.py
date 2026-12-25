"""What the pi and Fiber adapters share: the container, and the host side.

The container side talks to a Harbor environment through ``exec``,
``upload_file``, ``upload_dir`` and ``download_file`` only, so a fake stands
in for it in tests. The host side runs one Harbor trial per cell. Neither
imports Harbor.

A key reaches the container as a file the harness's command sources, never
as an argument: Harbor's Docker environment turns an ``exec`` environment
into ``-e NAME=value`` arguments on the host.
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import subprocess
import tempfile
from collections.abc import Callable, Mapping
from pathlib import Path

from eval_protocol import CellOutcome, Drive

HERE = Path(__file__).resolve().parent
RUN_DIR = "/tmp/eval"
SECRET_ENV = f"{RUN_DIR}/secret.env"
PROMPT = f"{RUN_DIR}/prompt.txt"
KEY_ENVS = ("OPENAI_API_KEY", "ANTHROPIC_API_KEY")
WITHHELD = "[key withheld]"


class Container:
    """One task container, as an adapter uses it."""

    def __init__(self, environment, logs: Path, secrets: tuple[str, ...]) -> None:
        self.environment = environment
        self.logs = logs
        self.secrets = tuple(s for s in secrets if s)
        self.owner = ""
        self.home = ""

    async def run(self, command: str, *, root: bool = False) -> str:
        user = {"user": "root"} if root else {}
        result = await self.environment.exec(command=command, **user)
        if result.return_code != 0:
            tail = "\n".join(self.redact(result.stderr or "").splitlines()[-10:])
            raise RuntimeError(
                f"container command failed with status {result.return_code}: "
                f"{command}\n{tail}"
            )
        return result.stdout or ""

    async def start(self) -> None:
        """Make the run directory, owned by the task's agent user."""
        self.owner = (await self.run('echo "$(id -u):$(id -g)"')).strip()
        self.home = (await self.run('echo "$HOME"')).strip()
        await self.run(f"mkdir -p {RUN_DIR} && chmod 700 {RUN_DIR}")

    async def put(self, text: str, path: str) -> None:
        """Write ``text`` to a file only the agent user can read."""
        with tempfile.TemporaryDirectory() as temp:
            source = Path(temp) / "upload"
            source.touch(mode=0o600)
            source.write_text(text, encoding="utf-8")
            await self.environment.upload_file(source, path)
        quoted = shlex.quote(path)
        await self.run(
            f"chown {self.owner} {quoted} && chmod 600 {quoted}", root=True
        )

    async def put_key(self, env: Mapping[str, str], name: str | None) -> None:
        line = f"export {name}={shlex.quote(env[name])}\n" if name else ""
        await self.put(line, SECRET_ENV)

    def redact(self, text: str) -> str:
        for secret in self.secrets:
            text = text.replace(secret, WITHHELD)
        return text

    async def read(self, path: str, name: str) -> str:
        """Fetch a container file, keeping a copy without any key in the logs."""
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp) / name
            await self.environment.download_file(path, target)
            text = self.redact(target.read_text(encoding="utf-8", errors="replace"))
        self.logs.mkdir(parents=True, exist_ok=True)
        (self.logs / name).write_text(text, encoding="utf-8")
        return text


def json_lines(text: str) -> list[dict]:
    records = []
    for line in text.splitlines():
        if line.strip():
            record = json.loads(line)
            if isinstance(record, dict):
                records.append(record)
    return records


def token_strings(value: object) -> list[str]:
    """Every long string of a stored login, to withhold from the logs."""
    if isinstance(value, dict):
        value = list(value.values())
    if isinstance(value, list):
        return [s for item in value for s in token_strings(item)]
    return [value] if isinstance(value, str) and len(value) >= 16 else []


def count(value: object) -> int | None:
    return value if type(value) is int and value >= 0 else None


def total(values: list[int | None]) -> int | None:
    return None if any(v is None for v in values) else sum(values)


def write_outcome(path: Path, outcome: dict) -> None:
    partial = path.with_name(path.name + ".partial")
    partial.write_text(json.dumps(outcome), encoding="utf-8")
    os.replace(partial, path)


def host_missing(env: Mapping[str, str]) -> str | None:
    """The host program a real run needs and does not have."""
    for program in ("docker", "harbor"):
        if shutil.which(program, path=env.get("PATH", "")) is None:
            return f"{program} is not on PATH"
    return None


class HarborHarness:
    """Runs each cell as one Harbor trial with the harness's Harbor agent."""

    agent_class: str
    unsupported: Mapping[str, str] = {}
    only_tool: Mapping[str, str] = {}

    def __init__(self, run: Callable = subprocess.run) -> None:
        self._run = run

    def missing(self, models: list[str], env: Mapping[str, str]) -> str | None:
        return host_missing(env) or self.login_missing(models, env)

    def login_missing(self, models: list[str], env: Mapping[str, str]) -> str | None:
        raise NotImplementedError

    def command(self, spec, work: Path) -> list[str]:
        kwargs = {
            "tool_setup": spec.setup,
            "provider": spec.model.partition("/")[0],
            "outcome_output": work / "outcome.json",
            "logs_output": work / "logs",
        }
        command = ["harbor", "run", "-p", str(spec.task_dir.resolve())]
        command += ["--agent", f"eval_harbor:{self.agent_class}"]
        command += ["--model", spec.harness_model]
        for name, value in kwargs.items():
            command += ["--ak", f"{name}={value}"]
        command += ["--jobs-dir", str(work / "jobs"), "--job-name", "cell"]
        return command + ["--n-concurrent", "1", "--yes"]

    async def run_cell(self, spec) -> CellOutcome:
        work = spec.work_dir.resolve()
        work.mkdir(parents=True, exist_ok=True)
        env = dict(spec.env)
        path = env.get("PYTHONPATH")
        env["PYTHONPATH"] = f"{HERE}{os.pathsep}{path}" if path else str(HERE)
        done = self._run(
            self.command(spec, work),
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        log = done.stdout + done.stderr
        for name in KEY_ENVS:
            if env.get(name):
                log = log.replace(env[name], WITHHELD)
        (work / "harbor.log").write_text(log, encoding="utf-8")
        if done.returncode != 0:
            raise RuntimeError(f"harbor exited {done.returncode}; see {work}/harbor.log")
        passed = _verdict(work / "jobs" / "cell")
        data = json.loads((work / "outcome.json").read_text(encoding="utf-8"))
        tools = data.pop("declared_tools")
        return CellOutcome(
            drive=Drive(**data.pop("drive")),
            passed=passed,
            declared_tools=None if tools is None else tuple(tools),
            **data,
        )


def _verdict(job: Path) -> bool:
    """Whether the hidden tests passed, from the one trial's result."""
    results = list(job.glob("*/result.json"))
    if len(results) != 1:
        raise RuntimeError(f"expected one trial result under {job}, got {len(results)}")
    result = json.loads(results[0].read_text(encoding="utf-8"))
    if result.get("exception_info"):
        kind = result["exception_info"].get("exception_type")
        raise RuntimeError(f"the trial raised {kind}; see {results[0]}")
    rewards = (result.get("verifier_result") or {}).get("rewards") or {}
    if "reward" not in rewards:
        raise RuntimeError(f"the trial has no reward; see {results[0]}")
    return rewards["reward"] == 1
