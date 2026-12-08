# OctoLoop

**OctoLoop** is a single-binary, fail-closed multi-machine orchestration engine for autonomous AI coding agents, written in Rust (Apache-2.0).

Built around a **dual-loop architecture**—an **Outer Loop** that plans, dispatches, reviews, and gates merges, and **Inner-Loop Units** across macOS and Linux machines that implement and adversarially cross-review each other—OctoLoop replaces fragile ad-hoc scripts and bloated Markdown boards with a deterministic, auditable engineering workflow.

## Highlights

- **Append-Only Event Log (`events-*.jsonl`)**: Crash-safe, monotonic-sequence state store with idempotent keys, bounded compaction, and read-only Markdown projection.
- **Hard Review & Push Gates**: Pre-receive Git hooks require independent adversarial verification (`--verified-by` bound to commit SHA) before any `task/N` branch can land on the hub.
- **Multi-Machine & 2-Tier Federation**: Restricted SSH forced commands, anti-replay heartbeats (`--nonce`, clock-skew & monotonic checks), fail-closed executor permission inspection (Codex, Pi, Claude Code, Kimi, Octos), 4-layer `agy` inner-loop prohibition, and federated sub-clusters (`relay open` / `deliver` with batched usage forwarding).
- **OS-Enforced Outer Duty Lock**: Death-coupled exclusive lock (`PR_SET_PDEATHSIG` on Linux, lock-holding supervisor on macOS) preventing split-brain outer loops.
- **Metrics & Self-Evolving Policies**: End-to-end latency & cost metrics (`to_claim`, `to_first_progress`, `work`, `outer_wait`, first-pass rate) plus hot-swappable external policies (`--policy` / Relax JIT `--policy-crate`) with `--samples` and offline `--replay` verification.
- **Built-In Panoramic Web Dashboard**: Zero-dependency, strictly read-only HTTP/SSE live topology & review timeline UI with HTTP Basic Auth (`octoloop dashboard`).

## Quick Start

```sh
# Build
cargo build --release

# Show all commands
octoloop --help

# Start the read-only panoramic web dashboard (with HTTP Basic Auth)
octoloop dashboard --log /path/to/log --units-dir /path/to/units --auth admin:secret
```

Both `octoloop <command> ...` and `octoloop olp <command> ...` (for drop-in compatibility with `octoscode olp`) are supported.

## Documentation

- [Architecture & Overall Design](Design/ARCHITECTURE.md) / [Interactive Feature Overview](Design/octoloop-features.html)
- [CLI Reference](docs/OLP_CLI.md)
- [Quickstart (English)](docs/OLP_QUICKSTART.en.md) / [快速入门 (中文)](docs/OLP_QUICKSTART.md)
- [Outer Loop Protocol](docs/OUTER_LOOP_PROTOCOL.md)
- [External Policies & Relax JIT](docs/OLP_POLICY.md)
- [2-Tier Federation](docs/OLP_FEDERATION.md)

## License

Apache-2.0 — see [LICENSE](LICENSE).
