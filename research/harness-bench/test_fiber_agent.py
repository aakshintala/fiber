import asyncio
import importlib.util
import io
import json
import os
import shlex
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from typing import Literal, get_args, get_origin, get_type_hints


FAKE_CREDENTIAL_CONTENT = '{"access_token":"fake-test-token-for-4695"}'


def load_adapter():
    path = Path(__file__).with_name("fiber_agent.py")
    spec = importlib.util.spec_from_file_location("fiber_agent_tested", path)
    if spec is None or spec.loader is None:
        raise AssertionError("could not load the Fiber adapter module")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


ADAPTER = load_adapter()
sys.modules.setdefault("fiber_agent", ADAPTER)


def load_codex_agent():
    path = Path(__file__).with_name("codex_agent.py")
    spec = importlib.util.spec_from_file_location("codex_agent_tested", path)
    if spec is None or spec.loader is None:
        raise AssertionError("could not load the codex subclass module")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


CODEX_AGENT = load_codex_agent()


def literal_choices(annotation):
    annotated_type = get_args(annotation)[0]
    literal = next(
        option for option in get_args(annotated_type) if get_origin(option) is Literal
    )
    return get_args(literal)


class FakeEnvironment:
    """The task container as the adapter sees it.

    Only the exec commands the adapter declares plus ``upload_file`` and
    ``download_file`` are understood. Any other command fails the test, so
    an image-building or layer operation cannot slip through unnoticed.
    Container paths starting with ~/ resolve under a temporary container
    home; /tmp paths are absolute staging paths; host paths never belong
    in a command. The HTTP HEAD probes are judged by their reply bytes,
    never the exit code: the allowlist host answers ``allowlist_reply``
    (default ``HTTP/1.1 301``) and the control host answers
    ``control_reply`` (default empty). Pass ``control_reachable=True`` to
    simulate a wide-open network answering the control host, or pass
    explicit reply strings to simulate a refused model host or an empty
    network.
    """

    def __init__(
        self,
        return_code=0,
        fail_prefixes=(),
        fail_upload=False,
        fail_download=False,
        control_reachable=False,
        allowlist_reply="HTTP/1.1 301 Moved Permanently\r\n",
        control_reply=None,
        ask_stderr="",
        fail_stderr_download=False,
        inside_repo=True,
    ):
        self.return_code = return_code
        self.fail_prefixes = tuple(fail_prefixes)
        self.fail_upload = fail_upload
        self.fail_download = fail_download
        self.control_reachable = control_reachable
        self.allowlist_reply = allowlist_reply
        if control_reply is None:
            control_reply = (
                "HTTP/1.1 200 OK\r\n" if control_reachable else ""
            )
        self.control_reply = control_reply
        self.ask_stderr = ask_stderr
        self.fail_stderr_download = fail_stderr_download
        self.inside_repo = inside_repo
        self.commands = []
        self.uploads = []
        self.dir_uploads = []
        self.downloads = []
        self._tmp = tempfile.TemporaryDirectory()
        self.container_home = Path(self._tmp.name)
        self._nodes = {}

    def cleanup(self):
        self._tmp.cleanup()

    def _resolve(self, container_path):
        if container_path.startswith("~/"):
            return container_path
        if container_path.startswith("/tmp/"):
            return container_path
        return None

    def _mkdir(self, container_path):
        key = self._resolve(container_path)
        if key is None:
            raise AssertionError(f"unexpected container path: {container_path!r}")
        if key.startswith("~/"):
            rel = key[2:]
            parts = Path(rel).parts
            for depth in range(1, len(parts) + 1):
                node = "~/" + "/".join(parts[:depth])
                self._nodes.setdefault(node, {"kind": "dir", "mode": 0o755})
            return
        parts = Path(key).parts
        for depth in range(2, len(parts) + 1):
            node = "/" + "/".join(part for part in parts[:depth] if part != "/")
            if not node.startswith("/tmp"):
                continue
            self._nodes.setdefault(node, {"kind": "dir", "mode": 0o755})

    def _follow(self, container_path):
        seen = set()
        current = container_path
        while True:
            if current in seen:
                return None
            seen.add(current)
            node = self._nodes.get(current)
            if node is None:
                return None
            if node["kind"] == "symlink":
                current = node["target"]
                continue
            return current

    def _ensure_parent(self, key):
        if key.startswith("~/"):
            parent_rel = str(Path(key[2:]).parent)
            if parent_rel != ".":
                self._mkdir("~/" + parent_rel)
        else:
            self._mkdir(str(Path(key).parent))

    def seed_container_file(self, container_path, mode=0o600, content=b""):
        key = self._resolve(container_path)
        if key is None:
            raise AssertionError(f"unexpected container path: {container_path!r}")
        self._ensure_parent(key)
        self._nodes[key] = {
            "kind": "file",
            "mode": mode,
            "content": bytes(content),
        }

    def seed_container_dir(self, container_path):
        self._mkdir(container_path)

    def container_mode(self, container_path):
        real = self._follow(container_path)
        return self._nodes[real]["mode"] if real in self._nodes else None

    def container_is_file(self, container_path):
        real = self._follow(container_path)
        return self._nodes.get(real, {}).get("kind") == "file"

    async def upload_file(self, source_path, target_path):
        self.uploads.append((Path(source_path), target_path))
        if self.fail_upload:
            raise OSError("fake upload refused")
        src = Path(source_path)
        if src.is_symlink() or not src.is_file():
            raise FileNotFoundError(f"missing host credential: {src}")
        key = self._resolve(target_path)
        if key is None:
            raise AssertionError(f"unexpected upload target: {target_path!r}")
        self._ensure_parent(key)
        # Harbor copies as root; the adapter must chown/chmod after.
        # Create wider so the test proves the adapter hardens to 0600.
        self._nodes[key] = {"kind": "file", "mode": 0o644}

    async def upload_dir(self, source_path, target_path):
        self.dir_uploads.append((Path(source_path), target_path))
        if self.fail_upload:
            raise OSError("fake upload refused")
        src = Path(source_path)
        if not src.is_dir():
            raise FileNotFoundError(f"missing host dir: {src}")
        key = self._resolve(target_path)
        if key is None:
            raise AssertionError(f"unexpected upload target: {target_path!r}")
        self._ensure_parent(key)
        self._nodes[key] = {"kind": "dir", "mode": 0o755}

    async def download_file(self, source_path, target_path):
        self.downloads.append((source_path, Path(target_path)))
        if self.fail_download or (
            self.fail_stderr_download
            and source_path == "/tmp/fiber-events/ask.stderr"
        ):
            raise OSError("fake download refused")
        key = self._resolve(source_path)
        if key is None:
            raise AssertionError(f"unexpected download source: {source_path!r}")
        real = self._follow(source_path)
        if real is None or self._nodes.get(real, {}).get("kind") != "file":
            raise FileNotFoundError(f"missing container file: {source_path}")
        target = Path(target_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(self._nodes[real].get("content", b""))

    async def exec(self, *, command):
        self.commands.append(command)
        if command.startswith(self.fail_prefixes):
            return SimpleNamespace(return_code=1, stdout="", stderr="")
        argv = shlex.split(command)
        if argv[:2] == ["mkdir", "-p"] and len(argv) >= 3:
            for raw in argv[2:]:
                if self._resolve(raw) is None:
                    raise AssertionError(f"unexpected container path: {raw!r}")
                self._mkdir(raw)
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if argv[0] == "chown" and len(argv) >= 2:
            target = argv[-1]
            if self._resolve(target) is None:
                raise AssertionError(f"unexpected container path: {target!r}")
            if target not in self._nodes:
                return SimpleNamespace(return_code=1, stdout="", stderr="")
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if len(argv) >= 3 and argv[0] == "chmod" and _is_octal(argv[1]):
            mode = int(argv[1], 8)
            for raw in argv[2:]:
                if self._resolve(raw) is None:
                    raise AssertionError(f"unexpected container path: {raw!r}")
                real = self._follow(raw)
                if real is None:
                    return SimpleNamespace(return_code=1, stdout="", stderr="")
            for raw in argv[2:]:
                real = self._follow(raw)
                self._nodes[real]["mode"] = mode
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if argv[0] == "mv" and len(argv) == 3:
            _, src, dst = argv
            if self._resolve(src) is None or self._resolve(dst) is None:
                raise AssertionError(f"unexpected move: {src!r} -> {dst!r}")
            node = self._nodes.pop(src, None)
            if node is None:
                return SimpleNamespace(return_code=1, stdout="", stderr="")
            dst_node = self._nodes.get(dst)
            if dst_node is not None and dst_node["kind"] == "dir":
                dst = dst.rstrip("/") + "/" + Path(src).name
            self._ensure_parent(dst)
            self._nodes[dst] = node
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if argv[:2] == ["test", "-f"] and len(argv) == 3:
            if self._resolve(argv[2]) is None:
                raise AssertionError(f"unexpected container path: {argv[2]!r}")
            real = self._follow(argv[2])
            node = self._nodes.get(real) if real is not None else None
            code = 0 if node is not None and node["kind"] == "file" else 1
            return SimpleNamespace(return_code=code, stdout="", stderr="")
        if "example.com" in command:
            # The control HEAD probe is judged by its reply bytes, never
            # the exit code: the exit stays 0 so a connect-only check
            # would misread an empty reply as reachable.
            return SimpleNamespace(
                return_code=0, stdout=self.control_reply, stderr=""
            )
        if argv[:2] == ["command", "-v"] and len(argv) == 3:
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if len(argv) == 2 and argv[1] == "--version":
            if self._resolve(argv[0]) is None:
                raise AssertionError(f"unexpected version target: {argv[0]!r}")
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if argv[:2] == ["git", "rev-parse"] and argv[2:] == [
            "--is-inside-work-tree",
        ]:
            code = 0 if self.inside_repo else 1
            return SimpleNamespace(return_code=code, stdout="", stderr="")
        if argv[:2] == ["git", "config"] and len(argv) == 4:
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if len(argv) == 4 and argv[1:3] == ["extension", "install"]:
            if self._resolve(argv[0]) is None:
                raise AssertionError(f"unexpected binary: {argv[0]!r}")
            if self._resolve(argv[3]) is None:
                raise AssertionError(f"unexpected extension dir: {argv[3]!r}")
            real = self._follow(argv[3])
            if real is None or self._nodes.get(real, {}).get("kind") != "dir":
                return SimpleNamespace(return_code=1, stdout="", stderr="")
            return SimpleNamespace(return_code=0, stdout="", stderr="")
        if "fiber ask " in command:
            if "/tmp/fiber-events/events.jsonl" in command:
                self.seed_container_file(
                    "/tmp/fiber-events/events.jsonl", mode=0o600
                )
            if "/tmp/fiber-events/ask.stderr" in command:
                self.seed_container_file(
                    "/tmp/fiber-events/ask.stderr",
                    mode=0o600,
                    content=self.ask_stderr.encode("utf-8"),
                )
            return SimpleNamespace(
                return_code=self.return_code,
                stdout="",
                stderr=self.ask_stderr,
            )
        if "/dev/tcp/chatgpt.com/80" in command:
            # The allowlist HEAD probe is judged by its reply bytes,
            # never the exit code: the exit stays 0 so a connect-only
            # check would misread an empty reply as allowed.
            return SimpleNamespace(
                return_code=0, stdout=self.allowlist_reply, stderr=""
            )
        raise AssertionError(f"unexpected container command: {command!r}")


def _is_octal(text):
    return len(text) == 3 and all(char in "01234567" for char in text)


class FakeEnsureParentTest(unittest.TestCase):
    def test_ensure_parent_creates_only_the_expected_parents(self):
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        environment._ensure_parent("/tmp/fiber-secrets/codex/default")
        for ancestor in (
            "/tmp",
            "/tmp/fiber-secrets",
            "/tmp/fiber-secrets/codex",
        ):
            self.assertEqual(environment.container_mode(ancestor), 0o755)
        self.assertIsNone(
            environment.container_mode("~/mp/fiber-secrets/codex")
        )

        nested_home = FakeEnvironment()
        self.addCleanup(nested_home.cleanup)
        nested_home._ensure_parent("~/.fiber/credentials/codex/default")
        for ancestor in (
            "~/.fiber",
            "~/.fiber/credentials",
            "~/.fiber/credentials/codex",
        ):
            self.assertEqual(nested_home.container_mode(ancestor), 0o755)

        top_level = FakeEnvironment()
        self.addCleanup(top_level.cleanup)
        top_level._ensure_parent("~/single")
        self.assertEqual(top_level._nodes, {})
        self.assertIsNone(top_level.container_mode("~/."))


class FiberAgentBehaviorTest(unittest.TestCase):
    def test_no_harbor_module_is_imported(self):
        self.assertFalse(
            any(
                name == "harbor" or name.startswith("harbor.")
                for name in sys.modules
            )
        )

    def test_options_shape(self):
        options = ADAPTER.FiberAgent.options_model
        self.assertEqual(options.__name__, "FiberOptions")
        self.assertEqual(options.__bases__[0].__name__, "InstalledAgentOptions")
        self.assertEqual(
            set(options.__annotations__),
            {
                "reasoning_effort",
                "reasoning_summary",
                "web_search",
                "dangerously_bypass_hook_trust",
                "events_output",
            },
        )
        self.assertIsNone(options.reasoning_effort)
        self.assertIsNone(options.reasoning_summary)
        self.assertIsNone(options.web_search)
        self.assertFalse(options.dangerously_bypass_hook_trust)
        self.assertEqual(options.events_output, "events.jsonl")

    def test_option_literals(self):
        fields = get_type_hints(ADAPTER.FiberAgent.options_model, include_extras=True)
        self.assertEqual(
            literal_choices(fields["reasoning_effort"]),
            ("none", "minimal", "low", "medium", "high", "xhigh", "max"),
        )
        self.assertEqual(
            literal_choices(fields["reasoning_summary"]),
            ("auto", "concise", "detailed", "none"),
        )
        self.assertEqual(literal_choices(fields["web_search"]), ("disabled", "cached", "live"))

    def test_events_output_defaults_without_options(self):
        agent = ADAPTER.FiberAgent()
        self.assertFalse(hasattr(agent, "options"))
        self.assertEqual(agent._events_output(), "events.jsonl")
        agent.options = SimpleNamespace(events_output="")
        self.assertEqual(agent._events_output(), "events.jsonl")

    def test_command_for_quotes_instruction(self):
        self.assertEqual(
            ADAPTER.FiberAgent.command_for("don't run shell"),
            "printf '%s' 'don'\"'\"'t run shell' "
            "| /tmp/fiber-bin/fiber ask --model codex/gpt-6-luna - "
            "> /tmp/fiber-events/events.jsonl 2> /tmp/fiber-events/ask.stderr",
        )

    def test_run_reports_fiber_exit_status(self):
        for return_code in (-1, 0, 1):
            with self.subTest(return_code=return_code):
                environment = FakeEnvironment(return_code)
                self.addCleanup(environment.cleanup)
                tmp = tempfile.TemporaryDirectory()
                self.addCleanup(tmp.cleanup)
                events_output = str(Path(tmp.name) / "events.jsonl")

                async def run():
                    agent = ADAPTER.FiberAgent()
                    agent.options = SimpleNamespace(events_output=events_output)
                    if return_code == 0:
                        await agent.run("fix file; do not run shell", environment, None)
                        return
                    try:
                        await agent.run(
                            "fix file; do not run shell", environment, None
                        )
                    except RuntimeError as error:
                        self.assertEqual(
                            str(error),
                            f"fiber ask exited with status {return_code}",
                        )
                    else:
                        self.fail("a failed fiber ask must fail the Harbor agent")

                asyncio.run(run())
                stderr_output = str(Path(events_output).parent / "ask.stderr")
                self.assertEqual(
                    environment.commands,
                    [
                        *ADAPTER.probe_commands(),
                        ADAPTER.probe_control_command(),
                        "printf '%s' 'fix file; do not run shell' "
                        "| /tmp/fiber-bin/fiber ask --model codex/gpt-6-luna - "
                        "> /tmp/fiber-events/events.jsonl"
                        " 2> /tmp/fiber-events/ask.stderr"
                    ],
                )
                if return_code == 0:
                    self.assertEqual(
                        environment.downloads,
                        [
                            (
                                "/tmp/fiber-events/events.jsonl",
                                Path(events_output),
                            ),
                            (
                                "/tmp/fiber-events/ask.stderr",
                                Path(stderr_output),
                            ),
                        ],
                    )
                else:
                    self.assertEqual(
                        environment.downloads,
                        [
                            (
                                "/tmp/fiber-events/ask.stderr",
                                Path(stderr_output),
                            ),
                        ],
                    )


class FakeFiberHomeTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.fake_home = Path(self._tmp.name)
        self._patch_env("FIBER_HOME", str(self.fake_home))

    def _patch_env(self, name, value):
        old = os.environ.get(name)
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value

        def restore():
            if old is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = old

        self.addCleanup(restore)

    def _write_fake_host_credential(self, label="default"):
        entry = self.fake_home / "credentials" / "codex" / label
        entry.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        entry.write_text(FAKE_CREDENTIAL_CONTENT)
        entry.chmod(0o600)
        return entry

    def _write_fake_config(self, label="default"):
        config = self.fake_home / "config.json"
        config.write_text(
            json.dumps({"providers": {"codex": {"credential": label}}}),
            encoding="utf-8",
        )
        return config

    def _write_fake_host_bin_dir(self, *, missing=(), symlinked=()):
        bindir = self.fake_home / "bin"
        bindir.mkdir(parents=True, mode=0o700, exist_ok=True)
        for name in ("fiber", "fiber-keeper"):
            if name in missing:
                continue
            leaf = bindir / name
            if leaf.is_symlink() or leaf.exists():
                leaf.unlink()
            if name in symlinked:
                target = self.fake_home / f"real-{name}"
                target.write_bytes(b"fake-fiber-binary-for-4695")
                leaf.symlink_to(target)
            else:
                leaf.write_bytes(b"fake-fiber-binary-for-4695")
        return bindir

    def _patch_bin_dir_env(self, bindir):
        self._patch_env(
            "FIBER_BIN_DIR", None if bindir is None else str(bindir)
        )

    def _write_fake_extension_src(self):
        src = self.fake_home / "providers" / "codex"
        src.mkdir(parents=True, mode=0o700, exist_ok=True)
        return src

    def _patch_extension_src_env(self, src):
        self._patch_env(
            "FIBER_CODEX_EXTENSION_SRC",
            None if src is None else str(src),
        )

    def _prepare_trial(self, label="default"):
        """The fake host state a passing setup needs: credential, config,
        bin dir, provider source, and the trial environment pointing at
        the bin dir and provider source."""
        host_entry = self._write_fake_host_credential(label)
        self._write_fake_config(label)
        bindir = self._write_fake_host_bin_dir()
        self._patch_bin_dir_env(bindir)
        self._patch_extension_src_env(self._write_fake_extension_src())
        return host_entry, bindir

    def _run_setup(self, environment):
        async def setup():
            await ADAPTER.FiberAgent().setup(environment)

        asyncio.run(setup())


class CredentialContractTest(FakeFiberHomeTest):
    def test_label_has_no_default(self):
        self.assertFalse(hasattr(ADAPTER, "DEFAULT_CREDENTIAL_LABEL"))
        with self.assertRaises(TypeError):
            ADAPTER.codex_credential_copy()
        with self.assertRaises(TypeError):
            ADAPTER.codex_credential_source()
        with self.assertRaises(TypeError):
            ADAPTER.container_credential_destination()
        with self.assertRaises(TypeError):
            ADAPTER.container_staging_destination()

    def test_explicit_label_copy_contract(self):
        copy = ADAPTER.codex_credential_copy(label="default")
        self.assertEqual(
            copy.source, self.fake_home / "credentials" / "codex" / "default"
        )
        self.assertEqual(
            copy.destination, "~/.fiber/credentials/codex/default"
        )
        self.assertEqual(copy.mode, 0o600)
        self.assertEqual(oct(copy.mode), "0o600")
        self.assertEqual(copy.mode, 384)

    def test_custom_label_changes_only_the_leaf(self):
        copy = ADAPTER.codex_credential_copy(label="work")
        self.assertEqual(copy.source, self.fake_home / "credentials" / "codex" / "work")
        self.assertEqual(copy.destination, "~/.fiber/credentials/codex/work")
        self.assertEqual(copy.mode, 0o600)

    def test_source_is_the_codex_entry_not_the_store(self):
        copy = ADAPTER.codex_credential_copy(label="default")
        self.assertEqual(copy.source.parent.name, "codex")
        self.assertEqual(copy.source.parent.parent.name, "credentials")
        self.assertNotEqual(copy.source, self.fake_home / "credentials")
        self.assertNotEqual(copy.source.parent, self.fake_home / "credentials")
        self.assertIn("codex", copy.source.parts)

    def test_fiber_home_defaults_to_dot_fiber(self):
        self._patch_env("FIBER_HOME", None)
        self.assertEqual(ADAPTER.fiber_home(), Path.home() / ".fiber")

    def test_fiber_home_respects_absolute_override(self):
        self.assertEqual(ADAPTER.fiber_home(), self.fake_home)
        self.assertEqual(
            ADAPTER.codex_credential_source(
                home=self.fake_home, label="default"
            ),
            self.fake_home / "credentials" / "codex" / "default",
        )

    def test_fiber_home_rejects_empty_and_relative_values(self):
        for bad in ("", "relative/path"):
            with self.subTest(value=bad):
                self._patch_env("FIBER_HOME", bad)
                with self.assertRaises(ValueError):
                    ADAPTER.fiber_home()
        for bad in ("", "relative/path"):
            with self.subTest(param=bad):
                with self.assertRaises(ValueError):
                    ADAPTER.fiber_home(home=bad)

    def test_label_must_be_one_file_name(self):
        for bad in ("", ".", "..", "a/b", "../x", "x.lock", "x.tmp", "a\x00b"):
            with self.subTest(label=bad):
                with self.assertRaises(ValueError):
                    ADAPTER.codex_credential_source(label=bad)
                with self.assertRaises(ValueError):
                    ADAPTER.container_credential_destination(label=bad)
                with self.assertRaises(ValueError):
                    ADAPTER.container_staging_destination(label=bad)

    def test_staging_destination_changes_only_the_leaf(self):
        self.assertEqual(
            ADAPTER.container_staging_destination("default"),
            "/tmp/fiber-secrets/codex/default",
        )
        self.assertEqual(
            ADAPTER.container_staging_destination("work"),
            "/tmp/fiber-secrets/codex/work",
        )


class CredentialSetupTest(FakeFiberHomeTest):
    def test_setup_commands_declare_the_transfer(self):
        copy = ADAPTER.codex_credential_copy(label="default")
        pre_upload, post_upload = ADAPTER.credential_setup_commands(copy)
        self.assertEqual(
            pre_upload,
            ("mkdir -p /tmp/fiber-secrets/codex ~/.fiber/credentials/codex",),
        )
        self.assertEqual(
            post_upload,
            (
                "chmod 700 ~/.fiber ~/.fiber/credentials "
                "~/.fiber/credentials/codex "
                "/tmp/fiber-secrets /tmp/fiber-secrets/codex",
                "chown $(stat -c %u:%g ~/.fiber) "
                "/tmp/fiber-secrets/codex/default",
                "chmod 600 /tmp/fiber-secrets/codex/default",
                "mv /tmp/fiber-secrets/codex/default "
                "~/.fiber/credentials/codex/default",
                "chmod 600 ~/.fiber/credentials/codex/default",
                "test -f ~/.fiber/credentials/codex/default",
            ),
        )

    def test_setup_emits_no_symlink_step(self):
        self._prepare_trial()
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)

        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(
                events_output=str(Path(tmp.name) / "events.jsonl")
            )
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(setup_then_run())
        self.assertTrue(environment.commands)
        for command in environment.commands:
            self.assertFalse(command.startswith("ln "))

    def test_setup_commands_carry_the_phase(self):
        credential = ADAPTER.codex_credential_copy(label="default")
        credential_pre, credential_post = ADAPTER.credential_setup_commands(
            credential
        )
        self.assertEqual(
            credential_pre,
            ("mkdir -p /tmp/fiber-secrets/codex ~/.fiber/credentials/codex",),
        )
        self.assertEqual(len(credential_post), 6)

    def test_setup_hardens_permissions_before_fiber_ask(self):
        host_entry, bindir = self._prepare_trial()
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        events_output = str(Path(tmp.name) / "events.jsonl")

        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(events_output=events_output)
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(setup_then_run())

        self.assertEqual(len(environment.uploads), 4)
        self.assertIsNone(
            environment.container_mode("/tmp/fiber-secrets/codex/default")
        )
        self.assertEqual(
            environment.container_mode("~/.fiber/credentials/codex/default"), 0o600
        )
        self.assertEqual(
            environment.container_mode("/tmp/fiber-bin/fiber"), 0o755
        )
        self.assertEqual(
            environment.container_mode("/tmp/fiber-bin/fiber-keeper"), 0o755
        )
        for ancestor in (
            "~/.fiber",
            "~/.fiber/credentials",
            "~/.fiber/credentials/codex",
            "/tmp/fiber-secrets",
            "/tmp/fiber-secrets/codex",
        ):
            self.assertEqual(environment.container_mode(ancestor), 0o700)
        self.assertEqual(
            environment.commands,
            [
                "mkdir -p /tmp/fiber-secrets/codex ~/.fiber/credentials/codex",
                "mkdir -p /tmp/fiber-bin /tmp/fiber-events",
                "mkdir -p /tmp/fiber-ext",
                "mkdir -p /tmp/fiber-config",
                "chmod 700 ~/.fiber ~/.fiber/credentials "
                "~/.fiber/credentials/codex "
                "/tmp/fiber-secrets /tmp/fiber-secrets/codex",
                "chown $(stat -c %u:%g ~/.fiber) "
                "/tmp/fiber-secrets/codex/default",
                "chmod 600 /tmp/fiber-secrets/codex/default",
                "mv /tmp/fiber-secrets/codex/default "
                "~/.fiber/credentials/codex/default",
                "chmod 600 ~/.fiber/credentials/codex/default",
                "test -f ~/.fiber/credentials/codex/default",
                "chmod 755 /tmp/fiber-bin/fiber",
                "test -f /tmp/fiber-bin/fiber",
                "chmod 755 /tmp/fiber-bin/fiber-keeper",
                "test -f /tmp/fiber-bin/fiber-keeper",
                "/tmp/fiber-bin/fiber extension install /tmp/fiber-ext/codex",
                "mv /tmp/fiber-config/config.json ~/.fiber/config.json",
                "chmod 644 ~/.fiber/config.json",
                "test -f ~/.fiber/config.json",
                "git rev-parse --is-inside-work-tree",
                'git config user.name "bench"',
                'git config user.email "bench@example.invalid"',
                "command -v bash",
                "/tmp/fiber-bin/fiber --version",
                ADAPTER.probe_commands()[2],
                ADAPTER.probe_control_command(),
                "printf '%s' 'fix file; do not run shell' "
                "| /tmp/fiber-bin/fiber ask --model codex/gpt-6-luna - "
                "> /tmp/fiber-events/events.jsonl"
                " 2> /tmp/fiber-events/ask.stderr",
            ],
        )
        self.assertEqual(
            environment.downloads,
            [
                ("/tmp/fiber-events/events.jsonl", Path(events_output)),
                (
                    "/tmp/fiber-events/ask.stderr",
                    Path(events_output).parent / "ask.stderr",
                ),
            ],
        )
        for command in environment.commands:
            self.assertNotIn(FAKE_CREDENTIAL_CONTENT, command)
            self.assertNotIn(str(self.fake_home), command)
            self.assertNotIn(str(host_entry), command)
            self.assertNotIn(str(bindir), command)

    def test_setup_upload_is_the_producer(self):
        host_entry, bindir = self._prepare_trial()
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)

        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(
                events_output=str(Path(tmp.name) / "events.jsonl")
            )
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(setup_then_run())

        self.assertEqual(len(environment.uploads), 4)
        source, target = environment.uploads[0]
        self.assertEqual(source, host_entry)
        self.assertEqual(target, "/tmp/fiber-secrets/codex/default")
        binary_source, binary_target = environment.uploads[1]
        self.assertEqual(binary_source, bindir / "fiber")
        self.assertEqual(binary_target, "/tmp/fiber-bin/fiber")
        keeper_source, keeper_target = environment.uploads[2]
        self.assertEqual(keeper_source, bindir / "fiber-keeper")
        self.assertEqual(keeper_target, "/tmp/fiber-bin/fiber-keeper")
        config_source, config_target = environment.uploads[3]
        self.assertEqual(config_source, self.fake_home / "config.json.upload")
        self.assertEqual(config_target, "/tmp/fiber-config/config.json")
        chown_commands = [
            command
            for command in environment.commands
            if command.startswith("chown ")
        ]
        self.assertEqual(len(chown_commands), 1)
        self.assertIn("stat -c %u:%g", chown_commands[0])
        self.assertIn(":", chown_commands[0])
        self.assertIn("/tmp/fiber-secrets/codex/default", chown_commands[0])
        self.assertIn(
            "chmod 600 /tmp/fiber-secrets/codex/default", environment.commands
        )
        self.assertIn(
            "chmod 600 ~/.fiber/credentials/codex/default", environment.commands
        )
        test_index = environment.commands.index(
            "test -f ~/.fiber/credentials/codex/default"
        )
        ask_index = next(
            index
            for index, command in enumerate(environment.commands)
            if "fiber ask " in command
        )
        self.assertLess(test_index, ask_index)
        self.assertTrue(
            environment.container_is_file("~/.fiber/credentials/codex/default")
        )
        self.assertIsNone(
            environment.container_mode("/tmp/fiber-secrets/codex/default")
        )
        for command in environment.commands:
            lowered = command.lower()
            for token in (
                "dockerfile",
                "docker build",
                "docker cp",
                "buildah",
                "skopeo",
                "crictl",
            ):
                self.assertNotIn(token, lowered)
            self.assertNotIn(FAKE_CREDENTIAL_CONTENT, command)

    def test_setup_refuses_a_missing_host_credential(self):
        self._write_fake_config("default")
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        copy = ADAPTER.codex_credential_copy(label="default")
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn(str(copy.source.parent), message)
        self.assertNotIn(str(copy.source), message)
        self.assertNotIn(FAKE_CREDENTIAL_CONTENT, message)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])

    def test_setup_refuses_a_symlinked_host_credential(self):
        target = self.fake_home / "real-target-outside-store"
        target.write_text(FAKE_CREDENTIAL_CONTENT)
        link = self.fake_home / "credentials" / "codex" / "default"
        link.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        link.symlink_to(target)
        self._write_fake_config("default")
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError):
            self._run_setup(environment)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])

    def test_setup_upload_failure_refuses_fiber_ask(self):
        host_entry, _binary = self._prepare_trial()
        environment = FakeEnvironment(return_code=0, fail_upload=True)
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn(str(host_entry.parent), message)
        self.assertNotIn(str(host_entry), message)
        self.assertNotIn(FAKE_CREDENTIAL_CONTENT, message)
        self.assertEqual(len(environment.uploads), 1)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertFalse(
            any("test -f " in command for command in environment.commands)
        )

    def test_setup_fails_when_the_destination_is_a_directory(self):
        self._prepare_trial()
        environment = FakeEnvironment(return_code=0)
        self.addCleanup(environment.cleanup)
        environment.seed_container_dir("~/.fiber/credentials/codex/default")
        with self.assertRaises(RuntimeError):
            self._run_setup(environment)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )

    def test_setup_reports_a_failed_mkdir(self):
        self._prepare_trial()
        environment = FakeEnvironment(return_code=0, fail_prefixes=("mkdir",))
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError):
            self._run_setup(environment)
        self.assertEqual(environment.uploads, [])
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )


