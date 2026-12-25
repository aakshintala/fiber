import contextlib
import dataclasses
import io
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import eval_kit  # noqa: E402
import eval_protocol  # noqa: E402
from eval_protocol import (  # noqa: E402
    CHECK_COMMAND,
    FAIL_LINE,
    KEEP_GOING_TEXT,
    PASS_LINE,
    ToolResult,
)


def shell(call, output):
    return ToolResult(call, output, code_mode=False)


def script(call, output):
    return ToolResult(call, output, code_mode=True)

OPENAI_KEY = "sk-fake-openai-0123456789"
ANTHROPIC_KEY = "sk-fake-anthropic-9876543210"
KEYS = {"OPENAI_API_KEY": OPENAI_KEY, "ANTHROPIC_API_KEY": ANTHROPIC_KEY}

PROVIDERS = {
    name: dataclasses.replace(
        provider,
        model_names={**provider.model_names, "fake": name + ":{model}", "other": "{model}"},
    )
    for name, provider in eval_kit.PROVIDERS.items()
}


class FakeSession:
    """Each turn appends that turn's tool results.

    A plain string is the output of a call that ran the check.
    """

    def __init__(self, turns):
        self.turns = list(turns)
        self.sent = []
        self.outputs = []

    async def send(self, text):
        self.sent.append(text)
        if self.turns:
            self.outputs.extend(
                shell(CHECK_COMMAND, o) if isinstance(o, str) else o
                for o in self.turns.pop(0)
            )

    async def tool_results(self):
        return list(self.outputs)


class FakeHarness:
    only_tool = {"bash-only": "bash", "code-mode-only": "codemode"}

    def __init__(
        self, turns=((PASS_LINE,),), error=None, passed=True, tokens=None,
        unsupported=None, declared=("bash",), lacking=None,
    ):
        self.unsupported = unsupported or {}
        self.declared = declared
        self.lacking = lacking
        self.turns = turns
        self.error = error
        self.passed = passed
        self.tokens = tokens or [100]
        self.specs = []
        self.sessions = []
        self.networks = []

    def missing(self, models, env):
        return self.lacking

    async def run_cell(self, spec):
        self.specs.append(spec)
        task = tomllib.loads((spec.task_dir / "task.toml").read_text())
        self.networks.append(task)
        if self.error:
            raise RuntimeError(self.error)
        session = FakeSession(self.turns)
        self.sessions.append(session)
        drive = await eval_protocol.drive(session, spec.instruction)
        tokens = self.tokens[(len(self.specs) - 1) % len(self.tokens)]
        return eval_kit.CellOutcome(
            drive, tokens, 7, 9, 2, None, self.passed, self.declared
        )


class KitCase(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        task = self.root / "task"
        task.mkdir()
        (task / "instruction.md").write_text("Fix the bug.\n")
        (task / "task.toml").write_text(
            '[agent]\ntimeout_sec = 5\nnetwork_mode = "public"\n'
            '[verifier]\nnetwork_mode = "no-network"\n'
        )
        self.tasks = {"bugfix": task}
        self.out = self.root / "out"

    def run_kit(self, *extra, harnesses=None, env=KEYS, models="codex/m1"):
        self.harness = FakeHarness() if harnesses is None else None
        harnesses = harnesses or {"fake": self.harness}
        argv = ["--models", models, "--setups", "bash-only", "--tasks", "bugfix"]
        argv += ["--out", str(self.out), *extra]
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = eval_kit.main(argv, env, PROVIDERS, harnesses, self.tasks)
        self.printed = stdout.getvalue() + stderr.getvalue()
        return code

    def results(self):
        return (self.out / "results.md").read_text()

    def assert_refused(self, fragment, *extra, **kwargs):
        harness = FakeHarness()
        kwargs.setdefault("harnesses", {"fake": harness})
        self.assertEqual(self.run_kit(*extra, **kwargs), 2, self.printed)
        self.assertIn(fragment, self.printed)
        self.assertEqual(harness.specs, [])
        self.assertFalse(self.out.exists())


class ResumeTests(KitCase):
    def test_default_is_three_runs_and_a_rerun_skips_them(self):
        harness = FakeHarness()
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0, self.printed)
        self.assertEqual([spec.run for spec in harness.specs], [1, 2, 3])
        before = self.results()
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0)
        self.assertEqual(len(harness.specs), 3)
        self.assertEqual(self.results(), before)

    def test_unparseable_saved_cell_is_retried(self):
        harness = FakeHarness()
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0)
        cells = sorted((self.out / "cells").glob("*.json"))
        cells[0].write_text("{broken")
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0, self.printed)
        self.assertEqual(len(harness.specs), 4)
        self.assertEqual(len(list((self.out / "cells").glob("*.json"))), 3)

    def test_a_higher_count_runs_only_the_missing_runs(self):
        harness = FakeHarness()
        self.run_kit("--runs", "1", harnesses={"fake": harness})
        self.run_kit("--runs", "4", harnesses={"fake": harness})
        self.assertEqual([spec.run for spec in harness.specs], [1, 2, 3, 4])

    def test_a_failed_cell_is_retried_and_the_others_still_run(self):
        harness = FakeHarness(error="boom")
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 1)
        self.assertEqual(len(harness.specs), 3)
        harness.error = None
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0)
        self.assertEqual(len(harness.specs), 6)


