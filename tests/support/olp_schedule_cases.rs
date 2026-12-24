//! Real Hub CLI, synthetic heartbeats, isolated Git repositories and
//! throw-away signing keys. No external unit, model, terminal or device.
use super::{BIN, DISPATCH, Site, UNTIL};
use serde_json::{Value, json};
use std::process::Stdio;

const APPLY: &[&str] = &["task", "pull", "--apply", "--log", "log", "--limit", "10"];
const PREVIEW: &[&str] = &["task", "pull", "--log", "log", "--limit", "10"];
const ADD: &[&str] = &["task", "add", "--log", "log", "--plan", "plan"];
const ACCEPT: &[&str] = &["card", "accept", "1", "reviewed", "--log", "log"];
const PROMOTE: &[&str] = &[
    "repo", "promote", "1", "--repo", "hub.git", "--board", "log", "--remote", "github",
];

fn plan(id: &str, unit: &str, parents: &[&str], priority: u16) -> Value {
    json!({"id":id,"unit":unit,"title":id,"body":"test only","depends_on":parents,"priority":priority})
}

impl Site {
    pub(super) fn status(&self, id: &str) -> Value {
        self.json(&["task", "status", id, "--log", "log"])["tasks"][0].clone()
    }
    pub(super) fn assign(&self, id: &str) -> String {
        self.json(&["task", "dispatch", id, "--log", "log"])["attempt_seq"].to_string()
    }
    pub(super) fn done(&self, n: &str, a: &str) {
        self.ok(&[
            "card",
            "ack",
            n,
            "done",
            "tested",
            "--attempt-seq",
            a,
            "--log",
            "log",
        ]);
    }
    fn configure(&self, cap: &str) -> Value {
        self.json(&[
            "task",
            "configure",
            "--mode",
            "auto",
            "--max-active",
            cap,
            "--log",
            "log",
        ])
    }
    pub(super) fn compact(&self) -> Value {
        self.json(&[
            "log",
            "compact",
            "log",
            "--keep-days",
            "0",
            "--keep",
            "0",
            "--json",
        ])
    }
}

#[test]
fn dag_registration_forbids_forward_edges_duplicates_and_mutations() {
    let s = Site::new();
    for (p, code) in [
        (plan("a", "m07", &["a"], 0), 2),
        (plan("a", "m07", &["b"], 1), 5),
        (plan("a", "m07", &["b", "b"], 1), 2),
    ] {
        s.write("plan", p.to_string());
        s.run(ADD, "", &[], code);
    }
    let first = s.add(plan("a", "auto", &[], 0));
    let again = s.add(plan("a", "auto", &[], 0));
    assert_eq!(first["seq"], again["seq"]);
    assert_eq!(again["created"], false);
    s.add(plan("b", "m07", &["a"], 1));
    s.write("plan", plan("a", "auto", &["b"], 0).to_string());
    s.run(ADD, "", &[], 5);
    let mut bad = plan("c", "m07", &["a"], 0);
    bad["required_evidence"] = json!(["host", "host"]);
    s.write("plan", bad.to_string());
    s.run(ADD, "", &[], 2);
    assert_eq!(s.status("b")["waiting_for"], json!(["a"]));
}

#[test]
fn dag_needs_an_accepted_current_attempt_and_preserves_void_through_compaction() {
    let s = Site::new();
    s.unit("m07");
    s.unit("m08");
    s.add(plan("a", "m07", &[], 1));
    s.add(plan("b", "m08", &["a"], 0));
    s.add(plan("c", "m08", &[], 1));
    s.add(plan("d", "m07", &["c"], 0));
    let a = s.assign("a");
    let b = ["task", "dispatch", "b", "--log", "log"];
    s.run(&b, "", &[], 1);
    s.run(ACCEPT, "", &[], 1);
    s.done("1", &a);
    assert_eq!(s.status("a")["state"], "awaiting_review");
    s.run(&b, "", &[], 1);
    s.ok(ACCEPT);
    assert_eq!(s.status("b")["state"], "pending");
    s.ok(&["card", "return", "1", "redo", "--log", "log"]);
    s.run(&b, "", &[], 1);
    let returned = s.status("a");
    assert_eq!(returned["state"], "returned");
    assert_ne!(returned["attempt_seq"].to_string(), a);
    s.done("1", &returned["attempt_seq"].to_string());
    s.ok(ACCEPT);
    s.assign("c");
    s.ok(&["card", "void", "2", "cancelled", "--log", "log"]);
    assert_eq!(s.compact()["cards_archived"], json!([1, 2]));
    assert_eq!(s.status("a")["satisfies_dependencies"], true);
    assert_eq!(s.status("c")["state"], "voided");
    assert_eq!(s.status("d")["waiting_for"], json!(["c"]));
    assert_eq!(s.json(&b)["number"], 3);
    assert_eq!(s.json(&b)["created"], false);
}

