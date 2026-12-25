#[path = "support/olp_env.rs"]
mod olp_env;

use octoloop::olp::log::{Draft, Log};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn command(d: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_octoloop"));
    c.env("HOME", d)
        .env("OLP_POLICY_STATE_DIR", d.join("state"))
        .env("OLP_UNITS_DIR", d.join("units"))
        .env("OLP_RELAX", d.join("missing"))
        .current_dir(d)
        .arg("olp");
    c
}
fn read(d: &Path) -> Value {
    let r = command(d).args(["doctor", "--json"]).output().unwrap();
    serde_json::from_slice::<Value>(&r.stdout).unwrap()["policy"].clone()
}

#[test]
fn policy_status_separates_capability_configuration_and_last_outcome() {
    let root = tempfile::tempdir().unwrap();
    let d = root.path();
    let initial = read(d);
    assert_eq!(initial["relax_compiled"], cfg!(feature = "relax"));
    assert_eq!(initial["runtime_found"], false);
    assert_eq!(initial["stall"]["default_engine"], "builtin");
    assert!(initial["stall"]["last"].is_null());
    let probe = command(d)
        .args(["doctor", "--json"])
        .env("OLP_RELAX", env!("CARGO_BIN_EXE_octoloop"))
        .env("OLP_STALL_POLICY", "sh -c 'touch not-a-real-job'")
        .output()
        .unwrap();
    assert!(!d.join("not-a-real-job").exists());
    let p: Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(p["policy"]["runtime_found"], true);
    assert_eq!(p["policy"]["stall"]["default_engine"], "command");
    assert!(!p.to_string().contains("not-a-real-job"));
    assert!(!d.join("state").exists());
    Log::at(d.join("events"))
        .append(Draft {
            kind: "dispatched".into(),
            card: Some(1),
            unit: Some("m01".into()),
            actor: "test".into(),
            data: json!({"title":"private-name"}),
            ..Default::default()
        })
        .unwrap();
    let stall = || {
        let mut c = command(d);
        c.args(["board", "stall", "events", "--quiet", "0", "--json"])
            .env("OLP_STALL_POLICY", "invalid-test-tool private-command");
        c
    };
    assert!(stall().arg("--peek").output().unwrap().status.success());
    assert!(!d.join("state").exists());
    assert!(stall().output().unwrap().status.success());
    let last = read(d)["stall"]["last"].clone();
    assert_eq!(last["applied"], "builtin");
    assert_eq!(last["requested"], "command");
    assert_eq!(last["outcome"], "notify");
    assert_eq!(last["failure"], "launch");
    assert_eq!(last["comparison"], "failed");
    assert_eq!(last["policy_sha256"].as_str().unwrap().len(), 64);
    assert!(
        !std::fs::read_to_string(d.join("state/stall.json"))
            .unwrap()
            .contains("private-")
    );
    std::fs::write(d.join("state/stall.json"), "not a trace").unwrap();
    let p = read(d);
    assert_eq!(p["stall"]["unreadable"], true);
    assert!(p["stall"]["last"].is_null());
}

#[test]
fn strict_dispatch_failure_is_observed_without_claiming_fallback() {
    let root = tempfile::tempdir().unwrap();
    let d = root.path();
    std::fs::write(d.join("request"), b"do this job").unwrap();
    let r = command(d)
        .args([
            "card",
            "dispatch",
            "auto",
            "--log",
            "events",
            "--title",
            "test",
            "--strict-policy",
            "--policy",
            "not-a-real-command",
        ])
        .stdin(std::fs::File::open(d.join("request")).unwrap())
        .output()
        .unwrap();
    assert_eq!(
        r.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&r.stderr)
    );
    let last = read(d)["dispatch"]["last"].clone();
    assert_eq!(last["outcome"], "refused");
    assert!(last["applied"].is_null());
    assert_eq!(last["failure"], "launch");
    assert!(Log::at(d.join("events")).read().unwrap().is_empty());
}

#[test]
fn doctor_reports_a_typed_comparison_without_candidate_text() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let log = Log::at(d.join("logs"));
    log.append(Draft {
        card: Some(1),
        kind: "dispatched".into(),
        unit: Some("m01".into()),
        actor: "test".into(),
        data: json!({"title":"private"}),
        ..Default::default()
    })
    .unwrap();
    std::fs::write(d.join("rule.py"), "print('{\"stalled\":false}')").unwrap();
    let output = command(d)
        .args([
            "board",
            "stall",
            "logs",
            "--policy",
            "python3 rule.py",
            "--quiet",
            "0",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status = read(d);
    assert_eq!(status["stall"]["last"]["comparison"], "notification");
    assert_eq!(status["stall"]["last"]["outcome"], "quiet");
    assert_eq!(status["stall"]["last"]["applied"], "command");
    assert!(!status.to_string().contains("rule.py"));
}
