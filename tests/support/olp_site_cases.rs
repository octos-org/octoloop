//! Standalone CLI exercises. All repositories, keys and programs are local test fixtures.
use super::{BIN, DISPATCH, Site};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn provider_beat(s: &Site, status: &str) -> Value {
    s.write(
        "octos",
        format!(
            "#!/bin/sh\n[ \"$*\" = 'auth status' ] || exit 12\ncat <<'STATUS'\n{status}\nSTATUS\n"
        ),
    );
    fs::set_permissions(s.path("octos"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = s.run(
        &[
            "unit",
            "heartbeat",
            "--unit",
            "m07",
            "--require",
            "disk",
            "--disk-min-free",
            "0",
        ],
        "",
        &[("OLP_OCTOS", s.path("octos").to_str().unwrap())],
        0,
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("secret@example.invalid"));
    serde_json::from_str(&text).unwrap()
}

#[test]
fn octos_heartbeat_separates_providers_without_forwarding_identity() {
    let s = Site::new();
    let beat = provider_beat(
        &s,
        "Authenticated providers:\n  moonshot: active [secret@example.invalid]\n  deepseek: expired [oauth]",
    );
    let status = |b: &Value, kind: &str| {
        b["reviewers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["kind"] == kind)
            .unwrap()["logged_in"]
            .clone()
    };
    assert_eq!(status(&beat, "octos-kimi"), true);
    assert_eq!(status(&beat, "octos-deepseek"), false);
    let empty = provider_beat(&s, "No saved credentials.");
    assert_eq!(status(&empty, "octos-kimi"), Value::Null);
    let conflict = provider_beat(&s, "moonshot: expired\nkimi: active\nnotdeepseek: active");
    assert_eq!(status(&conflict, "octos-kimi"), Value::Null);
    assert_eq!(status(&conflict, "octos-deepseek"), Value::Null);
}

fn provider_unit(s: &Site, login: Value) {
    let beat = json!({"v":1,"unit":"m07","hostname":"test-m07","macs":["aa:bb:cc:dd:ef:37"],
        "sent_at":(chrono::Utc::now()+chrono::Duration::seconds(if login.is_null(){1}else{2})).format("%Y-%m-%dT%H:%M:%SZ").to_string(),"nonce":if login.is_null(){"n2"}else{"n3"},
        "agents":[{"kind":"octos","status":"idle","pane":"w1:p1"}],
        "reviewers":[{"kind":"octos-kimi","installed":true,"logged_in":true},
          {"kind":"octos-deepseek","installed":true,"logged_in":login}],
        "checks":(["agent","disk","full"].map(|name|json!({"name":name,"ok":true,"detail":"ok"})))});
    s.run(&["unit", "receive"], &beat.to_string(), &[], 0);
}

#[test]
fn octos_named_dispatch_checks_both_roles_policy_and_git_signature() {
    let s = Site::new();
    s.unit("m07");
    let mut p = json!({"id":"install","title":"candidate","body":"test","unit":"m07","impl":"octos-kimi","review":["octos-moonshot"]});
    s.write("bad", p.to_string());
    s.run(
        &["task", "add", "--log", "log", "--plan", "bad"],
        "",
        &[],
        2,
    );
    p["impl"] = "octos-deepseek".into();
    s.add(p);
    provider_unit(&s, Value::Null);
    let refused = s.cmd(BIN).args(DISPATCH).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("octos-deepseek"));
    provider_unit(&s, true.into());
    for kind in ["octos", "octos-kimi", "octos-deepseek"] {
        let denied = s
            .cmd(BIN)
            .args(DISPATCH)
            .env("OLP_DENY_AGENTS", kind)
            .output()
            .unwrap();
        assert!(!denied.status.success());
    }
    let a = s.assign("install");
    s.git_setup();
    for (who, rc) in [
        ("m07-octos", 1),
        ("m07-octos-deepseek", 1),
        ("m07-octos-kimi", 0),
    ] {
        s.run(
            &[
                "repo",
                "push",
                "1",
                "--verified-by",
                who,
                "--attempt-seq",
                &a,
            ],
            "",
            &[],
            rc,
        );
    }
}

#[test]
fn frozen_paths_block_renames_intermediate_changes_and_publication_drift() {
    let s = Site::new();
    s.unit("m07");
    s.add(
        json!({"id":"install","title":"change","body":"test","unit":"m07",
        "avoid":["gateway/","path:docs/frozen specs","公开的 API 签名"]}),
    );
    let a = s.assign("install");
    s.git_setup();
    fs::create_dir(s.path("gateway")).unwrap();
    s.write("gateway/config", "locked");
    s.git(&["add", "gateway/config"]);
    s.git(&["commit", "-qm", "base"]);
    s.git(&["push", "-q", "hub.git", "HEAD:refs/heads/main"]);
    let base = s.git(&["rev-parse", "HEAD"]);
    let push = &[
        "repo",
        "push",
        "1",
        "--verified-by",
        "m07-codex",
        "--attempt-seq",
        &a,
    ];
    s.git(&["mv", "gateway/config", "moved"]);
    s.git(&["commit", "-qm", "move"]);
    let blocked = s.run(push, "", &[], 1);
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("冻结路径"),
        "{blocked:?}"
    );
    s.git(&["revert", "--no-edit", "HEAD"]);
    s.run(push, "", &[], 1);
    s.git(&["switch", "-C", "task/1", &base]);
    s.write("gateway-old", "allowed");
    s.git(&["add", "gateway-old"]);
    s.git(&["commit", "-qm", "different path"]);
    s.run(push, "", &[], 0);
    s.done("1", &a);
    s.ok(&["card", "accept", "1", "review", "--log", "log"]);
    let promote = &[
        "repo",
        "promote",
        "1",
        "--repo",
        "hub.git",
        "--board",
        "log",
        "--remote",
        "github",
        "--dry-run",
    ];
    s.ok(promote);
    s.write("gateway/config", "new");
    s.git(&["commit", "-qam", "new freeze"]);
    s.git(&["push", "-q", "hub.git", "HEAD:refs/heads/main"]);
    let out = s.cmd(BIN).args(promote).output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("冻结路径"),
        "{out:?}"
    );
}

