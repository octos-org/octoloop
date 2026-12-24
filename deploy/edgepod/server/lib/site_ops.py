"""Site operations shared by initialized roles. Inputs are supplied by the privileged launcher."""

import contextlib
import fcntl
import json
import os
import pwd
import re
import select
import shutil
import socket
import stat
import struct
import subprocess as sp
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path


def ensure(d):
    d.mkdir(parents=True, exist_ok=True, mode=0o700)
    if d.resolve() != d or d.stat().st_uid != os.geteuid() or d.stat().st_mode & 0o077:
        sys.exit("unsafe state location")


def serve(bus, expected, child, olp, log, repo):
    """One temporary socket, one expected caller, three permitted handlers."""
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    listener.bind("\0" + bus)
    listener.listen(8)
    # Stdin is a liveness pipe from the SSH operator launcher.
    print("OK", flush=True)
    while True:
        ready, _, _ = select.select([listener, sys.stdin], [], [])
        if sys.stdin in ready:
            listener.close()
            return
        conn, _ = listener.accept()
        with conn:
            fds = []
            try:
                cred = struct.unpack(
                    "3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
                )
                if pwd.getpwuid(cred[1]).pw_name != expected:
                    continue
                conn.settimeout(5)
                payload, fds, flags, _ = socket.recv_fds(conn, 8192, 3)
                if flags & (socket.MSG_TRUNC | socket.MSG_CTRUNC) or len(fds) != 3:
                    continue
                if any(not stat.S_ISFIFO(os.fstat(fd).st_mode) for fd in fds):
                    continue
                request = json.loads(payload)
                if not isinstance(request, list) or len(request) != 2:
                    continue
                key, line = request
                if not isinstance(line, str) or re.search("[\x00-\x1f]", line):
                    continue
                if key == "olp-log":
                    cmd = ["remote", "serve-log", "--unit", child, "--log", str(log)]
                elif key == "olp-repo":
                    cmd = ["repo", "serve", "--unit", child, "--repo", str(repo)]
                elif key == "olp-beat" and line == "report":
                    cmd = ["unit", "receive", "--unit", child]
                else:
                    continue
                result = sp.run(
                    [olp, *cmd],
                    check=False,
                    stdin=fds[0],
                    stdout=fds[1],
                    stderr=fds[2],
                    timeout=180,
                    env={**os.environ, "SSH_ORIGINAL_COMMAND": line, "EDGEPOD_CHANNEL": "-"},
                )
                conn.sendall(str(result.returncode if result.returncode >= 0 else 75).encode())
            except (ValueError, OSError, KeyError, TypeError, RecursionError, sp.TimeoutExpired):
                with contextlib.suppress(OSError):
                    conn.sendall(b"75")
            finally:
                for fd in fds:
                    os.close(fd)


