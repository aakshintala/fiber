#!/usr/bin/env python3
"""Run the tool-setup eval matrix, resume it and write the results file.

A cell is one (model, harness, setup, task, run). A finished cell is saved
as one file under ``<out>/cells/``, so a rerun skips it. ``<out>/results.md``
is rebuilt from every saved cell.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import shutil
import sys
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass, field
from decimal import Decimal
from pathlib import Path
from typing import Protocol

sys.path.insert(0, str(Path(__file__).resolve().parent))

from eval_fiber import FIBER  # noqa: E402
from eval_pi import PI  # noqa: E402
from eval_protocol import MAX_KEEP_GOING, CellOutcome  # noqa: E402


@dataclass(frozen=True)
class Provider:
    # The environment variable holding the API key; None means the
    # harness's own subscription login.
    key_env: str | None
    host: str
    # Harness name to the model name that harness takes.
    model_names: Mapping[str, str]


# The one table of providers. Anything else is refused.
PROVIDERS: dict[str, Provider] = {
    "codex": Provider(
        None,
        "chatgpt.com",
        {"pi": "openai-codex/{model}", "fiber": "codex/{model}"},
    ),
    "openai": Provider(
        "OPENAI_API_KEY",
        "api.openai.com",
        {"pi": "openai/{model}", "fiber": "openai/{model}"},
    ),
    "anthropic": Provider(
        "ANTHROPIC_API_KEY",
        "api.anthropic.com",
        {"pi": "anthropic/{model}", "fiber": "anthropic/{model}"},
    ),
}

SETUPS = ("all-tools", "bash-only", "code-mode-only")
TOOL_NAME = re.compile(r"[A-Za-z0-9_.:-]+")
# An Anthropic key starting so is a Claude subscription's OAuth token.
SUBSCRIPTION_TOKEN_PREFIX = "sk-ant-oat"
DEFAULT_RUNS = 3
MIN_COMPARABLE_RUNS = 3
MODEL_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]*")


@dataclass(frozen=True)
class CellSpec:
    """Everything a harness gets to run one cell."""

    model: str
    harness_model: str
    setup: str
    task: str
    run: int
    # A copy of the task whose agent phase may reach only `allowed_host`.
    task_dir: Path
    work_dir: Path
    instruction: str
    allowed_host: str
    # The environment for any process the harness starts: it holds this
    # provider's key and no other. A key goes to a container through this
    # environment, never through an argument.
    env: Mapping[str, str] = field(repr=False)


class Harness(Protocol):
    # Setup to why the harness's own settings cannot express it. The kit
    # starts no container for such a cell.
    unsupported: Mapping[str, str]
    # Restricted setup to the one tool the model may be declared in it.
    only_tool: Mapping[str, str]

    def missing(self, models: list[str], env: Mapping[str, str]) -> str | None:
        """What a real run of these models lacks on this host, or None."""

    async def run_cell(self, spec: CellSpec) -> CellOutcome:
        """Run one cell in its own container, driven by ``eval_protocol.drive``.

        Raise when the cell did not finish, so a rerun tries it again.
        """


# Harnesses and the ticket-derived task environments shipped with the kit.
HARNESSES: dict[str, Harness] = {"pi": PI, "fiber": FIBER}
TASKS: dict[str, Path] = {
    name: Path(__file__).resolve().parent / "tasks" / name
    for name in ("install-token", "ticket-refactor", "fold-search", "review-docs")
}


class Refusal(Exception):
    """Why the command starts nothing."""


@dataclass(frozen=True)
class Plan:
    models: list[str]
    harnesses: list[str]
    setups: list[str]
    tasks: list[str]
    runs: int
    out: Path


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> None:
        raise Refusal(message)


def _names(flag: str, value: str) -> list[str]:
    names = value.split(",")
    if not all(names):
        raise Refusal(f"{flag} takes a comma-separated list with no empty entry")
    return list(dict.fromkeys(names))


def _known(kind: str, names: list[str], known: Mapping | tuple) -> list[str]:
    for name in names:
        if name not in known:
            raise Refusal(
                f"{kind} {name!r} is not wired into the kit; "
                f"wired: {', '.join(known) or 'none'}"
            )
    return names


def _split_model(entry: str, providers: Mapping[str, Provider]) -> tuple[str, str]:
    provider, slash, model = entry.partition("/")
    if not slash or provider not in providers:
        raise Refusal(
            f"model {entry!r} names no supported provider; use "
            f"<provider>/<model> with provider one of: {', '.join(providers)}"
        )
    if not MODEL_NAME.fullmatch(model):
        raise Refusal(f"model {entry!r} has an invalid model name")
    return provider, model


def parse_plan(
    argv: list[str],
    env: Mapping[str, str],
    providers: Mapping[str, Provider],
    harnesses: Mapping[str, Harness],
    tasks: Mapping[str, Path],
) -> Plan:
    """Check every argument and key, before anything starts."""
    # Arguments become cell labels, saved rows and paths, so none may hold a key.
    for provider in providers.values():
        key = env.get(provider.key_env) if provider.key_env else None
        if key and any(key in arg for arg in argv):
            raise Refusal(f"an argument holds the value of {provider.key_env}")
    parser = _Parser(prog="run.sh", allow_abbrev=False)
    parser.add_argument("--models", required=True, help="provider/model,...")
    parser.add_argument("--setups", required=True, help=",".join(SETUPS))
    parser.add_argument("--tasks", required=True, help="task,...")
    parser.add_argument("--harnesses", help="harness,... (default: all wired)")
    parser.add_argument("--runs", default=str(DEFAULT_RUNS), help="runs per cell")
    parser.add_argument("--out", default="eval-results", help="results directory")
    args = parser.parse_args(argv)

    # Through Decimal: int() alone refuses a very long string.
    runs = int(Decimal(args.runs)) if re.fullmatch(r"[0-9]+", args.runs) else 0
    if runs < 1:
        raise Refusal(f"--runs takes a whole number from 1, not {args.runs!r}")
    if args.harnesses is None:
        chosen = list(harnesses)
        if not chosen:
            raise Refusal("no harness is wired into the kit yet")
    else:
        chosen = _known("harness", _names("--harnesses", args.harnesses), harnesses)
    setups = _known("setup", _names("--setups", args.setups), SETUPS)
    chosen_tasks = _known("task", _names("--tasks", args.tasks), tasks)
    models = _names("--models", args.models)
    for entry in models:
        name, _ = _split_model(entry, providers)
        provider = providers[name]
        for harness in chosen:
            if harness not in provider.model_names:
                raise Refusal(
                    f"harness {harness!r} has no model name for provider {name!r}"
                )
        if provider.key_env is not None and not env.get(provider.key_env):
            raise Refusal(f"set {provider.key_env} to run model {entry!r}")
        if name == "anthropic" and env[provider.key_env].startswith(
            SUBSCRIPTION_TOKEN_PREFIX
        ):
            raise Refusal(
                f"{provider.key_env} holds a Claude subscription token; "
                "the kit uses an Anthropic API key only"
            )
    for name in chosen:
        harness = harnesses[name]
        if all(setup in harness.unsupported for setup in setups):
            continue
        lacking = harness.missing(models, env)
        if lacking:
            raise Refusal(f"harness {name!r} cannot run: {lacking}")
    return Plan(models, chosen, setups, chosen_tasks, runs, Path(args.out))


def redact(text: str, env: Mapping[str, str], providers: Mapping[str, Provider]) -> str:
    for provider in providers.values():
        key = env.get(provider.key_env) if provider.key_env else None
        if key:
            text = text.replace(key, "[key withheld]")
    return text


def cell_env(
    env: Mapping[str, str], provider: Provider, providers: Mapping[str, Provider]
) -> dict[str, str]:
    """``env`` without any provider key but this provider's."""
    others = {p.key_env for p in providers.values()} - {provider.key_env}
    return {name: value for name, value in env.items() if name not in others}