class LabelResolutionTest(FakeFiberHomeTest):
    def test_resolves_label_from_global_config(self):
        self._write_fake_config("work")
        self._write_fake_host_credential("work")
        self.assertEqual(ADAPTER.resolve_credential_label(), "work")

    def test_missing_config_raises_naming_only_key_and_file(self):
        self._write_fake_host_credential("work")
        with self.assertRaises(RuntimeError) as caught:
            ADAPTER.resolve_credential_label()
        message = str(caught.exception)
        self.assertIn('providers."codex".credential', message)
        self.assertIn("config.json", message)
        self.assertNotIn(
            str(self.fake_home / "credentials" / "codex" / "work"), message
        )
        self.assertNotIn("work", message)

    def test_empty_config_credential_raises_without_value(self):
        self._write_fake_config("")
        with self.assertRaises(RuntimeError) as caught:
            ADAPTER.resolve_credential_label()
        message = str(caught.exception)
        self.assertIn('providers."codex".credential', message)
        self.assertIn("config.json", message)

    def test_invalid_configured_label_raises_rule_only(self):
        for bad, rule in (
            ("a/b", "slash"),
            ("x.lock", "reserved suffix"),
            ("", "empty label"),
        ):
            with self.subTest(label=bad):
                self._write_fake_config(bad)
                with self.assertRaises(RuntimeError) as caught:
                    ADAPTER.resolve_credential_label()
                message = str(caught.exception)
                self.assertIn('providers."codex".credential', message)
                self.assertIn("config.json", message)
                self.assertIn(rule, message)
                if bad:
                    self.assertNotIn(bad, message)

    def test_check_label_names_rule_not_value(self):
        cases = {
            "": "empty label",
            ".": "dot path",
            "..": "dot path",
            "a/b": "slash",
            "a\x00b": "NUL",
            "x.lock": "reserved suffix",
            "x.tmp": "reserved suffix",
        }
        for label, rule in cases.items():
            with self.subTest(label=label):
                with self.assertRaises(ValueError) as caught:
                    ADAPTER._check_label(label)
                message = str(caught.exception)
                self.assertIn(rule, message)
                if len(label) > 2:
                    self.assertNotIn(label, message)