#[test]
fn upstream_withdrawal_blocks_descendants_including_already_delivered_work() {
    let s = Site::new();
    s.unit("m07");
    for (id, deps) in [
        ("a", vec![]),
        ("b", vec!["a"]),
        ("c", vec!["b"]),
        ("d", vec!["c"]),
    ] {
        s.add(plan(id, "m07", &deps, 1));
    }
    for (id, n) in [("a", "1"), ("b", "2"), ("c", "3")] {
        s.done(n, &s.assign(id));
        if id != "c" {
            s.ok(&["card", "accept", n, "ok", "--log", "log"]);
        }
    }
    s.compact();
    assert_eq!(s.status("b")["satisfies_dependencies"], true);
    s.ok(&[
        "approval", "revoke", "a", "--log", "log", "--reason", "recalled",
    ]);
    s.compact();
    assert_eq!(s.status("b")["state"], "accepted");
    assert_eq!(s.status("b")["satisfies_dependencies"], false);
    assert_eq!(s.status("c")["waiting_for"], json!(["b"]));
    s.run(&["card", "accept", "3", "ok", "--log", "log"], "", &[], 1);
    assert_eq!(s.status("d")["state"], "waiting");
}

#[test]
fn preview_ranks_by_priority_then_immediate_unlocks_then_fifo_without_side_effects() {
    let s = Site::new();
    for u in ["m07", "m08", "m09"] {
        s.unit(u);
    }
    s.add(plan("z-first", "m07", &[], 1));
    s.add(plan("a-later", "m07", &[], 1));
    s.add(plan("gate", "m08", &[], 1));
    s.add(plan("leaf", "auto", &["gate"], 100));
    s.add(plan("diamond", "auto", &["gate", "z-first"], 0));
    s.add(plan("urgent", "auto", &[], 3));
    let before = s.json(&["task", "status", "--log", "log"]);
    let out = s.run(
        PREVIEW,
        "",
        &[
            ("OLP_DISPATCH_POLICY", "touch called"),
            ("OLP_DISPATCH_SAMPLES", "samples"),
        ],
        0,
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["dry_run"], true);
    assert_eq!(r["external_policy_skipped"], true);
    assert!(!s.path("called").exists() && !s.path("samples").exists());
    assert_eq!(r["selected"][0]["id"], "urgent");
    assert!(r["selected"][0]["attempt_seq"].is_null());
    assert_eq!(r["selected"][0]["proposed_number"], 1);
    assert_eq!(s.status("gate")["unlocks"], 1);
    assert_eq!(s.status("z-first")["unlocks"], 0);
    assert_eq!(s.json(&["task", "status", "--log", "log"]), before);
    s.run(APPLY, "", &[], 5);
    // Explicit units remove any dependence on auto selection tie breaking.
    let s = Site::new();
    for u in ["m07", "m08", "m09"] {
        s.unit(u);
    }
    for (id, unit) in [("z-first", "m07"), ("a-later", "m08"), ("gate", "m09")] {
        s.add(plan(id, unit, &[], 2));
    }
    s.add(plan("leaf", "m09", &["gate"], 100));
    s.add(plan("busy", "m08", &[], 1));
    let mut preview = PREVIEW.to_vec();
    preview.push("--dry-run");
    let v = s.json(&preview);
    let selected = |v: &Value| {
        v["selected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        selected(&v),
        [json!("gate"), json!("z-first"), json!("a-later")]
    );
    s.configure("3");
    assert_eq!(selected(&s.json(APPLY)), selected(&v));
    assert_eq!(s.json(APPLY)["selected"], json!([]));
}

#[test]
fn automatic_pull_skips_manual_tickets_unapproved_work_and_denied_agents() {
    let s = Site::new();
    s.init("marked");
    s.unit("m07");
    s.unit("m08");
    s.risk();
    let mut ticket = plan("once", "m08", &[], 8);
    ticket["go_once"] = json!(["device-permit"]);
    s.add(ticket);
    let mut denied = plan("denied", "m08", &[], 7);
    denied["impl"] = json!("agy");
    denied["review"] = json!(["codex"]);
    s.add(denied);
    s.add(plan("ordinary", "m08", &[], 0));
    s.configure("2");
    let out = s.run(APPLY, "", &[("OLP_DENY_AGENTS", "agy")], 0);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["selected"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["selected"][0]["id"], "ordinary");
    for id in ["once", "denied", "install"] {
        assert!(
            v["blocked"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == id),
            "{v}"
        );
        assert!(s.status(id)["card"].is_null());
    }
    s.authorize(&[]);
    let launched = s.json(APPLY);
    assert_eq!(launched["selected"][0]["id"], "install");
    assert_eq!(s.json(DISPATCH)["created"], false);
    assert_eq!(s.status("once")["state"], "pending");
}

#[test]
fn concurrent_auto_pull_and_direct_open_share_one_durable_capacity_limit() {
    let s = Site::new();
    s.unit("m07");
    s.unit("m08");
    s.add(plan("first", "m07", &[], 9));
    s.add(plan("second", "m08", &[], 0));
    s.run(
        &[
            "task",
            "configure",
            "--mode",
            "auto",
            "--max-active",
            "0",
            "--log",
            "log",
        ],
        "",
        &[],
        5,
    );
    let cfg = s.configure("1");
    assert_eq!(s.configure("1")["changed"], false);
    let mut jobs = vec![];
    for _ in 0..4 {
        jobs.push(
            s.cmd(BIN)
                .args(APPLY)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut total = 0;
    for child in jobs {
        let out = child.wait_with_output().unwrap();
        if out.status.code() == Some(75) {
            continue;
        }
        assert!(out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        total += v["selected"].as_array().unwrap().len();
    }
    assert_eq!(total, 1);
    assert_eq!(s.status("first")["card"], 1);
    let refused = s.run(
        &[
            "card",
            "open",
            "--unit",
            "m08",
            "--title",
            "extra",
            "--skip-health",
            "--allow-busy",
            "--allow-backlog",
            "--log",
            "log",
        ],
        "test",
        &[],
        1,
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("max-active"));
    s.done("1", &s.status("first")["attempt_seq"].to_string());
    assert_eq!(s.json(APPLY)["selected"], json!([]));
    s.ok(ACCEPT);
    s.compact();
    let v = s.json(APPLY);
    assert_eq!(v["selected"][0]["id"], "second");
    assert_eq!(v["scheduler"], cfg["scheduler"]);
    assert_eq!(s.status("first")["state"], "accepted");
}

fn attestation(name: &str) -> [&str; 6] {
    [
        "--evidence",
        name,
        "--artifact",
        "report",
        "--environment",
        "isolated-lab",
    ]
}
fn signed_plan(names: &[&str]) -> Value {
    let mut p = plan("install", "m07", &[], 0);
    p["required_evidence"] = json!(names);
    p
}
#[test]
fn evidence_is_scoped_to_named_environment_artifact_receipt_and_attempt() {
    let s = Site::new();
    s.init("marked");
    s.unit("m07");
    let mut p = signed_plan(&["host", "device"]);
    p["requires_human_approval"] = true.into();
    s.add(p);
    s.authorize(&[]);
    let attempt = s.assign("install");
    s.write("report", "host result");
    let refuse = |name: &str| {
        let mut args = vec![
            "approval",
            "challenge",
            "install",
            "--principal",
            "operator",
            "--expires-at",
            UNTIL,
            "--log",
            "log",
        ];
        args.extend(attestation(name));
        s.run(&args, "", &[], 5);
    };
    refuse("host");
    s.done("1", &attempt);
    refuse("unrequested");
    s.run(ACCEPT, "", &[], 1);
    s.write("report", "");
    refuse("host");
    s.write("report", "host result");
    let request = s.request(&attestation("host"));
    let data: Value = serde_json::from_str(&request).unwrap();
    let op = &data["operation"];
    assert_eq!(op["delivery"]["attempt_seq"].to_string(), attempt);
    assert_eq!(op["environment"], "isolated-lab");
    assert_eq!(op["artifact_sha256"].as_str().unwrap().len(), 64);
    s.sign(&request, "key");
    s.write("req", request.replace("isolated-lab", "other-lab"));
    s.record(5);
    s.write("req", &request);
    let stored: Value = serde_json::from_slice(&s.record(0).stdout).unwrap();
    assert_eq!(stored["attested"], true);
    assert!(stored.get("approved").is_none());
    s.run(ACCEPT, "", &[], 1);
    s.write("report", "device result");
    s.authorize(&attestation("device"));
    s.ok(&["card", "return", "1", "redo", "--log", "log"]);
    let next = s.status("install")["attempt_seq"].to_string();
    s.done("1", &next);
    s.record(5);
    s.run(ACCEPT, "", &[], 1);
    s.authorize(&attestation("device"));
    s.run(ACCEPT, "", &[], 1);
    s.write("report", "new host result");
    s.authorize(&attestation("host"));
    s.ok(ACCEPT);
    let status = s.status("install");
    assert_eq!(status["satisfies_dependencies"], true);
    assert_eq!(status["accepted_evidence"].as_array().unwrap().len(), 2);
    assert_eq!(status["attestations"].as_array().unwrap().len(), 4);
    assert_eq!(s.compact()["cards_archived"], json!([1]));
    assert_eq!(s.status("install"), status);
    refuse("host");
}

#[test]
fn fresh_push_needs_fresh_receipt_and_evidence_and_revoke_stops_publication() {
    let s = Site::new();
    s.init("marked");
    s.unit("m07");
    s.add(signed_plan(&["cross"]));
    let a = s.assign("install");
    s.git_setup();
    let push = [
        "repo",
        "push",
        "1",
        "--verified-by",
        "m07-codex",
        "--attempt-seq",
        &a,
    ];
    s.ok(&push);
    s.done("1", &a);
    s.write("report", "first cross-review");
    s.authorize(&attestation("cross"));
    s.git(&["commit", "--allow-empty", "-q", "-m", "second"]);
    s.ok(&push);
    s.run(ACCEPT, "", &[], 1);
    s.done("1", &a);
    s.run(ACCEPT, "", &[], 1);
    s.record(5);
    s.write("report", "second cross-review");
    let request = s.request(&attestation("cross"));
    let data: Value = serde_json::from_str(&request).unwrap();
    assert_eq!(
        data["operation"]["delivery"]["head"],
        s.git(&["rev-parse", "HEAD"])
    );
    s.sign(&request, "key");
    s.record(0);
    s.ok(ACCEPT);
    s.compact();
    s.ok(PROMOTE);
    s.ok(&[
        "approval", "revoke", "install", "--log", "log", "--reason", "defect",
    ]);
    assert_eq!(s.status("install")["satisfies_dependencies"], false);
    s.run(PROMOTE, "", &[], 5);
}

#[test]
fn automatic_dispatch_rechecks_the_site_manifest_and_review_backlog() {
    let s = Site::new();
    s.unit("m07");
    s.unit("m08");
    s.add(plan("guarded", "m07", &[], 8));
    s.add(plan("free", "m08", &[], 0));
    s.configure("2");
    let keep = |card: u64| {
        let leases = json!({"version":2,"expires_at":UNTIL,"cards":[],"resources":[{
            "id":"lab","generation":1,"state":"KEPT","mode":"WRITE","cards":[card],
            "units":["m07"],"evidence_sha256":"a".repeat(64)
        }]});
        s.write("leases", leases.to_string());
    };
    // Card 1 is the next number, even when a different unit is targeted.
    keep(1);
    let blocked = s.run(APPLY, "", &[("OLP_PROTECT_MANIFEST", "leases")], 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&blocked.stdout).unwrap()["selected"],
        json!([])
    );
    // Unrelated card, only the scoped unit is now unavailable.
    keep(91);
    let result = s.run(APPLY, "", &[("OLP_PROTECT_MANIFEST", "leases")], 0);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["blocked"][0]["id"], "guarded");
    assert_eq!(report["selected"][0]["id"], "free");
    s.done("1", &s.status("free")["attempt_seq"].to_string());
    s.ok(&[
        "tune",
        "set",
        "log",
        "review_backlog_max",
        "1",
        "--reason",
        "capacity",
    ]);
    let waiting = s.json(APPLY);
    assert!(
        waiting["blocked"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("review_backlog_max"),
        "{waiting}"
    );
    s.ok(ACCEPT);
    assert_eq!(s.json(APPLY)["selected"][0]["id"], "guarded");
}

#[test]
fn follow_has_one_owner_obeys_watch_stop_and_exits_on_policy_change() {
    use std::io::{BufRead, BufReader};
    let s = Site::new();
    s.unit("m07");
    s.add(plan("single", "m07", &[], 1));
    s.configure("1");
    let follow = [
        "task",
        "pull",
        "--apply",
        "--follow",
        "--interval",
        "1",
        "--max-cycles",
        "12",
        "--log",
        "log",
    ];
    let start = || {
        let mut child = s
            .cmd(BIN)
            .args(follow)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(!line.is_empty());
        child
    };
    let list = ["watch", "list", "--json"];
    let child = start();
    let registry = s.json(&list);
    let row = &registry["watchers"][0];
    assert_eq!(row["kind"], "task-pull");
    s.run(&follow, "", &[], 75);
    s.ok(&["watch", "stop", row["id"].as_str().unwrap()]);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(s.json(&list)["count"], 0);
    let child = start();
    s.ok(&[
        "task",
        "configure",
        "--mode",
        "manual",
        "--max-active",
        "0",
        "--log",
        "log",
    ]);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert_eq!(s.json(&list)["count"], 0);
    assert_eq!(s.status("single")["card"], 1);
}

fn at_unit(s: &Site, args: &[&str]) -> Value {
    let log = s.path("log");
    let out = s.run(
        args,
        "",
        &[
            ("OLP_STORE", "log"),
            ("OLP_HUB", "local"),
            ("OLP_UNIT_ID", "m07"),
            ("OLP_LOG", log.to_str().unwrap()),
            ("OLP_EXEC_LEDGER", "ledger"),
        ],
        0,
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn unknown_go_once_stays_out_of_both_new_and_legacy_automatic_wakeups() {
    let s = Site::new();
    s.unit("m07");
    let mut p = plan("install", "m07", &[], 0);
    p["go_once"] = json!(["once"]);
    s.add(p);
    let seq = s.assign("install");
    let raw = s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[("SSH_ORIGINAL_COMMAND", "inbox")],
        0,
    );
    let wire: Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(wire["items"], json!([]));
    assert_eq!(wire["ticket_checks"][0]["row"]["number"], 1);
    let inbox = || at_unit(&s, &["remote", "inbox"]);
    assert_eq!(inbox()["manual_review"][0]["number"], 1);
    let plan = json!({"version":1,"id":"once","expires_at":UNTIL,"cwd":s.0.path().canonicalize().unwrap(),
        "program":"/usr/bin/true","timeout_secs":10,"args":[]});
    s.write("exec-plan", plan.to_string());
    let env = [("OLP_EXEC_LEDGER", "ledger")];
    s.run(&["exec", "issue", "exec-plan"], "", &env, 0);
    let fresh = inbox();
    assert_eq!(fresh["items"][0]["go_once"], json!(["once"]));
    assert_eq!(fresh["items"][0]["attempt_seq"].to_string(), seq);
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[(
            "SSH_ORIGINAL_COMMAND",
            &format!("attempt={seq} progress 1 claimed"),
        )],
        0,
    );
    // A claimed card cannot be auto-restarted on a pending grant.
    assert_eq!(inbox()["manual_review"][0]["number"], 1);
    s.run(&["exec", "run", "exec-plan"], "", &env, 0);
    assert_eq!(inbox()["held"][0]["number"], 1);
    std::fs::remove_file(s.path("ledger/once/result.json")).unwrap();
    let blocked = inbox();
    assert_eq!(blocked["held"], json!([]));
    let row = &blocked["manual_review"][0];
    assert!(
        row["reason"]
            .as_str()
            .unwrap()
            .contains("INTERRUPTED_UNKNOWN")
    );
    assert!(row.get("body").is_none() && row.get("next").is_none());
    let log = s.path("log");
    let watch_env = [
        ("OLP_STORE", "log"),
        ("OLP_HUB", "local"),
        ("OLP_UNIT_ID", "m07"),
        ("OLP_LOG", log.to_str().unwrap()),
        ("OLP_EXEC_LEDGER", "ledger"),
    ];
    for _ in 0..2 {
        s.run(
            &[
                "remote",
                "watch",
                "--once",
                "--notify",
                r#"echo "$OLP_NOTIFY_KIND $OLP_NOTIFY_CARDS" >> notices"#,
            ],
            "",
            &watch_env,
            0,
        );
    }
    assert_eq!(
        std::fs::read_to_string(s.path("notices")).unwrap(),
        "manual_review 1\n"
    );
    assert!(!s.path("ledger/once/result.json").exists());
}

#[test]
fn stale_parent_or_withdrawn_approval_hides_instructions_from_new_and_active_units() {
    let s = Site::new();
    s.init("marked");
    s.unit("m07");
    s.add(plan("gate", "m07", &[], 1));
    let mut child = plan("install", "m07", &["gate"], 1);
    child["requires_human_approval"] = true.into();
    s.add(child);
    s.done("1", &s.assign("gate"));
    s.ok(ACCEPT);
    s.authorize(&[]);
    let seq = s.assign("install");
    let inbox = || at_unit(&s, &["remote", "inbox"]);
    assert_eq!(inbox()["items"][0]["number"], 2);
    s.ok(&["card", "return", "1", "follow up", "--log", "log"]);
    let blocked = inbox();
    assert_eq!(blocked["manual_review"][0]["number"], 2);
    assert_eq!(blocked["items"], json!([]));
    s.done("1", &s.status("gate")["attempt_seq"].to_string());
    s.ok(ACCEPT);
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[(
            "SSH_ORIGINAL_COMMAND",
            &format!("attempt={seq} progress 2 claimed"),
        )],
        0,
    );
    assert_eq!(inbox()["held"][0]["number"], 2);
    s.ok(&[
        "approval", "revoke", "install", "--log", "log", "--reason", "stop",
    ]);
    let revoked = inbox();
    assert_eq!(revoked["held"], json!([]));
    assert_eq!(revoked["manual_review"][0]["number"], 2);
}

#[test]
fn automatic_capacity_counts_reopened_work_but_allows_correction_of_an_active_card() {
    let s = Site::new();
    s.unit("m07");
    s.unit("m08");
    s.add(plan("a", "m07", &[], 0));
    s.add(plan("b", "m08", &[], 0));
    s.configure("1");
    s.done("1", &s.assign("a"));
    s.ok(ACCEPT);
    s.assign("b");
    let back = ["card", "return", "1", "new issue", "--log", "log"];
    s.run(&back, "", &[], 1);
    assert_eq!(s.status("a")["state"], "accepted");
    s.ok(&["card", "return", "2", "correct", "--log", "log"]);
    s.ok(&["card", "void", "2", "cancel", "--log", "log"]);
    s.ok(&back);
    assert_eq!(s.status("a")["state"], "returned");
}

#[test]
fn outer_handoff_reports_open_tasks_and_never_treats_another_lease_as_its_own() {
    let s = Site::new();
    s.unit("m07");
    s.add(plan("first", "m07", &[], 2));
    s.add(plan("second", "m07", &["first"], 0));
    s.risk();
    s.configure("2");
    s.assign("first");
    let status = s.json(&["task", "status", "--log", "log"]);
    let script = r#"
        "$OLP_DUTY_BIN" outer resume --project . --board log --json > brief || exit 41
        unset OLP_DUTY_LEASE
        "$OLP_DUTY_BIN" outer resume --project . --board log --json > observer
        test "$?" = 3
    "#;
    s.ok(&[
        "outer-duty",
        "hold",
        "--project",
        ".",
        "--",
        "/bin/sh",
        "-c",
        script,
    ]);
    let read = |file: &str| -> Value {
        serde_json::from_slice(&std::fs::read(s.path(file)).unwrap()).unwrap()
    };
    let brief = read("brief");
    let observer = read("observer");
    assert_eq!(brief["holder"], true);
    assert_eq!(observer["lock"], "HELD");
    assert_eq!(observer["holder"], false);
    assert_eq!(brief["task_handoff"], observer["task_handoff"]);
    let r = &brief["task_handoff"];
    assert_eq!(r["head_seq"], status["head_seq"]);
    assert_eq!(r["scheduler"], status["scheduler"]);
    assert_eq!(r["tasks"][0]["assigned_unit"], "m07");
    assert_eq!(r["tasks"][1]["waiting_for"], json!(["first"]));
    assert_eq!(r["tasks"][2]["requires_human_approval"], true);
    assert!(r["tasks"][2]["recorded_approval_seq"].is_null());
    assert!(!r.to_string().contains("only sandbox"));
    assert_eq!(s.json(&["task", "status", "--log", "log"]), status);
}

#[test]
fn unclaimed_pane_receipt_never_wakes_again_and_only_a_real_return_prompts_rework() {
    let s = Site::new();
    s.unit("m07");
    let mut p = plan("install", "m07", &[], 0);
    p["pane"] = json!("w1:p1");
    s.add(p);
    let a = s.assign("install");
    let log = s.path("log");
    let env = [
        ("OLP_STORE", "log"),
        ("OLP_HUB", "local"),
        ("OLP_UNIT_ID", "m07"),
        ("OLP_LOG", log.to_str().unwrap()),
    ];
    let inbox = || at_unit(&s, &["remote", "inbox", "w1:p1"]);
    let notify = || {
        s.run(
            &[
                "remote",
                "watch",
                "--once",
                "--notify",
                r#"echo "$OLP_NOTIFY_KIND $OLP_NOTIFY_CARDS" >> notices"#,
            ],
            "",
            &env,
            0,
        )
    };
    assert_eq!(inbox()["items"][0]["number"], 1);
    s.done("1", &a);
    notify();
    let first = inbox();
    assert_eq!(first["items"], json!([]));
    assert_eq!(first["pickup_only"][0]["number"], 1);
    assert!(first["pickup_only"][0].get("body").is_none());
    s.ok(ACCEPT);
    notify();
    assert!(!s.path("notices").exists());
    assert_eq!(s.compact()["cards_archived"], json!([]));
    let pending = inbox();
    let next = &pending["pickup_only"][0]["next"];
    assert_eq!(next.as_object().unwrap().len(), 1);
    assert_eq!(
        next["claim"],
        format!("octoloop remote progress 1 claimed --attempt-seq {a}")
    );
    s.ok(&["card", "return", "1", "try again", "--log", "log"]);
    let returned = inbox();
    assert_eq!(returned["items"], json!([]));
    assert_eq!(returned["held"][0]["returned"]["text"], "try again");
    let b = returned["held"][0]["attempt_seq"].to_string();
    assert_ne!(b, a);
    notify();
    notify();
    assert_eq!(
        std::fs::read_to_string(s.path("notices")).unwrap(),
        "returned 1\n"
    );
    s.done("1", &b);
    s.ok(ACCEPT);
    s.run(
        &["remote", "progress", "1", "claimed", "--attempt-seq", &a],
        "",
        &env,
        3,
    );
    s.run(
        &["remote", "progress", "1", "claimed", "--attempt-seq", &b],
        "",
        &env,
        0,
    );
    assert!(inbox().get("pickup_only").is_none());
    assert_eq!(s.compact()["cards_archived"], json!([1]));
}

#[test]
fn snoozed_unclaimed_panes_sleep_and_unclaimed_returns_keep_their_instructions() {
    let s = Site::new();
    s.unit("m07");
    s.run(
        &[
            "card", "open", "--unit", "m07", "--pane", "w1:p1", "--log", "log", "--title", "test",
        ],
        "do once",
        &[],
        0,
    );
    let inbox = || at_unit(&s, &["remote", "inbox"]);
    s.ok(&[
        "card",
        "snooze",
        "1",
        "wait",
        "--until",
        "2099-01-01",
        "--log",
        "log",
    ]);
    let sleeping = inbox();
    assert_eq!(sleeping["items"], json!([]));
    assert_eq!(sleeping["snoozed"][0]["until"], "2099-01-01");
    s.ok(&[
        "card",
        "return",
        "1",
        "updated requirements",
        "--log",
        "log",
    ]);
    let active = inbox();
    assert_eq!(active["held"], json!([]));
    assert_eq!(
        active["items"][0]["returned"]["text"],
        "updated requirements"
    );
    assert!(active["items"][0]["next"]["rework"].is_string());
    assert_eq!(active["items"][0]["attempt_seq"], 3);
    s.ok(&[
        "card",
        "snooze",
        "1",
        "freeze",
        "--until",
        "2099-01-01",
        "--log",
        "log",
    ]);
    assert_eq!(inbox()["snoozed"][0]["attempt_seq"], 3);
    assert_eq!(
        at_unit(&s, &["remote", "inbox", "w1:p2"]).get("snoozed"),
        None
    );
}

#[test]
fn pending_and_claimed_deliveries_recheck_generation_without_blocking_other_units() {
    let s = Site::new();
    s.unit("m07");
    s.unit("m08");
    let mut p = plan("install", "m07", &[], 0);
    p["resource"] = json!({"id":"lab","generation":4});
    p["body"] = json!("fenced content");
    s.add(p);
    let lease = |generation: u64, state: &str| {
        let obs = ["local", "station"].map(|name| {
            json!({
                "source":name, "state":state, "generation":generation,
                "observed_at":"2020-01-01T00:00:00Z", "expires_at":UNTIL,
                "evidence_sha256":"e".repeat(64)
            })
        });
        let data = json!({"version":2,"expires_at":UNTIL,"cards":[],"resources":[{
            "id":"lab","mode":"WRITE","generation":generation,"state":state,
            "units":["m07"],"cards":[1],"observations":obs,"evidence_sha256":"a".repeat(64)
        }]});
        s.write("leases", data.to_string());
    };
    let manifest = [("OLP_PROTECT_MANIFEST", "leases")];
    lease(4, "ABSENT");
    let out = s.run(DISPATCH, "", &manifest, 0);
    let a = serde_json::from_slice::<Value>(&out.stdout).unwrap()["attempt_seq"].to_string();
    s.run(
        &[
            "card", "open", "--unit", "m08", "--title", "other", "--log", "log",
        ],
        "unrelated",
        &manifest,
        0,
    );
    let report = |unit: &str| {
        let out = s.run(
            &["remote", "serve-log", "--unit", unit, "--log", "log"],
            "",
            &[manifest[0], ("SSH_ORIGINAL_COMMAND", "inbox")],
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let stopped = || {
        let r = report("m07");
        assert_eq!(r["items"], json!([]));
        assert_eq!(r["held"], json!([]));
        assert!(r.get("ticket_checks").is_none());
        assert_eq!(r["manual_review"][0]["attempt_seq"].to_string(), a);
        assert!(!r.to_string().contains("fenced content"));
    };
    assert_eq!(report("m07")["items"][0]["number"], 1);
    for (generation, state) in [(4, "KEPT"), (4, "HELD"), (5, "ABSENT")] {
        lease(generation, state);
        stopped();
        assert_eq!(report("m08")["items"][0]["number"], 2);
    }
    lease(4, "ABSENT");
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[
            manifest[0],
            (
                "SSH_ORIGINAL_COMMAND",
                &format!("attempt={a} progress 1 claimed"),
            ),
        ],
        0,
    );
    assert_eq!(report("m07")["held"][0]["number"], 1);
    lease(6, "ABSENT");
    stopped();
    s.write("leases", "invalid");
    stopped();
    std::fs::remove_file(s.path("leases")).unwrap();
    stopped();
    assert_eq!(
        at_unit(&s, &["remote", "inbox"])["manual_review"][0]["number"],
        1
    );
    lease(4, "ABSENT");
    assert_eq!(report("m07")["held"][0]["number"], 1);
}

#[test]
fn direct_cards_also_stop_waking_after_site_policy_changes() {
    let s = Site::new();
    s.run(
        &[
            "card",
            "open",
            "--unit",
            "m07",
            "--pane",
            "w1:p1",
            "--log",
            "log",
            "--title",
            "plain",
            "--skip-health",
            "--impl",
            "codex",
            "--review",
            "claude",
        ],
        "task text",
        &[],
        0,
    );
    assert_eq!(at_unit(&s, &["remote", "inbox"])["items"][0]["number"], 1);
    let report = |key: &str, value: &str| {
        let out = s.run(
            &["remote", "serve-log", "--unit", "m07", "--log", "log"],
            "",
            &[(key, value), ("SSH_ORIGINAL_COMMAND", "inbox")],
            0,
        );
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(r["items"], json!([]));
        assert_eq!(r["manual_review"][0]["number"], 1);
        assert!(!r.to_string().contains("task text"));
    };
    report("OLP_DENY_AGENTS", "claude");
    s.write("leases",json!({"version":2,"expires_at":UNTIL,"cards":[],"resources":[
        {"id":"lab","generation":2,"state":"KEPT","mode":"WRITE","cards":[1],"units":[],"evidence_sha256":"e".repeat(64)}]}).to_string());
    report("OLP_PROTECT_MANIFEST", "leases");
    s.init("all");
    assert_eq!(
        at_unit(&s, &["remote", "inbox"])["manual_review"][0]["number"],
        1
    );
}
