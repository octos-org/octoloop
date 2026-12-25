#[path = "support/olp_env.rs"]
mod olp_env;

use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn command(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_octoloop"));
    c.current_dir(dir)
        .env("HOME", dir)
        .env("OLP_UNITS_DIR", dir.join("units"))
        .env("OLP_POLICY_STATE_DIR", dir.join("state"))
        .env("OLP_TEST_SECRET", "must-not-pass")
        .env("NON_OLP_PRIVATE", "sensitive")
        .arg("olp");
    c
}
fn result(output: Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("sensitive"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("sensitive"));
    serde_json::from_slice(&output.stdout).unwrap()
}
fn fixture(dir: &Path) {
    let script = r#"import json,sys,os,time
assert 'OLP_TEST_SECRET' not in os.environ and 'NON_OLP_PRIVATE' not in os.environ
requests=[json.loads(line) for line in sys.stdin]
mode=sys.argv[1]
def decide(f):
    assert not f['title']
    return {'unit':next(c['unit'] for c in f['candidates'] if c['eligible']),'reason':'sensitive'}
batch='id' in requests[0]
if not batch:
    if mode=='defer':print('{"unit":null}')
    elif mode=='invalid':print('{"unit":"not-in-list"}')
    elif mode=='inject':print('{"unit":"m01","pane":"unapproved"}')
    elif mode=='crash':sys.exit('sensitive')
    elif mode=='timeout':time.sleep(3)
    else:print(json.dumps(decide(requests[0])))
else:
    rows=[{'id':q['id'],'decision':decide(q['facts'])}for q in requests]
    if mode=='reversed':rows.reverse()
    if mode=='extra':rows.append({'id':18,'decision':{'unit':None}})
    if mode=='duplicate':rows[1]=rows[0]
    if mode=='bad':rows[-1]['decision']={'unit':'wrong'}
    if mode=='missing':rows.pop()
    if mode=='crash':sys.exit('sensitive')
    for r in rows:print(json.dumps(r))
"#;
    fs::write(dir.join("rule.py"), script).unwrap();
    let mut data = String::new();
    for u in ["m01", "m02", "m03"] {
        data.push_str(&json!({"ts":"2026-12-01T00:00:00Z","human_label":"accept",
         "facts":{"title":"sensitive","candidates":[{"unit":u,"state":"healthy","dispatchable":true,"open_cards":0,"eligible":true}]},
         "builtin":{"unit":u}}).to_string());
        data.push('\n');
    }
    fs::write(dir.join("batch.jsonl"), data).unwrap();
}
fn run(dir: &Path, mode: &str, extra: &[&str], code: i32) -> Value {
    let cmd = format!("python3 rule.py {mode}");
    result(
        command(dir)
            .args([
                "policy",
                "shadow",
                "dispatch",
                "--replay",
                "batch.jsonl",
                "--policy",
                &cmd,
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap(),
        code,
    )
}

#[test]
fn shadow_batches_validate_ids_and_retry_only_unconfirmed_rows() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    fixture(dir);
    let before = fs::read(dir.join("batch.jsonl")).unwrap();
    for (mode, count) in [
        ("ok", 0),
        ("missing", 1),
        ("reversed", 2),
        ("bad", 1),
        ("duplicate", 3),
        ("extra", 3),
    ] {
        let r = run(dir, mode, &["--batch", "3"], 0);
        assert_eq!(r["samples"], 3);
        assert_eq!(r["retried"], count, "{r}");
        assert_eq!(r["processes"], 1 + count);
        assert_eq!(r["same"], 3);
        assert_eq!(r["rows"][0]["human_label"], "accept");
        for row in r["rows"].as_array().unwrap() {
            assert_eq!(row["builtin"], row["proposed"]);
            assert_eq!(row["builtin_changed"], false);
        }
    }
    let no_retry = run(dir, "duplicate", &["--batch", "--retry-limit", "1"], 1);
    assert_eq!(no_retry["errors"], 2);
    assert_eq!(no_retry["rows"][1]["failure"], "retry_limit");
    assert_eq!(fs::read(dir.join("batch.jsonl")).unwrap(), before);
    assert!(!dir.join("state").exists());
}

#[test]
fn shadow_distinguishes_deferral_invalid_selection_and_runtime_failures() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    fixture(dir);
    let defer = run(dir, "defer", &[], 1);
    assert_eq!(defer["changed"], 3);
    assert_eq!(defer["errors"], 0);
    assert_eq!(defer["rows"][0]["comparison"], "defer");
    assert!(defer["rows"][0]["proposed"]["unit"].is_null());
    for (mode, failure) in [
        ("invalid", "invalid"),
        ("inject", "invalid"),
        ("crash", "exit"),
        ("timeout", "timeout"),
    ] {
        let args: &[&str] = if mode == "timeout" {
            &["--timeout-ms", "25"]
        } else {
            &[]
        };
        let r = run(dir, mode, args, 1);
        assert_eq!(r["changed"], 0);
        assert_eq!(r["errors"], 3);
        assert_eq!(r["rows"][0]["failure"], failure);
    }
    let crash = run(dir, "crash", &["--batch"], 1);
    assert_eq!(crash["rows"][0]["batch_failure"], "exit");
    assert_eq!(crash["retried"], 3);
}

#[test]
fn stall_shadow_is_separate_from_live_alerts_and_ledger() {
    use octoloop::olp::log::{Draft, Log};
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let log = Log::at(dir.join("events"));
    log.append(Draft {
        kind: "dispatched".into(),
        unit: Some("m01".into()),
        card: Some(1),
        actor: "fixture".into(),
        data: json!({"title":"sensitive","body":"sensitive"}),
        ..Default::default()
    })
    .unwrap();
    let outbox = dir.join("facts.jsonl");
    let live = |flags: &[&str]| {
        command(dir)
            .args([
                "board",
                "stall",
                "events",
                "--quiet",
                "0",
                "--json",
                "--shadow-outbox",
                "facts.jsonl",
            ])
            .args(flags)
            .output()
            .unwrap()
    };
    assert!(live(&["--peek"]).status.success());
    assert!(!outbox.exists());
    assert_eq!(result(live(&[]), 0)["stalled"], true);
    let input = fs::read_to_string(&outbox).unwrap();
    assert!(!input.contains("sensitive"));
    let row: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(row["facts"]["cards"][0]["attempt_seq"], 1);
    assert_eq!(row["applied"], "builtin");
    let prior = fs::read(dir.join("state/stall.json")).unwrap();
    fs::write(dir.join("silence.py"), "print('{\"stalled\":false}')").unwrap();
    let output = command(dir)
        .args([
            "policy",
            "shadow",
            "stall",
            "--policy",
            "python3 silence.py",
            "--replay",
            "facts.jsonl",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(result(output, 1)["rows"][0]["comparison"], "notification");
    assert_eq!(fs::read(dir.join("state/stall.json")).unwrap(), prior);
    assert_eq!(log.read().unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&outbox).unwrap(), input);
}

#[test]
fn invalid_inputs_are_rejected_before_any_candidate_runs() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    fixture(dir);
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("batch.jsonl"))
            .unwrap(),
        "broken"
    )
    .unwrap();
    let o = command(dir)
        .args([
            "policy",
            "shadow",
            "dispatch",
            "--replay",
            "batch.jsonl",
            "--policy",
            "touch should-not-exist",
        ])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(4));
    assert!(!dir.join("should-not-exist").exists());
}