class BinarySetupTest(FakeFiberHomeTest):
    def test_bin_dir_copy_contract(self):
        _host_entry, bindir = self._prepare_trial(label="work")
        self.assertEqual(ADAPTER.fiber_bin_dir(), bindir)
        copy = ADAPTER.fiber_binary_copy()
        self.assertEqual(copy.source, bindir / "fiber")
        self.assertEqual(copy.destination, "/tmp/fiber-bin/fiber")
        self.assertEqual(copy.mode, 0o755)
        self.assertEqual(oct(copy.mode), "0o755")

    def test_bin_dir_must_be_absolute(self):
        self._prepare_trial(label="work")
        for bad in (None, "", "relative/path"):
            with self.subTest(value=bad):
                self._patch_bin_dir_env(bad)
                with self.assertRaises(RuntimeError) as caught:
                    ADAPTER.fiber_bin_dir()
                self.assertIn("FIBER_BIN_DIR", str(caught.exception))

    def test_file_binary_option_is_gone(self):
        source = Path(__file__).with_name("fiber_agent.py").read_text()
        self.assertFalse(hasattr(ADAPTER, "FIBER_BINARY_ENV"))
        self.assertFalse(hasattr(ADAPTER, "fiber_binary_source"))
        self.assertNotIn("FIBER_BINARY_ENV", source)
        self.assertNotIn("fiber_binary_source", source)
        self.assertNotIn('"FIBER_BINARY"', source)

    def test_setup_uploads_binary_with_mode_755(self):
        _host_entry, bindir = self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        self.assertIn(
            (bindir / "fiber", "/tmp/fiber-bin/fiber"),
            [(source, target) for source, target in environment.uploads],
        )
        self.assertEqual(
            environment.container_mode("/tmp/fiber-bin/fiber"), 0o755
        )
        self.assertIn("mkdir -p /tmp/fiber-bin /tmp/fiber-events", environment.commands)
        self.assertIn("chmod 755 /tmp/fiber-bin/fiber", environment.commands)
        self.assertIn("test -f /tmp/fiber-bin/fiber", environment.commands)

    def test_binary_setup_commands_carry_the_phase(self):
        self._prepare_trial(label="work")
        fiber = ADAPTER.fiber_binary_copy()
        keeper = ADAPTER.keeper_copy()
        pre_upload, post_upload = ADAPTER.binary_setup_commands(fiber, keeper)
        self.assertEqual(
            pre_upload, ("mkdir -p /tmp/fiber-bin /tmp/fiber-events",)
        )
        self.assertEqual(
            post_upload,
            (
                "chmod 755 /tmp/fiber-bin/fiber",
                "test -f /tmp/fiber-bin/fiber",
                "chmod 755 /tmp/fiber-bin/fiber-keeper",
                "test -f /tmp/fiber-bin/fiber-keeper",
            ),
        )

    def test_all_copies_share_one_transfer_shape(self):
        self._prepare_trial(label="work")
        credential = ADAPTER.codex_credential_copy(label="work")
        binary = ADAPTER.fiber_binary_copy()
        keeper = ADAPTER.keeper_copy()
        self.assertIs(type(credential), type(binary))
        self.assertIs(type(credential), type(keeper))
        for copy in (credential, binary, keeper):
            self.assertIsInstance(copy.source, Path)
            self.assertIsInstance(copy.destination, str)
            self.assertIsInstance(copy.mode, int)

    def test_setup_refuses_an_unset_bin_dir(self):
        self._write_fake_host_credential("work")
        self._write_fake_config("work")
        self._patch_bin_dir_env(None)
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        self.assertIn("FIBER_BIN_DIR", str(caught.exception))
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])

    def test_setup_refuses_a_symlinked_binary(self):
        self._write_fake_host_credential("work")
        self._write_fake_config("work")
        bindir = self._write_fake_host_bin_dir(symlinked=("fiber",))
        self._patch_bin_dir_env(bindir)
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn("fiber", message)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])


