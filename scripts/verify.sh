#!/usr/bin/env bash
# Unified validation entry.
#
# The standalone Rust CLI handles path resolution, metadata and locking.
# The former shell scripts' GNU stat/realpath requirement no longer applies.
# Keep all subprocesses from creating Python bytecode in the checkout.
#
# Usage:
#   scripts/verify.sh                # fmt --check, clippy -D warnings, test --all-targets
#   scripts/verify.sh --release-check # full local toolchain and feature matrix
#   scripts/verify.sh -- <cmd...>    # run <cmd> in the test environment (passthrough)
#
# Exit codes are REAL: the first failing step's status is propagated; nothing
# is swallowed.
# Passthrough propagation applies after a command starts. A failed exec
# (for example a nonexistent executable) can exit 1 under this shell's
# errexit handling; callers must not interpret that as a test failure.

set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: scripts/verify.sh [--release-check | -- <command> [args...]]
  (no arguments)   run the default ladder: cargo fmt --all --check,
                   cargo clippy --all-targets -- -D warnings, cargo test --all-targets
  --release-check  run all checks and report every failure, including missing
                   local 1.85.0 and 1.89.0 toolchains. Requires normal process
                   and loopback access. Does not install missing toolchains.
  -- <command>     exec <command> in the test environment (
                   PYTHONDONTWRITEBYTECODE=1), preserving its exit code
USAGE
}

# ── argument handling ────────────────────────────────────────────────────
matrix=false
if [[ $# -eq 1 && "$1" == "--release-check" ]]; then
  matrix=true
  shift
elif [[ $# -gt 0 ]]; then
  if [[ "$1" != "--" ]]; then
    echo "verify.sh: unknown argument: $1" >&2
    usage
    exit 64
  fi
  shift
  if [[ $# -eq 0 ]]; then
    echo "verify.sh: '--' requires a command" >&2
    usage
    exit 64
  fi
fi

export PYTHONDONTWRITEBYTECODE=1

if [[ $# -gt 0 ]]; then
  exec "$@"
fi

# Keep the default fast path fail-fast. The release report must show
# every unverified target even if the first toolchain is missing.
if [[ "$matrix" == true ]]; then
  first_failure=0
  release_step() {
    local result=0
    printf '==> verify.sh:'
    printf ' %q' "$@"
    printf '\n'
    "$@" || result=$?
    printf '==> exit %s\n' "$result"
    if [[ $result -ne 0 && $first_failure -eq 0 ]]; then
      first_failure=$result
    fi
    return 0
  }
  release_step cargo fmt --all --check
  for feature in default relax; do
    opts=(--all-targets --locked)
    if [[ "$feature" == relax ]]; then
      opts+=(--features relax)
    fi
    release_step cargo clippy "${opts[@]}" -- -D warnings
    release_step rustup run 1.89.0 cargo clippy "${opts[@]}" -- -D warnings
    release_step cargo test "${opts[@]}" --no-fail-fast
    release_step rustup run 1.85.0 cargo test "${opts[@]}" --no-fail-fast
  done
  if [[ $first_failure -ne 0 ]]; then
    echo "verify.sh: release checks incomplete or failed" >&2
    exit "$first_failure"
  fi
  echo "==> verify.sh: all release checks passed"
  exit 0
fi

# ── default validation ladder (real exit codes, no swallowing) ───────────
run_step() {
  local title="$1"; shift
  echo "==> verify.sh: $title"
  "$@"
  echo "==> verify.sh: $title OK"
}

run_step "cargo fmt --check"   cargo fmt --all --check
run_step "cargo clippy"        cargo clippy --all-targets -- -D warnings
run_step "cargo test"          cargo test --all-targets
echo "==> verify.sh: all steps passed"
