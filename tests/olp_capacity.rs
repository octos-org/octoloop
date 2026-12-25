#[path = "support/olp_env.rs"]
mod olp_env;

use octoloop::olp::log::{Draft, Log};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

struct Hub {
    dir: tempfile::TempDir,
}
fn ok(o: Output) -> Value {
    assert!(
        o.status.success(),
        "{:?}: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).unwrap()
}
fn refused(o: Output, needle: &str) {
    let msg = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && msg.contains(needle),
        "expected {needle}: {msg} {}",
        String::from_utf8_lossy(&o.stdout)
    );
}
fn host(n: usize) -> Value {
    json!({"role":"host","kind":"codex","pane":format!("w1:p{n}")})
}
fn pool(unit: &str, n: usize) -> Value {
    json!({"unit":unit,"max_active":n,"generation":7,"tools":["cargo"],"lease_seconds":3600,
           "panes":(1..=n).map(host).collect::<Vec<_>>()})
}
fn state(unit: &str) -> Value {
    json!({"unit":unit,"generation":7,"synced_seq":0,"holders":[]})
}

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("events")).unwrap();
        Self { dir }
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_octoloop"));
        c.current_dir(self.dir.path())
            .arg("olp")
            .env("HOME", self.dir.path())
            .env("OLP_UNITS_DIR", self.dir.path().join("units"))
            .env("OLP_HUB", "local")
            .env("OLP_UNIT_ID", "m01")
            .env("OLP_STORE", "log")
            .env("OLP_LOG", self.dir.path().join("events"));
        c
    }
    fn call(&self, argv: &[&str], text: &str) -> Output {
        let mut c = self
            .cmd()
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = c.stdin.take().unwrap().write_all(text.as_bytes());
        c.wait_with_output().unwrap()
    }
    fn dispatch(&self, unit: &str, title: &str, extra: &[&str]) -> Output {
        let mut args = vec![
            "card", "dispatch", unit, "--log", "events", "--title", title, "--json",
        ];
        args.extend_from_slice(extra);
        self.call(&args, "do the job")
    }
    fn beat(&self, pool: &Value, pane_state: Value) {
        let name = pool["unit"].as_str().unwrap();
        let host = format!("host-{name}");
        let mac = format!("aa:bb:cc:dd:ee:{:02x}", name.as_bytes()[name.len() - 1]);
        if !self
            .dir
            .path()
            .join(format!("units/heartbeat/{name}.json"))
            .exists()
        {
            let o = self.call(
                &["unit", "register", name, "--hostname", &host, "--mac", &mac],
                "",
            );
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let agents:Vec<_>=pool["panes"].as_array().unwrap().iter().map(|p|json!({
            "kind":p["kind"],"pane":p["pane"],"status":p["status"].as_str().unwrap_or("idle")
        })).collect();
        let b = json!({"v":1,"unit":name,"hostname":host,"macs":[mac],"permission":"full",
            "sent_at":chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "nonce":format!("b{}",NEXT.fetch_add(1,Ordering::Relaxed)),
            "checks":[{"name":"agent","ok":true},{"name":"disk","ok":true},{"name":"full","ok":true}],
            "agents":agents,"pane_state":pane_state,
            "reviewers":[{"kind":"codex","installed":true,"logged_in":true},{"kind":"agy","installed":true,"logged_in":true}]
        });
        let o = self.call(&["unit", "receive"], &b.to_string());
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    fn config(&self, units: Value) {
        self.configure(json!({"version":1,"units":units}));
    }
    fn configure(&self, v: Value) {
        fs::write(self.dir.path().join("events/capacity.json"), v.to_string()).unwrap();
    }
    fn log(&self) -> Log {
        Log::at(self.dir.path().join("events"))
    }
    fn status(&self) -> Value {
        ok(self.call(&["unit", "status", "--log", "events", "--json"], ""))["capacity"].clone()
    }
    fn add(&self, card: u64, kind: &str, data: Value) -> u64 {
        self.log()
            .append(Draft {
                card: Some(card),
                kind: kind.to_owned(),
                unit: Some("m01".to_owned()),
                data,
                actor: "fixture".to_owned(),
                ..Default::default()
            })
            .unwrap()
            .0
            .seq
    }
}

#[test]
fn capacity_is_exclusive_under_competing_writers_and_key_retries() {
    let h = std::sync::Arc::new(Hub::new());
    let u = pool("m01", 2);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    let a = ok(h.dispatch("auto", "first", &["--require-tool", "cargo"]));
    assert_eq!(a["pane"], "w1:p1");
    let again = ok(h.dispatch("auto", "first", &["--require-tool", "cargo"]));
    assert_eq!(again["pane"], "w1:p1");
    assert_eq!(again["created"], false);
    refused(
        h.dispatch("m01", "fixed", &["--allow-busy", "--pane", "w1:p1"]),
        "pane",
    );
    refused(
        h.dispatch("auto", "tools", &["--require-tool", "kicad"]),
        "missing_tools",
    );
    refused(h.dispatch("auto", "skip", &["--skip-health"]), "不能跳过");
    let workers: Vec<_> = (0..6)
        .map(|n| {
            let x = h.clone();
            std::thread::spawn(move || x.dispatch("auto", &format!("job{n}"), &["--allow-busy"]))
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.status.success()).count(), 1);
    let events = h.log().read().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].data["pane"], "w1:p2");
    assert_eq!(events[1].data["allocation"]["generation"], 7);
    refused(h.dispatch("m01", "third", &["--allow-busy"]), "unit_limit");
    h.add(1, "ack", json!({"result":"done"}));
    assert_eq!(h.status()["backlog"]["outer"], 1);
    refused(h.dispatch("m01", "third", &["--allow-busy"]), "unit_limit");
    h.add(1, "accepted", json!({}));
    assert_eq!(ok(h.dispatch("m01", "third", &[]))["pane"], "w1:p1");
}