class KeeperSetupTest(FakeFiberHomeTest):
    def test_keeper_copy_contract(self):
        _host_entry, bindir = self._prepare_trial(label="work")
        copy = ADAPTER.keeper_copy()
        self.assertEqual(copy.source, bindir / "fiber-keeper")
        self.assertEqual(copy.destination, "/tmp/fiber-bin/fiber-keeper")
        self.assertEqual(copy.mode, 0o755)
        self.assertEqual(oct(copy.mode), "0o755")

    def test_setup_uploads_keeper_with_mode_755(self):
        _host_entry, bindir = self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        self.assertIn(
            (bindir / "fiber-keeper", "/tmp/fiber-bin/fiber-keeper"),
            [(source, target) for source, target in environment.uploads],
        )
        self.assertEqual(
            environment.container_mode("/tmp/fiber-bin/fiber-keeper"), 0o755
        )
        self.assertIn(
            "chmod 755 /tmp/fiber-bin/fiber-keeper", environment.commands
        )
        self.assertIn(
            "test -f /tmp/fiber-bin/fiber-keeper", environment.commands
        )

    def test_setup_refuses_a_missing_keeper(self):
        self._write_fake_host_credential("work")
        self._write_fake_config("work")
        bindir = self._write_fake_host_bin_dir(missing=("fiber-keeper",))
        self._patch_bin_dir_env(bindir)
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn(str(bindir), message)
        self.assertIn("fiber-keeper", message)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])

    def test_setup_refuses_a_symlinked_keeper(self):
        self._write_fake_host_credential("work")
        self._write_fake_config("work")
        bindir = self._write_fake_host_bin_dir(symlinked=("fiber-keeper",))
        self._patch_bin_dir_env(bindir)
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn(str(bindir), message)
        self.assertIn("fiber-keeper", message)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])


