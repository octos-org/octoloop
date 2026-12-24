"""Controller workspace and scoped OctoLoop endpoints. Always invoked as a non-login DynamicUser."""

import hashlib
import json
import os
import pwd
import secrets
import shlex
import socket
import subprocess as sp
import sys
import tempfile
import uuid
from pathlib import Path

# -I excludes the directory containing this entry point. Only load this release's library.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from site_ops import add_plan, ensure, guarded_file, headless_args, profile, serve

config, role, action, bus, *argv = sys.argv[1:]
settings = json.loads(config)
inference = settings.get("inference")
roles = {"control": "control", "hub": "edge", "worker": "worker"}


def user(r):
    return "olp-" + roles[r]


uid = os.geteuid()
if uid == 0 or pwd.getpwuid(uid).pw_name != user(role):
    sys.exit("invalid service identity")
base = Path("/var/lib", user(role)).resolve(strict=True)
if base.name != user(role) or base.stat().st_uid != uid or base.stat().st_mode & 0o077:
    sys.exit("unverified state directory")
os.umask(0o077)
home = base / "home"
work = Path("/srv/edgepod/work") if role == "worker" else base / "work"
log = base / "log"
repo = base / "hub.git"
pkg = Path(__file__).resolve().parent.parent
binpath = pkg / "bin"
olp = str(binpath / "octoloop")
link = str(binpath / "olp-link")
child = {"control": settings["cluster_unit"], "hub": settings["worker_unit"]}.get(role)
unit = {"hub": settings["cluster_unit"], "worker": settings["worker_unit"]}.get(role)
up = {"hub": "control", "worker": "hub"}.get(role)


for path in [home, home / ".config", home / ".octos", home / ".octos/outer"]:
    ensure(path)
os.environ.clear()
os.environ.update(
    HOME=str(home),
    PATH=str(binpath) + ":/usr/bin:/bin",
    LOCALDOMAIN="",
    USER=user(role),
    LOGNAME=user(role),
    LANG="C.UTF-8",
    LC_ALL="C.UTF-8",
    TZ="UTC",
    TMPDIR="/tmp",
    XDG_CONFIG_HOME=str(home / ".config"),
    SHELL="/bin/sh",
    TERM="xterm-256color",
    GIT_CONFIG_NOSYSTEM="1",
    GIT_TERMINAL_PROMPT="0",
    GIT_ALLOW_PROTOCOL="file:ssh",
    GIT_AUTHOR_NAME="EdgePod " + role,
    GIT_AUTHOR_EMAIL=user(role) + "@localhost.invalid",
    GIT_COMMITTER_NAME="EdgePod " + role,
    GIT_COMMITTER_EMAIL=user(role) + "@localhost.invalid",
    OLP_STORE="log",
    OLP_DENY_AGENTS=",".join(settings["deny_agents"]),
    OCTOS_DISABLE_UPDATE_CHECK="1",
    OCTOS_NO_MODEL_DOWNLOAD="1",
    OCTOSCODE_NO_UPDATE_CHECK="1",
    GIT_SSH=link,
    GIT_SSH_VARIANT="simple",
    OLP_SSH=link,
    EDGEPOD_CHANNEL=bus,
    EDGEPOD_PEER=user(up) if up else "-",
)
if role == "worker":
    os.environ.update(
        EDGEPOD_LOCAL_INFERENCE="local-endpoint-no-auth", OLP_OCTOS=str(binpath / "octos")
    )
os.chdir(base)


def command(*args, stdin=None, cwd=None, timeout=65, ok=(0,), extra=None, quiet=False):
    cmd = [str(v) for v in args]
    out = sp.run(
        cmd,
        check=False,
        cwd=cwd,
        input=stdin if stdin is not None else "",
        text=True,
        capture_output=True,
        timeout=timeout,
        env={**os.environ, **(extra or {})},
    )
    if out.returncode not in ok:
        if not quiet:
            print(
                cmd[0].split("/")[-1], cmd[1:3], out.returncode, out.stderr[-650:], file=sys.stderr
            )
        sys.exit(out.returncode or 1)
    return out.stdout


if action == "serve":
    if not child or argv[0] != user({"control": "hub", "hub": "worker"}[role]):
        sys.exit(3)
    serve(bus, argv[0], child, olp, log, repo)
    sys.exit(0)
if action != "run":
    sys.exit(2)


def git(*args, **kw):
    return command("/usr/bin/git", *args, **kw)


