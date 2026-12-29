"""The pi and Fiber wiring, against a fake container and hand-written output.

No model, Docker, Harbor or pi runs here. Every session file and event log
below is written by hand after the formats pi 1.11.0 and ``docs/events.md``
describe; none is a recording.
"""

import asyncio
import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import eval_container  # noqa: E402
import eval_fiber  # noqa: E402
import eval_harbor  # noqa: E402
import eval_kit  # noqa: E402
import eval_pi  # noqa: E402
import eval_protocol  # noqa: E402
from eval_protocol import FAIL_LINE, PASS_LINE  # noqa: E402

OPENAI_KEY = "sk-fake-openai-0123456789"
ANTHROPIC_KEY = "sk-fake-anthropic-9876543210"
KEYS = {"OPENAI_API_KEY": OPENAI_KEY, "ANTHROPIC_API_KEY": ANTHROPIC_KEY}
LABEL = "person@example.invalid"
SECRET = "fake-subscription-token"


class FakeBox:
    """A container that records what the adapter did to it.

    ``turns`` holds each model turn's files, container path to text.
    """

    def __init__(self, turns=(), exit_code=0):
        self.turns = list(turns)
        self.exit_code = exit_code
        self.files = {}
        self.dirs = {}
        self.commands = []
        self.roots = []
        self.prompts = []

    async def exec(self, *, command, user=None):
        self.commands.append(command)
        if user == "root":
            self.roots.append(command)
        out = ""
        code = 0
        if command == 'echo "$(id -u):$(id -g)"':
            out = "1000:1000\n"
        elif command == 'echo "$HOME"':
            out = "/home/agent\n"
        elif command.startswith("ls "):
            out = "\n".join(p for p in self.files if "pi-sessions" in p)
        elif "pi --print" in command or "fiber ask" in command:
            self.prompts.append(self.files[eval_container.PROMPT])
            self.files.update(self.turns.pop(0) if self.turns else {})
            code = self.exit_code
        return SimpleNamespace(return_code=code, stdout=out, stderr="")

    async def upload_file(self, source, target):
        self.files[target] = Path(source).read_text(encoding="utf-8")

    async def upload_dir(self, source, target):
        self.dirs[target] = {
            str(path.relative_to(source)): path.read_bytes()
            for path in Path(source).rglob("*")
            if path.is_file()
        }

    async def download_file(self, source, target):
        Path(target).write_text(self.files.get(source, ""), encoding="utf-8")


def lines(*records):
    return "".join(json.dumps(record) + "\n" for record in records)


# Hand-written pi session entries.


def pi_system(added=(), sections=None):
    message = {"role": "system", "content": ""}
    if added:
        message["toolsAdded"] = [{"name": name} for name in added]
    if sections:
        message["sections"] = sections
    return {"type": "message", "message": message}


def pi_reply(*calls, model="openai/m1", stop="stop", usage=(10, 3, 5)):
    provider, _, name = model.partition("/")
    content = [
        {"type": "toolCall", "id": i, "name": tool, "arguments": arguments}
        for i, tool, arguments in calls
    ]
    return {
        "type": "message",
        "message": {
            "role": "assistant",
            "provider": provider,
            "model": name,
            "content": content,
            "stopReason": stop,
            "usage": dict(zip(("input", "cacheRead", "output"), usage)),
        },
    }


def pi_result(call_id, tool, output):
    return {
        "type": "message",
        "message": {
            "role": "toolResult",
            "toolCallId": call_id,
            "toolName": tool,
            "content": [{"type": "text", "text": output}],
        },
    }


SESSION = f"{eval_pi.SESSION_DIR}/s.jsonl"


def pi_session(box, setup="all-tools", provider="openai", env=KEYS, logs=None):
    container = eval_container.Container(
        box, logs or Path(tempfile.mkdtemp()), tuple(KEYS.values())
    )
    model = eval_kit.PROVIDERS[provider].model_names["pi"].format(model="m1")
    return eval_pi.PiSession(
        container,
        provider=provider,
        model=model,
        setup=setup,
        env=env,
        node_install="install-node",
    )


