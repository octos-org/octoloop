"""Local synthetic end-to-end T2 fixture. No external remotes or live identities."""

import argparse
import json
import subprocess
import sys
from copy import deepcopy
from datetime import datetime, timezone
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent


def check(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def verify(cli, expect_pass):
    with TemporaryDirectory(prefix="ep-fixture-") as work:
        root = Path(work)
        env = {
            "HOME": work,
            "TMPDIR": work,
            "PATH": "/usr/bin:/bin",
            "LANG": "C",
            "OLP_UNITS_DIR": str(root / "units"),
            "OLP_UNIT_CONF": str(root / "unit.conf"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_AUTHOR_NAME": "Fixture",
            "GIT_AUTHOR_EMAIL": "local@example.invalid",
            "GIT_COMMITTER_NAME": "Fixture",
            "GIT_COMMITTER_EMAIL": "local@example.invalid",
        }

        def call(*argv, data=b"", rc=0):
            res = subprocess.run(
                [str(v) for v in argv],
                cwd=work,
                env=env,
                capture_output=True,
                check=False,
                input=data,
                timeout=30,
            )
            check(
                res.returncode == rc,
                f"{Path(argv[0]).name} rc={res.returncode}, expected {rc}: "
                + res.stderr.decode("utf-8", "replace")[:450],
            )
            return res.stdout

        def write(name, obj):
            (root / name).write_text(json.dumps(obj), encoding="utf-8")

        # All test keys and the local bare repository live under the temporary HOME.
        sshkeygen = "/usr/bin/ssh-keygen"
        with (root / "allow").open("x", encoding="utf-8") as allow:
            for kind in ["operator", "judge"]:
                call(sshkeygen, "-q", "-t", "ed25519", "-N", "", "-C", kind, "-f", root / kind)
                pub = (root / (kind + ".pub")).read_text().strip()
                allow.write(f'{kind} namespaces="octoloop-v1" {pub}\n')
        call(
            cli,
            "approval",
            "init",
            "--log",
            "log",
            "--allowed-signers",
            "allow",
            "--scorer",
            "judge",
        )
        mac = "aa:bb:cc:dd:ef:37"
        call(cli, "unit", "register", "sim", "--hostname", "fixture", "--mac", mac)
        beat = {
            "v": 1,
            "unit": "sim",
            "hostname": "fixture",
            "macs": [mac],
            "nonce": "n1",
            "sent_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "agents": [{"kind": "octos", "status": "idle", "pane": "w1:p1"}],
            "reviewers": [
                {"kind": kind, "installed": True, "logged_in": True}
                for kind in ("octos-kimi", "octos-deepseek")
            ],
            "checks": [
                {"name": k, "ok": True, "detail": "fixture"} for k in ("agent", "disk", "full")
            ],
        }
        call(cli, "unit", "receive", data=json.dumps(beat).encode())
        git = "/usr/bin/git"
        call(git, "init", "-q", "-b", "task/1")
        call(git, "commit", "--allow-empty", "-q", "-m", "fixture baseline")
        base = call(git, "rev-parse", "HEAD").decode().strip()
        call(cli, "repo", "init", "hub.git", "--board", "log")
        call(cli, "repo", "connect-local", "--repo", "hub.git", "--unit", "sim")
        call(git, "commit", "--allow-empty", "-q", "-m", "fixture trial")
        head = call(git, "rev-parse", "HEAD").decode().strip()
        cases = [[sha256(str(i).encode()).hexdigest(), 100] for i in range(20)]
        digest = sha256(json.dumps(cases, separators=(",", ":")).encode("ascii")).hexdigest()
        gate = {
            "name": "t2",
            "environment": "fixture",
            "host": "synthetic",
            "baseline_head": base,
            "workload_sha256": digest,
        }
        plan = {
            "id": "trial",
            "title": "Synthetic trial",
            "body": "Do not run",
            "unit": "sim",
            "required_evidence": ["t2"],
            "paired_gate": gate,
            "impl": "octos-deepseek",
            "review": ["octos-kimi"],
        }
        write("plan", plan)
        call(cli, "task", "add", "--log", "log", "--plan", "plan")
        a = json.loads(call(cli, "task", "dispatch", "trial", "--log", "log"))["attempt_seq"]
        call(cli, "repo", "push", "1", "--verified-by", "sim-octos-kimi", "--attempt-seq", a)
        call(cli, "card", "ack", "1", "done", "fixture", "--attempt-seq", a, "--log", "log")
        runs = []
        for i, side in enumerate("ABBAAB"):
            is_b = side == "B"
            start = 1 + i * 3_000_000_000
            duration = 1_900_000_000 if is_b else 2_000_000_000
            ttft = (105 if expect_pass else 106) if is_b else 100
            rows = [
                {"case_sha256": c, "output_tokens": n, "ttft_us": ttft, "status": "ok"}
                for c, n in cases
            ]
            runs.append(
                {
                    "run_id": f"r{i}",
                    "host": gate["host"],
                    "environment": gate["environment"],
                    "card": 1,
                    "attempt_seq": a,
                    "head": head if is_b else base,
                    "workload_sha256": digest,
                    "start_ns": start,
                    "end_ns": start + duration,
                    "requests": rows,
                }
            )
        score = [
            sys.executable,
            "-I",
            HERE / "score_pairs.py",
            "plan",
            "runs",
            "--card",
            "1",
            "--attempt-seq",
            a,
            "--head",
            head,
        ]
        for k, value in [
            ("run_id", "r0"),
            ("host", "other"),
            ("head", base),
            ("start_ns", 42),
            ("attempt_seq", a + 1),
            ("requests", []),
        ]:
            invalid = deepcopy(runs)
            invalid[1][k] = value
            write("runs", invalid)
            check(not call(*score, rc=2), "invalid trial emitted a report")
        write("runs", runs)
        (root / "report").write_bytes(call(*score, rc=0 if expect_pass else 3))
        challenge = call(
            cli,
            "approval",
            "challenge",
            "trial",
            "--log",
            "log",
            "--principal",
            "judge",
            "--expires-at",
            "2099-01-01T00:00:00Z",
            "--evidence",
            "t2",
            "--environment",
            "fixture",
            "--artifact",
            "report",
        )
        check(
            json.loads(challenge)["operation"]["paired"]["passed"] is expect_pass,
            "Python and Rust thresholds disagree",
        )
        (root / "challenge").write_bytes(challenge)
        call(sshkeygen, "-Y", "sign", "-f", root / "judge", "-n", "octoloop-v1", "challenge")
        call(
            cli,
            "approval",
            "record",
            "--log",
            "log",
            "--request",
            "challenge",
            "--signature",
            "challenge.sig",
        )
        call(cli, "card", "accept", "1", "fixture", "--log", "log")
        result = json.loads(call(cli, "task", "status", "trial", "--log", "log"))["tasks"][0]
        check(
            result["paired_passed"] is expect_pass
            and result["satisfies_dependencies"] is expect_pass
            and result["experiment_complete"] is True,
            "incorrect signed result",
        )
        print(
            json.dumps(
                {
                    "synthetic": True,
                    "invalid_rejected": 6,
                    "experiment_complete": True,
                    "paired_passed": expect_pass,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("octoloop", type=Path)
    binary = parser.parse_args().octoloop.resolve(strict=True)
    verify(binary, True)
    verify(binary, False)