AGENT_HEADER = re.compile(r"\s*\[agent\]\s*(?:#.*)?$")
NETWORK_KEY = re.compile(r"\s*(network_mode|allowed_hosts)\s*=")
ANY_HEADER = re.compile(r"\s*\[")


def allow_only(task_toml: Path, host: str) -> None:
    """Limit the task's agent phase to ``host``; setup and verifier keep theirs."""
    lines = task_toml.read_text(encoding="utf-8").splitlines()
    override = ['network_mode = "allowlist"', f'allowed_hosts = ["{host}"]']
    at = next((i for i, line in enumerate(lines) if AGENT_HEADER.match(line)), None)
    if at is None:
        first = next(
            (i for i, line in enumerate(lines) if ANY_HEADER.match(line)), len(lines)
        )
        lines[first:first] = ["[agent]", *override, ""]
    else:
        end = next(
            (i for i in range(at + 1, len(lines)) if ANY_HEADER.match(lines[i])),
            len(lines),
        )
        body = [line for line in lines[at + 1 : end] if not NETWORK_KEY.match(line)]
        lines[at + 1 : end] = override + body
    text = "\n".join(lines) + "\n"
    parsed = tomllib.loads(text)
    agent = parsed.get("agent", {})
    if agent.get("network_mode") != "allowlist" or agent.get("allowed_hosts") != [host]:
        raise ValueError("could not limit the task's agent network to the provider")
    # A step's own agent policy would replace the task's.
    for step in parsed.get("steps", []):
        if {"network_mode", "allowed_hosts"} & step.get("agent", {}).keys():
            raise ValueError("a task step sets its own agent network policy")
    task_toml.write_text(text, encoding="utf-8")