#[test]
fn frozen_paths_reject_ambiguous_paths_before_dispatch() {
    let s = Site::new();
    for p in [
        "path:",
        "path:../../x",
        "/x",
        "././x",
        "dir//child",
        "src/*",
        "src\\x",
    ] {
        s.write(
            "bad",
            json!({"id":"a","unit":"m07","title":"freeze","body":"test","avoid":[p]}).to_string(),
        );
        s.run(
            &["task", "add", "--log", "log", "--plan", "bad"],
            "",
            &[],
            2,
        );
    }
}

fn paired_site() -> (Site, Value) {
    let s = Site::new();
    let mut allowed = String::new();
    for name in ["operator", "judge"] {
        s.other(
            "/usr/bin/ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-f", name],
        );
        let key = fs::read_to_string(s.path(&format!("{name}.pub"))).unwrap();
        allowed.push_str(&format!("{name} namespaces=\"octoloop-v1\" {key}"));
    }
    let init = &[
        "approval",
        "init",
        "--log",
        "log",
        "--allowed-signers",
        "allowed",
        "--scorer",
        "judge",
    ];
    let key = fs::read_to_string(s.path("judge.pub")).unwrap();
    s.write("allowed", format!("operator {key}judge {key}"));
    s.run(init, "", &[], 2);
    s.write("allowed", allowed);
    s.ok(init);
    s.unit("m07");
    s.git_setup();
    let base = s.git(&["rev-parse", "HEAD"]);
    s.git(&["commit", "--allow-empty", "-q", "-m", "candidate"]);
    let head = s.git(&["rev-parse", "HEAD"]);
    let gate = json!({"name":"t2","host":"node2","environment":"locked","baseline_head":base,"workload_sha256":"c".repeat(64)});
    s.add(json!({"unit":"m07","id":"install","title":"experiment","body":"trial","required_evidence":["t2"],"paired_gate":gate}));
    s.add(json!({"unit":"m07","id":"summary","title":"record","body":"record","after_experiments":["install"]}));
    s.add(json!({"unit":"m07","id":"release","title":"candidate","body":"publish","depends_on":["install"]}));
    let a = s.assign("install");
    s.ok(&[
        "repo",
        "push",
        "1",
        "--verified-by",
        "m07-codex",
        "--attempt-seq",
        &a,
    ]);
    s.done("1", &a);
    let mut report = gate;
    report.as_object_mut().unwrap().remove("name");
    report["head"] = head.into();
    report["version"] = 1.into();
    report["card"] = 1.into();
    report["attempt_seq"] = a.parse::<u64>().unwrap().into();
    report["pairs"] = json!([0, 1, 2].map(|i| json!({
        "order":if i==1{"BA"}else{"AB"},
        "baseline":{"run_id":format!("a{i}"),"milli_tps":1000,"p95_us":100},
        "candidate":{"run_id":format!("b{i}"),"milli_tps":if i==2{1001}else{1030},"p95_us":105}
    })));
    (s, report)
}

