# OctoLoop Architecture & Overall Design

OctoLoop is a single-binary, fail-closed multi-machine orchestration engine for autonomous AI coding agents (`octoloop`, Apache-2.0).

> Interactive visual feature & architecture overview: [octoloop-features.html](octoloop-features.html)

---

## 1. Core Model: Dual-Loop Architecture

```text
          +--------------------------------------------------+
          |  Outer Loop (Claude / Codex / Interactive Human) |
          |  duty hold (OS death-coupled lock) · dispatch    |
          |  review verdicts: accept / return / void / snooze|
          +-------------------------+------------------------+
                                    |  dispatched / returned / accepted
                                    v  ack / progress / usage / alert
          +--------------------------------------------------+
          |              OctoLoop Hub (Control Plane)        |
          |  events-*.jsonl + base.jsonl (append-only log)   |
          |  pre-receive Git gate (--verified-by == HEAD)    |
          |  unit registry + anti-replay heartbeat receiver  |
          |  strictly read-only HTTP/SSE Web Dashboard       |
          +------------+-----------------------+-------------+
                       |                       |
          +------------v------------+   +------v-----------------------+
          |  Single-Tier Units      |   |  2-Tier Federation Cluster   |
          |  (macOS / Linux)        |   |  (e.g. city-b -> b1..bN)     |
          |  Codex / Pi / Claude /  |   |  unit heartbeat --cluster    |
          |  Kimi / octos           |   |  relay open -> deliver --ack |
          |  dual-pane cross-review |   |  single-batch usage-batch    |
          +-------------------------+   +------------------------------+
```

- **Outer Loop**: Owns planning, card dispatch, independent verification verdicts, and merge gating. Protected against split-brain by an OS-enforced death-coupled exclusive lock (`outer-duty hold`: `PR_SET_PDEATHSIG` on Linux, lock-holding supervisor on macOS).
- **Hub**: Authoritative append-only event log (`events-*.jsonl`), bare Git repository with pre-receive verification hook, and unit health registry. Units interact with the hub strictly via restricted SSH forced commands (`serve-log`, `repo serve`, `unit receive`).
- **Inner-Loop Units**: Execute cards on macOS/Linux hosts via `herdr` panes, claim work (`remote progress <N> claimed --attempt-seq <S>`), run independent adversarial peer review, push verified `task/N` branches (`octoloop repo push <N> --verified-by <reviewer> --attempt-seq <S>`), and report structured receipts and token/cost usage.

---

## 2. Subsystems

| Subsystem | Module(s) | Responsibility |
|---|---|---|
| **Event Log & Compaction** | `src/olp/log.rs`, `compact.rs`, `import.rs`, `render.rs`, `board.rs` | Monotonic-sequence JSONL log with torn-UTF-8 active-tail tolerance, streaming `base.jsonl`, archived-key guard, bounded compaction, and read-only Markdown projection (`board render`). |
| **Card Lifecycle & Dispatch** | `src/olp/card.rs`, `dispatch.rs`, `inbox.rs`, `client.rs`, `serve.rs` | Atomic card state transitions, `auto` unit selection with retry-idempotent keys (`dispatch:auto:<hash>`), `--fail-on-blocked` exit code `10`, remote inbox/watcher wake with timeout nudges. |
| **Unit Health & Security Gates** | `src/olp/unit.rs`, `doctor.rs`, `keepalive.rs`, `outer.rs`, `outer_duty.rs` | Fail-closed permission inspection (`codex --strict-codex`, Pi `pi-launch/<pid>.json` + `pi_tool_gates`, Claude, Kimi, Octos), configurable `OLP_DENY_AGENTS` admission rules and separate Antigravity permission checks, heartbeat `--nonce` / `±120s` clock-skew / monotonic anti-replay, `plugin:` check prefix, and read-only `unit panes`. |
| **Adversarial Review & Repo Gate** | `src/olp/repo.rs`, `review*.rs`, `ask` (`olp_mcp.rs`) | Bare repo pre-receive hook refusing unverified pushes, structured evidence cross-review (`init/freeze/challenge/cross/classify`), and synchronous `ask_outer`/`report_blocked` MCP channel. |
| **2-Tier Federation** | `src/olp/relay.rs` | Lower-cluster hub reports aggregate `--cluster` heartbeat (`disk`-only built-in requirement), splits upper cards via `relay open`, merges accepted local branches into one `task/N` via `relay deliver --ack`, and forwards all lower usage in one atomic `usage-batch` request. |
| **Metrics & Self-Evolving Policy** | `src/olp/metrics.rs`, `symptom.rs`, `tune.rs`, `policy.rs`, `stall.rs` | Full latency/cost metrics (`to_claim`, `to_first_progress`, `work`, `outer_wait`, first-pass rate) by unit/impl/week/cluster, plus process-group-isolated external policies (`--policy` / Relax JIT `--policy-crate`) with `--samples` and offline `--replay` verification on both `board stall` and `card dispatch auto`. |
| **Panoramic Web Dashboard** | `src/olp/dashboard.rs`, `src/olp/dashboard.html` | Zero-dependency, strictly read-only HTTP/1.1 + SSE live dashboard with constant-time HTTP Basic Auth (`OLP_DASHBOARD_AUTH`), live 3-tier Outer-Loop/Hub/Inner-Loop interactive SVG topology, card review timeline drawer, live event tape, and delivery metrics. |

---

## 3. Repository Layout

- `src/` — Rust library (`octoloop`) and CLI binary (`octoloop`, supporting both `octoloop <cmd>` and `octoloop olp <cmd>`).
- `Design/` — High-level architecture documentation and interactive visual overview.
- `docs/` — Operational guides, CLI reference, protocol specifications (bundled into the binary for `init` / `skill install`).
- `scripts/` — Legacy compatibility scripts and `verify.sh` test helper.
- `skills/` — Agent-neutral `/octoloop` skill instructions.
- `tests/` — 50 unit and integration contract test suites.
- `.spec/`, `.fixtures/`, `.knowledge/` — Local archived SDD specs, test fixtures, and historical evolution records (gitignored; not committed to the repository).
