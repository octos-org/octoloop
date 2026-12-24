//! CLI contracts against a deterministic OUP transport peer. The peer
//! runs under the same isolated stdio and group guard as a real Octos.
use super::{BIN, Site};
use serde_json::{Value, json};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

const REPORT: &[&str] = &[
    "remote",
    "worker",
    "--once",
    "--delivery",
    "report",
    "--timeout",
    "12",
    "--json",
];
const PUSH: &[&str] = &[
    "remote",
    "worker",
    "--once",
    "--delivery",
    "push",
    "--repo",
    ".",
    "--timeout",
    "12",
    "--json",
];

fn setup(pair: bool, extras: &[&str]) -> Site {
    setup_mode(pair, extras, if pair { "report" } else { "octos-deepseek" })
}

fn setup_mode(pair: bool, extras: &[&str], mode: &str) -> Site {
    let site = Site::new();
    for (profile, family) in [("octos-deepseek", "deepseek"), ("octos-kimi", "moonshot")] {
        let root = site.path(&format!(".octos/olp/{profile}"));
        fs::create_dir_all(root.join("profiles")).unwrap();
        fs::write(
            root.join("config.json"),
            r#"{"appui":{"sessions_in_cwd":true}}"#,
        )
        .unwrap();
        fs::write(root.join(format!("profiles/{profile}.json")),json!({
            "id":profile,"enabled":true,
            "config":{"llm":{"primary":{"family_id":family,"model_id":"fixture"},"fallbacks":[]}}
        }).to_string()).unwrap();
    }
    site.executable("bin/octos", include_str!("worker_peer.py"));
    let mut args = vec![
        "card",
        "dispatch",
        "m07",
        "--log",
        "log",
        "--title",
        "trial",
        "--allow-busy",
        "--skip-health",
    ];
    if pair {
        args.extend(["--impl", "octos-deepseek", "--review", "octos-moonshot"]);
    }
    args.extend(extras);
    if !extras.contains(&"--pane") {
        register(&site, mode);
    }
    site.run(&args, &[], "local test", 0);
    if extras.contains(&"--pane") {
        register(&site, mode);
    }
    site
}

fn scenario(s: &Site, mode: &str) {
    fs::write(s.path("control"), mode).unwrap();
}