const CHALLENGE: &[&str] = &[
    "approval",
    "challenge",
    "install",
    "--log",
    "log",
    "--principal",
    "judge",
    "--expires-at",
    super::UNTIL,
    "--evidence",
    "t2",
    "--environment",
    "locked",
    "--artifact",
    "report",
];
const ACCEPT: &[&str] = &["card", "accept", "1", "signed trial", "--log", "log"];
const PUBLISH: &[&str] = &[
    "repo",
    "promote",
    "1",
    "--repo",
    "hub.git",
    "--board",
    "log",
    "--remote",
    "github",
    "--dry-run",
];

#[test]
fn paired_gate_checks_identity_provenance_and_recomputes_signed_metrics() {
    let (s, report) = paired_site();
    let judge = [
        "approval",
        "challenge",
        "release",
        "--log",
        "log",
        "--principal",
        "judge",
        "--expires-at",
        super::UNTIL,
    ];
    s.run(&judge, "", &[], 5);
    let mut wrong = CHALLENGE.to_vec();
    wrong[6] = "operator";
    s.write("report", report.to_string());
    s.run(&wrong, "", &[], 5);
    for f in [
        "host",
        "environment",
        "attempt_seq",
        "card",
        "head",
        "baseline_head",
        "workload_sha256",
    ] {
        let mut bad = report.clone();
        bad[f] = if matches!(f, "attempt_seq" | "card") {
            9999.into()
        } else {
            "wrong".into()
        };
        s.write("report", bad.to_string());
        s.run(CHALLENGE, "", &[], 5);
    }
    let mut bad = report.clone();
    bad["pairs"][2]["candidate"]["run_id"] = "b1".into();
    s.write("report", bad.to_string());
    s.run(CHALLENGE, "", &[], 5);
    let mut bad = report.clone();
    bad["pairs"][1]["order"] = "AB".into();
    s.write("report", bad.to_string());
    s.run(CHALLENGE, "", &[], 5);
    s.write("report", report.to_string());
    let req = s.ok(CHALLENGE);
    assert!(req.contains("\"passed\":true"));
    s.sign(&req, "operator");
    s.record(5);
    s.sign(&req.replace("\"passed\":true", "\"passed\":false"), "judge");
    s.record(5);
    s.run(ACCEPT, "", &[], 1);
    s.sign(&req, "judge");
    s.record(0);
    s.ok(ACCEPT);
    assert_eq!(s.status("install")["paired_passed"], true);
    for id in ["summary", "release"] {
        assert_eq!(s.status(id)["state"], "pending");
    }
    s.ok(PUBLISH);
    s.ok(&["card", "return", "1", "retest", "--log", "log"]);
    for id in ["summary", "release"] {
        assert_eq!(s.status(id)["state"], "waiting");
    }
    s.record(5);
}

#[test]
fn paired_loss_unblocks_only_report_and_survives_compaction_and_revocation() {
    let (s, report) = paired_site();
    for (i, k, val) in [
        (1, "milli_tps", 1029),
        (2, "milli_tps", 1000),
        (0, "p95_us", 106),
    ] {
        let mut trial = report.clone();
        trial["pairs"][i]["candidate"][k] = val.into();
        s.write("report", trial.to_string());
        assert_eq!(s.json(CHALLENGE)["operation"]["paired"]["passed"], false);
    }
    let req = s.ok(CHALLENGE);
    s.sign(&req.replace("\"passed\":false", "\"passed\":true"), "judge");
    s.record(5);
    s.sign(&req, "judge");
    s.record(0);
    assert_eq!(s.status("summary")["state"], "waiting");
    s.ok(ACCEPT);
    for archived in [false, true] {
        if archived {
            assert_eq!(s.compact()["cards_archived"], json!([1]));
        }
        let trial = s.status("install");
        assert_eq!(trial["paired_passed"], false);
        assert_eq!(trial["experiment_complete"], true);
        assert_eq!(trial["satisfies_dependencies"], false);
        assert_eq!(s.status("summary")["state"], "pending");
        assert_eq!(s.status("release")["state"], "waiting");
        s.run(PUBLISH, "", &[], 5);
        s.run(&["task", "dispatch", "release", "--log", "log"], "", &[], 1);
    }
    s.assign("summary");
    s.ok(&[
        "approval",
        "revoke",
        "install",
        "--reason",
        "invalidated",
        "--log",
        "log",
    ]);
    assert_eq!(s.status("summary")["waiting_for"], json!(["install"]));
}

