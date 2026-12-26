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

impl Hub {
    fn reconcile(&self, state: &Value, output: &str) -> Output {
        fs::write(self.dir.path().join("local"), state.to_string()).unwrap();
        self.call(
            &[
                "remote",
                "inbox",
                "--reconcile",
                "local",
                "--write-state",
                output,
            ],
            "",
        )
    }
}

#[test]
fn reconnect_is_read_only_and_resumes_the_exact_claim() {
    let h = Hub::new();
    let u = pool("m01", 1);
    let mut local = state("m01");
    h.beat(&u, local.clone());
    h.config(json!([u]));
    ok(h.dispatch("m01", "private title", &[]));
    let plan = ok(h.reconcile(&local, "next"));
    assert_eq!(plan["cards"][0]["action"], "waiting");
    assert_eq!(plan["synced_seq"], 1);
    assert!(!plan.to_string().contains("private"));
    assert!(!plan.to_string().contains("do the job"));
    assert!(!plan.to_string().contains("next"));
    let committed = fs::read(h.dir.path().join("next")).unwrap();
    let fail = h.reconcile(&local, "next");
    assert_eq!(fail.status.code(), Some(4));
    assert_eq!(fs::read(h.dir.path().join("next")).unwrap(), committed);
    let claim = h.call(
        &["remote", "progress", "1", "claimed", "--attempt-seq", "1"],
        "",
    );
    assert!(
        claim.status.success(),
        "{}",
        String::from_utf8_lossy(&claim.stderr)
    );
    h.add(
        1,
        "progress",
        json!({"node":"worker_checkpoint","attempt_seq":1,"text":"private checkpoint"}),
    );
    h.add(
        1,
        "progress",
        json!({"node":"review","attempt_seq":1,"round":1}),
    );
    local["synced_seq"] = json!(2);
    local["holders"] = json!([{"pane":"w1:p1","number":1,"attempt_seq":1}]);
    h.beat(&u, local.clone());
    let plan = ok(h.reconcile(&local, "after"));
    assert_eq!(plan["clean"], true);
    let card = &plan["cards"][0];
    assert_eq!(card["action"], "resume");
    assert_eq!(card["phase"], "review");
    assert_eq!(card["checkpoint_seq"], 3);
    assert!(!plan.to_string().contains("private"));
    let saved: Value =
        serde_json::from_slice(&fs::read(h.dir.path().join("after")).unwrap()).unwrap();
    assert_eq!(saved["synced_seq"], 4);
    assert_eq!(saved["holders"], local["holders"]);
    assert_eq!(h.log().read().unwrap().len(), 4);
    // A return starts a new attempt and must not resume the earlier holder.
    h.add(1, "ack", json!({"result":"done","attempt_seq":1}));
    h.add(1, "returned", json!({"text":"try again"}));
    let stale = h.reconcile(&saved, "no");
    assert_eq!(stale.status.code(), Some(3));
    let plan: Value = serde_json::from_slice(&stale.stdout).unwrap();
    assert_eq!(plan["cards"][0]["action"], "needs_review");
    assert_eq!(plan["synced_seq"], 4);
    assert_eq!(h.log().read().unwrap().len(), 6);
    assert!(!h.dir.path().join("no").exists());
}

#[test]
fn recovery_blocks_conflicting_holders_missing_config_and_lost_links() {
    let h = Hub::new();
    let u = pool("m01", 1);
    let mut stale = state("m01");
    h.config(json!([u]));
    h.beat(&u, stale.clone());
    ok(h.dispatch("m01", "private card", &[]));
    stale["synced_seq"] = json!(1);
    stale["holders"] = json!([{"pane":"w1:p1","number":1,"attempt_seq":1}]);
    h.beat(&u, stale.clone());
    let inbox = ok(h.call(&["remote", "inbox"], ""));
    assert_eq!(inbox["items"], json!([]));
    assert_eq!(inbox["manual_review"][0]["number"], 1);
    assert!(!inbox.to_string().contains("private card"));
    assert_eq!(h.reconcile(&stale, "no").status.code(), Some(3));
    let mut local = state("m01");
    h.beat(&u, local.clone());
    local["synced_seq"] = json!(12);
    assert_eq!(h.reconcile(&local, "no").status.code(), Some(3));
    local["synced_seq"] = json!(1);
    local["generation"] = json!(8);
    assert_eq!(h.reconcile(&local, "no").status.code(), Some(3));
    fs::remove_file(h.dir.path().join("events/capacity.json")).unwrap();
    let inbox = ok(h.call(&["remote", "inbox"], ""));
    assert_eq!(inbox["manual_review"][0]["number"], 1);
    assert_eq!(h.reconcile(&local, "no").status.code(), Some(4));
    assert_eq!(h.reconcile(&state("m02"), "no").status.code(), Some(2));
    assert_eq!(h.log().read().unwrap().len(), 1);
    assert!(!h.dir.path().join("no").exists());
}

