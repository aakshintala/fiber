import asyncio
import importlib.util
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise AssertionError(f"could not load {name}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


HERE = Path(__file__).resolve().parent
FIBER_SUPPORT = load_module(
    "pier_fiber_test_support", HERE / "test_fiber_agent.py"
)
load_module("read_usage", HERE / "read_usage.py")
FakeEnvironment = FIBER_SUPPORT.FakeEnvironment


class StubBaseAgent:
    def __init__(self, *, logs_dir, model_name=None, extra_env=None, **kwargs):
        self.logs_dir = Path(logs_dir)
        self.model_name = model_name
        self.extra_env = dict(extra_env or {})


class StubNetworkAllowlist:
    def __init__(self, *, domains=None):
        self.domains = list(domains or [])


class StubCodex(StubBaseAgent):
    @staticmethod
    def name():
        return "codex"

    def version(self):
        return "fake-codex"

    def network_allowlist(self):
        return StubNetworkAllowlist(domains=["api.openai.com"])

    async def setup(self, environment):
        await environment.exec(command="codex parent setup")

    async def run(self, instruction, environment, context):
        auth_path = self.extra_env.get("CODEX_AUTH_JSON_PATH")
        if auth_path and not Path(auth_path).is_file():
            raise ValueError(
                f"CODEX_AUTH_JSON_PATH points to non-existent file: {auth_path}"
            )
        await environment.exec(
            command="codex exec --dangerously-bypass-approvals-and-sandbox"
        )
        context.n_input_tokens = 12
        context.n_cache_tokens = 5
        context.n_output_tokens = 7


def load_pier_codex():
    return load_module("pier_codex_agent_tested", HERE / "pier_codex_agent.py")


class CodexPierEnvironment(FakeEnvironment):
    async def exec(self, *, command):
        if command == "codex parent setup":
            self.commands.append(command)
            return types.SimpleNamespace(return_code=0, stdout="", stderr="")
        if command == "codex exec --dangerously-bypass-approvals-and-sandbox":
            self.commands.append(command)
            return types.SimpleNamespace(return_code=0, stdout="", stderr="")
        return await super().exec(command=command)


def install_pier_stubs():
    pier = types.ModuleType("pier")
    pier.__path__ = []
    agents = types.ModuleType("pier.agents")
    agents.__path__ = []
    base = types.ModuleType("pier.agents.base")
    base.BaseAgent = StubBaseAgent
    installed = types.ModuleType("pier.agents.installed")
    installed.__path__ = []
    codex = types.ModuleType("pier.agents.installed.codex")
    codex.Codex = StubCodex
    models = types.ModuleType("pier.models")
    models.__path__ = []
    agent_models = types.ModuleType("pier.models.agent")
    agent_models.__path__ = []
    network = types.ModuleType("pier.models.agent.network")
    network.NetworkAllowlist = StubNetworkAllowlist
    sys.modules.update(
        {
            "pier": pier,
            "pier.agents": agents,
            "pier.agents.base": base,
            "pier.agents.installed": installed,
            "pier.agents.installed.codex": codex,
            "pier.models": models,
            "pier.models.agent": agent_models,
            "pier.models.agent.network": network,
        }
    )


install_pier_stubs()
ADAPTER = load_module("pier_fiber_agent_tested", HERE / "pier_fiber_agent.py")


class PierCodexSetupTest(unittest.TestCase):
    def test_network_allowlist_is_the_shared_model_host_only(self):
        with tempfile.TemporaryDirectory() as temp:
            agent = load_pier_codex().PierCodexAgent(
                logs_dir=Path(temp) / "logs",
                model_name="openai/gpt-6-luna",
                extra_env={},
            )

            self.assertEqual(agent.network_allowlist().domains, ["chatgpt.com"])

    def test_parent_setup_runs_before_repo_local_identity(self):
        adapter = load_pier_codex()
        with tempfile.TemporaryDirectory() as temp:
            agent = adapter.PierCodexAgent(
                logs_dir=Path(temp) / "logs",
                model_name="openai/gpt-6-luna",
                extra_env={},
            )
            environment = CodexPierEnvironment()
            self.addCleanup(environment.cleanup)

            asyncio.run(agent.setup(environment))

            self.assertEqual(
                environment.commands,
                [
                    "codex parent setup",
                    "git rev-parse --is-inside-work-tree",
                    'git config user.name "bench"',
                    'git config user.email "bench@example.invalid"',
                ],
            )

    def test_missing_opt_in_auth_file_refuses_run(self):
        with tempfile.TemporaryDirectory() as temp:
            missing = Path(temp) / "auth.json"
            agent = load_pier_codex().PierCodexAgent(
                logs_dir=Path(temp) / "logs",
                model_name="openai/gpt-6-luna",
                extra_env={"CODEX_AUTH_JSON_PATH": str(missing)},
            )
            environment = CodexPierEnvironment()
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            with self.assertRaisesRegex(
                ValueError, "CODEX_AUTH_JSON_PATH points to non-existent file"
            ):
                asyncio.run(agent.run("fix the task", environment, context))

            self.assertEqual(environment.commands, [])

    def test_inherited_run_uses_bypass_flag_and_populates_tokens(self):
        with tempfile.TemporaryDirectory() as temp:
            agent = load_pier_codex().PierCodexAgent(
                logs_dir=Path(temp) / "logs",
                model_name="openai/gpt-6-luna",
                extra_env={},
            )
            environment = CodexPierEnvironment()
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            asyncio.run(agent.run("fix the task", environment, context))

            self.assertIn(
                "codex exec --dangerously-bypass-approvals-and-sandbox",
                environment.commands,
            )
            self.assertEqual(
                (
                    context.n_input_tokens,
                    context.n_cache_tokens,
                    context.n_output_tokens,
                ),
                (12, 5, 7),
            )


class PierFiberSetupTest(unittest.TestCase):
    def test_setup_uploads_credentials_and_binaries_before_git_identity(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp) / "fiber-home"
            label = "test-label@example.invalid"
            credential = home / "credentials" / "codex" / label
            credential.parent.mkdir(parents=True)
            secret = b"fake-pier-test-credential-bytes"
            credential.write_bytes(secret)
            config = home / "config.json"
            config.write_text(
                json.dumps({"providers": {"codex": {"credential": label}}}),
                encoding="utf-8",
            )
            bindir = Path(temp) / "bin"
            bindir.mkdir()
            (bindir / "fiber").write_bytes(b"fiber binary")
            (bindir / "fiber-keeper").write_bytes(b"keeper binary")
            extension = Path(temp) / "providers" / "codex"
            extension.mkdir(parents=True)
            logs = Path(temp) / "logs"
            environment = FakeEnvironment()
            self.addCleanup(environment.cleanup)
            agent = ADAPTER.PierFiberAgent(
                logs_dir=logs,
                model_name="codex/gpt-6-luna",
                extra_env={
                    "FIBER_HOME": str(home),
                    "FIBER_BIN_DIR": str(bindir),
                    "FIBER_CODEX_EXTENSION_SRC": str(extension),
                },
            )

            asyncio.run(agent.setup(environment))

            self.assertIn(
                (credential, f"/tmp/fiber-secrets/codex/{label}"),
                environment.uploads,
            )
            self.assertIn((bindir / "fiber", "/tmp/fiber-bin/fiber"), environment.uploads)
            self.assertIn(
                (bindir / "fiber-keeper", "/tmp/fiber-bin/fiber-keeper"),
                environment.uploads,
            )
            self.assertIn((extension, "/tmp/fiber-ext/codex"), environment.dir_uploads)
            self.assertEqual(
                environment.container_mode(f"~/.fiber/credentials/codex/{label}"),
                0o600,
            )
            self.assertEqual(environment.container_mode("/tmp/fiber-bin/fiber"), 0o755)
            self.assertEqual(
                environment.container_mode("/tmp/fiber-bin/fiber-keeper"), 0o755
            )
            self.assertEqual(environment.container_mode("~/.fiber/config.json"), 0o644)
            self.assertEqual(
                json.loads((home / "config.json.upload").read_text(encoding="utf-8")),
                {"providers": {"codex": {"credential": label}}},
            )
            self.assertIn(
                "git rev-parse --is-inside-work-tree", environment.commands
            )
            self.assertEqual(
                environment.commands[-3:],
                [
                    "git rev-parse --is-inside-work-tree",
                    'git config user.name "bench"',
                    'git config user.email "bench@example.invalid"',
                ],
            )
            self.assertTrue(all(secret.decode() not in command for command in environment.commands))


class PierFiberRunTest(unittest.TestCase):
    def _fixture(self, root):
        home = root / "fiber-home"
        label = "private-label@example.invalid"
        credential = home / "credentials" / "codex" / label
        credential.parent.mkdir(parents=True)
        secret = b"fake-pier-secret-content-not-for-commands-or-errors"
        credential.write_bytes(secret)
        (home / "config.json").write_text(
            json.dumps({"providers": {"codex": {"credential": label}}}),
            encoding="utf-8",
        )
        bindir = root / "bin"
        bindir.mkdir()
        (bindir / "fiber").write_bytes(b"fiber executable")
        (bindir / "fiber-keeper").write_bytes(b"keeper executable")
        extension = root / "providers" / "codex"
        extension.mkdir(parents=True)
        logs = root / "logs"
        agent = ADAPTER.PierFiberAgent(
            logs_dir=logs,
            model_name="codex/gpt-6-luna",
            extra_env={
                "FIBER_HOME": str(home),
                "FIBER_BIN_DIR": str(bindir),
                "FIBER_CODEX_EXTENSION_SRC": str(extension),
            },
        )
        return agent, secret

    def test_identity_is_skipped_outside_a_work_tree(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            environment = FakeEnvironment(inside_repo=False)
            self.addCleanup(environment.cleanup)

            asyncio.run(agent.setup(environment))

            self.assertEqual(
                environment.commands[-1], "git rev-parse --is-inside-work-tree"
            )
            self.assertFalse(any("git config " in c for c in environment.commands))

    def test_network_allowlist_is_the_model_host_only(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            self.assertEqual(agent.network_allowlist().domains, ["chatgpt.com"])

    def test_binary_directory_must_be_absolute_and_a_directory(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            agent, _secret = self._fixture(root)
            environment = FakeEnvironment()
            self.addCleanup(environment.cleanup)
            file_path = root / "not-a-directory"
            file_path.write_text("not a directory", encoding="utf-8")
            for value in (None, "", "relative/path", str(file_path)):
                with self.subTest(value=value):
                    agent._agent_env["FIBER_BIN_DIR"] = value
                    with self.assertRaises(RuntimeError):
                        asyncio.run(agent.setup(environment))
                    self.assertEqual(environment.commands, [])
                    self.assertEqual(environment.uploads, [])

    def test_missing_fiber_binary_refuses_setup_before_remote_effects(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            (Path(agent._agent_env["FIBER_BIN_DIR"]) / "fiber").unlink()
            environment = FakeEnvironment()
            self.addCleanup(environment.cleanup)

            with self.assertRaisesRegex(RuntimeError, "fiber is not a regular host file"):
                asyncio.run(agent.setup(environment))

            self.assertEqual(environment.commands, [])
            self.assertEqual(environment.uploads, [])

    def test_model_name_is_required_before_network_probe(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            agent.model_name = None
            environment = FakeEnvironment()
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            with self.assertRaisesRegex(RuntimeError, "model name is required"):
                asyncio.run(agent.run("fix the task", environment, context))

            self.assertEqual(environment.commands, [])

    def test_probe_uses_reply_bytes_not_exit_codes_and_folds_usage(self):
        events = (
            b'{"kind":"usage_recorded","payload":{"generation_id":"g1",'
            b'"tokens":{"input":5,"cache_read":2,"output":3}}}\n'
            b'{"kind":"usage_recorded","payload":{"generation_id":"g1",'
            b'"tokens":{"input":6,"cache_read":1,"output":4}}}\n'
            b'{"kind":"usage_recorded","payload":{"generation_id":"g2",'
            b'"tokens":{"input":7,"cache_read":2,"output":5}}}\n'
        )
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            environment = FiberPierEnvironment(
                events_content=events,
                probe_return_code=1,
                allowlist_reply="HTTP/1.1 200 OK\\r\\n",
                control_reply="HTTP/1.1 403 Forbidden\\r\\n",
            )
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            asyncio.run(agent.run("fix the task", environment, context))

            self.assertEqual(context.n_input_tokens, 16)
            self.assertEqual(context.n_cache_tokens, 3)
            self.assertEqual(context.n_output_tokens, 9)
            self.assertIn(
                ADAPTER.PierFiberAgent.command_for("fix the task", "codex/gpt-6-luna"),
                environment.commands,
            )

    def test_command_for_asks_for_thinking_high(self):
        command = ADAPTER.PierFiberAgent.command_for("fix the task", "codex/gpt-6-luna")

        self.assertIn(" -c model_reasoning_effort=high - ", command)

    def test_run_uses_pier_filtered_proxy_for_probe_and_agent(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            environment = FiberPierEnvironment(
                allowlist_reply="HTTP/1.1 200 Connection established\\r\\n",
            )
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            asyncio.run(agent.run("fix the task", environment, context))

            self.assertTrue(
                any("CONNECT chatgpt.com:443" in command for command in environment.commands)
            )
            self.assertTrue(
                any("CONNECT example.com:443" in command for command in environment.commands)
            )
            self.assertEqual(
                environment.exec_envs,
                [environment.agent_process_env(None)] * len(environment.exec_envs),
            )
            self.assertNotIn("proxy-test-token", "\\n".join(environment.commands))

    def test_missing_usage_counts_remain_unavailable(self):
        events = (
            b'{"kind":"usage_recorded","payload":{"generation_id":"g1",'
            b'"tokens":{"input":null,"cache_read":2,"output":4}}}\n'
        )
        with tempfile.TemporaryDirectory() as temp:
            agent, _secret = self._fixture(Path(temp))
            environment = FiberPierEnvironment(events_content=events)
            self.addCleanup(environment.cleanup)
            context = types.SimpleNamespace(
                n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
            )

            asyncio.run(agent.run("fix the task", environment, context))

            self.assertIsNone(context.n_input_tokens)
            self.assertEqual(context.n_cache_tokens, 2)
            self.assertEqual(context.n_output_tokens, 4)

    def test_agent_exit_status_checks_both_sides_of_zero(self):
        for return_code in (-1, 0, 1):
            with self.subTest(return_code=return_code), tempfile.TemporaryDirectory() as temp:
                agent, _secret = self._fixture(Path(temp))
                environment = FiberPierEnvironment(return_code=return_code)
                self.addCleanup(environment.cleanup)
                context = types.SimpleNamespace(
                    n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
                )

                if return_code == 0:
                    asyncio.run(agent.run("fix the task", environment, context))
                else:
                    with self.assertRaisesRegex(
                        RuntimeError, f"status {return_code}"
                    ):
                        asyncio.run(agent.run("fix the task", environment, context))
                self.assertTrue(
                    any("fiber ask " in command for command in environment.commands)
                )

    def test_probe_refuses_unavailable_model_host_or_reachable_control(self):
        for kwargs in (
            {"allowlist_reply": ""},
            {"allowlist_reply": "HTTP/1.1 200 OK\\r\\n", "control_reply": "HTTP/1.1 200 OK\\r\\n"},
        ):
            with self.subTest(kwargs=kwargs), tempfile.TemporaryDirectory() as temp:
                agent, _secret = self._fixture(Path(temp))
                environment = FiberPierEnvironment(**kwargs)
                self.addCleanup(environment.cleanup)
                context = types.SimpleNamespace(
                    n_input_tokens=None, n_cache_tokens=None, n_output_tokens=None
                )

                with self.assertRaises(RuntimeError):
                    asyncio.run(agent.run("do not call the model", environment, context))
                self.assertFalse(any("fiber ask " in c for c in environment.commands))

    def test_upload_error_does_not_echo_credential_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            agent, secret = self._fixture(Path(temp))
            environment = SecretUploadFailureEnvironment(secret.decode())
            self.addCleanup(environment.cleanup)

            with self.assertRaises(RuntimeError) as caught:
                asyncio.run(agent.setup(environment))

            self.assertNotIn(secret.decode(), str(caught.exception))
            self.assertTrue(all(secret.decode() not in c for c in environment.commands))

    def test_adapter_does_not_read_or_sleep_on_a_real_clock(self):
        source = Path(ADAPTER.__file__).read_text(encoding="utf-8")
        self.assertNotIn("time.sleep", source)
        self.assertNotIn("time.time", source)


class FiberPierEnvironment(FakeEnvironment):
    def __init__(self, *, events_content=b"", probe_return_code=0, **kwargs):
        kwargs.setdefault(
            "allowlist_reply", "HTTP/1.1 200 Connection established\\r\\n"
        )
        super().__init__(**kwargs)
        self.events_content = events_content
        self.probe_return_code = probe_return_code
        self.proxy_control_reply = self.control_reply or (
            "HTTP/1.1 403 Forbidden\\r\\n" if not self.control_reachable else ""
        )
        self.exec_envs = []

    def agent_process_env(self, env):
        return {"HTTPS_PROXY": "http://agent:proxy-test-token@pier-egress-proxy:8080"}

    async def exec(self, *, command, env=None):
        self.exec_envs.append(env)
        if "CONNECT chatgpt.com:443" in command:
            self.commands.append(command)
            return types.SimpleNamespace(
                return_code=self.probe_return_code,
                stdout=self.allowlist_reply,
                stderr="",
            )
        if "CONNECT example.com:443" in command:
            self.commands.append(command)
            return types.SimpleNamespace(
                return_code=0, stdout=self.proxy_control_reply, stderr=""
            )
        result = await super().exec(command=command)
        if "/dev/tcp/chatgpt.com/80" in command:
            return types.SimpleNamespace(
                return_code=self.probe_return_code,
                stdout=result.stdout,
                stderr=result.stderr,
            )
        if "fiber ask " in command:
            self._nodes["/tmp/fiber-events/events.jsonl"]["content"] = self.events_content
        return result


class SecretUploadFailureEnvironment(FakeEnvironment):
    def __init__(self, secret):
        super().__init__()
        self.secret = secret

    async def upload_file(self, source_path, target_path):
        if target_path.startswith("/tmp/fiber-secrets/codex/"):
            raise OSError(self.secret)
        await super().upload_file(source_path, target_path)


if __name__ == "__main__":
    unittest.main()
