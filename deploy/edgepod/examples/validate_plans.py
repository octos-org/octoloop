"""Validate only the offline EdgePod fixtures with a supplied OctoLoop binary.

Creates one disposable Hub and two throw-away PUBLIC trust entries. No shell,
remote, sign, dispatch, watch, push, benchmark, or change to an existing Hub.
"""

import argparse
import json
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent


def check(condition, why):
    if not condition:
        raise ValueError(why)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("octoloop", type=Path, help="patched local binary")
    args = parser.parse_args()
    cli = args.octoloop.resolve(strict=True)
    plans = sorted((HERE / "plans").glob("*.json"))
    check(len(plans) == 10, "expected ten fixture plans")
    with TemporaryDirectory(prefix="ep-offline-") as work:
        root = Path(work)
        env = {
            "HOME": work,
            "TMPDIR": work,
            "PATH": "/usr/bin:/bin",
            "LANG": "C",
            "OLP_UNITS_DIR": str(root / "units"),
            "OLP_UNIT_CONF": str(root / "unit.conf"),
        }

        def call(*argv):
            result = subprocess.run(
                [str(v) for v in argv],
                cwd=work,
                capture_output=True,
                check=False,
                env=env,
                timeout=20,
            )
            if result.returncode:
                raise RuntimeError(result.stderr.decode("utf-8", "replace"))
            return result.stdout

        trust = root / "fixture.allowed"
        log = root / "log"
        with trust.open("x", encoding="utf-8") as allowed:
            for name in ["operator", "judge"]:
                # Temporary test keys only. Discard the private halves at creation.
                path = root / name
                call("/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", name, "-f", path)
                path.unlink()
                public = path.with_suffix(".pub").read_text().strip()
                allowed.write(f'{name} namespaces="octoloop-v1" {public}\n')
        call(
            cli,
            "approval",
            "init",
            "--log",
            log,
            "--allowed-signers",
            trust,
            "--scorer",
            "judge",
            "--require",
            "all",
        )
        expected = []
        for path in plans:
            plan = json.loads(path.read_bytes())
            check(plan["unit"] in ("sim-dev", "sim-bench"), "non-fixture unit")
            check(plan["requires_human_approval"] is True, "approval required")
            if plan["unit"] == "sim-bench":
                check(
                    plan["resource"]["id"] == "fixture-bench-8" and len(plan["go_once"]) == 1,
                    "only fixture GPU reservations",
                )
            expected.append(plan["id"])
            call(cli, "task", "add", "--log", log, "--plan", path)
        tasks = json.loads(call(cli, "task", "status", "--log", log))["tasks"]
        check(
            len(tasks) == len(expected) and {t["id"] for t in tasks} == set(expected),
            "DAG mismatch",
        )

        def events():
            return [
                json.loads(line)
                for f in sorted(log.glob("events-*.jsonl"))
                for line in f.read_bytes().splitlines()
            ]

        before = events()
        preview = json.loads(call(cli, "task", "pull", "--log", log, "--limit", "10", "--dry-run"))
        check(
            len([e for e in before if e["kind"] == "task_created"]) == len(plans),
            "expected one event per plan",
        )
        check(
            events() == before
            and not preview["selected"]
            and not any(e["kind"] == "dispatched" for e in before),
            "preview wrote to the Hub or proposed a dispatch",
        )
        print(
            json.dumps(
                {
                    "offline": True,
                    "registered": len(tasks),
                    "dispatched": 0,
                    "selected": 0,
                    "preview_writes": 0,
                }
            )
        )


if __name__ == "__main__":
    main()
