# OctoLoop

**OctoLoop** is a single-binary, fail-closed multi-machine orchestration engine for autonomous AI coding agents, written in Rust (Apache-2.0).

Built around a **dual-loop architecture**—an **Outer Loop** that plans, dispatches, reviews, and gates merges, and **Inner-Loop Units** across macOS and Linux machines that implement and adversarially cross-review each other—OctoLoop replaces fragile ad-hoc scripts and bloated Markdown boards with a deterministic, auditable engineering workflow.

## Highlights

- **Append-Only Event Log (`events-*.jsonl`)**: Crash-safe, monotonic-sequence state store with idempotent keys, bounded compaction, and read-only Markdown projection.
- **Hard Review & Push Gates**: Pre-receive Git hooks require independent adversarial verification (`--verified-by` bound to commit SHA) before any `task/N` branch can land on the hub.
- **Multi-Machine & 2-Tier Federation**: Restricted SSH forced commands, anti-replay heartbeats (`--nonce`, clock-skew & monotonic checks), fail-closed executor permission inspection (Codex, Pi, Claude Code, Kimi, Octos, Antigravity), project-level executor restrictions (`OLP_DENY_AGENTS`), and federated sub-clusters (`relay open` / `deliver` with batched usage forwarding).
- **Task governance** binds delivery, review evidence and optional signed approvals to the plan and attempt. Dependency scheduling starts in manual mode.
- **Session recovery** checks the original machine, workspace, agent session and current hub assignment before reconnecting. Rex integration is opt-in.
- **OS-Enforced Outer Duty Lock**: Death-coupled exclusive lock (`PR_SET_PDEATHSIG` on Linux, lock-holding supervisor on macOS) preventing split-brain outer loops.
- **Metrics & Self-Evolving Policies**: End-to-end latency & cost metrics (`to_claim`, `to_first_progress`, `work`, `outer_wait`, first-pass rate) plus hot-swappable external policies (`--policy` / Relax JIT `--policy-crate`) with `--samples` and offline `--replay` verification.
- **Built-In Panoramic Web Dashboard**: Zero-dependency, strictly read-only HTTP/SSE live topology & review timeline UI with HTTP Basic Auth (`octoloop dashboard`).

## Quick Start

```sh
# Build
cargo build --release --locked

# Show all commands
./target/release/octoloop --help

# Inject OLP_DASHBOARD_AUTH through the service environment first.
test -n "$OLP_DASHBOARD_AUTH" &&
  ./target/release/octoloop dashboard --log /path/to/log --units-dir /path/to/units
```

Both `octoloop <command> ...` and `octoloop olp <command> ...` (for drop-in compatibility with `octoscode olp`) are supported.

## Documentation

- [Architecture & Overall Design](Design/ARCHITECTURE.md) / [Interactive Feature Overview](Design/octoloop-features.html)
- [CLI Reference](docs/OLP_CLI.md)
- [Dispatch, attempts and approvals](docs/OLP_GOVERNANCE.md) / [Scheduling and evidence](docs/OLP_SCHEDULING.md)
- [Session recovery and Rex](docs/OLP_SESSION.md)
- [Quickstart (English)](docs/OLP_QUICKSTART.en.md) / [快速入门 (中文)](docs/OLP_QUICKSTART.md)
- [Outer Loop Protocol](docs/OUTER_LOOP_PROTOCOL.md)
- [External Policies & Relax JIT](docs/OLP_POLICY.md)
- [2-Tier Federation](docs/OLP_FEDERATION.md)
- [EdgePod deployment and operator tools (中文)](deploy/edgepod/README.md) — optional Linux roles, SSH client and offline examples

## License

Apache-2.0 — see [LICENSE](LICENSE).