#[test]
fn inner_review_backlog_and_pane_generation_are_hard_gates() {
    let h = Hub::new();
    let mut u = pool("m01", 2);
    u["review_backlog_max"] = json!(1);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    let first = ok(h.dispatch("m01", "initial", &[]));
    h.add(
        1,
        "progress",
        json!({"node":"review","round":1,"attempt_seq":first["attempt_seq"]}),
    );
    assert_eq!(h.status()["backlog"]["review"], 1);
    assert_eq!(h.status()["backlog"]["outer"], 0);
    refused(
        h.dispatch("auto", "blocked", &["--allow-backlog", "--allow-busy"]),
        "review_limit",
    );
    h.add(1, "progress", json!({"node":"rework","round":1}));
    let mut wrong = state("m01");
    wrong["generation"] = json!(8);
    h.beat(&u, wrong);
    refused(h.dispatch("m01", "blocked", &[]), "generation_unconfirmed");
    let mut conflict = state("m01");
    conflict["synced_seq"] = json!(2);
    conflict["holders"] = json!([{"pane":"w1:p2","number":1,"attempt_seq":1}]);
    h.beat(&u, conflict);
    refused(h.dispatch("auto", "blocked", &[]), "holder_mismatch");
    h.beat(&u, state("m01"));
    assert_eq!(ok(h.dispatch("auto", "second", &[]))["pane"], "w1:p2");
    fs::remove_file(h.dir.path().join("events/capacity.json")).unwrap();
    refused(
        h.dispatch("auto", "unsafe", &["--allow-busy"]),
        "恢复 capacity.json",
    );
}

#[test]
fn role_capacity_requires_matching_live_idle_panes() {
    let h = Hub::new();
    let mut u = pool("m01", 2);
    u["panes"] = json!([{"role":"implement","kind":"codex","pane":"w1:p1"},
                      {"role":"implement","kind":"codex","pane":"w1:p2"},
                      {"role":"review","kind":"agy","pane":"w1:p3"}]);
    h.config(json!([u]));
    let role = ["--impl", "codex", "--review", "agy"];
    let mut busy = u.clone();
    busy["panes"][2]["status"] = json!("working");
    h.beat(&busy, state("m01"));
    refused(h.dispatch("auto", "wrong", &role), "no_review_pane");
    h.beat(&u, state("m01"));
    assert_eq!(ok(h.dispatch("auto", "roles", &role))["pane"], "w1:p1");
    let log = h.log().read().unwrap();
    assert_eq!(log[0].data["allocation"]["slots"][1]["pane"], "w1:p3");
    refused(h.dispatch("auto", "no reviewer", &role), "no_review_pane");
    let mut bad = pool("m01", 2);
    bad["panes"][1] = host(1);
    h.config(json!([bad]));
    refused(h.dispatch("auto", "duplicated", &[]), "无效");
}