def gitwork(*args):
    return git(*args, cwd=work)


def remote_repo():
    return "olp-repo:" + str(base.parent / user(up) / "hub.git")


def init():
    if child:
        ensure(log)
        if not repo.exists():
            if role == "control":
                command(olp, "repo", "init", repo, "--board", log)
            else:
                command(
                    olp,
                    "relay",
                    "init",
                    repo,
                    "--board",
                    log,
                    "--from",
                    remote_repo(),
                    "--ssh-command",
                    link,
                )
        if git("--git-dir", repo, "config", "--local", "--get-all", "olp.board").splitlines() != [
            str(log)
        ]:
            sys.exit("wrong hub binding")
        if not (repo / "hooks/pre-receive").is_file():
            sys.exit("hook missing")
        if not (log / ".site-initialized").exists():
            command(
                olp,
                "log",
                "note",
                log,
                "--key",
                "site-init-" + role + "-v1",
                stdin="EdgePod "
                + role
                + " JSONL initialized. Manual operation. No GPU lease or approval granted.",
            )
            guarded_file(log / ".site-initialized", "v1\n")
        interfaces = sorted(
            x
            for x in Path("/sys/class/net").iterdir()
            if (x / "device").exists()
            and (x / "address").is_file()
            and (x / "operstate").read_text().strip() == "up"
        )
        if not interfaces:
            sys.exit("physical interface unavailable")
        mac = (interfaces[0] / "address").read_text().strip()
        command(
            olp,
            "unit",
            "register",
            child,
            "--hostname",
            socket.gethostname().split(".")[0],
            "--mac",
            mac,
            "--note",
            "EdgePod local IPC",
        )
    if up:
        guarded_file(
            home / ".octos/outer/unit.conf",
            "hub = olp-log\nunit = "
            + unit
            + "\nstore = log\n"
            + ("cluster = " + unit + "\n" if role == "hub" else ""),
        )
    if not work.exists():
        if role == "control":
            git("init", "-q", "-b", "main", work)
            gitwork("remote", "add", "origin", repo)
            guarded_file(work / ".gitignore", ".octos/\n.octoloop-resume/\n.octos-workspace.toml\n")
            guarded_file(
                work / "README.md",
                "# EdgePod OctoLoop\n\nPrivate integration workspace. No model weights, production source or credentials.\n",
            )
            gitwork("add", ".gitignore", "README.md")
            gitwork("commit", "-qm", "Initialize isolated EdgePod workspace")
            gitwork("push", "-q", "-u", "origin", "main")
            git("--git-dir", repo, "symbolic-ref", "HEAD", "refs/heads/main")
        elif role == "hub":
            git("clone", "-q", "-o", "low", repo, work)
            gitwork("remote", "add", "hub", remote_repo())
        else:
            git("clone", "-q", "-o", "hub", remote_repo(), work)
    if role == "worker":
        profile(home, settings)
    command(olp, "skill", "install", "--agents", cwd=work)
    print(role, "ready", gitwork("rev-parse", "--short=12", "HEAD").strip(), flush=True)


def show_status():
    def version(exe):
        return command(binpath / exe, "--version").strip()

    doc = {
        "role": role,
        "identity": user(role),
        "environment": "site",
        "release": pkg.name,
        "octoloop_sha256": hashlib.sha256(Path(olp).read_bytes()).hexdigest(),
        "octoloop": version("octoloop"),
        "workspace": str(work),
        "branch": gitwork("branch", "--show-current").strip(),
        "head": gitwork("rev-parse", "HEAD").strip(),
        "skill": (home / ".agents/skills/octoloop/SKILL.md").is_file(),
    }
    if child:
        info = json.loads(command(olp, "log", "status", log, "--json"))
        doc.update(
            board=str(log),
            repo=str(repo),
            binding=git(
                "--git-dir", repo, "config", "--local", "--get-all", "olp.board"
            ).splitlines()
            == [str(log)],
            hooks=all(
                os.access(repo / "hooks" / file, os.X_OK)
                for file in ["pre-receive", "post-receive"]
            ),
            main=git("--git-dir", repo, "rev-parse", "refs/heads/main").strip(),
            log=info,
            units=[
                {k: row.get(k) for k in ["unit", "state", "dispatchable", "reasons"]}
                for row in json.loads(command(olp, "unit", "status", "--json"))["units"]
            ],
        )
    if up:
        view = json.loads(command(olp, "remote", "inbox"))
        doc.update(
            inbox=len(view.get("items", [])),
            held=len(view.get("held", [])),
            upstream_main=gitwork("ls-remote", "hub", "refs/heads/main").split()[0],
        )
    if role == "worker":
        doc.update(
            octos=version("octos"),
            octoscode=version("octoscode"),
            model=f"{inference['label']}:{inference['port']}/{inference['model']}",
            kimi="disabled",
        )
    print(json.dumps(doc, ensure_ascii=False))