KEY_FIELDS = ("model", "harness", "setup", "task", "run")
COUNT_FIELDS = (
    "input_tokens",
    "cache_read_tokens",
    "output_tokens",
    "requests",
    "tool_calls",
)


def _cell_id(model: str, harness: str, setup: str, task: str, run: int) -> str:
    key = json.dumps([model, harness, setup, task, run])
    return hashlib.sha256(key.encode()).hexdigest()[:24]


def _row(key: dict, outcome: CellOutcome) -> dict:
    """The saved row. Only typed values pass, so no harness text is saved."""
    row = dict(key)
    for name in COUNT_FIELDS:
        value = getattr(outcome, name)
        if value is not None and (type(value) is not int or value < 0):
            raise ValueError(f"the harness returned an invalid {name}")
        row[name] = value
    turns = outcome.drive.keep_going_turns
    if type(turns) is not int or not 0 <= turns <= MAX_KEEP_GOING:
        raise ValueError("the harness returned an invalid keep-going count")
    if type(outcome.drive.ended_done) is not bool or type(outcome.passed) is not bool:
        raise ValueError("the harness returned an invalid done or pass value")
    row["wall_seconds"] = float(outcome.drive.wall_seconds)
    row["keep_going_turns"] = turns
    row["ended_done"] = outcome.drive.ended_done
    row["passed"] = outcome.passed
    tools = outcome.declared_tools
    if tools is not None:
        if not all(type(t) is str and TOOL_NAME.fullmatch(t) for t in tools):
            raise ValueError("the harness returned an invalid declared tool name")
        tools = sorted(set(tools))
    # Nothing read is unavailable, not an empty tool list.
    row["declared_tools"] = tools or None
    return row


def _check_restriction(row: dict, harness: Harness) -> None:
    """A restricted cell that declared any other tool did not finish."""
    if row["setup"] == "all-tools" or row["declared_tools"] is None:
        return
    others = set(row["declared_tools"]) - {harness.only_tool[row["setup"]]}
    if others:
        raise ValueError(
            f"a {row['setup']} cell declared other tools: {', '.join(sorted(others))}"
        )


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    partial = path.with_name(path.name + ".partial")
    partial.write_text(text, encoding="utf-8")
    os.replace(partial, path)


def _read_saved(path: Path) -> dict | None:
    try:
        row = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError):
        return None
    return row if isinstance(row, dict) else None


def _load_rows(out: Path) -> list[dict]:
    rows = [
        row for path in (out / "cells").glob("*.json")
        if (row := _read_saved(path)) is not None
    ]
    return sorted(rows, key=lambda row: [row[name] for name in KEY_FIELDS])


def _number(value: float | None) -> str:
    if value is None:
        return "unavailable"
    return f"{value:.1f}" if isinstance(value, float) else str(value)


def _spread(values: list) -> str:
    if any(value is None for value in values):
        return "unavailable"
    mean = sum(values) / len(values)
    return f"{mean:.1f} ({_number(min(values))}-{_number(max(values))})"


def _table(header: list[str], rows: list[list[str]]) -> list[str]:
    lines = [header, ["---"] * len(header), *rows]
    return ["| " + " | ".join(line) + " |" for line in lines]