class ChoiceTests(KitCase):
    def test_every_wired_harness_runs_unless_some_are_named(self):
        both = {"fake": FakeHarness(), "other": FakeHarness()}
        self.run_kit("--runs", "1", harnesses=both)
        self.assertEqual([len(h.specs) for h in both.values()], [1, 1])
        self.run_kit("--runs", "2", "--harnesses", "other", harnesses=both)
        self.assertEqual([len(h.specs) for h in both.values()], [1, 2])
        # Cells of a harness left out of this run stay in the results file.
        self.assertIn("| codex/m1 | fake |", self.results())

    def test_unwired_or_unknown_harness_is_refused(self):
        for name in ("pi", "nope", "fake,pi"):
            self.assert_refused("is not wired into the kit", "--harnesses", name)

    def test_the_shipped_kit_wires_pi_and_fiber_and_no_task(self):
        self.assertEqual(list(eval_kit.HARNESSES), ["pi", "fiber"])
        done = subprocess.run(
            ["bash", str(HERE / "run.sh"), "--models", "codex/m1", "--setups",
             "bash-only", "--tasks", "bugfix", "--out", str(self.out)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(done.returncode, 2, done.stderr)
        self.assertIn("task 'bugfix' is not wired", done.stderr)
        self.assertFalse(self.out.exists())

    def test_a_host_lacking_something_is_refused_before_any_cell(self):
        harness = FakeHarness(lacking="docker is not on PATH")
        self.assert_refused("docker is not on PATH", harnesses={"fake": harness})
        self.assertEqual(harness.specs, [])

    def test_an_anthropic_subscription_token_is_refused(self):
        env = {"ANTHROPIC_API_KEY": "sk-ant-oat01-fake"}
        self.assert_refused("API key only", models="anthropic/a", env=env)
        self.assertNotIn("sk-ant-oat01-fake", self.printed)

    def test_run_counts_other_than_whole_numbers_from_one_are_refused(self):
        for value in ("0", "-1", "1.5", "three", "", "+2", "1_0"):
            self.assert_refused("--runs", f"--runs={value}")

    def test_a_run_count_of_any_size_is_accepted(self):
        for value in ("1000000", "9" * 5000):
            argv = ["--models", "codex/m1", "--setups", "bash-only", "--tasks",
                    "bugfix", "--runs", value]
            plan = eval_kit.parse_plan(
                argv, {}, PROVIDERS, {"fake": FakeHarness()}, self.tasks
            )
            self.assertEqual(plan.runs, eval_kit.Decimal(value))

    def test_unknown_provider_setup_and_task_are_refused(self):
        for model in ("google/g", "gpt-6", "codex/", "codex/a b"):
            self.assert_refused("model", models=f"codex/m1,{model}")
        self.assert_refused("setup 'none'", "--setups", "none")
        self.assert_refused("task 'none'", "--tasks", "none")


class KeyTests(KitCase):
    def test_a_missing_or_empty_key_is_refused_by_name(self):
        for model, name in (("openai/o", "OPENAI_API_KEY"), ("anthropic/a", "ANTHROPIC_API_KEY")):
            for env in ({}, {name: ""}):
                self.assert_refused(name, models=f"codex/m1,{model}", env=env)

    def test_codex_needs_no_key(self):
        self.assertEqual(self.run_kit(env={}), 0, self.printed)

    def test_an_argument_holding_a_key_is_refused(self):
        for key, name in ((OPENAI_KEY, "OPENAI_API_KEY"), (ANTHROPIC_KEY, "ANTHROPIC_API_KEY")):
            for extra, models in (
                ((), f"openai/{key}"),
                ((), f"codex/m-{key}"),
                (("--out", str(self.root / key)), "codex/m1"),
            ):
                self.assert_refused(name, *extra, models=models)
                self.assertNotIn(key, self.printed)
                self.assertFalse((self.root / key).exists())

    def test_a_cell_gets_only_its_own_key(self):
        harness = FakeHarness()
        env = {**KEYS, "PATH": "/bin"}
        self.run_kit("--runs", "1", harnesses={"fake": harness}, env=env,
                     models="codex/c,openai/o,anthropic/a")
        self.assertEqual(
            [dict(spec.env) for spec in harness.specs],
            [
                {"PATH": "/bin"},
                {"PATH": "/bin", "OPENAI_API_KEY": OPENAI_KEY},
                {"PATH": "/bin", "ANTHROPIC_API_KEY": ANTHROPIC_KEY},
            ],
        )
        self.assertNotIn(OPENAI_KEY, repr(harness.specs))

    def test_no_key_value_is_printed_or_written(self):
        harness = FakeHarness(error=f"bad header {OPENAI_KEY} {ANTHROPIC_KEY}")
        self.run_kit(harnesses={"fake": harness}, models="openai/o")
        self.assertIn("[key withheld]", self.printed)
        printed = self.printed
        harness.error = None
        self.run_kit(harnesses={"fake": harness}, models="openai/o")
        printed += self.printed
        self.run_kit("--harnesses", OPENAI_KEY, models="openai/o")
        printed += self.printed
        self.run_kit(OPENAI_KEY, models="openai/o")
        printed += self.printed
        written = "".join(
            path.read_text() for path in self.out.rglob("*") if path.is_file()
        )
        for key in (OPENAI_KEY, ANTHROPIC_KEY):
            self.assertNotIn(key, printed)
            self.assertNotIn(key, written)


class AllowlistTests(KitCase):
    def test_each_cell_may_reach_only_its_providers_api(self):
        harness = FakeHarness()
        self.run_kit("--runs", "1", harnesses={"fake": harness},
                     models="codex/c,openai/o,anthropic/a")
        hosts = ["chatgpt.com", "api.openai.com", "api.anthropic.com"]
        self.assertEqual([spec.allowed_host for spec in harness.specs], hosts)
        for task, host in zip(harness.networks, hosts):
            self.assertEqual(
                task["agent"],
                {"network_mode": "allowlist", "allowed_hosts": [host], "timeout_sec": 5},
            )
            self.assertEqual(task["verifier"], {"network_mode": "no-network"})
        self.assertEqual(
            [spec.harness_model for spec in harness.specs],
            ["codex:c", "openai:o", "anthropic:a"],
        )

    def test_a_task_without_an_agent_table_gets_one(self):
        path = self.root / "bare.toml"
        path.write_text('version = "1"\n[verifier]\ntimeout_sec = 1\n')
        eval_kit.allow_only(path, "chatgpt.com")
        self.assertEqual(
            tomllib.loads(path.read_text())["agent"]["allowed_hosts"], ["chatgpt.com"]
        )

    def test_a_step_that_widens_the_network_stops_the_cell(self):
        with (self.tasks["bugfix"] / "task.toml").open("a") as handle:
            handle.write('[[steps]]\nname = "a"\n[steps.agent]\nnetwork_mode = "public"\n')
        harness = FakeHarness()
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 1)
        self.assertEqual(harness.specs, [])


class KeepGoingTests(KitCase):
    def turns(self, *turns):
        harness = FakeHarness(turns=turns)
        shutil.rmtree(self.out, ignore_errors=True)  # or the cell is skipped
        self.run_kit("--runs", "1", harnesses={"fake": harness})
        self.assertEqual(harness.sessions[0].sent[0], "Fix the bug.\n")
        self.assertTrue(all(t == KEEP_GOING_TEXT for t in harness.sessions[0].sent[1:]))
        row = next(line for line in self.results().splitlines() if line.startswith("| codex"))
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        return len(harness.sessions[0].sent) - 1, cells[-3], cells[-2]

    def test_a_pass_on_the_first_turn_sends_nothing_more(self):
        self.assertEqual(self.turns([f"ran\n{PASS_LINE}\n"]), (0, "0", "yes"))

    def test_keep_going_stops_at_three(self):
        self.assertEqual(self.turns([FAIL_LINE]), (3, "3", "no"))

    def test_keep_going_stops_when_the_check_passes(self):
        self.assertEqual(self.turns([], [PASS_LINE]), (1, "1", "yes"))

    def test_the_newest_result_wins(self):
        self.assertEqual(
            self.turns([PASS_LINE, FAIL_LINE], [PASS_LINE]), (1, "1", "yes")
        )

    def test_the_line_quoted_inside_other_text_is_no_result(self):
        result = shell(CHECK_COMMAND, f'echo "{PASS_LINE}"')
        self.assertFalse(eval_protocol.check_passed([result]))

    def test_a_line_printed_by_another_command_is_no_result(self):
        for call in (f"echo '{PASS_LINE}'", "cat notes.txt", f"cat {CHECK_COMMAND}",
                     f"{CHECK_COMMAND}-old", ""):
            other = shell(call, PASS_LINE)
            self.assertEqual(self.turns([other]), (3, "3", "no"), call)

    def test_another_commands_line_does_not_hide_the_checks_result(self):
        self.assertEqual(
            self.turns([PASS_LINE, shell("cat notes.txt", FAIL_LINE)]),
            (0, "0", "yes"),
        )
        self.assertEqual(
            self.turns([FAIL_LINE, shell("cat notes.txt", PASS_LINE)]),
            (3, "3", "no"),
        )

    def test_the_check_is_found_however_it_is_run(self):
        for call in (
            CHECK_COMMAND,
            f"cd /app && {CHECK_COMMAND} 2>&1 | tail -5",
            f"RUST_LOG=off timeout 600 ./{CHECK_COMMAND}",
            f"bash /app/{CHECK_COMMAND}; echo done",
            f"timeout -k 5 600s {CHECK_COMMAND}",
            f'bash -lc "cd /app && {CHECK_COMMAND}"',
            f'out="$({CHECK_COMMAND})"; echo "$out"',
            f"# don't stop\n{CHECK_COMMAND} >log 2>&1",
            f"cat <<'EOF' >n\nit's\nEOF\n{CHECK_COMMAND}",
            f"if {CHECK_COMMAND}; then echo ok; fi",
        ):
            result = shell(call, PASS_LINE)
            self.assertTrue(eval_protocol.check_passed([result]), call)

    def test_the_check_named_but_not_run_is_no_result(self):
        for call in (
            f"printf '{CHECK_COMMAND}'; printf '{PASS_LINE}'",
            f'grep "{CHECK_COMMAND}" notes.txt',
            f'echo "; {CHECK_COMMAND}"',
            f"ls # {CHECK_COMMAND}",
            f"cat <<EOF\n{CHECK_COMMAND}\nEOF",
            f"cat > {CHECK_COMMAND}",
        ):
            result = shell(call, PASS_LINE)
            self.assertFalse(eval_protocol.check_passed([result]), call)

    def test_a_code_mode_script_counts_when_a_string_in_it_runs_the_check(self):
        run = 'const r = await tools.bash({command: %s});\ntext(r);'
        for call in (
            run % f'"{CHECK_COMMAND}"',
            run % f"'cd /app\\n{CHECK_COMMAND} 2>&1'",
            "// don't skip\n" + run % f"`{CHECK_COMMAND}`",
        ):
            result = script(call, PASS_LINE)
            self.assertTrue(eval_protocol.check_passed([result]), call)
        for call in (
            run % f"\"printf '{CHECK_COMMAND}'\"",
            run % f"'grep \"{CHECK_COMMAND}\" notes.txt'",
            f"// {CHECK_COMMAND}\ntext(1);",
        ):
            result = script(call, PASS_LINE)
            self.assertFalse(eval_protocol.check_passed([result]), call)


class ResultsTests(KitCase):
    def test_results_file_has_a_row_per_cell_and_a_summary(self):
        harness = FakeHarness(tokens=[100, 300])
        self.run_kit("--runs", "2", harnesses={"fake": harness})
        text = self.results()
        self.assertIn(
            "| Model | Harness | Setup | Task | Run | Declared tools "
            "| Input tokens | Cache-read tokens "
            "| Output tokens | Requests | Tool calls | Wall time (s) | Keep-going turns "
            "| Ended done | Result |",
            text,
        )
        self.assertRegex(
            text,
            r"\| codex/m1 \| fake \| bash-only \| bugfix \| 1 \| bash \| 100 \| 7 \| 9 \| 2 "
            r"\| unavailable \| [0-9.]+ \| 0 \| yes \| pass \|",
        )
        self.assertRegex(
            text,
            r"\| codex/m1 \| fake \| bash-only \| bugfix \| 2/2 \| 1\.0 \(1-1\) "
            r"\| 200\.0 \(100-300\) \| 7\.0 \(7-7\) \|.*\| too few runs to compare \|",
        )

    def test_three_runs_are_enough_to_compare(self):
        self.run_kit(harnesses={"fake": FakeHarness(passed=False)})
        self.assertIn("| 0/3 | 0.0 (0-0) |", self.results())
        self.assertNotIn("too few", self.results())


class UnsupportedTests(KitCase):
    REASON = "no switch for built-in tools"

    def test_an_unsupported_cell_starts_nothing_and_is_no_failure(self):
        harness = FakeHarness(
            unsupported={"bash-only": self.REASON}, lacking="docker is missing"
        )
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0, self.printed)
        self.assertEqual(harness.specs, [])
        self.assertFalse((self.out / "work").exists())
        text = self.results()
        self.assertIn(
            "| codex/m1 | fake | bash-only | bugfix | 1 | - | - | - | - | - | - "
            f"| - | - | - | unsupported: {self.REASON} |",
            text,
        )
        self.assertIn(
            "| codex/m1 | fake | bash-only | bugfix | unsupported | - | - | - "
            f"| - | - | - | - | - | unsupported: {self.REASON} |",
            text,
        )
        self.assertNotIn("0/", text)

    def test_unsupported_cells_stay_outside_other_harnesses_counts(self):
        both = {
            "fake": FakeHarness(unsupported={"bash-only": self.REASON}),
            "other": FakeHarness(),
        }
        self.assertEqual(self.run_kit(harnesses=both), 0, self.printed)
        self.assertIn("| other | bash-only | bugfix | 3/3 | 1.0 (1-1) |", self.results())

    def test_a_cell_runs_once_its_setup_is_supported(self):
        harness = FakeHarness(unsupported={"bash-only": self.REASON})
        self.run_kit(harnesses={"fake": harness})
        harness.unsupported = {}
        self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0, self.printed)
        self.assertEqual(len(harness.specs), 3)
        self.assertNotIn("unsupported", self.results())


class DeclaredToolTests(KitCase):
    def test_a_restricted_cell_that_declared_another_tool_is_not_saved(self):
        for declared in (("bash", "read"), ("read",)):
            harness = FakeHarness(declared=declared)
            self.assertEqual(self.run_kit(harnesses={"fake": harness}), 1)
            self.assertIn("declared other tools", self.printed)
            self.assertEqual(list((self.out / "cells").glob("*.json")), [])

    def test_all_tools_may_declare_any_tool(self):
        harness = FakeHarness(declared=("write", "bash", "bash"))
        self.run_kit("--setups", "all-tools", harnesses={"fake": harness})
        self.assertIn("| bash, write |", self.results())

    def test_tools_that_could_not_be_read_are_unavailable(self):
        for declared in (None, ()):
            shutil.rmtree(self.out, ignore_errors=True)
            harness = FakeHarness(declared=declared)
            self.assertEqual(self.run_kit(harnesses={"fake": harness}), 0)
            self.assertIn("| 1 | unavailable | 100 |", self.results())


if __name__ == "__main__":
    unittest.main()