#[test]
#[cfg(unix)]
fn recovery_connection_loss_keeps_local_state() {
    use std::os::unix::fs::PermissionsExt;
    let h = Hub::new();
    let ssh = h.dir.path().join("offline");
    fs::write(&ssh, "#!/bin/sh\nexit 255\n").unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let input = h.dir.path().join("local");
    let before = state("m01").to_string();
    fs::write(&input, &before).unwrap();
    let o = h
        .cmd()
        .env("OLP_HUB", "test.invalid")
        .env("OLP_SSH", ssh)
        .args([
            "remote",
            "inbox",
            "--reconcile",
            "local",
            "--write-state",
            "after",
        ])
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(fs::read_to_string(input).unwrap(), before);
    assert!(!h.dir.path().join("after").exists());
}

#[test]
fn reused_sequences_cannot_resume_a_different_log() {
    let u = pool("m01", 2);
    let new_hub = |title: &str| {
        let h = Hub::new();
        h.beat(&u, state("m01"));
        h.config(json!([u]));
        ok(h.dispatch("m01", title, &[]));
        h
    };
    let original = new_hub("original");
    let other = new_hub("other");
    ok(original.reconcile(&state("m01"), "cursor"));
    let s: Value =
        serde_json::from_slice(&fs::read(original.dir.path().join("cursor")).unwrap()).unwrap();
    assert_eq!(s["anchor"].as_str().unwrap().len(), 64);
    original.beat(&u, s.clone());
    ok(original.reconcile(&s, "cursor2"));
    other.beat(&u, s.clone());
    assert_eq!(other.reconcile(&s, "no").status.code(), Some(3));
    refused(other.dispatch("auto", "stale", &[]), "cursor_mismatch");
    assert!(!other.dir.path().join("no").exists());
}

#[test]
fn dispatch_outbox_is_redacted_nonblocking_and_never_controls_placement() {
    let h = Hub::new();
    let u = pool("m01", 3);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    let flags = ["--shadow-outbox", "samples.jsonl"];
    let first = ok(h.dispatch("auto", "must stay private", &flags));
    assert_eq!(first["pane"], "w1:p1");
    let p = h.dir.path().join("samples.jsonl");
    let text = fs::read_to_string(&p).unwrap();
    assert!(!text.contains("private"));
    assert!(!text.contains("do the job"));
    let row: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(row["facts"]["title"], "");
    assert_eq!(row["facts"]["candidates"][0]["capacity"]["free_panes"], 3);
    assert_eq!(row["builtin"]["unit"], "m01");
    assert_eq!(row["applied"], "builtin");
    // Even in the face of an occupied consumer lock or unsafe destination
    // a new eligible card is still admitted. Retry keys don't add samples.
    let lock = fs::File::open(&p).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    assert_eq!(
        ok(h.dispatch("auto", "must stay private", &flags))["created"],
        false
    );
    assert_eq!(ok(h.dispatch("auto", "second", &flags))["pane"], "w1:p2");
    assert_eq!(fs::read_to_string(&p).unwrap(), text);
    drop(lock);
    let bad = h.dir.path().join("target.jsonl");
    fs::create_dir(&bad).unwrap();
    assert_eq!(
        ok(h.dispatch("auto", "third", &["--shadow-outbox", "target.jsonl"]))["pane"],
        "w1:p3"
    );
    assert_eq!(h.log().read().unwrap().len(), 3);
    refused(
        h.dispatch(
            "auto",
            "bad",
            &["--shadow-outbox", "samples.jsonl", "--policy", "false"],
        ),
        "内置",
    );
}

