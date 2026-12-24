#!/usr/bin/env python3
"""Isolated OUP transport peer for OctoLoop integration tests, no network."""
import json
import os
from pathlib import Path
import sys
import time

root = Path(__file__).resolve().parent.parent
cwd = Path.cwd()
assert sys.argv[1:5] == ["serve", "--stdio", "--solo", "--no-network"]
assert "--danger-full-access" not in sys.argv
assert cwd == Path(sys.argv[sys.argv.index("--cwd") + 1])
assert not (cwd / ".git").exists()
assert not any(k.startswith(("OLP_", "OSC7577_", "HERDR_", "REX_", "SSH_")) for k in os.environ)
assert "PROGRAM_RESUME_TOKEN" not in os.environ
assert "TEST_CREDENTIAL" not in os.environ
assert Path(os.environ["HOME"]) != root
profile = Path(sys.argv[sys.argv.index("--data-dir") + 1]).name
control = root / "control"
scenario = control.read_text().strip() if control.exists() else ""


def send(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)


def respond(result):
    send(id=req["id"], result=result)


for line in sys.stdin:
    req = json.loads(line)
    m, p = req["method"], req["params"]
    if m == "client_hello":
        respond(dict(type="server_hello", transport="stdio",
                     capabilities={"supported_features": p["supported_features"]}))
    elif m == "session/open":
        sid = p["session_id"]
        assert p["profile_id"] == profile
        assert sid.startswith(profile + ":local:")
        history = cwd / ".octos" / (sid + ".json")
        history.parent.mkdir(exist_ok=True)
        state = json.loads(history.read_text()) if history.exists() else dict(turns=[], messages=[])
        respond(dict(opened=dict(session_id=sid, active_profile_id=profile,
                                 workspace_root="/" if scenario == "wrong-cwd" else str(cwd))))
    elif m == "permission/profile/set":
        assert p["session_id"] == sid
        access = p["update"]
        assert access["network"] == "deny"
        if scenario == "wrong-permissions":
            access["mode"] = "full"
        respond(dict(session_id=sid, current=access, applied=False))
    elif m == "session/hydrate":
        if scenario == "drift" and state["messages"]:
            state["messages"][0]["content"] = "replaced"
        respond(dict(**state, session_id=sid, pending_approvals=[], pending_questions=[]))
    elif m == "turn/start":
        turn = p["turn_id"]
        text = p["input"][0]["text"]
        record = dict(sid=sid, turn=turn, profile=profile, mode=access["mode"])
        with (root / "calls").open("a") as f:
            print(json.dumps(record), file=f)
        respond({"accepted": True})
        if scenario == "no-ledger":
            sys.exit(0)
        if scenario == "wait":
            time.sleep(90)
        if scenario == "ask":
            send(method="approval/requested", params={"session_id": sid, "turn_id": turn})
            sys.exit(0)
        answer = {"status": "done", "summary": "report complete"}
        if "Independently review" in text:
            assert access["mode"] == "read_only"
            if "candidate.txt" in text:
                assert (cwd / "candidate.txt").read_text() == "reviewed\n"
                assert not (cwd / "local-only").exists()
                assert "\n+reviewed\n" in text
            answer["status"] = "changes" if scenario == "reject" else "approved"
            answer["summary"] = "checked"
        elif scenario == "checkpoint" and not state["turns"]:
            answer["status"] = "continue"
        elif scenario == "blocked":
            answer["status"] = "blocked"
        elif access["mode"] == "workspace_write":
            assert not (cwd / "local-only").exists()
            if scenario != "missing-file":
                (cwd / "candidate.txt").write_text("reviewed\n")
            (cwd / ".octos-workspace.toml").write_text("private")
            (cwd / "not-for-delivery").write_text("exclude me")
            answer["files"] = ["candidate.txt"]
            if scenario == "bad-path":
                answer["files"].append(".octos-workspace.toml")
        content = json.dumps(answer)
        if scenario == "prose":
            content = "success! " + content
        if scenario == "fence":
            content = "```json\n" + content + "\n```"
        state["turns"].append(dict(turn_id=turn, state="completed",
                                   completed_at_durable=scenario != "volatile"))
        for role, body in [("user", text), ("assistant", content)]:
            state["messages"].append(dict(seq=len(state["messages"]), role=role, thread_id=turn, content=body))
        history.write_text(json.dumps(state))
        if scenario == "lost-terminal":
            sys.exit(0)
        send(method="projection/envelope", params=dict(session_id=sid, turn_id=turn,
             payload=dict(type="turn_terminal", data=dict(outcome="completed"))))
    else:
        raise AssertionError(m)