class Case(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def assert_no_key_in_a_command(self, box):
        for command in box.commands:
            for secret in (OPENAI_KEY, ANTHROPIC_KEY, SECRET, LABEL):
                self.assertNotIn(secret, command)


class PiSetupTests(Case):
    def test_each_setup_writes_only_pis_own_settings(self):
        expected = {
            "all-tools": None,
            "bash-only": {"defaultTools": ["bash"]},
            "code-mode-only": {
                "defaultTools": ["+codemode"],
                "codemode": {"mode": "only"},
            },
        }
        for setup, settings in expected.items():
            box = FakeBox()
            asyncio.run(pi_session(box, setup, logs=self.root).prepare())
            written = box.files.get(f"{eval_pi.AGENT_DIR}/settings.json")
            self.assertEqual(written and json.loads(written), settings, setup)
            install = next(c for c in box.commands if "npm install" in c)
            self.assertIn("install-node", install)
            self.assertIn("@earendil-works/pi-coding-agent@1.11.0", install)

    def test_an_api_key_goes_in_a_file_and_only_its_providers(self):
        for provider, name in (("openai", "OPENAI_API_KEY"),
                               ("anthropic", "ANTHROPIC_API_KEY")):
            box = FakeBox()
            session = pi_session(box, provider=provider, logs=self.root)
            asyncio.run(session.prepare())
            self.assertEqual(
                box.files[eval_container.SECRET_ENV], f"export {name}={KEYS[name]}\n"
            )
            self.assertNotIn(f"{eval_pi.AGENT_DIR}/auth.json", box.files)
            self.assert_no_key_in_a_command(box)

    def test_codex_copies_only_the_subscription_login(self):
        entry = {"type": "oauth", "access": SECRET}
        (self.root / "auth.json").write_text(
            json.dumps({"openai-codex": entry, "anthropic": {"type": "oauth"}})
        )
        box = FakeBox()
        env = {**KEYS, "PI_CODING_AGENT_DIR": str(self.root)}
        session = pi_session(box, provider="codex", env=env, logs=self.root / "l")
        asyncio.run(session.prepare())
        box.files[SESSION] = SECRET
        read = asyncio.run(session.container.read(SESSION, "s.jsonl"))
        self.assertNotIn(SECRET, read)
        self.assertEqual(
            json.loads(box.files[f"{eval_pi.AGENT_DIR}/auth.json"]),
            {"openai-codex": entry},
        )
        self.assertEqual(box.files[eval_container.SECRET_ENV], "")
        self.assert_no_key_in_a_command(box)
        self.assertEqual(session.model, "openai-codex/m1")

    def test_a_turn_is_one_pi_process_and_the_next_continues_it(self):
        reply = {SESSION: lines(pi_system(["bash"]), pi_reply())}
        box = FakeBox(turns=[reply, reply])
        session = pi_session(box, logs=self.root)

        async def two_turns():
            await session.prepare()
            await session.send("do it")
            await session.send("Keep going.")

        asyncio.run(two_turns())
        first, second = [c for c in box.commands if "pi --print" in c]
        self.assertNotIn("--continue", first)
        self.assertIn("--continue", second)
        for command in (first, second):
            self.assertIn("--model openai/m1", command)
            self.assertIn(f"PI_CODING_AGENT_DIR={eval_pi.AGENT_DIR}", command)
            self.assertIn("--no-approve", command)
        self.assertEqual(box.prompts, ["do it", "Keep going."])

    def test_a_turn_that_did_not_finish_raises(self):
        for turn, exit_code, message in (
            (lines(pi_reply(stop="error")), 0, "did not end"),
            (lines(pi_reply(model="openai/other")), 0, "ran openai/other"),
            (lines(pi_reply()), 1, "pi exited 1"),
        ):
            box = FakeBox(turns=[{SESSION: turn}], exit_code=exit_code)
            session = pi_session(box, logs=self.root)
            with self.assertRaisesRegex(RuntimeError, message):
                asyncio.run(session.send("do it"))


class PiSessionTests(Case):
    CODEMODE = (
        "<codemode>\n### `read`\ntools.read\n\n### `bash`\ntools.bash\n\n"
        "### `edit`\n\n### `write`\n</codemode>"
    )
    ACTIVE = ["read", "bash", "edit", "write", "codemode"]

    def test_declared_tools_leave_out_what_only_mode_hides(self):
        entries = [
            pi_system(self.ACTIVE, {"codemode": self.CODEMODE}),
            pi_reply(),
        ]
        self.assertEqual(eval_pi.declared_tools(entries), ("codemode",))

    def test_declared_tools_are_every_tool_of_some_request(self):
        entries = [pi_system(["read", "bash"]), pi_reply()]
        self.assertEqual(eval_pi.declared_tools(entries), ("bash", "read"))
        entries += [pi_system(["grep"]), pi_reply()]
        self.assertEqual(eval_pi.declared_tools(entries), ("bash", "grep", "read"))

    def test_a_session_with_no_request_or_loadout_has_none(self):
        self.assertIsNone(eval_pi.declared_tools([pi_system(["bash"])]))
        self.assertIsNone(eval_pi.declared_tools([pi_reply()]))

    def test_counts_come_from_the_session(self):
        script = {"code": 'await tools.bash({command: "eval-check"})'}
        entries = [
            pi_system(["bash"]),
            pi_reply(("1", "bash", {"command": "eval-check"}), usage=(10, 3, 5)),
            pi_result("1", "bash", FAIL_LINE),
            pi_reply(("2", "codemode", script), usage=(1, 2, 4)),
            pi_result("2", "codemode", f"Script completed\n{PASS_LINE}"),
            {"type": "usage", "usage": {"input": 1, "cacheRead": 0, "output": 1}},
        ]
        self.assertEqual(
            eval_pi.measures(entries),
            {
                "input_tokens": 12,
                "cache_read_tokens": 5,
                "output_tokens": 10,
                "requests": 3,
                "tool_calls": 2,
                "declared_tools": ("bash",),
            },
        )
        results = eval_pi.tool_results(entries)
        self.assertEqual([r.code_mode for r in results], [False, True])
        self.assertTrue(eval_protocol.check_passed(results))

    def test_nested_tool_usage_counts_as_a_request(self):
        result = pi_result("1", "codemode", "done")
        result["message"]["usage"] = {"input": 2, "cacheRead": 3, "output": 4}
        found = eval_pi.measures([pi_reply(), result])
        self.assertEqual(found["requests"], 2)
        self.assertEqual((found["input_tokens"], found["cache_read_tokens"],
                          found["output_tokens"]), (12, 6, 9))

    def test_a_missing_count_is_unavailable(self):
        reply = pi_reply()
        del reply["message"]["usage"]["output"]
        found = eval_pi.measures([reply])
        self.assertIsNone(found["output_tokens"])
        self.assertEqual(found["input_tokens"], 10)


def fiber_tree(root):
    """A host Fiber home with a Codex login, and a dir of fake binaries."""
    home, binaries = root / "home", root / "bin"
    (home / "credentials" / "codex").mkdir(parents=True)
    (home / "credentials" / "codex" / LABEL).write_text(SECRET)
    (home / "config.json").write_text(eval_fiber.container_config_text(LABEL))
    binaries.mkdir()
    for name in ("fiber", "fiber-keeper"):
        (binaries / name).write_text("binary")
    return {**KEYS, "FIBER_HOME": str(home), "FIBER_BIN_DIR": str(binaries)}


def fiber_session(box, env, logs, provider="openai", setup="all-tools"):
    container = eval_container.Container(box, logs, tuple(KEYS.values()))
    return eval_fiber.FiberSession(
        container,
        provider=provider,
        model=f"{provider}/m1",
        setup=setup,
        env=env,
    )


# Hand-written Fiber events.


def event(kind, seq, action=None, **payload):
    line = {"kind": kind, "session_id": "s_1", "seq": seq, "payload": payload}
    if action:
        line["action_id"] = action
    return line


def fiber_turn(number, events):
    return {f"{eval_container.RUN_DIR}/turn-{number}.events.jsonl": lines(*events)}


def preamble(seq, *names):
    return event("preamble_built", seq, tools=[{"name": n} for n in names])


def usage(seq, generation, tokens):
    counts = dict(zip(("input", "cache_read", "output"), tokens))
    return event("usage_recorded", seq, generation_id=generation, tokens=counts)


class FiberSetupTests(Case):
    def test_container_explicitly_selects_package_reviewer_even_for_same_model(self):
        env = fiber_tree(self.root)
        for provider in ("codex", "openai", "anthropic"):
            with self.subTest(provider=provider):
                package = eval_fiber.REPO / "providers" / provider / "providers" / f"{provider}.json"
                reviewer = f"{provider}/{json.loads(package.read_text())['reviewer_model']}"
                box = FakeBox()
                session = fiber_session(box, env, self.root / provider, provider)
                session.model = reviewer
                asyncio.run(session.prepare())
                home = "/home/agent/.fiber"
                copied = box.dirs.get(home, {})
                config = json.loads(
                    copied.get("config.json")
                    or box.files.get(f"{home}/config.json", "{}")
                )
                self.assertEqual(config.get("reviewer", {}).get("model"), reviewer)
                if provider == "codex":
                    self.assertEqual(config["providers"]["codex"]["credential"], LABEL)
                self.assert_no_key_in_a_command(box)

    def test_all_tools_installs_every_first_party_extension(self):
        env = fiber_tree(self.root)
        box = FakeBox()
        asyncio.run(fiber_session(box, env, self.root / "l").prepare())
        installed = sorted(
            command.rsplit("/", 1)[-1]
            for command in box.commands
            if " extension install " in command
        )
        self.assertEqual(
            installed,
            sorted(
                "anthropic bedrock codex codemode databricks export gemini hooks "
                "init memory muse openai opencode openrouter vertex".split()
            ),
        )
        # A fresh install writes no settings but the reviewer's model, which
        # the kit names so that the reviewer is never off by default.
        self.assertEqual(
            json.loads(box.dirs["/home/agent/.fiber"]["config.json"]),
            {"reviewer": {"model": "openai/gpt-6-luna"}},
        )
        self.assertIn("/tmp/fiber-bin/fiber", box.files)
        self.assertIn("/tmp/fiber-bin/fiber-keeper", box.files)
        self.assertEqual(
            box.files[eval_container.SECRET_ENV],
            f"export OPENAI_API_KEY={OPENAI_KEY}\n",
        )
        self.assert_no_key_in_a_command(box)

    def test_an_api_key_provider_never_reads_stored_credentials(self):
        env = fiber_tree(self.root)
        shutil.rmtree(Path(env["FIBER_HOME"]))
        box = FakeBox()
        session = fiber_session(box, env, self.root / "l", provider="anthropic")
        asyncio.run(session.prepare())
        self.assertEqual(
            box.files[eval_container.SECRET_ENV],
            f"export ANTHROPIC_API_KEY={ANTHROPIC_KEY}\n",
        )

    def test_codex_copies_the_one_login_without_naming_its_label(self):
        env = fiber_tree(self.root)
        box = FakeBox()
        session = fiber_session(box, env, self.root / "l", provider="codex")
        asyncio.run(session.prepare())
        box.files["/e"] = f"{SECRET} {LABEL}"
        read = asyncio.run(session.container.read("/e", "e"))
        self.assertNotIn(SECRET, read)
        self.assertNotIn(LABEL, read)
        copied = box.dirs["/home/agent/.fiber"]
        self.assertEqual(
            sorted(copied), ["config.json", f"credentials/codex/{LABEL}"]
        )
        self.assertEqual(copied[f"credentials/codex/{LABEL}"], SECRET.encode())
        self.assertIn(
            "chown -R 1000:1000 /home/agent/.fiber && "
            "chmod -R go-rwx /home/agent/.fiber",
            box.roots,
        )
        self.assert_no_key_in_a_command(box)

    def test_each_restricted_setup_adds_only_tool_modes(self):
        expected = {
            "bash-only": {
                "tools_default": "off",
                "tools": {"shell": {"mode": "on"}, "codemode": {"mode": "off"}},
            },
            "code-mode-only": {"tools_default": "script_only"},
        }
        env = fiber_tree(self.root)
        for setup, modes in expected.items():
            with self.subTest(setup=setup):
                box = FakeBox()
                session = fiber_session(box, env, self.root / setup, setup=setup)
                asyncio.run(session.prepare())
                self.assertEqual(
                    json.loads(box.dirs["/home/agent/.fiber"]["config.json"]),
                    {"reviewer": {"model": "openai/gpt-6-luna"}, **modes},
                )
                # Code mode is an extension, so its scripts need it installed.
                self.assertTrue(
                    any(c.endswith("/extensions/codemode") for c in box.commands)
                )

    def test_later_turns_resume_the_session(self):
        first = [preamble(1, "shell")]
        box = FakeBox(turns=[fiber_turn(1, first), fiber_turn(2, [])])
        session = fiber_session(box, fiber_tree(self.root), self.root / "l")

        async def two_turns():
            await session.send("do it")
            await session.send("Keep going.")

        asyncio.run(two_turns())
        one, two = [c for c in box.commands if "fiber ask" in c]
        self.assertIn("ask --model openai/m1 - <", one)
        self.assertIn("ask --model openai/m1 --resume s_1 - <", two)
        self.assertEqual(box.prompts, ["do it", "Keep going."])

    def test_a_failed_ask_raises(self):
        box = FakeBox(exit_code=1)
        session = fiber_session(box, {}, self.root)
        with self.assertRaisesRegex(RuntimeError, "fiber ask exited 1"):
            asyncio.run(session.send("do it"))


class FiberEventTests(Case):
    def test_counts_and_declared_tools_come_from_the_log(self):
        log = [
            preamble(1, "shell", "read"),
            usage(2, "g1", (100, 0, 1)),
            usage(3, "g1", (10, 3, 5)),
            event("tool_call_requested", 4, "a1", name="codemode",
                  arguments={"source": 'host.tool("shell", {command="eval-check"})'}),
            event("tool_call_requested", 5, "a2", name="shell",
                  arguments={"command": "eval-check"},
                  ran_by={"extension": "codemode", "outer_action_id": "a1"}),
            event("tool_call_started", 6, "a2", effects=[], reversible=True),
            event("tool_call_completed", 7, "a2",
                  content=[{"type": "text", "text": FAIL_LINE}]),
            event("tool_call_completed", 8, "a1",
                  content=[{"type": "text", "text": PASS_LINE}]),
            preamble(9, "codemode"),
            usage(10, "g2", (1, 2, 4)),
        ]
        # A resume may print a durable line again.
        log += log[:4]
        self.assertEqual(
            eval_fiber.measures(log),
            {
                "input_tokens": 11,
                "cache_read_tokens": 5,
                "output_tokens": 9,
                "requests": 2,
                "tool_calls": 1,
                "declared_tools": ("codemode", "read", "shell"),
            },
        )
        results = eval_fiber.tool_results(log)
        self.assertEqual(len(results), 1)
        self.assertTrue(eval_protocol.check_passed(results))

    def test_no_preamble_means_no_declared_tools(self):
        self.assertIsNone(eval_fiber.measures([])["declared_tools"])

    def test_the_check_is_found_in_a_lua_script(self):
        for source, ran in (
            ('-- don\'t stop\nhost.tool("shell", {command="eval-check"})', True),
            ('host.tool("shell", {command=[[cd /app && eval-check]]})', True),
            ('--[[ "eval-check" ]] print(1)', False),
            ('print(1) -- "eval-check"', False),
        ):
            script = eval_protocol.ToolResult(
                eval_fiber._lua_as_script(source), PASS_LINE, True
            )
            self.assertEqual(eval_protocol.check_passed([script]), ran, source)

    def test_a_printed_check_line_does_not_end_a_fiber_run(self):
        # The script prints the check's name and its pass line, and runs nothing.
        script = 'print("eval-check"); print("EVAL_CHECK: PASS")'
        printed = [
            preamble(1, "codemode", "shell"),
            event("tool_call_requested", 2, "a1", name="codemode",
                  arguments={"source": script}),
            event("tool_call_completed", 3, "a1",
                  content=[{"type": "text", "text": f"{PASS_LINE}\nScript finished"}]),
        ]
        box = FakeBox(turns=[
            fiber_turn(1, printed), fiber_turn(2, []),
            fiber_turn(3, []), fiber_turn(4, []),
        ])
        session = fiber_session(box, {}, self.root / "l")
        outcome = asyncio.run(eval_protocol.drive(session, "do it"))
        self.assertFalse(outcome.ended_done)
        self.assertEqual(outcome.keep_going_turns, 3)
        self.assertEqual(
            box.prompts, ["do it", "Keep going.", "Keep going.", "Keep going."]
        )

    def test_a_shell_run_of_the_check_in_a_script_ends_a_fiber_run(self):
        script = 'local r = host.tool("shell", {command="eval-check"}); print(r.output)'
        ran = [
            preamble(1, "codemode", "shell"),
            event("tool_call_requested", 2, "a1", name="codemode",
                  arguments={"source": script}),
            event("tool_call_requested", 3, "a2", name="shell",
                  arguments={"command": "eval-check"},
                  ran_by={"extension": "codemode", "outer_action_id": "a1"}),
            event("tool_call_started", 4, "a2", effects=[], reversible=True),
            event("tool_call_completed", 5, "a2",
                  content=[{"type": "text", "text": PASS_LINE}]),
            event("tool_call_completed", 6, "a1",
                  content=[{"type": "text", "text": f"{PASS_LINE}\nScript finished"}]),
        ]
        box = FakeBox(turns=[fiber_turn(1, ran)])
        session = fiber_session(box, {}, self.root / "l")
        outcome = asyncio.run(eval_protocol.drive(session, "do it"))
        self.assertTrue(outcome.ended_done)
        self.assertEqual(outcome.keep_going_turns, 0)
        self.assertEqual(box.prompts, ["do it"])

    def test_a_denied_inner_check_run_does_not_end_a_fiber_run(self):
        # The script's shell call is requested, then denied before it starts,
        # so nothing ran; the script still prints the pass line.
        script = (
            'local r = host.tool("shell", {command="eval-check"}); '
            'print("EVAL_CHECK: PASS")'
        )
        denied = [
            preamble(1, "codemode", "shell"),
            event("tool_call_requested", 2, "a1", name="codemode",
                  arguments={"source": script}),
            event("tool_call_requested", 3, "a2", name="shell",
                  arguments={"command": "eval-check"},
                  ran_by={"extension": "codemode", "outer_action_id": "a1"}),
            event("tool_call_completed", 4, "a1",
                  content=[{"type": "text", "text": f"{PASS_LINE}\nScript finished"}]),
        ]
        box = FakeBox(turns=[
            fiber_turn(1, denied), fiber_turn(2, []),
            fiber_turn(3, []), fiber_turn(4, []),
        ])
        session = fiber_session(box, {}, self.root / "l")
        outcome = asyncio.run(eval_protocol.drive(session, "do it"))
        self.assertFalse(outcome.ended_done)
        self.assertEqual(outcome.keep_going_turns, 3)
        self.assertEqual(
            box.prompts, ["do it", "Keep going.", "Keep going.", "Keep going."]
        )


class HarborAgentTests(Case):
    def test_an_agent_drives_to_the_limit_and_writes_its_outcome(self):
        replies = lines(
            pi_system(["bash"]),
            pi_reply(("1", "bash", {"command": "eval-check"})),
            pi_result("1", "bash", f"{FAIL_LINE} {OPENAI_KEY}\n{FAIL_LINE}"),
            pi_reply(),
        )
        box = FakeBox(turns=[{SESSION: replies}] * 4)
        outcome = self.root / "outcome.json"
        agent = eval_harbor.PiEvalAgent(
            logs_dir=self.root / "agent-logs",
            tool_setup="bash-only",
            provider="openai",
            outcome_output=str(outcome),
            logs_output=str(self.root / "logs"),
        )
        agent.model_name = "openai/m1"

        async def trial():
            await agent.setup(box)
            await agent.run("do it", box, None)

        with mock.patch.dict(os.environ, KEYS), mock.patch.object(
            eval_harbor, "nvm_node_install_snippet", lambda: "install-node"
        ), contextlib.redirect_stdout(io.StringIO()):
            asyncio.run(trial())
        written = json.loads(outcome.read_text())
        self.assertEqual(written["drive"]["keep_going_turns"], 3)
        self.assertEqual(written["declared_tools"], ["bash"])
        self.assertEqual(box.prompts, ["do it"] + ["Keep going."] * 3)
        self.assertTrue(box.commands[-1].startswith("rm -rf /tmp/eval/secret.env"))
        self.assertNotIn(OPENAI_KEY, (self.root / "logs" / "session.jsonl").read_text())
        self.assert_no_key_in_a_command(box)

    def test_the_fiber_agent_drives_fiber_and_removes_the_login(self):
        log = [
            preamble(1, "shell", "codemode"),
            usage(2, "g1", (10, 3, 5)),
            event("tool_call_requested", 3, "a1", name="shell",
                  arguments={"command": "eval-check"}),
            event("tool_call_completed", 4, "a1",
                  content=[{"type": "text", "text": f"{FAIL_LINE} {SECRET}"}]),
        ]
        box = FakeBox(turns=[fiber_turn(n, log) for n in (1, 2, 3, 4)])
        env = fiber_tree(self.root)
        outcome = self.root / "outcome.json"
        agent = eval_harbor.FiberEvalAgent(
            logs_dir=self.root / "agent-logs",
            tool_setup="all-tools",
            provider="codex",
            outcome_output=str(outcome),
            logs_output=str(self.root / "logs"),
        )
        agent.model_name = "codex/m1"

        async def trial():
            await agent.setup(box)
            await agent.run("do it", box, None)

        with mock.patch.dict(os.environ, env), contextlib.redirect_stdout(
            io.StringIO()
        ):
            asyncio.run(trial())
        written = json.loads(outcome.read_text())
        self.assertEqual(written["drive"]["keep_going_turns"], 3)
        self.assertFalse(written["drive"]["ended_done"])
        self.assertEqual(written["declared_tools"], ["codemode", "shell"])
        self.assertEqual(written["requests"], 1)
        self.assertEqual(box.prompts, ["do it"] + ["Keep going."] * 3)
        asks = [c for c in box.commands if "fiber ask" in c]
        self.assertIn("ask --model codex/m1 --resume s_1 - <", asks[-1])
        self.assertIn("/home/agent/.fiber", box.dirs)
        self.assertTrue(box.commands[-1].startswith("rm -rf /tmp/eval/secret.env"))
        self.assertIn('"$HOME/.fiber/credentials"', box.commands[-1])
        logged = (self.root / "logs" / "turn-1.events.jsonl").read_text()
        self.assertNotIn(SECRET, logged)
        self.assert_no_key_in_a_command(box)


class FakeHarbor:
    """Stands in for `harbor run`: writes what a trial would leave."""

    def __init__(self, reward=1, exception=None, code=0, declared=("bash",)):
        self.declared = list(declared)
        self.result = {"verifier_result": {"rewards": {"reward": reward}},
                       "exception_info": exception}
        self.code = code

    def __call__(self, command, *, env, **_):
        self.command, self.env = command, env
        jobs = Path(command[command.index("--jobs-dir") + 1])
        trial = jobs / "cell" / "task__x"
        trial.mkdir(parents=True)
        (trial / "result.json").write_text(json.dumps(self.result))
        outcome = {
            "drive": {"keep_going_turns": 1, "ended_done": True, "wall_seconds": 2.0},
            "input_tokens": 1, "cache_read_tokens": 2, "output_tokens": 3,
            "requests": 4, "tool_calls": 5, "declared_tools": self.declared,
        }
        (jobs.parent / "outcome.json").write_text(json.dumps(outcome))
        return subprocess.CompletedProcess(command, self.code, f"log {OPENAI_KEY}", "")


class HostTests(Case):
    def spec(self):
        return eval_kit.CellSpec(
            model="openai/m1", harness_model="openai/m1", setup="bash-only",
            task="t", run=1, task_dir=self.root / "task",
            work_dir=self.root / "work", instruction="x",
            allowed_host="api.openai.com", env={"OPENAI_API_KEY": OPENAI_KEY},
        )

    def test_a_cell_is_one_harbor_trial_with_no_key_in_an_argument(self):
        harbor = FakeHarbor()
        outcome = asyncio.run(eval_pi.PiHarness(run=harbor).run_cell(self.spec()))
        self.assertTrue(outcome.passed)
        self.assertEqual(outcome.declared_tools, ("bash",))
        self.assertEqual(outcome.drive.keep_going_turns, 1)
        self.assertEqual(harbor.command[:2], ["harbor", "run"])
        self.assertIn("eval_harbor:PiEvalAgent", harbor.command)
        self.assertIn("tool_setup=bash-only", harbor.command)
        self.assertNotIn(OPENAI_KEY, " ".join(harbor.command))
        self.assertEqual(harbor.env["OPENAI_API_KEY"], OPENAI_KEY)
        self.assertEqual(harbor.env["PYTHONPATH"], str(HERE))
        self.assertNotIn(OPENAI_KEY, (self.root / "work" / "harbor.log").read_text())
        self.assertIsNotNone(eval_harbor.PiEvalAgent)

    def test_hidden_tests_decide_the_pass_and_a_broken_trial_raises(self):
        failing = FakeHarbor(reward=0)
        run = eval_fiber.FiberHarness(run=failing).run_cell(self.spec())
        self.assertFalse(asyncio.run(run).passed)
        self.assertIn("eval_harbor:FiberEvalAgent", failing.command)
        for harbor in (FakeHarbor(code=1),
                       FakeHarbor(exception={"exception_type": "Timeout"})):
            shutil.rmtree(self.root / "work", ignore_errors=True)
            with self.assertRaises(RuntimeError):
                asyncio.run(eval_pi.PiHarness(run=harbor).run_cell(self.spec()))

    def test_a_restricted_fiber_cell_is_saved_only_with_its_one_tool(self):
        for setup, declared, failed in (
            ("bash-only", ["shell"], 0),
            ("bash-only", ["codemode", "shell"], 1),
            ("code-mode-only", ["codemode"], 0),
            ("code-mode-only", ["codemode", "shell"], 1),
        ):
            with self.subTest(setup=setup, declared=declared):
                out = self.root / f"{setup}-{len(declared)}"
                harness = eval_fiber.FiberHarness(run=FakeHarbor(declared=declared))
                plan = eval_kit.Plan(
                    ["openai/m1"], ["fiber"], [setup], ["install-token"], 1, out
                )
                with contextlib.redirect_stdout(
                    io.StringIO()
                ), contextlib.redirect_stderr(io.StringIO()):
                    result = eval_kit.run_plan(
                        plan, KEYS, eval_kit.PROVIDERS, {"fiber": harness},
                        eval_kit.TASKS,
                    )
                self.assertEqual(result, failed)
                saved = list((out / "cells").glob("*.json"))
                self.assertEqual(len(saved), 1 - failed)

    def test_a_missing_program_or_login_is_named(self):
        for harness in eval_kit.HARNESSES.values():
            self.assertEqual(
                harness.missing(["openai/m"], {"PATH": ""}), "docker is not on PATH"
            )
        for program in ("docker", "harbor"):
            (self.root / program).write_text("#!/bin/sh\n")
            (self.root / program).chmod(0o755)
        env = {"PATH": str(self.root), "HOME": str(self.root)}
        self.assertIsNone(eval_pi.PI.missing(["openai/m"], env))
        self.assertIn("pi auth login", eval_pi.PI.missing(["codex/m"], env))
        self.assertIn("FIBER_BIN_DIR", eval_fiber.FIBER.missing(["openai/m"], env))
        tree = {**env, **fiber_tree(self.root)}
        self.assertIsNone(eval_fiber.FIBER.missing(["codex/m"], tree))
        shutil.rmtree(Path(tree["FIBER_HOME"]) / "credentials")
        self.assertIn("fiber login codex", eval_fiber.FIBER.missing(["codex/m"], tree))


if __name__ == "__main__":
    unittest.main()