#[test]
fn shadow_outbox_only_appends_to_its_own_complete_rows() {
    let h = Hub::new();
    let u = pool("m01", 4);
    h.beat(&u, state("m01"));
    h.config(json!([u]));
    let p = h.dir.path().join("samples.jsonl");
    let flags = ["--shadow-outbox", "samples.jsonl"];
    ok(h.dispatch("auto", "one", &flags));
    ok(h.dispatch("auto", "two", &flags));
    assert_eq!(fs::read_to_string(&p).unwrap().lines().count(), 2);
    fs::write(&p, b"{\"seq\":1}\n").unwrap();
    ok(h.dispatch("auto", "three", &flags));
    assert_eq!(fs::read(&p).unwrap(), b"{\"seq\":1}\n");
    fs::write(
        &p,
        b"{\"mode\":\"shadow\",\"hook\":\"dispatch\",\"schema\":1}",
    )
    .unwrap();
    ok(h.dispatch("auto", "four", &flags));
    assert_eq!(
        fs::read(&p).unwrap(),
        b"{\"mode\":\"shadow\",\"hook\":\"dispatch\",\"schema\":1}"
    );
}

impl Hub {
    fn adaptive(&self, units: Value) {
        self.configure(json!({"version":1,"strategy":"least_loaded","units":units}));
    }
}

#[test]
fn adaptive_selection_normalizes_pressure_and_rotates_free_panes() {
    let h = Hub::new();
    let (a, b) = (pool("m01", 2), pool("m02", 4));
    h.beat(&a, state("m01"));
    h.beat(&b, state("m02"));
    h.adaptive(json!([a, b]));
    let d = |title| ok(h.dispatch("auto", title, &["--shadow-outbox", "facts.jsonl"]));
    let first = d("one");
    assert_eq!(first["unit"], "m01");
    let second = d("two");
    assert_eq!(second["unit"], "m02");
    let third = d("three");
    assert_eq!(third["unit"], "m02"); // one of four vs one of two
    assert_eq!(third["pane"], "w1:p2");
    let trace = fs::read_to_string(h.dir.path().join("facts.jsonl")).unwrap();
    let sample: Value = serde_json::from_str(trace.lines().last().unwrap()).unwrap();
    for (i, amount) in [(0, 5000), (1, 2500)] {
        assert_eq!(
            sample["facts"]["candidates"][i]["capacity"]["load"]["pressure_bps"],
            amount
        );
    }
    assert_eq!(d("four")["unit"], "m01"); // equal pressure, older grant
    let again = d("three");
    assert_eq!(again["number"], third["number"]);
    assert_eq!(again["pane"], third["pane"]);
    assert_eq!(again["created"], false);
    let single = Hub::new();
    single.adaptive(json!([a]));
    single.beat(&a, state("m01"));
    assert_eq!(ok(single.dispatch("auto", "first", &[]))["pane"], "w1:p1");
    single.add(1, "accepted", json!({}));
    assert_eq!(ok(single.dispatch("auto", "second", &[]))["pane"], "w1:p2");
}

