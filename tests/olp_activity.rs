#[path = "support/olp_env.rs"]
mod olp_env;

use octoloop::olp::dashboard::{Config, build_snapshot};
use octoloop::olp::log::{Draft, Log};
use serde_json::{Value, json};

struct Hub {
    _dir: tempfile::TempDir,
    cfg: Config,
}

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            log_dir: dir.path().join("events"),
            units_dir: Some(dir.path().join("units")),
            bind: "127.0.0.1:0".into(),
            interval_secs: 2,
            stale_after: 90,
            duty_project: None,
            outer_agent: None,
            auth: None,
        };
        std::fs::create_dir_all(cfg.units_dir.as_ref().unwrap()).unwrap();
        Self { _dir: dir, cfg }
    }
    fn add(&self, n: u64, kind: &str, data: Value) -> u64 {
        Log::at(&self.cfg.log_dir)
            .append(Draft {
                card: Some(n),
                kind: kind.into(),
                data,
                unit: Some("m01".into()),
                actor: "fixture".into(),
                ..Default::default()
            })
            .unwrap()
            .0
            .seq
    }
    fn json(&self, cmd: &str, extra: &[&str]) -> Value {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_octoloop"))
            .args(["olp", "board", cmd])
            .arg(&self.cfg.log_dir)
            .arg("--json")
            .args(extra)
            .env("OLP_UNITS_DIR", self.cfg.units_dir.as_ref().unwrap())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
    fn snapshot(&self) -> Value {
        serde_json::to_value(build_snapshot(&self.cfg).unwrap()).unwrap()
    }
    fn expect(&self, phase: &str, seq: u64) {
        let c = &self.snapshot()["cards"][0];
        let a = &self.json("inbox", &["--all"])["items"][0];
        assert_eq!(c["phase"], phase);
        assert_eq!(c["attempt_seq"], seq);
        for key in [
            "phase",
            "partition",
            "reason",
            "attempt_seq",
            "claimed",
            "claimed_at",
            "review_round",
            "phase_since",
            "checkpoint_seq",
            "action_seq",
            "dispatch_pane",
        ] {
            assert_eq!(c[key], a[key], "field {key}");
        }
        if c["partition"] == "working" {
            let unit = &self.json("inbox", &["--units"])["units"][0]["open"][0];
            assert_eq!(unit["phase"], phase);
            let alert = &self.json("stall", &["--quiet", "0", "--peek"])["alerts"][0];
            assert_eq!(alert["phase"], phase);
            assert_eq!(alert["seq"], c["action_seq"]);
            assert_eq!(alert["telemetry_unknown"], true);
        }
    }
}

#[test]
fn all_readers_use_current_attempt_and_disposition() {
    let h = Hub::new();
    let first = h.add(1, "dispatched", json!({"pane":"w1:p1"}));
    h.expect("waiting", first);
    h.add(1, "progress", json!({"node":"claimed"}));
    h.expect("claimed", first);
    h.add(1, "progress", json!({"node":"worker_checkpoint"}));
    h.expect("active", first);
    h.add(1, "progress", json!({"node":"review","round":2}));
    h.expect("review", first);
    let old = h.snapshot()["cards"][0].clone();
    for _ in 0..32 {
        h.add(1, "usage", json!({"input_tokens":4}));
    }
    h.add(1, "progress", json!({"node":"worker_checkpoint"}));
    let after = h.snapshot()["cards"][0].clone();
    assert_eq!(old["phase_since"], after["phase_since"]);
    assert_eq!(after["phase"], "review");
    assert_eq!(after["review_round"], 2);
    assert_eq!(after["dispatch_pane"], "w1:p1");
    h.add(1, "progress", json!({"node":"rework","round":2}));
    h.expect("rework", first);
    h.add(1, "ack", json!({"result":"done"}));
    h.expect("inbox", first);
    let attempt = h.add(1, "returned", json!({}));
    h.expect("returned", attempt);
    for stamp in [json!(first), json!("7"), Value::Null] {
        h.add(
            1,
            "progress",
            json!({"node":"review","round":4,"attempt_seq":stamp}),
        );
        h.add(1, "progress", json!({"node":"claimed","attempt_seq":stamp}));
    }
    h.expect("returned", attempt);
    let back = h.snapshot()["cards"][0].clone();
    assert_eq!(back["action_seq"], attempt);
    assert_eq!(back["claimed"], false);
    assert_eq!(back["review_count"], 1);
    assert!(
        back["claimed_at"].is_null()
            && back["review_round"].is_null()
            && back["checkpoint_seq"].is_null()
    );
    h.add(
        1,
        "progress",
        json!({"node":"claimed","attempt_seq":attempt}),
    );
    h.expect("rework", attempt);
    h.add(1, "snoozed", json!({"text":"至 2099-12-31"}));
    h.expect("snoozed", attempt);
    h.add(1, "ack", json!({"result":"blocked"}));
    h.expect("blocked", attempt);
    h.add(1, "accepted", json!({}));
    h.expect("accepted", attempt);
    h.add(1, "voided", json!({}));
    h.expect("voided", attempt);
}

#[test]
fn count_full_population_and_keep_inner_rework_separate() {
    let h = Hub::new();
    for n in 1..=52 {
        h.add(n, "dispatched", json!({}));
        if n == 1 {
            h.add(n, "progress", json!({"node":"claimed"}));
            for round in [1, 2] {
                for node in ["review", "rework"] {
                    h.add(n, "progress", json!({"node":node,"round":round}));
                }
            }
            h.add(n, "usage", json!({"cost_usd":0.0}));
        }
        h.add(n, "usage", json!({"seconds":12}));
        h.add(n, "accepted", json!({}));
    }
    let s = h.snapshot();
    assert_eq!(s["cards"].as_array().unwrap().len(), 50);
    assert_eq!(s["counts"]["phases"]["accepted"], 52);
    assert_eq!(s["counts"]["settled_by_unit"]["m01"], 52);
    let m = &s["metrics"]["summary"];
    for (field, value) in [
        ("claimed_cards", 1),
        ("review_cards", 1),
        ("review_events", 2),
        ("rework_events", 2),
        ("rework_cards", 1),
        ("first_pass", 52),
        ("returns", 0),
    ] {
        assert_eq!(m[field], value, "{field}");
    }
    assert_eq!(m["usage"]["cost_reports"], 1);
    assert_eq!(m["usage"]["reports"], 53);
}