#[test]
fn after_experiments_cannot_turn_plain_receipts_or_unscored_tasks_into_evidence() {
    let s = Site::new();
    s.init("marked");
    s.add(json!({"unit":"m07","id":"plain","title":"test","body":"test"}));
    let mut p = json!({"unit":"m07","id":"candidate","title":"test","body":"test","after_experiments":["plain"]});
    let add = ["task", "add", "--plan", "bad", "--log", "log"];
    s.write("bad", p.to_string());
    s.run(&add, "", &[], 5);
    p["depends_on"] = json!(["plain"]);
    s.write("bad", p.to_string());
    s.run(&add, "", &[], 2);
    p["after_experiments"] = json!([]);
    p["paired_gate"] = json!({"name":"t2","host":"node2","baseline_head":"b".repeat(40),"environment":"locked","workload_sha256":"a".repeat(64)});
    s.write("bad", p.to_string());
    s.run(&add, "", &[], 2);
    p["required_evidence"] = json!(["t2"]);
    s.write("bad", p.to_string());
    s.run(&add, "", &[], 5);
}

const HOLD: &[&str] = &[
    "resource", "handoff", "hold", "--root", "slot", "--plan", "trial", "--order", "order",
];
const RELEASE: &[&str] = &[
    "resource", "handoff", "release", "--root", "slot", "--proof", "proof",
];
const MANIFEST: &str = "slot/manifest.json";

fn observations(generation: u64) -> Value {
    json!({"resource":"rack","unit":"m07","observations":(["scheduler","device"]).map(|source|json!({
        "source":source,"state":"ABSENT","generation":generation,"observed_at":chrono::Utc::now(),
        "expires_at":super::UNTIL,"evidence_sha256":if source=="scheduler"{"b".repeat(64)}else{"c".repeat(64)}
    }))})
}

fn rack(body: &str) -> Site {
    use sha2::{Digest, Sha256};
    let s = Site::new();
    s.unit("m07");
    s.init("resources");
    let program = format!("#!/bin/sh\n{body}\n");
    let hash = format!("{:x}", Sha256::digest(program.as_bytes()));
    s.write("test-bin", program);
    fs::set_permissions(s.path("test-bin"), fs::Permissions::from_mode(0o700)).unwrap();
    s.write("proof", observations(9).to_string());
    let init = [
        "resource",
        "handoff",
        "init",
        "--root",
        "slot",
        "--proof",
        "proof",
        "--program-sha256",
        &hash,
    ];
    let lease = s.json(&init);
    assert_eq!(lease["state"], "ABSENT");
    assert!(!s.cmd(BIN).args(init).output().unwrap().status.success());
    s.add(json!({"id":"install","title":"test","body":"staging","unit":"m07","resource":{"id":"rack","generation":9},"go_once":["ticket9"]}));
    s.authorize(&[]);
    let assigned = s.run(DISPATCH, "", &[("OLP_PROTECT_MANIFEST", MANIFEST)], 0);
    let seq = serde_json::from_slice::<Value>(&assigned.stdout).unwrap()["attempt_seq"].to_string();
    s.write("trial",json!({"version":1,"program":s.path("test-bin"),"id":"ticket9","timeout_secs":30,
        "cwd":s.0.path(),"program_sha256":hash,"expires_at":super::UNTIL,
        "resource":{"id":"rack","generation":9,"unit":"m07","card":1,"evidence_sha256":lease["evidence_sha256"]}}).to_string());
    let mut prepare = [
        "resource",
        "handoff",
        "prepare",
        "--log",
        "log",
        "--task",
        "install",
        "--attempt-seq",
        "9999",
        "--plan",
        "trial",
        "--protect-manifest",
        MANIFEST,
    ];
    s.run(&prepare, "", &[], 5);
    prepare[8] = &seq;
    s.write("order", s.ok(&prepare));
    s
}