#[test]
fn adaptive_ranking_sees_unreserved_busy_panes_and_review_pressure() {
    let h = Hub::new();
    let a = pool("m01", 3);
    let b = pool("m02", 3);
    h.adaptive(json!([a, b]));
    let mut busy = a.clone();
    busy["panes"][1]["status"] = json!("working");
    h.beat(&busy, state("m01"));
    h.beat(&b, state("m02"));
    assert_eq!(ok(h.dispatch("auto", "first", &[]))["unit"], "m02");
    h.beat(&a, state("m01"));
    assert_eq!(ok(h.dispatch("auto", "second", &[]))["unit"], "m01");
    h.log()
        .append(Draft {
            card: Some(1),
            unit: Some("m02".into()),
            actor: "fixture".to_string(),
            kind: "progress".to_owned(),
            data: json!({"attempt_seq":1,"node":"review","round":1}),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ok(h.dispatch("auto", "third", &[]))["unit"], "m01");
    // Alphabetical remains the default in the absence of an explicit choice.
    h.config(json!([a, b]));
    assert_eq!(ok(h.dispatch("auto", "fourth", &[]))["unit"], "m01");
}

#[test]
fn external_pane_preference_must_be_eligible_and_revalidated() {
    let h = Hub::new();
    let u = pool("m01", 3);
    h.adaptive(json!([u]));
    h.beat(&u, state("m01"));
    fs::write(
        h.dir.path().join("pick.py"),
        r#"import json,sys
f=json.load(sys.stdin)
if sys.argv[1]=='race':
    s=json.load(open('events/capacity.json'))
    s['units'][0]['panes'][0]['kind']='other'
    json.dump(s,open('events/capacity.json','w'))
print(json.dumps({'unit':'m01','pane':'w1:p1' if sys.argv[1]=='race' else 'w1:p2'}))"#,
    )
    .unwrap();
    let p = "python3 pick.py second";
    assert_eq!(
        ok(h.dispatch("auto", "choice", &["--policy", p, "--strict-policy"]))["pane"],
        "w1:p2"
    );
    refused(
        h.dispatch(
            "auto",
            "other",
            &["--policy", p, "--strict-policy", "--allow-busy"],
        ),
        "窗格",
    );
    assert_eq!(h.log().read().unwrap().len(), 1);
    let attempt = h.dispatch(
        "auto",
        "race",
        &["--policy", "python3 pick.py race", "--strict-policy"],
    );
    assert!(!attempt.status.success());
    assert_eq!(h.log().read().unwrap().len(), 1);
    h.adaptive(json!([u]));
    // Invalid preference in ordinary mode follows the verified built-in route.
    assert_eq!(
        ok(h.dispatch("auto", "other", &["--policy", p]))["pane"],
        "w1:p1"
    );
}

#[test]
fn a_busy_neighbor_does_not_hide_a_stall_and_stale_holders_are_unknown() {
    let h = Hub::new();
    let u = pool("m01", 2);
    h.adaptive(json!([u]));
    h.beat(&u, state("m01"));
    ok(h.dispatch("auto", "test", &[]));
    let quiet = || {
        ok(h.call(
            &[
                "board", "stall", "events", "--peek", "--json", "--quiet", "0",
            ],
            "",
        ))
    };
    let mut observed = u.clone();
    observed["panes"][1]["status"] = json!("working");
    h.beat(&observed, state("m01"));
    let r = quiet();
    assert_eq!(r["stalled"], true, "{r}");
    assert_eq!(r["alerts"][0]["phase"], "waiting");
    assert_eq!(r["alerts"][0]["ownership"]["confirmed"], false);
    h.add(1, "progress", json!({"node":"claimed","attempt_seq":1}));
    let mut local = state("m01");
    local["synced_seq"] = json!(2);
    local["holders"] = json!([{"pane":"w1:p1","number":1,"attempt_seq":1}]);
    h.beat(&observed, local.clone());
    let r = quiet();
    assert_eq!(r["alerts"][0]["ownership"]["holders"][0]["pane"], "w1:p1");
    assert_eq!(r["alerts"][0]["ownership"]["working"], false);
    observed["panes"][0]["status"] = json!("working");
    h.beat(&observed, local);
    assert_eq!(quiet()["stalled"], false);
    let path = h.dir.path().join("units/heartbeat/m01.json");
    let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    raw["received_at"] = json!(1);
    fs::write(path, raw.to_string()).unwrap();
    let v = &h.status()["units"]["m01"];
    assert_eq!(v["panes"][0]["status"], "unknown");
    assert_eq!(v["telemetry_known"], false);
    assert_eq!(v["panes"][0]["reserved"]["number"], 1);
    let alert = &quiet()["alerts"][0];
    assert_eq!(alert["telemetry_unknown"], true);
    assert_eq!(alert["phase"], "claimed");
    assert_eq!(alert["ownership"]["holders"], json!([]));
}