def render_results(rows: list[dict]) -> str:
    measured = (*COUNT_FIELDS, "wall_seconds", "keep_going_turns")
    titles = [
        "Input tokens",
        "Cache-read tokens",
        "Output tokens",
        "Requests",
        "Tool calls",
        "Wall time (s)",
        "Keep-going turns",
    ]
    cells = []
    for row in rows:
        key = [row["model"], row["harness"], row["setup"], row["task"], str(row["run"])]
        if "unsupported" in row:
            blank = ["-"] * (len(measured) + 2)
            cells.append(key + blank + [f"unsupported: {row['unsupported']}"])
            continue
        tools = row["declared_tools"]
        cells.append(
            key
            + [", ".join(tools) if tools else "unavailable"]
            + [_number(row[name]) for name in measured]
            + ["yes" if row["ended_done"] else "no"]
            + ["pass" if row["passed"] else "fail"]
        )
    groups: dict[tuple, list[dict]] = {}
    for row in rows:
        groups.setdefault(tuple(row[name] for name in KEY_FIELDS[:4]), []).append(row)
    summary = []
    for key, group in groups.items():
        # An unsupported cell counts in no pass count and no mean.
        finished = [row for row in group if "unsupported" not in row]
        if not finished:
            blank = ["-"] * (len(measured) + 1)
            summary.append(
                [*key, "unsupported", *blank, f"unsupported: {group[0]['unsupported']}"]
            )
            continue
        rewards = [int(row["passed"]) for row in finished]
        note = "too few runs to compare" if len(finished) < MIN_COMPARABLE_RUNS else ""
        summary.append(
            [*key, f"{sum(rewards)}/{len(finished)}", _spread(rewards)]
            + [_spread([row[name] for row in finished]) for name in measured]
            + [note]
        )
    head = ["Model", "Harness", "Setup", "Task"]
    cell_head = [*head, "Run", "Declared tools", *titles, "Ended done", "Result"]
    lines = [
        "# Eval results",
        "",
        "## Cells",
        "",
        *_table(cell_head, cells),
        "",
        "## Summary",
        "",
        "Passes over finished runs, then mean (min-max).",
        "",
        *_table([*head, "Passes", "Reward", *titles, "Note"], summary),
    ]
    return "\n".join(lines) + "\n"


def run_plan(
    plan: Plan,
    env: Mapping[str, str],
    providers: Mapping[str, Provider],
    harnesses: Mapping[str, Harness],
    tasks: Mapping[str, Path],
) -> int:
    """Run the cells that have no saved result. Returns how many failed."""
    failed = 0
    # Run number outermost, so a stopped matrix still compares like with like.
    matrix = (
        (model, harness, setup, task, run)
        for run in range(1, plan.runs + 1)
        for model in plan.models
        for harness in plan.harnesses
        for setup in plan.setups
        for task in plan.tasks
    )
    for cell in matrix:
        model, harness, setup, task, run = cell
        cell_id = _cell_id(*cell)
        saved = plan.out / "cells" / f"{cell_id}.json"
        label = f"{model} {harness} {setup} {task} run {run}"
        reason = harnesses[harness].unsupported.get(setup)
        if reason is not None:
            print(f"unsupported {label}: {reason}")
            record = dict(zip(KEY_FIELDS, cell), unsupported=reason)
            _write(saved, json.dumps(record) + "\n")
            continue
        # A record left from when the setup was unsupported is not finished.
        row = _read_saved(saved)
        if row is not None and "unsupported" not in row:
            print(f"skip {label}: finished")
            continue
        print(f"run {label}", flush=True)
        try:
            provider_name, model_name = _split_model(model, providers)
            provider = providers[provider_name]
            work = plan.out / "work" / cell_id
            shutil.rmtree(work, ignore_errors=True)
            task_dir = work / "task"
            shutil.copytree(tasks[task], task_dir)
            allow_only(task_dir / "task.toml", provider.host)
            spec = CellSpec(
                model=model,
                harness_model=provider.model_names[harness].format(model=model_name),
                setup=setup,
                task=task,
                run=run,
                task_dir=task_dir,
                work_dir=work,
                instruction=(task_dir / "instruction.md").read_text(encoding="utf-8"),
                allowed_host=provider.host,
                env=cell_env(env, provider, providers),
            )
            outcome = asyncio.run(harnesses[harness].run_cell(spec))
            row = _row(dict(zip(KEY_FIELDS, cell)), outcome)
            _check_restriction(row, harnesses[harness])
        except Exception as error:
            failed += 1
            message = f"failed {label}: {type(error).__name__}: {error}"
            print(redact(message, env, providers), file=sys.stderr)
            continue
        _write(saved, json.dumps(row) + "\n")
        _write(plan.out / "results.md", render_results(_load_rows(plan.out)))
    _write(plan.out / "results.md", render_results(_load_rows(plan.out)))
    return failed


def main(
    argv: list[str] | None = None,
    env: Mapping[str, str] | None = None,
    providers: Mapping[str, Provider] = PROVIDERS,
    harnesses: Mapping[str, Harness] = HARNESSES,
    tasks: Mapping[str, Path] = TASKS,
) -> int:
    argv = sys.argv[1:] if argv is None else argv
    env = os.environ if env is None else env
    try:
        plan = parse_plan(argv, env, providers, harnesses, tasks)
    except Refusal as refusal:
        print(redact(f"refused: {refusal}", env, providers), file=sys.stderr)
        return 2
    failed = run_plan(plan, env, providers, harnesses, tasks)
    if failed:
        print(f"{failed} cell(s) did not finish; rerun to retry", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
