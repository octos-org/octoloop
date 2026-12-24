"""Tests for the optional site adapter. No real SSH connections, model calls or machine settings."""

import contextlib
import copy
import fcntl
import io
import json
import os
import pwd
import runpy
import secrets
import select
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CLIENT = runpy.run_path(str(ROOT / "octoloop-edgepod"))
LAUNCHER = runpy.run_path(str(ROOT / "server/bin/edgepod"))
OPS = runpy.run_path(str(ROOT / "server/lib/site_ops.py"))
SITE = json.loads((ROOT / "site.json.example").read_bytes())
# The checked-in example uses a documentation-only address. Test the allowlist
# with an isolated address. No test makes an inference or SSH connection.
SITE["inference"]["ipv4"] = "10.0.0.10"
LINUX = sys.platform == "linux"
OLP = os.environ.get("OCTOLOOP_TEST_BINARY")


def settings():
    d = json.loads((ROOT / "client.json.example").read_bytes())
    d.update(host="example.test", user="operator", release="test-build", octoloop_sha256="a" * 64)
    return d


class PrivateDirectory(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.path = Path(root.name).resolve()
        before = os.umask(0o077)
        self.addCleanup(os.umask, before)


class ClientTests(PrivateDirectory):
    def test_headless_operator_routes_and_long_session(self):
        from unittest.mock import patch

        main = CLIENT["main"]
        sent = []
        with patch.dict(
            main.__globals__,
            {
                "read_config": lambda path: {},
                "connect": lambda cfg, commands, **options: sent.append((commands, options)),
            },
        ):
            for mode in ("enable", "disable", "heartbeat", "--follow"):
                main(["headless", mode])
            with self.assertRaises(SystemExit):
                main(["headless", "--delivery", "push"])
        self.assertEqual(sent, [
            ([["hub", "headless", "enable"]], {}),
            ([["hub", "headless", "disable"]], {}),
            ([["worker", "headless", "heartbeat"], ["hub", "heartbeat"]], {}),
            ([["worker", "headless", "--follow"]], {"read": True}),
        ])

    def test_help_needs_no_site_or_ssh(self):
        f = self.path / "unconfigured"
        self.assertFalse(f.exists())
        with contextlib.redirect_stdout(io.StringIO()) as out:
            CLIENT["main"](["--config", str(f), "--help"])
        self.assertIn("plan", out.getvalue())
        self.assertFalse(f.exists())

    def test_private_config_and_strict_fields(self):
        f = self.path / "cfg"
        safe = settings()
        f.write_text(json.dumps(safe))
        self.assertEqual(CLIENT["read_config"](f), safe)
        f.chmod(0o644)
        with self.assertRaises(SystemExit):
            CLIENT["read_config"](f)
        f.chmod(0o600)
        alias = self.path / "alias"
        alias.symlink_to(f)
        with self.assertRaises(SystemExit):
            CLIENT["read_config"](alias)
        alias.unlink()
        os.link(f, alias)
        with self.assertRaises(SystemExit):
            CLIENT["read_config"](f)
        alias.unlink()
        for change in (
            {"user": "x y"},
            {"host": "-port"},
            {"port": True},
            {"port": 70000},
            {"release": "../other"},
            {"identity_file": "relative"},
            {"octoloop_sha256": "abc"},
            {"extra": True},
        ):
            f.write_text(json.dumps({**safe, **change}))
            with self.subTest(change=change), self.assertRaises(SystemExit):
                CLIENT["read_config"](f)
        f.write_text('{"port":22,' + json.dumps(safe)[1:])
        with self.assertRaises(SystemExit):
            CLIENT["read_config"](f)

    def test_pinned_ssh_and_input_quoting(self):
        cfg = settings()
        words = ["hub", "olp", "task", "status", "--log", "@log", "two words", "a'b", "$HOME"]
        cmd = CLIENT["ssh_args"](cfg, [words], False)
        for rule in (
            "StrictHostKeyChecking=yes",
            "BatchMode=yes",
            "ForwardAgent=no",
            "ClearAllForwardings=yes",
            "IdentitiesOnly=yes",
        ):
            self.assertIn(rule, cmd)
        self.assertEqual(cmd[-3:-1], ["-T", cfg["user"] + "@" + cfg["host"]])
        guard, actual = cmd[-1].split("|| exit 35; ", 1)
        self.assertIn(cfg["octoloop_sha256"], guard)
        self.assertIn("/opt/octoloop/current", guard)
        self.assertEqual(shlex.split(actual)[3:], words)
        self.assertNotIn(cfg["identity_file"], cmd[-1])

    def test_status_checks_every_role_and_release(self):
        cfg = settings()
        rows = [
            {
                "role": r,
                "environment": "site",
                "skill": True,
                "release": cfg["release"],
                "octoloop_sha256": cfg["octoloop_sha256"],
                "hooks": True,
                "binding": True,
                "log": {"readers": {"valid": True}},
            }
            for r in ("control", "hub", "worker")
        ]

        def report(records):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                CLIENT["report_status"](
                    cfg, b"\n".join(json.dumps(r).encode() for r in records), True
                )
            return json.loads(out.getvalue())

        self.assertEqual(report(rows), rows)
        for bad in (
            rows[:-1],
            rows[::-1],
            [*rows[:2], {**rows[2], "release": "old"}],
            [{**rows[0], "hooks": False}, *rows[1:]],
        ):
            with self.assertRaises(SystemExit):
                report(bad)


class ServerTests(PrivateDirectory):
    def test_host_policy_and_typed_snapshot(self):
        site = LAUNCHER["validate"](copy.deepcopy(SITE))
        for role in ("control", "hub", "worker"):
            args = LAUNCHER["launch"](site, role, ["run", "-", "status"])
            props = args[: args.index("--")]
            for rule in (
                "ProtectHome=yes",
                "PrivateDevices=yes",
                "DynamicUser=yes",
                "NoNewPrivileges=yes",
                "IPAddressDeny=any",
                "CapabilityBoundingSet=",
            ):
                self.assertIn(rule, props)
            self.assertTrue(
                any(
                    p.startswith("InaccessiblePaths=") and site["inaccessible_paths"][0] in p
                    for p in props
                )
            )
            snap = json.loads(args[args.index(role) - 1])
            self.assertNotIn("inaccessible_paths", snap)
            if role == "worker":
                self.assertEqual(snap["inference"], site["inference"])
                self.assertIn("IPAddressAllow=" + snap["inference"]["ipv4"] + "/32", props)
            else:
                self.assertNotIn("inference", snap)
                self.assertIn("RestrictAddressFamilies=AF_UNIX", props)
                self.assertFalse(any(p.startswith("IPAddressAllow=") for p in props))

    def test_rejects_malformed_and_ambiguous_site_config(self):
        validate = LAUNCHER["validate"]
        for change in (
            {"worker_unit": SITE["cluster_unit"]},
            {"worker_unit": "a\nb"},
            {"deny_agents": ["x y"]},
            {"inaccessible_paths": ["/tmp/../home"]},
            {"inaccessible_paths": ["/opt:a b"]},
            {"ssh": "value"},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate({**SITE, **change})
        for change in (
            {"ipv4": "0.0.0.0/0"},
            {"ipv4": "127.0.0.1"},
            {"ipv4": "169.254.1.1"},
            {"ipv4": "192.0.2.10"},
            {"port": False},
            {"probe_ports": [-1]},
            {"model": "two words"},
            {"api_key": "not-accepted"},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate({**SITE, "inference": {**SITE["inference"], **change}})
        with self.assertRaises(ValueError):
            LAUNCHER["distinct"]([("port", 1), ("port", 2)])

    def test_profile_reuse_and_drift(self):
        profile = OPS["profile"]
        p = profile(self.path, SITE)
        file = p / "profiles/octos-deepseek.json"
        data = file.read_bytes()
        llm = json.loads(data)["config"]["llm"]
        model = SITE["inference"]
        self.assertEqual(
            llm["primary"]["route"]["base_url"], f"http://{model['ipv4']}:{model['port']}/v1"
        )
        self.assertEqual(llm["fallbacks"], [])
        self.assertEqual(json.loads(data)["config"]["env_vars"],
                         {"EDGEPOD_LOCAL_INFERENCE": "local-endpoint-no-auth"})
        self.assertEqual(profile(self.path, SITE), p)
        new = copy.deepcopy(SITE)
        new["inference"]["port"] += 1
        with self.assertRaises(SystemExit):
            profile(self.path, new)
        with self.assertRaises(SystemExit):
            profile(self.path, {**SITE, "deny_agents": ["octos-deepseek"]})
        self.assertEqual(file.read_bytes(), data)
        old = json.loads(data)
        del old["config"]["env_vars"]
        legacy = json.dumps(old, indent=2) + "\n"
        file.write_text(legacy)
        profile(self.path, SITE)
        self.assertEqual(file.read_text(), legacy)

    def test_headless_site_cannot_select_another_profile_repo_or_push(self):
        command = OPS["headless_args"]
        flags = ["--once", "--max-turns", "2", "--card", "7", "--timeout", "600"]
        fixed = ["remote", "worker", "--delivery", "report", "--report-as",
                 "octos-deepseek", "--repo", str(self.path), "--json"]
        self.assertEqual(command(self.path, flags), fixed + flags)
        self.assertEqual(command(self.path, ["heartbeat"]), fixed + ["--heartbeat"])
        for args in (
            [], ["enable"], ["--once", "--delivery", "push"], ["--once", "--repo", "/"],
            ["--once", "--report-as", "octos-kimi"], ["heartbeat", "--card", "5"],
            ["--follow", "--timeout"], ["--dry-run", "--card", "0"],
            ["--once", "--card", "1", "--card", "2"], ["--once", "--max-turns", "bad"],
        ):
            with self.subTest(args=args), self.assertRaises(SystemExit):
                command(self.path, args)

    def test_plan_rejects_oversize_busy_and_unsafe_inputs(self):
        log = self.path / "log"
        log.mkdir()

        def check(content):
            OPS["add_plan"]("must-not-run", log, content, preview=True)

        with self.assertRaises(SystemExit):
            check(b"A" * (512 * 1024 + 1))
        with (log / "events.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with self.assertRaises(SystemExit):
                check(b"{}")
        segment = log / "events-000001.jsonl"
        segment.symlink_to(log / "events.lock")
        with self.assertRaises(OSError):
            check(b"{}")
        segment.unlink()
        (self.path / "outside").write_bytes(b"")
        os.link(self.path / "outside", segment)
        with self.assertRaises(SystemExit):
            check(b"{}")

    @unittest.skipUnless(OLP, "set OCTOLOOP_TEST_BINARY to run the native CLI integration")
    def test_real_plan_preflight_does_not_mutate_the_log(self):
        log = self.path / "log"
        plan = json.loads((ROOT / "plan-example.json").read_bytes())
        self.assertEqual(plan["unit"], SITE["worker_unit"])

        def add(preview, **fields):
            return OPS["add_plan"](
                OLP, log, json.dumps({**plan, **fields}).encode(), preview=preview
            )

        def snapshot():
            return {str(p.relative_to(log)): p.read_bytes() for p in log.rglob("*") if p.is_file()}

        with self.isolated_environment():
            created = add(False)
            self.assertTrue(created["created"])
            before = snapshot()
            self.assertFalse(add(True)["would_create"])
            child = add(True, id="second", depends_on=[plan["id"]])
            self.assertTrue(child["would_create"])
            self.assertFalse(child["registered"])
            self.assertEqual(before, snapshot())
            self.assertFalse(add(False)["created"])
            actual = add(False, id="second", depends_on=[plan["id"]])
            self.assertEqual(actual["plan_sha256"], child["plan_sha256"])

    @contextlib.contextmanager
    def isolated_environment(self):
        from unittest.mock import patch

        with patch.dict(
            os.environ, {"HOME": str(self.path), "PATH": "/usr/bin:/bin", "LANG": "C"}, clear=True
        ):
            yield


@unittest.skipUnless(LINUX, "SO_PEERCRED and abstract sockets require Linux")
class TransportTests(PrivateDirectory):
    @contextlib.contextmanager
    def channel(self, expected, *, native=None):
        bus = "fixture-" + secrets.token_hex(16)
        exe = self.path / "handler"
        exe.write_text(
            "#!" + sys.executable + " -I\n"
            "import os,sys,json\n"
            "print(json.dumps([sys.argv[1:],os.environ['SSH_ORIGINAL_COMMAND'],"
            "os.environ['EDGEPOD_CHANNEL'],sys.stdin.read()]))\n"
        )
        exe.chmod(0o700)
        code = "import sys,runpy; runpy.run_path(sys.argv[1])['serve'](*sys.argv[2:])"
        proc = subprocess.Popen(
            [
                sys.executable,
                "-I",
                "-B",
                "-c",
                code,
                ROOT / "server/lib/site_ops.py",
                bus,
                expected,
                "worker-a",
                str(Path(OLP).resolve()) if native else exe,
                "fixture-log",
                "fixture-repo",
            ],
            env=native,
            cwd=self.path,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        )
        try:
            self.assertTrue(select.select([proc.stdout], [], [], 10)[0])
            self.assertEqual(proc.stdout.readline(), b"OK\n")
            yield bus
        finally:
            proc.stdin.close()
            proc.stdout.close()
            try:
                self.assertEqual(proc.wait(timeout=10), 0)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise

    def request(self, bus, key, cmd, peer=None):
        user = pwd.getpwuid(os.geteuid()).pw_name
        return subprocess.run(
            [sys.executable, "-I", "-B", ROOT / "server/bin/olp-link", key, cmd],
            input=b"body\n",
            capture_output=True,
            check=False,
            timeout=10,
            env={"EDGEPOD_CHANNEL": bus, "EDGEPOD_PEER": peer or user},
        )

    @unittest.skipUnless(OLP, "set OCTOLOOP_TEST_BINARY to exercise the log channel")
    def test_native_worker_reconnects_through_a_new_private_channel(self):
        uid = pwd.getpwuid(os.geteuid()).pw_name
        hub = self.path / "hub"
        worker = self.path / "unit"
        hub.mkdir()
        worker.mkdir()
        binary = str(Path(OLP).resolve())
        log = self.path / "fixture-log"
        log.mkdir()
        site = {"HOME": str(hub), "PATH": "/usr/bin:/bin", "OLP_STORE": "log"}

        def run(env, *args, body=""):
            result = subprocess.run(
                [binary, *args], cwd=self.path, capture_output=True, env=env,
                input=body, text=True, timeout=30, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout

        run(site, "unit", "register", "worker-a", "--hostname", "test-worker", "--mac",
            "aa:bb:cc:dd:ee:02", "--worker", "octos-deepseek")
        run(site, "card", "dispatch", "worker-a", "--title", "trial", "--log", log,
            "--skip-health", body="local test")
        OPS["profile"](worker, SITE)
        tools = worker / "bin"
        tools.mkdir()
        for src, name in (
            (ROOT / "server/bin/olp-link", "olp-link"),
            (ROOT.parents[1] / "tests/support/worker_peer.py", "octos"),
        ):
            path = tools / name
            path.write_text("#!" + sys.executable + " -I\n" + src.read_text().split("\n", 1)[1])
            path.chmod(0o700)
        (worker / "control").write_text("checkpoint")
        for expected in ("checkpoint", "done", "idle"):
            with self.channel(uid, native=site) as bus:
                env = {
                    **site, "HOME": str(worker), "PATH": f"{tools}:/usr/bin:/bin",
                    "EDGEPOD_CHANNEL": bus, "EDGEPOD_PEER": uid, "OLP_HUB": "olp-log",
                    "OLP_UNIT_ID": "worker-a", "OLP_SSH": str(tools / "olp-link"),
                }
                result = run(env, "remote", "worker", "--delivery", "report",
                             "--report-as", "octos-deepseek", "--max-turns", "1", "--json")
                self.assertEqual(json.loads(result)["status"], expected)
        calls = [json.loads(s) for s in (worker / "calls").read_text().splitlines()]
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0]["sid"], calls[1]["sid"])
        self.assertFalse((worker / "fixture-log").exists())

    def test_three_scoped_handlers_and_framed_stdin(self):
        with self.channel(pwd.getpwuid(os.geteuid()).pw_name) as bus:
            for key, line, args in [
                (
                    "olp-log",
                    "inbox",
                    ["remote", "serve-log", "--unit", "worker-a", "--log", "fixture-log"],
                ),
                (
                    "olp-repo",
                    "git-upload-pack 'fixture-repo'",
                    ["repo", "serve", "--unit", "worker-a", "--repo", "fixture-repo"],
                ),
                ("olp-beat", "report", ["unit", "receive", "--unit", "worker-a"]),
            ]:
                result = self.request(bus, key, line)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), [args, line, "-", "body\n"])

    def test_refuses_wrong_peers_and_unlisted_routes(self):
        with self.channel("different-user") as bus:
            self.assertNotEqual(self.request(bus, "olp-log", "inbox").returncode, 0)
        with self.channel(pwd.getpwuid(os.geteuid()).pw_name) as bus:
            self.assertNotEqual(
                self.request(bus, "olp-log", "inbox", "different-user").returncode, 0
            )
            for key, line in [("other", "report"), ("olp-beat", "not-report"), ("olp-log", "a\nb")]:
                result = self.request(bus, key, line)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(result.stdout)
            self.assertEqual(self.request(bus, "olp-log", "inbox").returncode, 0)


class OfflineTests(PrivateDirectory):
    def test_kit_refuses_overwrite_and_detects_modified_input(self):
        build = runpy.run_path(str(ROOT / "prepare_local.py"))["build"]
        kit = self.path / ".local/share/octoloop-edgepod" / "test-release"
        build(Path(sys.executable), kit)
        with self.assertRaises(ValueError):
            build(Path(sys.executable), kit)
        (kit / "examples/verify_scoring.py").write_bytes(b"# changed")
        env = {"HOME": str(self.path), "PATH": "/usr/bin:/bin"}
        cfg = self.path / "settings.json"
        cfg.write_text(json.dumps({**settings(), "release": kit.name}))

        def reject(message):
            result = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-B",
                    ROOT / "octoloop-edgepod",
                    "--config",
                    cfg,
                    "offline-check",
                ],
                env=env,
                timeout=8,
                capture_output=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(message, result.stderr)

        reject(b"kit mismatch")
        manifest = kit / "checksums.json"
        alias = kit / "alias"
        manifest.rename(alias)
        manifest.symlink_to(alias)
        reject(b"Unsafe verification manifest")