fn execute(s: &Site, action: &str, ledger: &str, rc: i32) {
    s.run(
        &[
            "exec",
            action,
            "trial",
            "--ledger",
            ledger,
            "--protect-manifest",
            MANIFEST,
        ],
        "",
        &[],
        rc,
    );
}

#[test]
fn exclusive_handoff_serializes_holders_pins_plan_and_requires_two_fresh_observers() {
    let s = rack("echo done >> invoked");
    let children: Vec<_> = (0..4)
        .map(|_| {
            s.cmd(BIN)
                .args(HOLD)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let out: Vec<_> = children
        .into_iter()
        .map(|c| c.wait_with_output().unwrap())
        .collect();
    assert_eq!(
        out.iter().filter(|o| o.status.success()).count(),
        1,
        "{out:?}"
    );
    assert!(
        out.iter()
            .all(|o| matches!(o.status.code(), Some(0 | 5 | 75)))
    );
    let status = s.json(&["resource", "status", "--protect-manifest", MANIFEST]);
    assert_eq!(status["resources"][0]["state"], "HELD");
    assert_eq!(status["resources"][0]["grant_count"], 1);
    let old = fs::read(s.path("trial")).unwrap();
    let mut modified: Value = serde_json::from_slice(&old).unwrap();
    modified["args"] = json!(["extra"]);
    s.write("trial", modified.to_string());
    execute(&s, "issue", "slot/ledger", 5);
    s.write("trial", old);
    execute(&s, "issue", "rogue", 5);
    execute(&s, "issue", "slot/ledger", 0);
    let before = observations(10);
    s.run(RELEASE, "", &[], 75);
    execute(&s, "run", "slot/ledger", 0);
    execute(&s, "run", "slot/ledger", 5);
    assert_eq!(fs::read_to_string(s.path("invoked")).unwrap(), "done\n");
    s.write("proof", before.to_string());
    s.run(RELEASE, "", &[], 5);
    let kept = s.json(&["resource", "status", "--protect-manifest", MANIFEST]);
    assert_eq!(kept["resources"][0]["state"], "KEPT");
    let mut conflict = observations(10);
    conflict["observations"][1]["source"] = "scheduler".into();
    s.write("proof", conflict.to_string());
    s.run(RELEASE, "", &[], 5);
    s.write("proof", observations(9).to_string());
    s.run(RELEASE, "", &[], 5);
    s.write("proof", observations(10).to_string());
    let done = s.json(RELEASE);
    assert_eq!(done["generation"], 10);
    assert_eq!(done["state"], "ABSENT");
    s.run(HOLD, "", &[], 5);
    s.run(RELEASE, "", &[], 5);
}

#[test]
fn failed_or_missing_ticket_keeps_slot_and_refresh_does_not_resurrect_stale_orders() {
    let s = rack("exit 7");
    s.ok(HOLD);
    execute(&s, "issue", "slot/ledger", 0);
    execute(&s, "run", "slot/ledger", 1);
    s.write("proof", observations(10).to_string());
    s.run(RELEASE, "", &[], 5);
    s.run(HOLD, "", &[], 5);
    let status = s.json(&["resource", "status", "--protect-manifest", MANIFEST]);
    assert_eq!(status["resources"][0]["state"], "KEPT");
    let refresh = [
        "resource", "handoff", "refresh", "--root", "slot", "--proof", "proof",
    ];
    s.run(&refresh, "", &[], 5);
    let s = rack("exit 0");
    s.write("proof", observations(9).to_string());
    s.ok(&refresh);
    s.run(HOLD, "", &[], 5);
    let s = rack("exit 0");
    s.ok(HOLD);
    s.write("proof", observations(10).to_string());
    s.run(RELEASE, "", &[], 5);
    execute(&s, "issue", "slot/ledger", 5);
}

#[test]
fn revoked_unspent_ticket_releases_only_after_independent_clearance() {
    let s = rack("echo not-expected > ran");
    s.ok(HOLD);
    execute(&s, "issue", "slot/ledger", 0);
    s.ok(&["exec", "revoke", "ticket9", "--ledger", "slot/ledger"]);
    s.write("proof", observations(10).to_string());
    assert_eq!(s.json(RELEASE)["state"], "ABSENT");
    execute(&s, "run", "slot/ledger", 5);
    assert!(!s.path("ran").exists());
}