def read_owned(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as f:
        st = os.fstat(f.fileno())
        if (
            not stat.S_ISREG(st.st_mode)
            or st.st_uid != os.geteuid()
            or st.st_nlink != 1
            or st.st_size > 1048576
        ):
            sys.exit("Unexpected configuration file identity.")
        return f.read(1048577).decode("utf-8")


def guarded_file(path, content):
    if path.is_symlink():
        sys.exit("symlink rejected")
    if path.exists():
        if read_owned(path) != content:
            sys.exit("existing configuration differs: " + path.name)
        return
    with path.open("x") as f:
        f.write(content)


def profile(home, settings):
    inference = settings["inference"]
    p = "octos-deepseek"
    if p in settings["deny_agents"] or "octos" in settings["deny_agents"]:
        sys.exit("Octos is disabled by the site policy.")
    data = home / ".octos" / "olp" / p
    ensure(data / "profiles")
    ensure(data / "skills")
    route = {
        "route_id": "edgepod",
        "label": "EdgePod " + inference["label"],
        "api_type": "openai",
        "api_key_env": "EDGEPOD_LOCAL_INFERENCE",
        "base_url": f"http://{inference['ipv4']}:{inference['port']}/v1",
    }
    primary = {"family_id": "deepseek", "model_id": inference["model"], "route": route}
    saved = data / "profiles" / (p + ".json")
    now = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    created = updated = now
    legacy_profile = False
    if saved.exists() and not saved.is_symlink():
        # Preserve a prior release's timestamps without accepting routing changes.
        prev = json.loads(read_owned(saved))
        legacy_profile = "env_vars" not in prev.get("config", {})
        created, updated = prev["created_at"], prev["updated_at"]
        if not all(isinstance(v, str) and v for v in (created, updated)):
            sys.exit("Invalid Octos profile timestamps.")
    model = {
        "id": p,
        "name": "DeepSeek local " + inference["label"],
        "enabled": True,
        "config": {"llm": {"primary": primary, "fallbacks": []}},
        "created_at": created,
        "updated_at": updated,
    }
    # Octos 2.1 isolates non-main profiles from the server environment.
    # Preserve the exact bytes of previously installed rc.1 profiles.
    if not legacy_profile:
        model["config"]["env_vars"] = {"EDGEPOD_LOCAL_INFERENCE": "local-endpoint-no-auth"}
    for f, v in [
        (data / "client.json", {}),
        (data / "config.json", {"appui": {"sessions_in_cwd": True}}),
        (saved, model),
    ]:
        guarded_file(f, json.dumps(v, indent=2) + "\n")
    return data


def headless_args(work, args):
    """Expose only the site's dedicated, read-only DeepSeek lane."""
    fixed = [
        "remote", "worker", "--delivery", "report", "--report-as", "octos-deepseek",
        "--repo", str(work), "--json",
    ]
    if args == ["heartbeat"]:
        return fixed + ["--heartbeat"]
    if not args or args[0] not in ("--once", "--follow", "--dry-run"):
        sys.exit("choose --once, --follow or --dry-run")
    seen = set()
    for index in range(1, len(args), 2):
        flag = args[index]
        if flag not in ("--card", "--max-turns", "--timeout") or flag in seen:
            sys.exit("unexpected worker option")
        if index + 1 >= len(args) or not re.fullmatch("[1-9][0-9]{0,19}", args[index + 1]):
            sys.exit("expected a positive integer")
        seen.add(flag)
    return fixed + args


def add_plan(olp, log, content, *, preview):
    """Feed one regular file to OctoLoop; previews never write the caller's log."""
    if not content or len(content) > 512 * 1024:
        sys.exit("expected one JSON plan, at most 512 KiB")
    with tempfile.TemporaryDirectory(prefix="one-plan-") as temp:
        path = Path(temp) / "plan.json"
        path.write_bytes(content)
        target = log
        if preview:
            # Copy only the active replay input while holding the writer's lock shared.
            # No hard links and no copying of signing keys, credentials, or worktrees.
            target = Path(temp) / "preview"
            target.mkdir(mode=0o700)

            def opened(src):
                f = os.fdopen(os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb")
                st = os.fstat(f.fileno())
                if not stat.S_ISREG(st.st_mode) or st.st_uid != os.geteuid() or st.st_nlink != 1:
                    f.close()
                    sys.exit("unexpected log file identity")
                return f

            if log.is_symlink() or log.resolve(strict=True) != log:
                sys.exit("unexpected log path")
            with opened(log / "events.lock") as guard:
                try:
                    fcntl.flock(guard, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    sys.exit("log busy, retry preflight")
                sources = [
                    f
                    for f in log.iterdir()
                    if re.fullmatch(r"base\.jsonl|events-[0-9]{6,}\.jsonl", f.name)
                ]
                if not sources:
                    sys.exit("empty site log")
                for src in sources:
                    with opened(src) as f, (target / src.name).open("xb") as dest:
                        shutil.copyfileobj(f, dest)

        p = sp.run(
            [olp, "task", "add", "--log", target, "--plan", path],
            stdin=sp.DEVNULL,
            stdout=sp.PIPE,
            check=False,
            timeout=65,
        )
        if p.returncode:
            sys.exit(p.returncode)
        result = json.loads(p.stdout)
        if preview:
            return {
                "preflight": True,
                "registered": False,
                "would_create": result["created"],
                "plan_sha256": result["plan_sha256"],
                "id": result["id"],
            }
        return result
