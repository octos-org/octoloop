# OctoLoop

**OctoLoop** is a single-binary, fail-closed multi-machine orchestration engine for autonomous AI coding agents, written in Rust (Apache-2.0).

Built around a **dual-loop architecture**—an **Outer Loop** that plans, dispatches, reviews, and gates merges, and **Inner-Loop Units** across macOS and Linux machines that implement and adversarially cross-review each other—OctoLoop replaces fragile ad-hoc scripts and bloated Markdown boards with a deterministic, auditable engineering workflow.

## Highlights

- **Append-Only Event Log (`events-*.jsonl`)**: Crash-safe, monotonic-sequence state store with idempotent keys, bounded compaction, and read-only Markdown projection.
- **Hard Review & Push Gates**: Pre-receive Git hooks require independent adversarial verification (`--verified-by` bound to commit SHA) before any `task/N` branch can land on the hub.
- **Multi-Machine & 2-Tier Federation**: Restricted SSH forced commands, anti-replay heartbeats (`--nonce`, clock-skew & monotonic checks), fail-closed executor permission inspection (Codex, Pi, Claude Code, Kimi, Octos, Antigravity), project-level executor restrictions (`OLP_DENY_AGENTS`), and federated sub-clusters (`relay open` / `deliver` with batched usage forwarding).
- **Task governance** binds delivery, review evidence and optional signed approvals to the plan and attempt. Dependency scheduling starts in manual mode.
- **Session recovery** checks the original machine, workspace, agent session and current hub assignment before reconnecting. Rex integration is opt-in.
- **Project requests** let members submit work through restricted SSH accounts. The Hub can balance requests and track external jobs through reconciliation and cleanup.
- **OS-Enforced Outer Duty Lock**: Death-coupled exclusive lock (`PR_SET_PDEATHSIG` on Linux, lock-holding supervisor on macOS) preventing split-brain outer loops.
- **Metrics & Self-Evolving Policies**: End-to-end latency & cost metrics (`to_claim`, `to_first_progress`, `work`, `outer_wait`, first-pass rate) plus hot-swappable external policies (`--policy` / Relax JIT `--policy-crate`) with `--samples` and offline `--replay` verification.
- **Built-In Panoramic Web Dashboard**: Zero-dependency, strictly read-only HTTP/SSE live topology & review timeline UI with HTTP Basic Auth (`octoloop dashboard`).

## Install

Download a [GitHub release](https://github.com/octos-org/octoloop/releases) for macOS ARM64, Linux x86-64 or Linux ARM64. Verify the archive against `SHA256SUMS` and put the extracted `octoloop` executable on `PATH`. For a source installation with Rust 1.85 or newer, use Cargo.

```sh
cargo install octoloop --locked
octoloop --version
octoloop --help
```

The executable embeds the dashboard, Skill and reference documents. Git, OpenSSH, agent CLIs and pane management tools are needed only for the features that use them. The optional EdgePod deployment adapter has its own prerequisites.

## Quick Start

```sh
# Install the shared agent instructions for Codex and agy.
octoloop skill install --agents

# Create a local event log and inspect it.
printf '%s\n' 'Workspace initialized' | octoloop log note ./board --key first-note
octoloop log status ./board --json

# Supply OLP_DASHBOARD_AUTH through the service environment first.
test -n "$OLP_DASHBOARD_AUTH" &&
  octoloop dashboard --log ./board --units-dir /path/to/units
```

To build from a checkout, run `cargo build --release --locked` and use `./target/release/octoloop`.

Both `octoloop <command> ...` and `octoloop olp <command> ...` (for drop-in compatibility with `octoscode olp`) are supported.

## Documentation

- [Release process and checksum verification](https://github.com/octos-org/octoloop/blob/main/docs/RELEASE.md)
- [Architecture & Overall Design](https://github.com/octos-org/octoloop/blob/main/Design/ARCHITECTURE.md) / [Interactive Feature Overview](https://github.com/octos-org/octoloop/blob/main/Design/octoloop-features.html)
- [CLI Reference](https://github.com/octos-org/octoloop/blob/main/docs/OLP_CLI.md)
- [Dispatch, attempts and approvals](https://github.com/octos-org/octoloop/blob/main/docs/OLP_GOVERNANCE.md) / [Scheduling and evidence](https://github.com/octos-org/octoloop/blob/main/docs/OLP_SCHEDULING.md)
- [Project access, scoped dashboards and external job receipts](docs/OLP_PROJECTS.md)
- [Session recovery and Rex](https://github.com/octos-org/octoloop/blob/main/docs/OLP_SESSION.md)
- [Headless Octos workers, turn recovery and reviewed Git delivery](https://github.com/octos-org/octoloop/blob/main/docs/OLP_HEADLESS.md)
- [Quickstart (English)](https://github.com/octos-org/octoloop/blob/main/docs/OLP_QUICKSTART.en.md) / [快速入门 (中文)](https://github.com/octos-org/octoloop/blob/main/docs/OLP_QUICKSTART.md)
- [Outer Loop Protocol](https://github.com/octos-org/octoloop/blob/main/docs/OUTER_LOOP_PROTOCOL.md)
- [External Policies & Relax JIT](https://github.com/octos-org/octoloop/blob/main/docs/OLP_POLICY.md)
- [2-Tier Federation](https://github.com/octos-org/octoloop/blob/main/docs/OLP_FEDERATION.md)
- [EdgePod deployment and operator tools (中文)](https://github.com/octos-org/octoloop/blob/main/deploy/edgepod/README.md) — optional Linux roles, SSH client and offline examples

## License

Apache-2.0 — see [LICENSE](LICENSE).