fn rows(s: &Site, name: &str) -> Vec<Value> {
    fs::read_to_string(s.path(name))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn calls(s: &Site) -> Vec<Value> {
    rows(s, "calls")
}
fn events(s: &Site) -> Vec<Value> {
    raw_events(s)
        .into_iter()
        .filter(|e| e["data"]["node"] != "worker_checkpoint")
        .collect()
}
fn raw_events(s: &Site) -> Vec<Value> {
    rows(s, "project/log/events-000001.jsonl")
}
fn worker(s: &Site, args: &[&str], code: i32) -> Value {
    let out = s.run(
        args,
        &[
            ("TEST_CREDENTIAL", "do-not-inherit"),
            ("OSC7577_TOKEN", "do-not-inherit"),
            ("HERDR_ENV", "do-not-inherit"),
        ],
        "",
        code,
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn with<'a>(args: &'a [&'a str], extra: &'a [&'a str]) -> Vec<&'a str> {
    args.iter().chain(extra).copied().collect()
}

#[test]
fn octos_worker_resumes_an_exact_turn_and_requires_a_distinct_review() {
    let s = setup(true, &[]);
    scenario(&s, "checkpoint");
    let dry = worker(&s, &with(REPORT, &["--dry-run"]), 0);
    assert_eq!(dry["status"], "available");
    assert!(!s.path(".octoloop-workers").exists());
    let one = with(REPORT, &["--max-turns", "1"]);
    let a = worker(&s, &one, 0);
    assert_eq!(a["status"], "checkpoint");
    assert_eq!(a["card"], 2);
    assert_eq!(a["attempt_seq"], 2);
    assert_eq!(a["turns"], 1);
    let saved = worker(&s, &with(REPORT, &["--dry-run"]), 0);
    assert_eq!(saved["status"], "claimed");
    assert_eq!(
        saved["checkpoint"],
        json!({"stage":"implement","revision":2,"turns":1,"pending":false})
    );
    assert_eq!(worker(&s, &one, 0)["turns"], 2);
    assert_eq!(
        worker(&s, &with(REPORT, &["--dry-run"]), 0)["checkpoint"]["stage"],
        "review"
    );
    let finished = worker(&s, &one, 0);
    assert_eq!(finished["status"], "done");
    assert_eq!(finished["turns"], 3);
    assert_eq!(worker(&s, REPORT, 0)["status"], "idle");
    let calls = calls(&s);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["sid"], calls[1]["sid"]);
    assert_ne!(calls[0]["turn"], calls[1]["turn"]);
    assert_ne!(calls[1]["sid"], calls[2]["sid"]);
    assert_eq!(calls[2]["profile"], "octos-kimi");
    assert!(calls.iter().all(|c| c["mode"] == "read_only"));
    let e = events(&s);
    assert_eq!(e.len(), 4);
    assert_eq!(e[2]["data"]["node"], "claimed");
    assert_eq!(e[3]["data"]["verified_by"], "m07-octos-kimi");
    assert_eq!(e[3]["data"]["attempt_seq"], 2);
    assert!(!serde_json::to_string(&e).unwrap().contains(":local:"));
}

#[test]
fn octos_worker_recovers_lost_completion_without_submitting_twice() {
    let s = setup(false, &[]);
    scenario(&s, "lost-terminal");
    worker(&s, REPORT, 5);
    let args = with(REPORT, &["--report-as", "octos-deepseek"]);
    worker(&s, &args, 4);
    assert_eq!(calls(&s).len(), 1);
    let result = worker(&s, &args, 0);
    assert_eq!(result["status"], "done");
    assert_eq!(calls(&s).len(), 1);
    let log = events(&s);
    assert_eq!(log.len(), 4);
    assert!(log[3]["data"]["verified_by"].is_null());
    assert_eq!(worker(&s, &args, 0)["status"], "idle");
}

#[test]
fn octos_worker_never_replays_an_unproven_turn() {
    for (mode, rc) in [("no-ledger", 4), ("ask", 5), ("volatile", 5), ("prose", 5)] {
        let s = setup(true, &[]);
        scenario(&s, mode);
        worker(&s, REPORT, rc);
        scenario(&s, "normal");
        worker(&s, REPORT, 5);
        assert_eq!(calls(&s).len(), 1, "{mode}");
        assert_eq!(events(&s).len(), 3);
    }
}

#[test]
fn octos_worker_rechecks_policy_permissions_and_ledger_before_continuing() {
    let s = setup(true, &[]);
    scenario(&s, "checkpoint");
    worker(&s, &with(REPORT, &["--max-turns", "1"]), 0);
    for why in ["wrong-cwd", "wrong-permissions", "drift"] {
        scenario(&s, why);
        worker(&s, REPORT, 5);
        assert_eq!(calls(&s).len(), 1);
    }
    scenario(&s, "normal");
    s.run(REPORT, &[("OLP_DENY_AGENTS", "octos-kimi")], "", 5);
    let profile = s.path(".octos/olp/octos-kimi/profiles/octos-kimi.json");
    let before = fs::read_to_string(&profile).unwrap();
    fs::write(&profile, before.replace("fixture", "other")).unwrap();
    worker(&s, REPORT, 5);
    assert_eq!(calls(&s).len(), 1);
    fs::write(&profile, before).unwrap();
    assert_eq!(worker(&s, REPORT, 0)["status"], "done");
}

#[test]
fn octos_worker_rejects_another_owner_and_does_not_take_human_or_pane_work() {
    let s = setup(true, &[]);
    s.remote("m07", "attempt=2 progress 2 claimed", "manual", 0);
    assert_eq!(worker(&s, REPORT, 0)["status"], "idle");
    assert!(calls(&s).is_empty());
    let s = setup(true, &["--pane", "w2:p2"]);
    assert_eq!(worker(&s, REPORT, 0)["status"], "idle");
    let s = setup(true, &[]);
    scenario(&s, "checkpoint");
    worker(&s, &with(REPORT, &["--max-turns", "1"]), 0);
    let root = s.path(".octoloop-workers");
    fs::rename(&root, s.path("original-checkpoints")).unwrap();
    worker(&s, REPORT, 5);
    assert_eq!(calls(&s).len(), 1);
    assert_eq!(events(&s).len(), 3);
}

#[test]
fn octos_worker_enforces_delivery_mode_and_restarts_returned_work_in_new_sessions() {
    let s = setup(true, &[]);
    let wrong = with(PUSH, &["--report-as", "octos-deepseek"]);
    worker(&s, &wrong, 2);
    worker(&s, &with(REPORT, &["--report-as", "octos-deepseek"]), 5);
    assert_eq!(events(&s).len(), 2);
    scenario(&s, "reject");
    assert_eq!(worker(&s, REPORT, 0)["status"], "blocked");
    assert_eq!(events(&s).last().unwrap()["data"]["result"], "blocked");
    s.ok(&["card", "return", "2", "redo", "--log", "log"]);
    let new_attempt = raw_events(&s).pop().unwrap()["seq"].clone();
    scenario(&s, "fence");
    let result = worker(&s, REPORT, 0);
    assert_eq!(result["status"], "done");
    assert_eq!(result["attempt_seq"], new_attempt);
    let c = calls(&s);
    assert_eq!(c.len(), 4);
    assert_ne!(c[0]["sid"], c[2]["sid"]);
}

#[test]
fn octos_worker_lock_and_parent_death_fence_the_prior_process() {
    let s = setup(true, &[]);
    scenario(&s, "wait");
    let start = Instant::now();
    let mut child = s
        .cmd(BIN)
        .args(REPORT)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while calls(&s).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(10));
    }
    worker(&s, REPORT, 75);
    child.kill().unwrap();
    child.wait().unwrap();
    thread::sleep(Duration::from_millis(100));
    worker(&s, REPORT, 5);
    assert_eq!(calls(&s).len(), 1);
}

fn git_site(avoid: &[&str]) -> Site {
    let s = setup_mode(true, avoid, "push");
    connect(&s);
    s
}

fn connect(s: &Site) {
    s.ok(&["repo", "init", "../hub.git", "--board", "log"]);
    s.git(&["push", "-q", "../hub.git", "HEAD:refs/heads/main"]);
    s.ok(&[
        "repo",
        "connect-local",
        "--unit",
        "m07",
        "--repo",
        "../hub.git",
    ]);
    fs::write(s.path("project/local-only"), "private").unwrap();
}

#[test]
fn octos_worker_hub_rejects_manual_pushes_before_review_and_on_read_only_cards() {
    let manual = |s: &Site, rev: &str| {
        let git = || s.cmd("/usr/bin/git");
        let object = git().args(["rev-parse", rev]).output().unwrap();
        assert!(object.status.success());
        let sha = String::from_utf8(object.stdout).unwrap();
        let sha = sha.trim();
        let out = git()
            .args([
                "push",
                "-o",
                "olp-attempt=2",
                "-o",
                &format!("olp-verified={sha}:m07-octos-kimi"),
                "hub",
                &format!("{sha}:refs/heads/task/2"),
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("无头卡"),
            "{out:?}"
        );
    };
    let readonly = setup(false, &[]);
    connect(&readonly);
    manual(&readonly, "HEAD");
    let s = git_site(&[]);
    manual(&s, "HEAD");
    assert_eq!(
        worker(&s, &with(PUSH, &["--max-turns", "1"]), 0)["status"],
        "checkpoint"
    );
    let mark = raw_events(&s).pop().unwrap()["data"]["checkpoint"].clone();
    assert_eq!(mark["stage"], "review");
    let candidate = mark["candidate"].as_str().unwrap();
    manual(&s, candidate);
    assert_eq!(events(&s).len(), 3);
    assert_eq!(worker(&s, PUSH, 0)["head"], candidate);
    assert_eq!(calls(&s).len(), 2);
}

#[test]
fn octos_worker_pushes_the_reviewed_snapshot_and_confirms_the_hub_receipt() {
    let s = git_site(&[]);
    let result = worker(&s, PUSH, 0);
    assert_eq!(result["status"], "done");
    let c = calls(&s);
    assert_eq!(c[0]["mode"], "workspace_write");
    assert_eq!(c[1]["mode"], "read_only");
    let e = events(&s);
    assert_eq!(e.len(), 5);
    assert_eq!(e[3]["kind"], "pushed");
    assert_eq!(e[3]["data"]["sha"], result["head"]);
    assert_eq!(e[3]["data"]["verified_by"], "m07-octos-kimi");
    assert_eq!(e[4]["kind"], "ack");
    assert_eq!(e[4]["data"]["sha"], result["head"]);
    assert_eq!(e[4]["data"]["result"], "done");
    let ls = s
        .cmd("/usr/bin/git")
        .args([
            "--git-dir=../hub.git",
            "ls-tree",
            "--name-only",
            "-r",
            "refs/heads/task/2",
        ])
        .output()
        .unwrap();
    assert_eq!(ls.stdout, b"candidate.txt\n");
    assert!(!s.path("project/candidate.txt").exists());
    assert_eq!(
        fs::read_to_string(s.path("project/local-only")).unwrap(),
        "private"
    );
}

#[test]
fn octos_worker_excludes_runtime_files_and_respects_frozen_paths() {
    for mode in ["bad-path", "missing-file", "normal"] {
        let avoid = if mode == "normal" {
            &["--avoid", "candidate.txt"][..]
        } else {
            &[]
        };
        let s = git_site(avoid);
        scenario(&s, mode);
        worker(&s, PUSH, 5);
        assert_eq!(calls(&s).len(), 1);
        assert_eq!(events(&s).len(), 3);
    }
}

fn register(s: &Site, mode: &str) {
    s.ok(&[
        "unit",
        "register",
        "m07",
        "--hostname",
        "test-m07",
        "--mac",
        "aa:bb:cc:dd:ee:07",
        "--worker",
        mode,
    ]);
}

fn beat(s: &Site, mode: &str) -> Value {
    let mut args = vec![
        "remote",
        "worker",
        "--heartbeat",
        "--nonce",
        "fresh",
        "--delivery",
        "report",
    ];
    if mode != "report" {
        args.extend(["--report-as", mode]);
    }
    let mut b = worker(s, &args, 0);
    assert_eq!(b["worker"], mode);
    assert_eq!(b["permission"], "sandboxed");
    assert_eq!(b["agents"], json!([]));
    assert_eq!(b["checks"][1]["name"], "octos-worker");
    assert!(calls(s).is_empty());
    // The CI host's disk and NIC are not part of this protocol test.
    b["hostname"] = json!("test-m07");
    b["macs"] = json!(["aa:bb:cc:dd:ee:07"]);
    b["checks"][0]["ok"] = json!(true);
    b
}

#[test]
fn octos_worker_heartbeat_requires_hub_opt_in_and_scopes_dispatch() {
    let s = setup(true, &["--pane", "w2:p2"]);
    let b = beat(&s, "report");
    assert_eq!(b["checks"][1]["ok"], true);
    let receive = [
        "unit",
        "receive",
        "--unit",
        "m07",
        "--expect-nonce",
        "fresh",
    ];
    register(&s, "off");
    s.run(&receive, &[], &b.to_string(), 3);
    register(&s, "report");
    s.run(&receive, &[], &b.to_string(), 0);
    let status = s.json(&["unit", "status", "--json"]);
    assert_eq!(status["units"][0]["worker"], "report");
    assert_eq!(status["units"][0]["dispatchable"], true);
    let dispatch = [
        "card",
        "dispatch",
        "m07",
        "--title",
        "scope",
        "--log",
        "log",
        "--allow-busy",
    ];
    s.run(
        &with(
            &dispatch,
            &[
                "--impl",
                "codex",
                "--review",
                "octos-kimi",
                "--allow-reviewers",
            ],
        ),
        &[],
        "bad",
        1,
    );
    s.run(
        &with(
            &dispatch,
            &["--impl", "octos-deepseek", "--review", "octos-kimi"],
        ),
        &[],
        "test",
        0,
    );
    assert_eq!(events(&s)[2]["data"]["worker"], "report");
    worker(&s, PUSH, 5);
    let out = worker(&s, REPORT, 0);
    assert_eq!(out["card"], 3);
    assert_eq!(out["status"], "done");
    s.ok(&["unit", "set-state", "m07", "offline"]);
    worker(&s, REPORT, 5);
}

#[test]
fn octos_worker_preserves_claim_and_session_across_hub_compaction() {
    let s = setup(true, &[]);
    scenario(&s, "checkpoint");
    s.ok(&["card", "void", "1", "obsolete", "--log", "log"]);
    let first = worker(&s, &with(REPORT, &["--max-turns", "1"]), 0);
    assert_eq!(first["status"], "checkpoint");
    s.ok(&["log", "compact", "log", "--keep", "0", "--keep-days", "0"]);
    assert!(s.path("project/log/base.jsonl").is_file());
    assert!(s.path("project/log/archive/events-000001.jsonl").is_file());
    let last = worker(&s, REPORT, 0);
    assert_eq!(last["status"], "done");
    assert_eq!(first["attempt_seq"], last["attempt_seq"]);
    let c = calls(&s);
    assert_eq!(c.len(), 3);
    assert_eq!(c[0]["sid"], c[1]["sid"]);
    assert_ne!(c[0]["turn"], c[1]["turn"]);
    assert_eq!(worker(&s, REPORT, 0)["status"], "idle");
}

#[test]
fn octos_worker_checks_implicit_provider_at_dispatch_even_when_skipping_health() {
    let s = setup(false, &[]);
    let denied = s.run(
        &[
            "card",
            "dispatch",
            "m07",
            "--title",
            "forbidden",
            "--log",
            "log",
            "--allow-busy",
            "--skip-health",
        ],
        &[("OLP_DENY_AGENTS", "octos-deepseek")],
        "test",
        1,
    );
    assert!(String::from_utf8_lossy(&denied.stderr).contains("OLP_DENY_AGENTS"));
    assert_eq!(events(&s).len(), 2);
    assert!(calls(&s).is_empty());
}

#[test]
fn octos_worker_single_provider_admits_read_only_work_without_herdr() {
    let s = setup(false, &["--pane", "w2:p2"]);
    register(&s, "octos-deepseek");
    fs::remove_dir_all(s.path(".octos/olp/octos-kimi")).unwrap();
    let b = beat(&s, "octos-deepseek");
    s.run(&["unit", "receive"], &[], &b.to_string(), 0);
    let dispatch = [
        "card",
        "dispatch",
        "auto",
        "--title",
        "read only",
        "--log",
        "log",
        "--allow-busy",
    ];
    s.run(&dispatch, &[], "report", 0);
    let out = worker(&s, &with(REPORT, &["--report-as", "octos-deepseek"]), 0);
    assert_eq!(out["status"], "done");
    assert_eq!(calls(&s).len(), 1);
    assert_eq!(calls(&s)[0]["mode"], "read_only");
}

#[test]
fn octos_worker_unavailable_profile_is_not_a_healthy_unit() {
    let s = setup(true, &[]);
    register(&s, "report");
    scenario(&s, "wrong-permissions");
    let b = beat(&s, "report");
    assert_eq!(b["checks"][1]["ok"], false);
    s.run(&["unit", "receive"], &[], &b.to_string(), 0);
    assert_eq!(
        s.json(&["unit", "status", "--json"])["units"][0]["dispatchable"],
        false
    );
}

#[test]
fn octos_worker_timeout_keeps_the_sent_turn_fenced() {
    let s = setup(true, &[]);
    scenario(&s, "wait");
    let args = [
        "remote",
        "worker",
        "--delivery",
        "report",
        "--timeout",
        "2",
        "--json",
    ];
    let start = Instant::now();
    worker(&s, &args, 4);
    assert!(start.elapsed() < Duration::from_secs(15));
    worker(&s, REPORT, 5);
    assert_eq!(calls(&s).len(), 1);
}

#[test]
fn octos_worker_missing_post_receive_event_cannot_become_a_done_receipt() {
    let s = git_site(&[]);
    fs::remove_file(s.path("hub.git/hooks/post-receive")).unwrap();
    worker(&s, PUSH, 5);
    assert_eq!(events(&s).len(), 3);
    worker(&s, PUSH, 5);
    assert_eq!(calls(&s).len(), 2);
    assert_eq!(events(&s).len(), 3);
}

fn checkpoint(s: &Site) -> std::path::PathBuf {
    let mut paths = fs::read_dir(s.path(".octoloop-workers"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("checkpoint.json"))
        .filter(|p| p.exists());
    let path = paths.next().unwrap();
    assert!(paths.next().is_none());
    path
}

#[test]
fn octos_worker_rejects_rollback_tampering_and_second_claimants() {
    let s = setup(true, &[]);
    scenario(&s, "checkpoint");
    let one = with(REPORT, &["--max-turns", "1"]);
    worker(&s, &one, 0);
    let f = checkpoint(&s);
    let old = fs::read(&f).unwrap();
    let after = raw_events(&s);
    let mark = &after.last().unwrap()["data"]["checkpoint"];
    assert_eq!(mark["revision"], 2);
    assert_eq!(mark["turns"], 1);
    assert_eq!(mark["pending"], false);
    s.remote("m07", "attempt=2 progress 2 claimed", "manual", 3);
    s.remote("m07", "attempt=2 ack 2 done m07:race", "manual", 3);
    worker(&s, &one, 0);
    let current = fs::read(&f).unwrap();
    fs::write(&f, old).unwrap();
    let rollback = worker(&s, REPORT, 5);
    assert!(rollback["error"].as_str().unwrap().contains("检查点"));
    let tampered = String::from_utf8(current.clone())
        .unwrap()
        .replace("report complete", "unverified work");
    assert_ne!(tampered.as_bytes(), current);
    fs::write(&f, tampered).unwrap();
    worker(&s, REPORT, 5);
    assert_eq!(calls(&s).len(), 2);
    fs::write(&f, current).unwrap();
    assert_eq!(worker(&s, REPORT, 0)["status"], "done");
}

#[test]
fn octos_worker_rejects_modified_review_files_before_another_turn_or_push() {
    let s = git_site(&[]);
    let one = with(PUSH, &["--max-turns", "1"]);
    let result = worker(&s, &one, 0);
    assert_eq!(result["status"], "checkpoint");
    let raw: Value = serde_json::from_slice(&fs::read(checkpoint(&s)).unwrap()).unwrap();
    let dir = std::path::Path::new(raw["state"]["run"]["review"]["path"].as_str().unwrap());
    let file = dir.join("candidate.txt");
    fs::write(&file, "modified\n").unwrap();
    worker(&s, PUSH, 5);
    fs::write(&file, "reviewed\n").unwrap();
    fs::write(dir.join("extra"), "modified").unwrap();
    worker(&s, PUSH, 5);
    assert_eq!(calls(&s).len(), 1);
    assert_eq!(events(&s).len(), 3);
    fs::remove_file(dir.join("extra")).unwrap();
    assert_eq!(worker(&s, PUSH, 0)["status"], "done");
}

#[test]
fn octos_worker_disabled_or_voided_during_a_checkpoint_stays_stopped() {
    let s = setup(true, &[]);
    let args = with(REPORT, &["--max-turns", "1"]);
    scenario(&s, "checkpoint");
    worker(&s, &args, 0);
    s.ok(&["unit", "set-worker", "m07", "off"]);
    worker(&s, REPORT, 5);
    s.ok(&["unit", "set-worker", "m07", "push"]);
    worker(&s, REPORT, 5);
    assert_eq!(worker(&s, PUSH, 0)["status"], "idle");
    s.ok(&["unit", "set-worker", "m07", "report"]);
    s.ok(&["card", "void", "2", "withdrawn", "--log", "log"]);
    assert_eq!(worker(&s, REPORT, 0)["status"], "idle");
    assert_eq!(calls(&s).len(), 1);
    assert!(!events(&s).iter().any(|e| e["kind"] == "ack"));
}

#[test]
fn octos_worker_will_not_adopt_a_legacy_unscoped_card() {
    let s = Site::new();
    worker(&s, REPORT, 5);
    register(&s, "octos-deepseek");
    let args = with(REPORT, &["--report-as", "octos-deepseek"]);
    assert_eq!(worker(&s, &args, 0)["status"], "idle");
    assert_eq!(events(&s).len(), 1);
    assert!(calls(&s).is_empty());
}

#[test]
fn octos_worker_follow_announces_readiness_then_collects_a_new_task() {
    let s = setup(false, &["--pane", "w2:p2"]);
    let mut child = s
        .cmd(BIN)
        .args([
            "remote",
            "worker",
            "--follow",
            "--delivery",
            "report",
            "--report-as",
            "octos-deepseek",
            "--interval",
            "1",
            "--timeout",
            "10",
            "--json",
        ])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let beat = s.path(".octos/outer/units/heartbeat/m07.json");
    let mut dispatched = false;
    let mut done = false;
    while Instant::now() < until && child.try_wait().unwrap().is_none() {
        if !dispatched && beat.exists() {
            s.run(
                &[
                    "card",
                    "dispatch",
                    "m07",
                    "--log",
                    "log",
                    "--allow-busy",
                    "--skip-health",
                    "--title",
                    "after startup",
                ],
                &[],
                "new work",
                0,
            );
            dispatched = true;
        }
        if dispatched
            && fs::read_to_string(s.path("project/log/events-000001.jsonl"))
                .unwrap()
                .contains("\"kind\":\"ack\"")
        {
            done = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    child.wait().unwrap();
    assert!(dispatched && done);
    let b: Value = serde_json::from_slice(&fs::read(&beat).unwrap()).unwrap();
    assert_eq!(b["worker"], "octos-deepseek");
    assert!(b["nonce"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(calls(&s).len(), 1);
    assert_eq!(events(&s).last().unwrap()["card"], 3);
}

#[test]
fn octos_worker_refuses_go_once_even_with_a_healthy_single_profile() {
    let s = setup(false, &["--pane", "w2:p2"]);
    let b = beat(&s, "octos-deepseek");
    s.run(&["unit", "receive"], &[], &b.to_string(), 0);
    for n in ["1", "2"] {
        s.ok(&["card", "void", n, "withdrawn", "--log", "log"]);
    }
    let plan = json!({"id":"guarded","unit":"m07","title":"guarded","body":"do not run","go_once":["device-permit"]});
    fs::write(s.path("project/plan"), plan.to_string()).unwrap();
    s.ok(&["task", "add", "--plan", "plan", "--log", "log"]);
    let refused = s.run(&["task", "dispatch", "guarded", "--log", "log"], &[], "", 1);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("GO_ONCE"));
    assert!(calls(&s).is_empty());
    assert_eq!(events(&s).last().unwrap()["kind"], "task_created");
}