#[test]
fn pull_reserves_distinct_panes_but_retains_project_and_dag_gates() {
    let h = Hub::new();
    let u = pool("m01", 3);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    ok(h.call(
        &[
            "task",
            "configure",
            "--mode",
            "auto",
            "--max-active",
            "2",
            "--log",
            "events",
        ],
        "",
    ));
    for (id, priority, tool, deps) in [
        ("a", 2, "cargo", vec![]),
        ("b", 3, "cargo", vec![]),
        ("c", 1, "cargo", vec![]),
        ("d", 4, "kicad", vec![]),
        ("e", 5, "cargo", vec!["a"]),
    ] {
        let plan = json!({"id":id,"unit":"auto","title":id,"body":"example","priority":priority,
        "require_tools":[tool],"depends_on":deps});
        fs::write(h.dir.path().join("plan"), plan.to_string()).unwrap();
        ok(h.call(&["task", "add", "--log", "events", "--plan", "plan"], ""));
    }
    let preview = ["task", "pull", "--log", "events", "--limit", "8"];
    let dry = ok(h.call(&preview, ""));
    assert_eq!(h.log().read().unwrap().len(), 6);
    let live = ok(h.call(&[&preview[..], &["--apply"]].concat(), ""));
    for result in [&dry, &live] {
        assert_eq!(result["selected"].as_array().unwrap().len(), 2, "{result}");
        assert_eq!(result["selected"][0]["id"], "b");
        assert_eq!(result["selected"][0]["pane"], "w1:p1");
        assert_eq!(result["selected"][1]["id"], "a");
        assert_eq!(result["selected"][1]["pane"], "w1:p2");
        assert!(result["blocked"].to_string().contains("missing_tools"));
        assert_eq!(result["blocked"][0]["waiting_for"], json!(["a"]));
    }
    assert_eq!(h.status()["units"]["m01"]["open"], 2);
    refused(
        h.dispatch("m01", "overflow", &["--allow-busy"]),
        "max-active",
    );
}

#[test]
fn a_policy_result_cannot_outlive_the_offer() {
    let h = Hub::new();
    let u = pool("m01", 2);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    fs::write(
        h.dir.path().join("roll.sh"),
        r#"cat >/dev/null
mv new.json events/capacity.json
echo '{"unit":"m01"}'
"#,
    )
    .unwrap();
    let mut changed = u.clone();
    changed["panes"][0] = host(4);
    fs::write(
        h.dir.path().join("new.json"),
        json!({"version":1,"units":[changed]}).to_string(),
    )
    .unwrap();
    refused(
        h.dispatch("auto", "race", &["--policy", "sh roll.sh"]),
        "窗格占用或代次已变化",
    );
    assert!(h.log().read().unwrap().is_empty());
    assert_eq!(ok(h.dispatch("auto", "race", &[]))["pane"], "w1:p2");
}

#[test]
fn idle_expiry_and_missing_panes_never_free_slots() {
    let h = Hub::new();
    let mut u = pool("m01", 2);
    u["lease_seconds"] = json!(1);
    h.config(json!([u]));
    h.beat(&u, state("m01"));
    ok(h.dispatch("auto", "one", &[]));
    let mut report = state("m01");
    report["synced_seq"] = json!(1);
    report["holders"] = json!([{"pane":"w1:p1","number":1,"attempt_seq":1}]);
    let mut partial = u.clone();
    partial["panes"] = json!([host(2)]);
    h.beat(&partial, report.clone());
    refused(h.dispatch("auto", "two", &[]), "reserved_pane_unconfirmed");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    h.beat(&u, report);
    let view = &h.status()["units"]["m01"];
    assert_eq!(view["panes"][0]["expired"], true);
    assert_eq!(view["panes"][0]["reserved"]["number"], 1);
    refused(h.dispatch("auto", "two", &[]), "reconcile_expired");
    h.add(1, "progress", json!({"node":"claimed","attempt_seq":1}));
    assert_eq!(ok(h.dispatch("auto", "two", &[]))["pane"], "w1:p2");
}