class ContainerConfigTest(FakeFiberHomeTest):
    def test_container_config_content(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        staged = self.fake_home / "config.json.upload"
        self.assertEqual(
            json.loads(staged.read_text(encoding="utf-8")),
            {"providers": {"codex": {"credential": "work"}}},
        )
        self.assertIn(
            (staged, "/tmp/fiber-config/config.json"),
            [(source, target) for source, target in environment.uploads],
        )
        self.assertEqual(
            environment.container_mode("~/.fiber/config.json"), 0o644
        )

    def test_container_config_steps_carry_no_label(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        config_commands = [
            command
            for command in environment.commands
            if "/tmp/fiber-config" in command or ".fiber/config.json" in command
        ]
        self.assertEqual(
            config_commands,
            [
                "mkdir -p /tmp/fiber-config",
                "mv /tmp/fiber-config/config.json ~/.fiber/config.json",
                "chmod 644 ~/.fiber/config.json",
                "test -f ~/.fiber/config.json",
            ],
        )
        for command in config_commands:
            self.assertNotIn("work", command)

    def test_container_config_failure_carries_no_label(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment(
            fail_prefixes=("mv /tmp/fiber-config/config.json",)
        )
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn("mv /tmp/fiber-config/config.json", message)
        self.assertNotIn("work", message)
        self.assertNotIn(FAKE_CREDENTIAL_CONTENT, message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )

    def test_setup_refuses_missing_label_before_any_change(self):
        self._write_fake_host_credential("work")
        bindir = self._write_fake_host_bin_dir()
        self._patch_bin_dir_env(bindir)
        self._patch_extension_src_env(self._write_fake_extension_src())
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn('providers."codex".credential', message)
        self.assertIn("config.json", message)
        self.assertEqual(environment.commands, [])
        self.assertEqual(environment.uploads, [])
        self.assertEqual(environment.dir_uploads, [])


class ProviderInstallTest(FakeFiberHomeTest):
    def test_extension_src_contract(self):
        src = self._write_fake_extension_src()
        self._patch_extension_src_env(src)
        self.assertEqual(ADAPTER.codex_extension_src(), src)

    def test_extension_src_refuses_a_bad_source(self):
        self._prepare_trial()
        not_a_dir = self.fake_home / "not-a-dir"
        not_a_dir.write_bytes(b"fake")
        for bad in (
            None,
            "",
            "relative/path",
            not_a_dir,
            self.fake_home / "missing",
        ):
            with self.subTest(value=str(bad)):
                self._patch_extension_src_env(bad)
                with self.assertRaises(RuntimeError) as caught:
                    ADAPTER.codex_extension_src()
                message = str(caught.exception)
                self.assertIn("FIBER_CODEX_EXTENSION_SRC", message)
                self.assertNotIn(str(self.fake_home), message)

    def test_setup_uploads_provider_dir(self):
        self._prepare_trial()
        src = ADAPTER.codex_extension_src()
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        self.assertEqual(
            environment.dir_uploads, [(src, "/tmp/fiber-ext/codex")]
        )
        self.assertIn("mkdir -p /tmp/fiber-ext", environment.commands)

    def test_setup_installs_extension_after_binary_test(self):
        self._prepare_trial()
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        install = "/tmp/fiber-bin/fiber extension install /tmp/fiber-ext/codex"
        self.assertEqual(environment.commands.count(install), 1)
        self.assertLess(
            environment.commands.index("test -f /tmp/fiber-bin/fiber-keeper"),
            environment.commands.index(install),
        )

    def test_setup_install_failure_refuses_fiber_ask(self):
        self._prepare_trial()
        environment = FakeEnvironment(
            fail_prefixes=("/tmp/fiber-bin/fiber extension install",)
        )
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn("fiber extension install failed", message)
        self.assertIn("with status 1", message)
        self.assertIn(
            "/tmp/fiber-bin/fiber extension install /tmp/fiber-ext/codex",
            message,
        )
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )

    def test_setup_refuses_a_bad_extension_src_before_any_change(self):
        self._write_fake_host_credential("work")
        self._write_fake_config("work")
        bindir = self._write_fake_host_bin_dir()
        self._patch_bin_dir_env(bindir)
        not_a_dir = self.fake_home / "not-a-dir"
        not_a_dir.write_bytes(b"fake")
        for bad in (None, not_a_dir):
            with self.subTest(value=str(bad)):
                self._patch_extension_src_env(bad)
                environment = FakeEnvironment()
                self.addCleanup(environment.cleanup)
                with self.assertRaises(RuntimeError) as caught:
                    self._run_setup(environment)
                self.assertIn(
                    "FIBER_CODEX_EXTENSION_SRC", str(caught.exception)
                )
                self.assertEqual(environment.commands, [])
                self.assertEqual(environment.uploads, [])
                self.assertEqual(environment.dir_uploads, [])


class EventsDownloadTest(FakeFiberHomeTest):
    def _setup_then_run(self, environment, events_output):
        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(events_output=events_output)
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(setup_then_run())

    def test_run_redirects_and_downloads_events(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"
        self._setup_then_run(environment, str(output))
        asks = [
            command
            for command in environment.commands
            if "fiber ask " in command
        ]
        self.assertEqual(len(asks), 1)
        self.assertIn(
            "/tmp/fiber-bin/fiber ask --model codex/gpt-6-luna -", asks[0]
        )
        self.assertIn("> /tmp/fiber-events/events.jsonl", asks[0])
        self.assertIn("2> /tmp/fiber-events/ask.stderr", asks[0])
        self.assertNotIn("fiber/codex/gpt-6-luna", asks[0])
        self.assertNotIn("| fiber ask ", asks[0])
        self.assertEqual(
            environment.downloads,
            [
                ("/tmp/fiber-events/events.jsonl", output),
                ("/tmp/fiber-events/ask.stderr", self.fake_home / "ask.stderr"),
            ],
        )
        self.assertTrue(output.is_file())

    def test_run_refuses_download_failure(self):
        self._prepare_trial()
        environment = FakeEnvironment(fail_download=True)
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"
        with self.assertRaises(RuntimeError) as caught:
            self._setup_then_run(environment, str(output))
        message = str(caught.exception)
        self.assertIn("/tmp/fiber-events/events.jsonl", message)
        self.assertNotIn(FAKE_CREDENTIAL_CONTENT, message)
        self.assertFalse(output.exists())


class AskStderrTest(FakeFiberHomeTest):
    def _setup_then_run(self, environment, events_output):
        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(events_output=events_output)
            await agent.run("fix file; do not run shell", environment, None)

        return setup_then_run()

    def test_run_downloads_stderr_on_success(self):
        self._prepare_trial(label="work")
        stderr_text = "warning: slow model\n"
        environment = FakeEnvironment(ask_stderr=stderr_text)
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"
        asyncio.run(self._setup_then_run(environment, str(output)))
        stderr_output = self.fake_home / "ask.stderr"
        self.assertEqual(
            environment.downloads,
            [
                ("/tmp/fiber-events/events.jsonl", output),
                ("/tmp/fiber-events/ask.stderr", stderr_output),
            ],
        )
        self.assertEqual(stderr_output.read_text(encoding="utf-8"), stderr_text)

    def test_failure_error_carries_redacted_tail(self):
        self._prepare_trial(label="work")
        lines = [f"event line {index}" for index in range(15)]
        lines[12] = "credential for work expired"
        lines[14] = "retry with work again"
        environment = FakeEnvironment(
            return_code=1, ask_stderr="\n".join(lines) + "\n"
        )
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"
        with self.assertRaises(RuntimeError) as caught:
            asyncio.run(self._setup_then_run(environment, str(output)))
        self.assertEqual(
            str(caught.exception),
            "fiber ask exited with status 1\n"
            + "\n".join(
                [
                    "event line 5",
                    "event line 6",
                    "event line 7",
                    "event line 8",
                    "event line 9",
                    "event line 10",
                    "event line 11",
                    "credential for [credential label withheld] expired",
                    "event line 13",
                    "retry with [credential label withheld] again",
                ]
            ),
        )
        message = str(caught.exception)
        self.assertNotIn("work", message)
        self.assertIn("[credential label withheld]", message)
        self.assertEqual(
            environment.downloads,
            [
                (
                    "/tmp/fiber-events/ask.stderr",
                    self.fake_home / "ask.stderr",
                ),
            ],
        )

    def test_run_only_without_config_never_crashes(self):
        environment = FakeEnvironment(return_code=1, ask_stderr="boom\nbust")
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"

        async def run_only():
            agent = ADAPTER.FiberAgent()
            agent.options = SimpleNamespace(events_output=str(output))
            await agent.run("fix file; do not run shell", environment, None)

        with self.assertRaises(RuntimeError) as caught:
            asyncio.run(run_only())
        self.assertEqual(
            str(caught.exception), "fiber ask exited with status 1\nboom\nbust"
        )

    def test_stderr_download_failure(self):
        self._prepare_trial()
        environment = FakeEnvironment(fail_stderr_download=True)
        self.addCleanup(environment.cleanup)
        output = self.fake_home / "events.jsonl"
        with self.assertRaises(RuntimeError) as caught:
            asyncio.run(self._setup_then_run(environment, str(output)))
        message = str(caught.exception)
        self.assertIn("fiber ask stderr download failed", message)
        self.assertIn("/tmp/fiber-events/ask.stderr", message)
        self.assertNotIn(FAKE_CREDENTIAL_CONTENT, message)

    def test_tail_and_redact_helpers(self):
        self.assertEqual(ADAPTER.ask_stderr_tail("a\nb\nc"), "a\nb\nc")
        self.assertEqual(ADAPTER.ask_stderr_tail(""), "")
        long_text = "\n".join(f"line {index}" for index in range(15))
        self.assertEqual(
            ADAPTER.ask_stderr_tail(long_text),
            "\n".join(f"line {index}" for index in range(5, 15)),
        )
        self.assertEqual(
            ADAPTER.ask_stderr_tail(long_text, lines=2), "line 13\nline 14"
        )
        self.assertEqual(
            ADAPTER.redact_label("use work here", "work"),
            "use [credential label withheld] here",
        )
        self.assertEqual(ADAPTER.redact_label("untouched", None), "untouched")
        self.assertEqual(ADAPTER.redact_label("untouched", ""), "untouched")


class GitIdentityTest(FakeFiberHomeTest):
    def test_git_identity_commands(self):
        self.assertEqual(
            ADAPTER.git_identity_commands(),
            (
                "git rev-parse --is-inside-work-tree",
                'git config user.name "bench"',
                'git config user.email "bench@example.invalid"',
            ),
        )
        for command in ADAPTER.git_identity_commands()[1:]:
            self.assertNotIn("--global", command)
            self.assertNotIn("--system", command)
            self.assertNotIn("--file", command)
            self.assertNotIn(" -C", command)

    def test_setup_sets_identity_inside_repo(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self._run_setup(environment)
        self.assertLess(
            environment.commands.index("test -f ~/.fiber/config.json"),
            environment.commands.index("git rev-parse --is-inside-work-tree"),
        )
        self.assertLess(
            environment.commands.index("git rev-parse --is-inside-work-tree"),
            environment.commands.index('git config user.name "bench"'),
        )
        self.assertLess(
            environment.commands.index('git config user.name "bench"'),
            environment.commands.index('git config user.email "bench@example.invalid"'),
        )

    def test_setup_skips_identity_outside_repo(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment(inside_repo=False)
        self.addCleanup(environment.cleanup)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)

        async def setup_then_run():
            agent = ADAPTER.FiberAgent()
            await agent.setup(environment)
            agent.options = SimpleNamespace(
                events_output=str(Path(tmp.name) / "events.jsonl")
            )
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(setup_then_run())
        self.assertIn(
            "git rev-parse --is-inside-work-tree", environment.commands
        )
        self.assertFalse(
            any("git config " in command for command in environment.commands)
        )
        self.assertEqual(
            environment.commands.count("git rev-parse --is-inside-work-tree"), 1
        )
        self.assertTrue(
            any("fiber ask " in command for command in environment.commands)
        )

    def test_identity_set_failure_refuses_setup(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment(fail_prefixes=("git config",))
        self.addCleanup(environment.cleanup)
        with self.assertRaises(RuntimeError) as caught:
            self._run_setup(environment)
        message = str(caught.exception)
        self.assertIn("fiber git identity setup failed", message)
        self.assertIn("with status 1", message)
        self.assertIn('git config user.name "bench"', message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )


class CodexIdentityTest(FakeFiberHomeTest):
    def test_subclass_overrides_only_setup(self):
        own = CODEX_AGENT.CodexBenchIdentity.__dict__
        self.assertIn("setup", own)
        self.assertNotIn("install", own)
        self.assertNotIn("run", own)
        self.assertNotIn("configure", own)

    def test_subclass_runs_parent_setup_then_helper(self):
        agent = CODEX_AGENT.CodexBenchIdentity()
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        asyncio.run(agent.setup(environment))
        self.assertEqual(agent.setup_calls, [environment])
        self.assertEqual(agent.setup_command_count, 0)
        self.assertIn("git rev-parse --is-inside-work-tree", environment.commands)
        self.assertIn('git config user.name "bench"', environment.commands)
        self.assertIn(
            'git config user.email "bench@example.invalid"',
            environment.commands,
        )

    def test_subclass_skips_identity_outside_repo(self):
        agent = CODEX_AGENT.CodexBenchIdentity()
        environment = FakeEnvironment(inside_repo=False)
        self.addCleanup(environment.cleanup)
        asyncio.run(agent.setup(environment))
        self.assertEqual(agent.setup_calls, [environment])
        self.assertEqual(
            environment.commands, ["git rev-parse --is-inside-work-tree"]
        )


class GitIdentityLogTest(FakeFiberHomeTest):
    SET_LINE = (
        "fiber git identity: set repo-local user.name bench, "
        "user.email bench@example.invalid"
    )
    SKIPPED_LINE = "fiber git identity: skipped (no work tree in exec cwd)"

    def _captured_setup(self, agent, environment):
        async def setup():
            await agent.setup(environment)

        stream = io.StringIO()
        with redirect_stdout(stream):
            asyncio.run(setup())
        return stream.getvalue()

    def test_fiber_logs_set_inside_repo(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self.assertEqual(
            self._captured_setup(ADAPTER.FiberAgent(), environment),
            self.SET_LINE + "\n",
        )

    def test_fiber_logs_skipped_outside_repo(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment(inside_repo=False)
        self.addCleanup(environment.cleanup)
        self.assertEqual(
            self._captured_setup(ADAPTER.FiberAgent(), environment),
            self.SKIPPED_LINE + "\n",
        )

    def test_codex_logs_set_inside_repo(self):
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        self.assertEqual(
            self._captured_setup(
                CODEX_AGENT.CodexBenchIdentity(), environment
            ),
            self.SET_LINE + "\n",
        )

    def test_codex_logs_skipped_outside_repo(self):
        environment = FakeEnvironment(inside_repo=False)
        self.addCleanup(environment.cleanup)
        self.assertEqual(
            self._captured_setup(
                CODEX_AGENT.CodexBenchIdentity(), environment
            ),
            self.SKIPPED_LINE + "\n",
        )

    def test_log_never_carries_label_values(self):
        label = "someone@example.invalid"
        self._prepare_trial(label=label)
        environment = FakeEnvironment()
        self.addCleanup(environment.cleanup)
        output = self._captured_setup(ADAPTER.FiberAgent(), environment)
        self.assertEqual(output, self.SET_LINE + "\n")
        self.assertNotIn(label, output)

    def test_log_silent_on_set_failure(self):
        self._prepare_trial(label="work")
        environment = FakeEnvironment(fail_prefixes=("git config",))
        self.addCleanup(environment.cleanup)
        stream = io.StringIO()
        with redirect_stdout(stream):
            with self.assertRaises(RuntimeError):
                asyncio.run(ADAPTER.FiberAgent().setup(environment))
        self.assertEqual(stream.getvalue(), "")


class AllowlistProbeTest(FakeFiberHomeTest):
    def _run_only(self, environment, events_output):
        async def run():
            agent = ADAPTER.FiberAgent()
            agent.options = SimpleNamespace(events_output=events_output)
            await agent.run("fix file; do not run shell", environment, None)

        asyncio.run(run())

    def _fresh_events_output(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        return str(Path(tmp.name) / "events.jsonl")

    def _passing_run(self, environment):
        events_output = self._fresh_events_output()
        self._run_only(environment, events_output)
        return events_output

    def _assert_run_refuses_ask(self, environment):
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError):
            self._run_only(environment, events_output)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_opens_with_probe_before_ask(self):
        self._prepare_trial()
        environment = FakeEnvironment(
            allowlist_reply="HTTP/1.1 301 Moved Permanently\r\n",
            control_reply="",
        )
        self.addCleanup(environment.cleanup)
        events_output = self._passing_run(environment)
        joined = "\n".join(environment.commands)
        for token in ("python3", "curl", "wget"):
            self.assertNotIn(token, joined)
        self.assertEqual(
            environment.commands[:4],
            [
                "command -v bash",
                "/tmp/fiber-bin/fiber --version",
                ADAPTER.probe_commands()[2],
                ADAPTER.probe_control_command(),
            ],
        )
        allow_probe = environment.commands[2]
        control_probe = environment.commands[3]
        for probe, host in (
            (allow_probe, "chatgpt.com"),
            (control_probe, "example.com"),
        ):
            self.assertIn(f"/dev/tcp/{host}/80", probe)
            self.assertIn("HEAD /", probe)
            self.assertIn(f"Host: {host}", probe)
        self.assertIn("HTTP/1.1 301", environment.allowlist_reply)
        self.assertEqual(environment.control_reply, "")
        asks = [
            command for command in environment.commands if "fiber ask " in command
        ]
        self.assertEqual(len(asks), 1)
        self.assertEqual(environment.commands[-1], asks[0])
        self.assertEqual(
            environment.downloads,
            [
                ("/tmp/fiber-events/events.jsonl", Path(events_output)),
                (
                    "/tmp/fiber-events/ask.stderr",
                    Path(events_output).parent / "ask.stderr",
                ),
            ],
        )

    def test_run_refuses_without_bash(self):
        self._prepare_trial()
        environment = FakeEnvironment(fail_prefixes=("command -v",))
        self.addCleanup(environment.cleanup)
        self._assert_run_refuses_ask(environment)

    def test_run_refuses_unreachable_model_host(self):
        self._prepare_trial()
        environment = FakeEnvironment(fail_prefixes=("timeout 10 bash",))
        self.addCleanup(environment.cleanup)
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError) as caught:
            self._run_only(environment, events_output)
        self.assertIn("chatgpt.com", str(caught.exception))
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_refuses_open_control_host(self):
        self._prepare_trial()
        environment = FakeEnvironment(control_reachable=True)
        self.addCleanup(environment.cleanup)
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError) as caught:
            self._run_only(environment, events_output)
        message = str(caught.exception)
        self.assertIn("example.com", message)
        self.assertIn("HTTP/1.1 200", message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_refuses_control_host_reply(self):
        self._prepare_trial()
        environment = FakeEnvironment(
            allowlist_reply="HTTP/1.1 301 Moved Permanently\r\n",
            control_reply="HTTP/1.1 200 OK\r\n",
        )
        self.addCleanup(environment.cleanup)
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError) as caught:
            self._run_only(environment, events_output)
        message = str(caught.exception)
        self.assertIn("example.com", message)
        self.assertIn("HTTP/1.1 200", message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_refuses_empty_allowlist_reply(self):
        self._prepare_trial()
        environment = FakeEnvironment(allowlist_reply="", control_reply="")
        self.addCleanup(environment.cleanup)
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError) as caught:
            self._run_only(environment, events_output)
        message = str(caught.exception)
        self.assertIn("chatgpt.com", message)
        self.assertIn("''", message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_refuses_both_hosts_empty(self):
        self._prepare_trial()
        environment = FakeEnvironment(
            allowlist_reply="\r\n", control_reply=""
        )
        self.addCleanup(environment.cleanup)
        events_output = self._fresh_events_output()
        with self.assertRaises(RuntimeError) as caught:
            self._run_only(environment, events_output)
        message = str(caught.exception)
        self.assertIn("chatgpt.com", message)
        self.assertFalse(
            any("fiber ask " in command for command in environment.commands)
        )
        self.assertEqual(environment.downloads, [])

    def test_run_passes_probe_then_asks_and_downloads(self):
        self._prepare_trial()
        environment = FakeEnvironment(
            allowlist_reply="HTTP/1.1 301 Moved Permanently\r\n",
            control_reply="",
        )
        self.addCleanup(environment.cleanup)
        events_output = self._passing_run(environment)
        asks = [
            command for command in environment.commands if "fiber ask " in command
        ]
        self.assertEqual(len(asks), 1)
        self.assertIn(
            "/tmp/fiber-bin/fiber ask --model codex/gpt-6-luna -", asks[0]
        )
        self.assertEqual(
            environment.downloads,
            [
                ("/tmp/fiber-events/events.jsonl", Path(events_output)),
                (
                    "/tmp/fiber-events/ask.stderr",
                    Path(events_output).parent / "ask.stderr",
                ),
            ],
        )


class AdapterHygieneTest(unittest.TestCase):
    def _adapter_source(self):
        return Path(__file__).with_name("fiber_agent.py").read_text()

    def test_no_image_layer_operation_is_declared(self):
        source = self._adapter_source().lower()
        for token in (
            "dockerfile",
            "docker build",
            "docker cp",
            "buildah",
            "skopeo",
            "crictl",
        ):
            self.assertNotIn(token, source)

    def test_no_secret_capable_import_is_used(self):
        source = self._adapter_source()
        for token in (
            "subprocess",
            "socket",
            "urllib",
            "http.client",
            "requests",
            "shutil",
            "tarfile",
            "tempfile",
        ):
            self.assertNotIn(token, source)

    def test_no_probe_tool_token_is_in_the_source(self):
        source = self._adapter_source()
        for token in ("python3", "curl", "wget"):
            self.assertNotIn(token, source)


if __name__ == "__main__":
    unittest.main()