def report(headless=False):
    if not up:
        sys.exit(2)
    flags = (
        ["--require", "disk", "--cluster", log]
        if role == "hub"
        else ["--require", "serve,disk,full"]
    )
    args = headless_args(work, ["heartbeat"]) if headless else [
        "unit", "heartbeat", "--unit", unit, *flags,
    ]
    beat = command(olp, *args, "--nonce", secrets.token_hex(12))
    command(link, "olp-beat", "report", stdin=beat)
    obj = json.loads(beat)
    print(
        json.dumps(
            {
                "role": role,
                "checks": [(x["name"], x["ok"]) for x in obj["checks"]],
                "cluster": obj.get("cluster"),
                "sent_at": obj["sent_at"],
                "sent": True,
            }
        )
    )


def chat(args):
    if role != "worker":
        sys.exit("only the isolated worker may run a model")
    data = profile(home, settings)
    checked = args == ["--probe"]
    if not checked and args:
        sys.exit("send a prompt through standard input or use --probe")
    marker = "E" + secrets.token_hex(3).upper()
    prompt = (
        "This is a connectivity check. Do not use any tools. Reply only with " + marker
        if checked
        else sys.stdin.read(24577).strip()
    )
    if not prompt or len(prompt) > 24576:
        sys.exit("expect a prompt of 1..24576 characters via stdin")
    with tempfile.TemporaryDirectory(prefix="chat-") as d:
        res = sp.run(
            [
                binpath / "octos",
                "chat",
                "--json",
                "--cwd",
                d,
                "--data-dir",
                str(data),
                "--profile",
                "octos-deepseek",
                "--no-retry",
                "--max-iterations",
                "3",
                "--message",
                prompt,
            ],
            cwd=d,
            check=False,
            text=True,
            capture_output=True,
            timeout=100,
            stdin=sp.DEVNULL,
        )
        if res.returncode:
            print(
                "octos chat failed",
                res.returncode,
                "Check the configured model with worker endpoints.",
                file=sys.stderr,
            )
            sys.exit(res.returncode)
        reply = json.loads(res.stdout)
        if checked:
            answer = next(
                (
                    reply[k]
                    for k in ("response", "content", "text", "answer", "reply", "message", "result")
                    if isinstance(reply.get(k), str)
                ),
                "",
            )
            if (
                marker not in answer
                or reply.get("model") != inference["model"]
                or not reply.get("output_tokens")
            ):
                sys.exit("no matching model output")
            print(
                json.dumps(
                    {
                        "provider": inference["label"],
                        "port": inference["port"],
                        "model": reply.get("model"),
                        "reply_verified": True,
                        "input_tokens": reply.get("input_tokens"),
                        "output_tokens": reply.get("output_tokens"),
                    }
                )
            )
        else:
            if not reply.get("input_tokens") and not reply.get("output_tokens"):
                sys.exit("No model tokens were returned. Check the model with the probe command.")
            print(json.dumps(reply, ensure_ascii=False))


def tui_command(tid):
    data = profile(home, settings)
    return [
        str(binpath / "octoscode"),
        "--config",
        str(data / "client.json"),
        "--mode",
        "protocol",
        "--stdio-command",
        shlex.join(
            [
                str(binpath / "octos"),
                "serve",
                "--stdio",
                "--solo",
                "--data-dir",
                str(data),
                "--config",
                str(data / "config.json"),
            ]
        ),
        "--session",
        "octos-deepseek:local:" + tid,
        "--profile-id",
        "octos-deepseek",
        "--cwd",
        str(work),
    ]


def launch_tui():
    tid = str(uuid.uuid4())
    print("session UUID", tid, flush=True)
    params = tui_command(tid)
    os.execv(params[0], params)


