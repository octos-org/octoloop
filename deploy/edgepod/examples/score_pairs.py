"""Offline T2 report builder. No network, signing, or machine control.

The caller supplies an immutable task plan, six raw runs and an independently
checked delivery identity. Only a trusted site should produce and attest runs.
See README.md. Write a valid loss report as well as a valid win.
"""

import argparse
import json
import re
import sys
from hashlib import sha256
from pathlib import Path


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def distinct(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON field")
    return obj


def read(path):
    with Path(path).open("rb") as stream:
        raw = stream.read(64 * 1024 * 1024 + 1)
    require(len(raw) <= 64 * 1024 * 1024, "input exceeds 64 MiB")
    return json.loads(raw, object_pairs_hook=distinct)


def natural(n):
    return type(n) is int and 0 < n < 2**64


def name(value):
    return isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,95}", value)


def digest(value, lengths=(64,)):
    return isinstance(value, str) and len(value) in lengths and re.fullmatch("[0-9a-f]+", value)


def build(plan, runs, card, attempt, head):
    gate = plan["paired_gate"]
    require(
        name(gate["name"])
        and gate["name"] in plan["required_evidence"]
        and name(gate["host"])
        and name(gate["environment"])
        and digest(gate["workload_sha256"])
        and digest(gate["baseline_head"], (40, 64)),
        "invalid paired gate",
    )
    require(
        natural(card)
        and natural(attempt)
        and digest(head, (len(gate["baseline_head"]),))
        and head != gate["baseline_head"],
        "invalid delivery",
    )
    report = {k: gate[k] for k in ("host", "environment", "workload_sha256", "baseline_head")}
    report.update(version=1, head=head, card=card, attempt_seq=attempt, pairs=[])
    require(type(runs) is list and len(runs) == 6, "expected six raw runs")
    run_keys = {
        "run_id",
        "host",
        "environment",
        "workload_sha256",
        "head",
        "card",
        "attempt_seq",
        "start_ns",
        "end_ns",
        "requests",
    }
    seen = set()
    samples = []
    end = 0
    for index, run in enumerate(runs):
        require(type(run) is dict and set(run) == run_keys, "raw run fields")
        require(name(run["run_id"]) and run["run_id"] not in seen, "duplicate or invalid run ID")
        seen.add(run["run_id"])
        require(
            natural(run["card"])
            and natural(run["attempt_seq"])
            and all(
                run[k] == report[k]
                for k in ("host", "environment", "workload_sha256", "card", "attempt_seq")
            ),
            "mixed experiment",
        )
        require(run["head"] in (head, gate["baseline_head"]), "unexpected code revision")
        start, finish = run["start_ns"], run["end_ns"]
        require(
            natural(start) and natural(finish) and end <= start < finish, "overlap or clock error"
        )
        end = finish
        requests = run["requests"]
        require(
            type(requests) is list and len(requests) >= 20, "expected at least 20 measured requests"
        )
        cases = []
        ttft = []
        total = 0
        for req in requests:
            require(
                type(req) is dict
                and set(req) == {"case_sha256", "ttft_us", "output_tokens", "status"},
                "request fields",
            )
            require(
                req["status"] == "ok"
                and digest(req["case_sha256"])
                and natural(req["ttft_us"])
                and natural(req["output_tokens"])
                and req["ttft_us"] * 1000 <= finish - start,
                "failed, partial or invalid request",
            )
            # Requests arrive in the original workload order, not completion order.
            cases.append([req["case_sha256"], req["output_tokens"]])
            ttft.append(req["ttft_us"])
            total += req["output_tokens"]
        payload = json.dumps(cases, separators=(",", ":")).encode("ascii")
        require(sha256(payload).hexdigest() == gate["workload_sha256"], "workload mismatch")
        duration = finish - start
        tps = (total * 10**12 + duration // 2) // duration
        p95 = sorted(ttft)[(95 * len(ttft) + 99) // 100 - 1]
        require(natural(tps), "throughput out of range")
        samples.append(
            (
                "B" if run["head"] == head else "A",
                {"run_id": run["run_id"], "milli_tps": tps, "p95_us": p95},
            )
        )
    prior = None
    positive = True
    wins = 0
    for start in (0, 2, 4):
        pair = samples[start : start + 2]
        order = "".join(k for k, _ in pair)
        require(order in ("AB", "BA") and order != prior, "pairs must alternate")
        prior = order
        data = dict(pair)
        a, b = data["A"], data["B"]
        report["pairs"].append({"order": order, "baseline": a, "candidate": b})
        positive &= b["milli_tps"] > a["milli_tps"] and b["p95_us"] * 100 <= a["p95_us"] * 105
        wins += b["milli_tps"] * 100 >= a["milli_tps"] * 103
    return report, bool(positive and wins >= 2)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("plan")
    p.add_argument("runs")
    p.add_argument("--card", required=True, type=int)
    p.add_argument("--attempt-seq", required=True, type=int)
    p.add_argument("--head", required=True)
    args = p.parse_args()
    try:
        report, passed = build(
            read(args.plan), read(args.runs), args.card, args.attempt_seq, args.head
        )
        raw = json.dumps(report, separators=(",", ":"))
        require(len(raw) + 1 <= 4096, "report too large for OctoLoop")
    except (ValueError, TypeError, OSError, KeyError, RecursionError) as exc:
        print(f"invalid trial ({type(exc).__name__})", file=sys.stderr)
        return 2
    print(raw)
    print("local check: " + ("passed" if passed else "negative"), file=sys.stderr)
    return 0 if passed else 3


if __name__ == "__main__":
    sys.exit(main())