def register(tid, card, attempt):
    if role != "worker" or str(uuid.UUID(tid)) != tid:
        sys.exit(2)
    root = work / ".octos/octos-deepseek"
    key = "octos-deepseek%3Alocal%3A" + tid
    ledger = root / "users" / key / "sessions/default.jsonl"
    if not ledger.exists():
        ledger = root / "sessions" / (key + ".jsonl")
    return json.loads(
        command(
            olp,
            "session",
            "register",
            "--role",
            "inner-agent",
            "--agent",
            "octos-deepseek",
            "--card",
            card,
            "--attempt-seq",
            attempt,
            "--allow-fast-forward",
            "--session-id",
            tid,
            "--transcript",
            ledger,
            "--json",
        )
    )["id"]


def main():
    name, *args = argv
    if name == "init":
        init()
        return
    if not (work / ".git").is_dir():
        sys.exit("workspace is not initialized")
    os.chdir(work)
    if name == "status":
        show_status()
    elif name == "headless" and role == "hub" and args in (["enable"], ["disable"]):
        mode = "octos-deepseek" if args == ["enable"] else "off"
        os.execv(olp, [olp, "unit", "set-worker", child, mode])
    elif name == "headless" and role == "worker":
        params = headless_args(work, args)
        profile(home, settings)
        if args == ["heartbeat"]:
            report(headless=True)
        else:
            os.execv(olp, [olp, *params])
    elif name == "heartbeat":
        report()
    elif name == "inbox" and up:
        os.execv(olp, [olp, "remote", "inbox"])
    elif name == "endpoints" and role == "worker":
        import http.client

        for port in dict.fromkeys([inference["port"], *inference["probe_ports"]]):
            c = http.client.HTTPConnection(inference["ipv4"], port, timeout=4)
            result = {"port": port, "selected": port == inference["port"]}
            try:
                c.request("GET", "/v1/models")
                r = c.getresponse()
                result["http"] = r.status
                if r.status == 200:
                    result["model_present"] = any(
                        m.get("id") == inference["model"]
                        for m in json.loads(r.read(131072))["data"]
                    )
            except (
                OSError,
                ValueError,
                TypeError,
                KeyError,
                AttributeError,
                http.client.HTTPException,
            ) as e:
                result["error"] = type(e).__name__
            finally:
                c.close()
            print(json.dumps(result))
    elif name == "chat":
        chat(args)
    elif name == "tui" and role == "worker" and sys.stdin.isatty():
        launch_tui()
    elif name == "plan":
        if not child or args not in (["--check"], ["--register"]):
            sys.exit("choose control or hub, then plan --check or plan --register")
        content = sys.stdin.buffer.read(512 * 1024 + 1)
        print(json.dumps(add_plan(olp, log, content, preview=args == ["--check"])))
    elif name == "olp":
        params = [
            str(log) if s == "@log" and child else str(repo) if s == "@repo" and child else s
            for s in args
        ]
        os.execv(olp, [olp, *params])
    elif (
        name == "git"
        and args
        and args[0]
        in (
            "status",
            "branch",
            "show",
            "rev-parse",
            "log",
            "ls-remote",
            "fetch",
            "diff",
            "ls-files",
            "checkout",
            "add",
            "commit",
            "switch",
        )
    ):
        os.execv("/usr/bin/git", ["git", *args])
    elif name == "threads" and role == "worker":
        root = work / ".octos/octos-deepseek"
        tag = "octos-deepseek%3Alocal%3A"
        seen = {}
        for layout, pattern in [
            ("flat", "sessions/" + tag + "*.jsonl"),
            ("user", "users/" + tag + "*/sessions/default.jsonl"),
        ]:
            for f in root.glob(pattern):
                if f.resolve() != f or not f.is_file() or f.stat().st_uid != uid:
                    continue
                tid = (f.stem if layout == "flat" else f.parent.parent.name)[len(tag) :]
                try:
                    if str(uuid.UUID(tid)) != tid:
                        continue
                except ValueError:
                    continue
                seen.setdefault(tid, []).append(layout)
        print(
            json.dumps(
                [
                    {"thread": t, "layouts": v, "ambiguous": len(v) > 1}
                    for t, v in sorted(seen.items())
                ]
            )
        )
    elif name == "bind" and role == "worker" and len(args) == 3:
        print(register(*args))
    else:
        sys.exit("unrecognized action for this role")


if __name__ == "__main__":
    try:
        main()
    except (KeyError, TypeError, ValueError, OSError, sp.TimeoutExpired) as exc:
        sys.exit(
            "EdgePod action failed ("
            + type(exc).__name__
            + "). Check configuration and role status."
        )
