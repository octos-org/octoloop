//! Black-box tests with a synthetic SSH forced command and external controller.
//! Reuses the environment guard, per-test project and heartbeats of olp_governance.
use super::{Site, UNTIL};
use serde_json::{Value, json};

const ACCEPT: &[&str] = &["card", "accept", "1", "checked", "--log", "log"];
const RETURN: &[&str] = &["card", "return", "1", "again", "--log", "log"];
const VOID: &[&str] = &["card", "void", "1", "stopped", "--log", "log"];
const JOBS: &[&str] = &["job", "status", "--log", "log"];
const STATUS: &[&str] = &["request", "status", "--log", "log"];
const ADD: &[&str] = &["task", "add", "--log", "log", "--plan", "plan"];
const WIRE: &str = "octoloop-request-v1";

fn digest(c: &str) -> String {
    c.repeat(64)
}
fn demand() -> Value {
    json!({"kind":"accelerator","count":8,"max_seconds":900})
}
fn grant(s: &Site, who: &str, role: &str) -> Value {
    s.json(&["request", "init", "--log", "log", "--project", "demo"]);
    s.json(&[
        "request",
        "grant",
        "--log",
        "log",
        "--subject",
        who,
        "--role",
        role,
        "--expires-at",
        UNTIL,
    ])
}
fn rpc(s: &Site, g: &Value, command: Value, code: i32) -> Value {
    let request = json!({"version":1,"project":"demo","command":command});
    let out = s.run(
        &[
            "request",
            "serve",
            "--log",
            "log",
            "--scope",
            g["scope"].as_str().unwrap(),
            "--subject",
            g["subject"].as_str().unwrap(),
            "--grant-seq",
            &g["grant_seq"].to_string(),
            "--json",
        ],
        &request.to_string(),
        &[("SSH_ORIGINAL_COMMAND", WIRE)],
        code,
    );
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    if code == 0 {
        assert_eq!(body["project"], "demo");
        body["data"].clone()
    } else {
        body
    }
}
fn submission(id: &str) -> Value {
    json!({"action":"submit","request":{"request_id":id,"title":format!("private-{id}"),
        "input_sha256":digest("a"),"resources":demand()}})
}
fn query(action: &str) -> Value {
    json!({"action":action,"request_id":"r1"})
}
fn plan(id: &str, reference: &Value) -> Value {
    json!({"id":id,"title":"reviewed","body":"private-body","unit":"m07","request_ref":reference})
}
fn link(s: &Site, g: &Value) -> Value {
    let r = rpc(s, g, submission("r1"), 0);
    s.unit("m07");
    s.add(plan("install", &r["request_ref"]));
    r
}
fn prepare(s: &Site, attempt: &str) -> Value {
    s.json(&[
        "job",
        "prepare",
        "install",
        "--log",
        "log",
        "--scheduler",
        "test-queue",
        "--input-sha256",
        &digest("a"),
        "--attempt-seq",
        attempt,
    ])
}
fn instance() -> Value {
    json!({"id":"720","submitted_at":"2026-12-20T05:02:00Z","restart_count":0})
}
fn running() -> Value {
    json!({"state":"running","resources":demand(),"allocation_sha256":digest("d")})
}
fn success() -> Value {
    json!({"state":"terminal","outcome":"succeeded","artifact_sha256":digest("b"),
    "usage":{"queue_seconds":12,"run_seconds":30,"cost_usd_micros":0}})
}
fn cleared() -> Value {
    json!({"state":"cleared","controller":{"source":"controller","sha256":digest("e")},
        "node":{"source":"device","sha256":digest("f")}})
}
fn report(job: &Value, seq: &Value, observation: Value) -> Value {
    json!({"job_ref":job["job_ref"],"attempt_seq":job["ticket"]["attempt_seq"],"previous_seq":seq,
        "observation_sha256":digest("c"),"instance":instance(),"observation":observation})
}
fn record(s: &Site, report: &Value, reconcile: bool, code: i32) -> Value {
    let args = &[
        "job",
        if reconcile { "reconcile" } else { "record" },
        "--log",
        "log",
        "--json",
    ];
    let bytes = s.run(args, &report.to_string(), &[], code).stdout;
    serde_json::from_slice(&bytes).unwrap()
}
fn step(s: &Site, job: &Value, seq: &Value, o: Value) -> Value {
    record(s, &report(job, seq, o), false, 0)["seq"].clone()
}
fn inbox(s: &Site) -> Value {
    let out = s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[("SSH_ORIGINAL_COMMAND", "inbox")],
        0,
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn queued(s: &Site) -> (Value, String, Value, Value) {
    let grant = grant(s, "alice", "member");
    link(s, &grant);
    let a = s.assign("install");
    let job = prepare(s, &a);
    let seq = step(s, &job, &job["seq"], json!({"state":"queued"}));
    (grant, a, job, seq)
}

#[test]
fn members_share_request_numbers_without_sharing_authority() {
    let s = Site::new();
    let a = grant(&s, "alice", "member");
    let b = grant(&s, "bob", "member");
    let watch = grant(&s, "ops", "observer");
    let first = rpc(&s, &a, submission("r1"), 0);
    assert_eq!(first["created"], true);
    let again = rpc(&s, &a, submission("r1"), 0);
    assert_eq!(again["created"], false);
    assert_eq!(again["request_ref"], first["request_ref"]);
    let mut other = submission("r1");
    other["request"]["resources"]["count"] = 1.into();
    rpc(&s, &a, other, 5);
    rpc(&s, &b, query("get"), 5);
    rpc(&s, &b, query("cancel"), 5);
    let second = rpc(&s, &b, submission("r1"), 0);
    assert_ne!(first["request_ref"], second["request_ref"]);
    assert_eq!(
        rpc(&s, &b, query("get"), 0)["request_ref"],
        second["request_ref"]
    );
    assert_eq!(
        rpc(&s, &a, json!({"action":"list"}), 0)["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let all = rpc(&s, &watch, json!({"action":"summary"}), 0);
    assert_eq!(all["requests"], 2);
    assert!(all["usage"]["cost_usd_micros"].is_null());
    for forbidden in [
        "alice",
        "bob",
        "private",
        "request_id",
        "request_ref",
        "subject",
    ] {
        assert!(!all.to_string().contains(forbidden));
    }
    assert_eq!(rpc(&s, &b, json!({"action":"summary"}), 0)["requests"], 1);
    for command in [
        query("get"),
        query("result"),
        query("cancel"),
        submission("r2"),
        json!({"action":"list"}),
    ] {
        rpc(&s, &watch, command, 5);
    }
    rpc(
        &s,
        &a,
        json!({"action":"get","subject":"bob","request_id":"r1"}),
        2,
    );
    rpc(&s, &a, json!({"action":"init","project":"other"}), 2);
    let mut injected = submission("r3");
    injected["request"]["argv"] = json!(["program"]);
    rpc(&s, &a, injected, 2);
    assert_eq!(s.json(STATUS)["requests"].as_array().unwrap().len(), 2);
    s.run(
        &["request", "init", "--log", "log", "--project", "other"],
        "",
        &[],
        5,
    );
    let t = Site::new();
    let alt = grant(&t, "alice", "member");
    rpc(&t, &a, submission("r1"), 5);
    assert_ne!(
        rpc(&t, &alt, submission("r1"), 0)["request_ref"],
        first["request_ref"]
    );
}

#[test]
fn cancellation_and_revocation_fence_planning_dispatch_and_wake() {
    let s = Site::new();
    let a = grant(&s, "alice", "member");
    let r = link(&s, &a);
    s.write("plan", plan("second", &r["request_ref"]).to_string());
    s.run(ADD, "", &[], 5);
    assert_eq!(rpc(&s, &a, query("cancel"), 0)["changed"], true);
    assert_eq!(rpc(&s, &a, query("cancel"), 0)["changed"], false);
    assert_eq!(rpc(&s, &a, query("get"), 0)["task_state"], "cancelled");
    s.run(super::DISPATCH, "", &[], 1);
    assert_eq!(
        s.json(&["task", "pull", "--log", "log"])["selected"],
        json!([])
    );
    let s = Site::new();
    let a = grant(&s, "alice", "member");
    link(&s, &a);
    let attempt = s.assign("install");
    assert_eq!(inbox(&s)["items"].as_array().unwrap().len(), 1);
    let revoke = [
        "request",
        "revoke",
        "--log",
        "log",
        "--subject",
        "alice",
        "--grant-seq",
        &a["grant_seq"].to_string(),
    ];
    s.ok(&revoke);
    rpc(&s, &a, query("get"), 5);
    let fresh = grant(&s, "alice", "member");
    assert_ne!(fresh["grant_seq"], a["grant_seq"]);
    rpc(&s, &fresh, query("get"), 5);
    rpc(&s, &fresh, query("cancel"), 5);
    rpc(&s, &fresh, submission("r1"), 5);
    let dashboard = rpc(&s, &fresh, json!({"action":"dashboard"}), 0);
    assert_eq!(dashboard["summary"]["requests"], 0);
    assert_eq!(dashboard["page"]["items"], json!([]));
    assert_eq!(rpc(&s, &fresh, submission("r2"), 0)["created"], true);
    s.run(&revoke, "", &[], 5);
    rpc(&s, &a, query("get"), 5);
    assert_eq!(inbox(&s)["items"], json!([]));
    assert_eq!(s.status("install")["request"]["active"], false);
    s.run(
        &[
            "job",
            "prepare",
            "install",
            "--log",
            "log",
            "--scheduler",
            "test-queue",
            "--input-sha256",
            &digest("a"),
            "--attempt-seq",
            &attempt,
        ],
        "",
        &[],
        5,
    );
    s.done("1", &attempt);
    s.run(ACCEPT, "", &[], 1);
    s.ok(VOID);
}

#[test]
fn external_job_retries_and_cleanup_do_not_grant_early_acceptance() {
    let s = Site::new();
    let (g, a, j, q) = queued(&s);
    assert_eq!(j["created"], true);
    assert_eq!(prepare(&s, &a)["created"], false);
    let check = [
        "job",
        "check",
        j["job_ref"].as_str().unwrap(),
        "--log",
        "log",
    ];
    assert_eq!(s.json(&check)["read_only"], true);
    let start = report(&j, &q, running());
    let mut bad = start.clone();
    bad["instance"]["restart_count"] = 1.into();
    record(&s, &bad, false, 5);
    bad = start.clone();
    bad["instance"]["submitted_at"] = "2026-12-21T05:02:00Z".into();
    record(&s, &bad, false, 5);
    bad = start.clone();
    bad["observation"]["resources"]["count"] = 4.into();
    record(&s, &bad, false, 5);
    let started = record(&s, &start, false, 0);
    assert_eq!(started["new_start"], true);
    assert_eq!(record(&s, &start, false, 0)["new_start"], false);
    s.run(&check, "", &[], 5);
    s.run(RETURN, "", &[], 1);
    s.run(VOID, "", &[], 1);
    let end = step(&s, &j, &started["seq"], success());
    assert_eq!(rpc(&s, &g, query("get"), 0)["job"]["released"], false);
    s.done("1", &a);
    s.run(ACCEPT, "", &[], 1);
    let mut partial = cleared();
    partial["node"]["source"] = "controller".into();
    record(&s, &report(&j, &end, partial), false, 5);
    let clean = step(&s, &j, &end, cleared());
    s.run(ACCEPT, "", &[], 1);
    rpc(&s, &g, query("result"), 5);
    s.done("1", &a);
    s.ok(ACCEPT);
    let reply = rpc(&s, &g, query("result"), 0);
    assert_eq!(reply["result"]["artifact_sha256"], digest("b"));
    assert_eq!(reply["result"]["passes"], true);
    assert!(!reply.to_string().contains("private"));
    assert!(!reply.to_string().contains("job_ref"));
    let total = rpc(&s, &g, json!({"action":"summary"}), 0);
    assert_eq!(total["usage"]["resource_seconds"]["accelerator"], 240);
    assert_eq!(total["usage"]["cost_usd_micros"], 0);
    assert_eq!(s.json(JOBS)["jobs"][0]["seq"], clean);
    rpc(&s, &g, query("cancel"), 5);
    s.ok(RETURN);
    rpc(&s, &g, query("result"), 5);
    record(&s, &start, false, 5);
    assert!(s.status("install")["request"]["job"].is_null());
}

#[test]
fn cancellation_is_not_release_and_uncertainty_requires_reconciliation() {
    let s = Site::new();
    let (g, _, j, q) = queued(&s);
    let unknown = step(&s, &j, &q, json!({"state":"unknown"}));
    assert_eq!(inbox(&s)["items"], json!([]));
    record(&s, &report(&j, &unknown, running()), false, 5);
    record(&s, &report(&j, &unknown, running()), true, 5);
    rpc(&s, &g, query("cancel"), 0);
    let status = &s.json(JOBS)["jobs"][0];
    assert_eq!(status["cancel_requested"], true);
    assert_eq!(status["released"], false);
    s.run(VOID, "", &[], 1);
    let resume = report(&j, &unknown, json!({"state":"queued"}));
    let seq = record(&s, &resume, true, 0)["seq"].clone();
    record(&s, &report(&j, &seq, running()), false, 5);
    let terminal = step(
        &s,
        &j,
        &seq,
        json!({"state":"terminal","outcome":"cancelled"}),
    );
    let held = step(&s, &j, &terminal, json!({"state":"quarantined"}));
    let cleanup = report(&j, &held, cleared());
    record(&s, &cleanup, false, 5);
    record(&s, &cleanup, true, 0);
    assert_eq!(s.json(JOBS)["jobs"][0]["released"], true);
    s.run(RETURN, "", &[], 1);
    s.ok(VOID);
    rpc(&s, &g, query("result"), 5);
}

fn race(f: impl Fn() -> Value + Sync) -> Vec<Value> {
    std::thread::scope(|scope| {
        let handles = (0..6).map(|_| scope.spawn(&f)).collect::<Vec<_>>();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

#[test]
fn concurrent_submission_and_start_each_have_one_winner() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let submitted = race(|| rpc(&s, &g, submission("r1"), 0));
    assert_eq!(submitted.iter().filter(|v| v["created"] == true).count(), 1);
    s.unit("m07");
    s.add(plan("install", &submitted[0]["request_ref"]));
    let attempt = s.assign("install");
    let jobs = race(|| prepare(&s, &attempt));
    assert_eq!(jobs.iter().filter(|j| j["created"] == true).count(), 1);
    let j = &jobs[0];
    let seq = step(&s, j, &j["seq"], json!({"state":"queued"}));
    let start = report(j, &seq, running());
    let reports = race(|| record(&s, &start, false, 0));
    assert_eq!(reports.iter().filter(|v| v["new_start"] == true).count(), 1);
    assert!(reports.iter().all(|v| v["seq"] == reports[0]["seq"]));
    let mut conflict = start;
    conflict["observation_sha256"] = digest("9").into();
    record(&s, &conflict, false, 5);
    assert_eq!(s.json(JOBS)["jobs"].as_array().unwrap().len(), 1);
}

#[test]
fn stop_intents_pin_the_instance_and_never_reissue_after_lost_confirmation() {
    let s = Site::new();
    let (g, _, j, queued) = queued(&s);
    let stop = report(&j, &queued, json!({"state":"stop_reserved"}));
    record(&s, &stop, false, 5);
    rpc(&s, &g, query("cancel"), 0);
    let mut recycled = stop.clone();
    recycled["instance"]["submitted_at"] = "2026-12-20T07:30:01Z".into();
    record(&s, &recycled, false, 5);
    let replies = race(|| record(&s, &stop, false, 0));
    assert_eq!(replies.iter().filter(|r| r["new_stop"] == true).count(), 1);
    let version = &replies[0]["seq"];
    assert!(
        replies
            .iter()
            .all(|r| r["seq"] == *version && r["new_start"] == false)
    );
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "confirm_stop");
    assert_eq!(rpc(&s, &g, query("get"), 0)["job"]["phase"], "stopping");
    record(&s, &report(&j, version, running()), false, 5);
    record(&s, &report(&j, version, success()), false, 5);
    record(
        &s,
        &report(&j, version, json!({"state":"stop_reserved"})),
        false,
        5,
    );
    let lost = step(&s, &j, version, json!({"state":"unknown"}));
    record(&s, &report(&j, &lost, json!({"state":"queued"})), true, 5);
    let _ = s.compact();
    assert_eq!(record(&s, &stop, false, 0)["new_stop"], false);
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "manual_review");
    let end = record(
        &s,
        &report(&j, &lost, json!({"state":"terminal","outcome":"cancelled"})),
        true,
        0,
    );
    s.run(VOID, "", &[], 1);
    step(&s, &j, &end["seq"], cleared());
    s.ok(VOID);
    assert_eq!(s.json(TRIAGE)["count"], 0);
}

#[test]
fn grant_withdrawal_can_stop_running_work_without_inventing_its_outcome() {
    let s = Site::new();
    let (g, _, j, q) = queued(&s);
    let started = step(&s, &j, &q, running());
    s.ok(&[
        "request",
        "revoke",
        "--log",
        "log",
        "--subject",
        "alice",
        "--grant-seq",
        &g["grant_seq"].to_string(),
    ]);
    let fresh = grant(&s, "alice", "member");
    let stop = record(
        &s,
        &report(&j, &started, json!({"state":"stop_reserved"})),
        false,
        0,
    );
    assert_eq!(stop["new_stop"], true);
    assert_eq!(s.json(JOBS)["jobs"][0]["released"], false);
    // The scheduler can observe a successful exit while the stop is in flight.
    let end = step(&s, &j, &stop["seq"], success());
    step(&s, &j, &end, cleared());
    let status = s.json(STATUS);
    assert_eq!(status["summary"]["outcomes"]["succeeded"], 1);
    assert_eq!(status["summary"]["usage"]["run_seconds"], 30);
    assert_eq!(status["requests"][0]["result_ready"], false);
    rpc(&s, &fresh, query("result"), 5);
    s.run(ACCEPT, "", &[], 1);
    s.ok(VOID);
}

#[test]
fn project_archive_preserves_receipts_balances_and_personal_results() {
    let s = Site::new();
    let (g, a, j, q) = queued(&s);
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "pickup",
        &[(
            "SSH_ORIGINAL_COMMAND",
            &format!("attempt={a} progress 1 claimed"),
        )],
        0,
    );
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "in=150 out=50 cost=0.125 seconds=2 model=private-service",
        &[("SSH_ORIGINAL_COMMAND", "usage 1")],
        0,
    );
    let run = step(&s, &j, &q, running());
    let end = step(&s, &j, &run, success());
    let clean = report(&j, &end, cleared());
    record(&s, &clean, false, 0);
    s.done("1", &a);
    s.ok(ACCEPT);
    let answer = rpc(&s, &g, query("result"), 0);
    let usage = rpc(&s, &g, json!({"action":"summary"}), 0);
    assert_eq!(usage["unit_usage"]["input_tokens"], 150);
    assert_eq!(usage["unit_usage"]["cost_usd"], 0.125);
    assert_eq!(usage["usage"]["cost_usd_micros"], 0);
    assert!(!usage.to_string().contains("private-service"));
    let before = s.json(JOBS);
    assert_eq!(s.compact()["cards_archived"], json!([1]));
    assert_eq!(s.json(JOBS), before);
    assert_eq!(rpc(&s, &g, query("result"), 0), answer);
    assert_eq!(rpc(&s, &g, json!({"action":"summary"}), 0), usage);
    assert_eq!(rpc(&s, &g, submission("r1"), 0)["created"], false);
    assert_eq!(record(&s, &clean, false, 0)["changed"], false);
    assert_eq!(s.status("install")["satisfies_dependencies"], true);
    let feed = s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[("SSH_ORIGINAL_COMMAND", "events")],
        0,
    );
    assert!(
        !String::from_utf8(feed.stdout)
            .unwrap()
            .contains("project_event")
    );
}

#[test]
fn unconfirmed_submission_never_reissues_or_invents_an_instance() {
    let s = Site::new();
    let g = grant(&s, "bob", "member");
    link(&s, &g);
    let a = s.assign("install");
    let j = prepare(&s, &a);
    let mut lost = report(&j, &j["seq"], json!({"state":"unknown"}));
    lost["instance"] = Value::Null;
    let unknown = record(&s, &lost, false, 0);
    s.run(
        &[
            "job",
            "prepare",
            "install",
            "--log",
            "log",
            "--scheduler",
            "test-queue",
            "--input-sha256",
            &digest("a"),
            "--attempt-seq",
            &a,
        ],
        "",
        &[],
        5,
    );
    s.run(RETURN, "", &[], 1);
    let mut none = report(
        &j,
        &unknown["seq"],
        json!({"state":"terminal","outcome":"not_submitted"}),
    );
    record(&s, &none, true, 5);
    none["instance"] = Value::Null;
    let end = record(&s, &none, true, 0);
    let mut release = report(&j, &end["seq"], cleared());
    record(&s, &release, false, 5);
    release["instance"] = Value::Null;
    record(&s, &release, false, 0);
    s.ok(RETURN);
    let next = prepare(&s, &s.status("install")["attempt_seq"].to_string());
    assert_ne!(next["job_ref"], j["job_ref"]);
    record(&s, &lost, false, 5);
}

#[test]
fn unknown_settlement_requires_clearance_and_fences_reissue() {
    let s = Site::new();
    let g = grant(&s, "bob", "member");
    link(&s, &g);
    let a = s.assign("install");
    let j = prepare(&s, &a);
    let obs = json!({"state":"terminal","outcome":"unknown_settled"});
    let mut terminal = report(&j, &j["seq"], obs);
    terminal["instance"] = Value::Null;
    record(&s, &terminal, false, 5);
    let mut lost = report(&j, &j["seq"], json!({"state":"unknown"}));
    lost["instance"] = Value::Null;
    let unknown = record(&s, &lost, false, 0);
    terminal["previous_seq"] = unknown["seq"].clone();
    record(&s, &terminal, false, 5);
    for (field, val) in [
        ("usage", json!({"queue_seconds":0,"run_seconds":0})),
        ("artifact_sha256", json!(digest("c"))),
    ] {
        let mut bad = terminal.clone();
        bad["observation"][field] = val;
        record(&s, &bad, true, 5);
    }
    let end = record(&s, &terminal, true, 0);
    assert_eq!(s.json(JOBS)["jobs"][0]["outcome"], "unknown_settled");
    assert_eq!(s.json(JOBS)["jobs"][0]["released"], false);
    let mut clear = report(&j, &end["seq"], cleared());
    clear["instance"] = Value::Null;
    let mut conflict = clear.clone();
    conflict["observation"]["node"] = clear["observation"]["controller"].clone();
    record(&s, &conflict, false, 5);
    record(&s, &clear, false, 0);
    let archived = &s.json(JOBS)["jobs"][0];
    assert_eq!(archived["released"], true);
    assert_eq!(archived["outcome"], "unknown_settled");
    assert!(archived["usage"].is_null() && archived["instance"].is_null());
    s.run(RETURN, "", &[], 1);
    let other = Site::new();
    let (_, _, bound, seq) = queued(&other);
    let mut m = report(&bound, &seq, json!({"state":"unknown"}));
    let u = record(&other, &m, false, 0);
    m["previous_seq"] = u["seq"].clone();
    m["observation"] = terminal["observation"].clone();
    record(&other, &m, true, 5);
}

#[test]
fn independent_members_cannot_bind_the_same_scheduler_instance() {
    let s = Site::new();
    let (alice, _, j, seq) = queued(&s);
    let bob = grant(&s, "bob", "member");
    let other = rpc(&s, &bob, submission("r1"), 0);
    s.unit("m08");
    let mut b = plan("other", &other["request_ref"]);
    b["unit"] = "m08".into();
    s.add(b);
    let attempt = s.assign("other");
    let j2 = s.json(&[
        "job",
        "prepare",
        "other",
        "--log",
        "log",
        "--attempt-seq",
        &attempt,
        "--scheduler",
        "test-queue",
        "--input-sha256",
        &digest("a"),
    ]);
    let mut queue = report(&j2, &j2["seq"], json!({"state":"queued"}));
    record(&s, &queue, false, 5);
    queue["instance"]["submitted_at"] = "2026-12-22T06:02:00Z".into();
    record(&s, &queue, false, 5);
    let stop = step(
        &s,
        &j,
        &seq,
        json!({"state":"terminal","outcome":"cancelled"}),
    );
    record(&s, &queue, false, 5);
    step(&s, &j, &stop, cleared());
    record(
        &s,
        &report(&j2, &j2["seq"], json!({"state":"queued"})),
        false,
        5,
    );
    record(&s, &queue, false, 0);
    assert_eq!(rpc(&s, &bob, query("get"), 0)["job"]["phase"], "queued");
    assert_eq!(rpc(&s, &alice, query("get"), 0)["job"]["phase"], "cleared");
}

#[test]
fn ordinary_requests_need_no_external_scheduler_and_legacy_plans_remain_valid() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let mut submit = submission("r1");
    submit["request"]
        .as_object_mut()
        .unwrap()
        .remove("resources");
    let r = rpc(&s, &g, submit, 0);
    s.unit("m07");
    let mut escalated = plan("changed", &r["request_ref"]);
    escalated["resource"] = json!({"id":"device","generation":8});
    s.write("plan", escalated.to_string());
    s.run(ADD, "", &[], 5);
    s.add(plan("install", &r["request_ref"]));
    let attempt = s.assign("install");
    s.run(
        &[
            "job",
            "prepare",
            "install",
            "--log",
            "log",
            "--scheduler",
            "test-queue",
            "--input-sha256",
            &digest("a"),
            "--attempt-seq",
            &attempt,
        ],
        "",
        &[],
        5,
    );
    s.done("1", &attempt);
    s.ok(ACCEPT);
    assert_eq!(rpc(&s, &g, query("result"), 0)["result"]["passes"], true);
    s.add(json!({"id":"legacy","title":"old","unit":"m07","body":"original"}));
    assert!(s.status("legacy")["plan"].get("request_ref").is_none());
    assert!(s.status("legacy").get("request").is_none());
}

#[test]
fn member_wire_rejects_mixed_commands_role_spoofing_and_stale_leases() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let args = [
        "request",
        "serve",
        "--log",
        "log",
        "--scope",
        g["scope"].as_str().unwrap(),
        "--subject",
        "alice",
        "--grant-seq",
        &g["grant_seq"].to_string(),
        "--json",
    ];
    let payload = json!({"version":1,"project":"demo","command":submission("r1")});
    let before = s.json(STATUS);
    for cmd in [
        "",
        "octoloop-request-v1 --role admin",
        "job record",
        "octoloop-request-v1\nextra",
    ] {
        s.run(
            &args,
            &payload.to_string(),
            &[("SSH_ORIGINAL_COMMAND", cmd)],
            5,
        );
    }
    let mut wrong = payload.clone();
    wrong["project"] = "other".into();
    s.run(
        &args,
        &wrong.to_string(),
        &[("SSH_ORIGINAL_COMMAND", WIRE)],
        5,
    );
    for input in [
        r#"{"version":1,"version":1,"project":"demo","command":{"action":"summary"}}"#.to_owned(),
        r#"{"version":1,"project":"demo","command":{"action":"summary","role":"owner"}}"#
            .to_owned(),
        " ".repeat(65537),
    ] {
        s.run(&args, &input, &[("SSH_ORIGINAL_COMMAND", WIRE)], 2);
    }
    s.run(
        &args,
        &payload.to_string(),
        &[("SSH_ORIGINAL_COMMAND", WIRE), ("OLP_DUTY_LEASE", "stale")],
        6,
    );
    assert_eq!(s.json(STATUS), before);
    assert_eq!(
        s.json(&["request", "schema", "--json"])["additionalProperties"],
        false
    );
    s.run(
        &["request", "send", "--hub=-BadOption"],
        &payload.to_string(),
        &[],
        2,
    );
}

#[test]
fn external_resource_approval_is_checked_again_after_queueing() {
    let s = Site::new();
    s.init("resources");
    let grant = grant(&s, "alice", "member");
    link(&s, &grant);
    assert_eq!(s.status("install")["requires_human_approval"], true);
    s.run(super::DISPATCH, "", &[], 5);
    s.authorize(&[]);
    let a = s.assign("install");
    let job = prepare(&s, &a);
    let q = step(&s, &job, &job["seq"], json!({"state":"queued"}));
    let check = [
        "job",
        "check",
        job["job_ref"].as_str().unwrap(),
        "--log",
        "log",
    ];
    s.ok(&check);
    s.ok(&[
        "approval", "revoke", "install", "--log", "log", "--reason", "stop",
    ]);
    s.run(&check, "", &[], 5);
    record(&s, &report(&job, &q, running()), false, 5);
    // Revoked work may still be reconciled and released.
    let end = step(
        &s,
        &job,
        &q,
        json!({"state":"terminal","outcome":"cancelled"}),
    );
    step(&s, &job, &end, cleared());
    s.ok(VOID);
}

#[test]
fn one_shot_handoff_requires_the_running_instance_and_the_exact_plan() {
    use sha2::{Digest, Sha256};
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let r = rpc(&s, &g, submission("r1"), 0);
    s.unit("m07");
    let mut p = plan("install", &r["request_ref"]);
    p["go_once"] = json!(["run-9"]);
    s.write("plan", p.to_string());
    s.run(ADD, "", &[], 5);
    p["resource"] = json!({"id":"device","generation":9});
    let observations = ["observer-a", "observer-b"].map(|source| {
        json!({"source":source,"state":"ABSENT",
        "generation":9,"observed_at":chrono::Utc::now(),"expires_at":UNTIL,
        "evidence_sha256":if source=="observer-a"{digest("b")}else{digest("c")}})
    });
    s.write(
        "proof",
        json!({"unit":"m07","resource":"device","observations":observations}).to_string(),
    );
    let path = "slot/manifest.json";
    let env = [("OLP_PROTECT_MANIFEST", path)];
    let program = digest("d");
    let manifest = s.json(&[
        "resource",
        "handoff",
        "init",
        "--root",
        "slot",
        "--proof",
        "proof",
        "--program-sha256",
        &program,
    ]);
    s.add(p);
    let assigned = s.run(super::DISPATCH, "", &env, 0);
    let a = serde_json::from_slice::<Value>(&assigned.stdout).unwrap()["attempt_seq"].to_string();
    let mut plan = json!({"version":1,"program":s.path("never-runs"),"id":"run-9","timeout_secs":20,
        "cwd":s.0.path(),"program_sha256":program,"expires_at":UNTIL,
        "resource":{"id":"device","generation":9,"unit":"m07","card":1,"evidence_sha256":manifest["evidence_sha256"]}});
    let bytes = plan.to_string();
    s.write("trial", &bytes);
    let handoff = [
        "resource",
        "handoff",
        "prepare",
        "--log",
        "log",
        "--task",
        "install",
        "--attempt-seq",
        &a,
        "--plan",
        "trial",
        "--protect-manifest",
        path,
    ];
    s.run(&handoff, "", &[], 5);
    let init = s.run(
        &[
            "job",
            "prepare",
            "install",
            "--log",
            "log",
            "--attempt-seq",
            &a,
            "--scheduler",
            "test-queue",
            "--input-sha256",
            &digest("a"),
        ],
        "",
        &env,
        0,
    );
    let j: Value = serde_json::from_slice(&init.stdout).unwrap();
    let queued = step(&s, &j, &j["seq"], json!({"state":"queued"}));
    s.run(&handoff, "", &[], 5);
    let start = ["job", "record", "--log", "log", "--json"];
    s.run(&start, &report(&j, &queued, running()).to_string(), &env, 5);
    let mut ready = running();
    ready["execution_sha256"] = format!("{:x}", Sha256::digest(bytes.as_bytes())).into();
    s.run(&start, &report(&j, &queued, ready).to_string(), &env, 0);
    let order = s.json(&handoff);
    assert_eq!(order["attempt_seq"].to_string(), a);
    plan["timeout_secs"] = 19.into();
    s.write("trial", plan.to_string());
    s.run(&handoff, "", &[], 5);
    s.write("trial", bytes);
    rpc(&s, &g, query("cancel"), 0);
    s.run(&handoff, "", &[], 5);
    assert!(!s.path("slot/ledger/run-9").exists());
}

#[cfg(unix)]
#[test]
fn request_send_uses_a_fixed_ssh_command_and_bounded_stdin() {
    use std::os::unix::fs::PermissionsExt;
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let script = format!(
        r#"#!/bin/sh
set -eu
for arg in "$@"; do
  case "$arg" in *private*|*request_id*) exit 2;; esac
  done_marker="$arg"
done
test "$done_marker" = octoloop-request-v1
export SSH_ORIGINAL_COMMAND="$done_marker"
exec "$FIXTURE_BIN" request serve --log log --subject alice --grant-seq {} --scope {} --json
"#,
        g["grant_seq"],
        g["scope"].as_str().unwrap()
    );
    s.write("ssh", script);
    std::fs::set_permissions(s.path("ssh"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:/usr/bin:/bin", s.0.path().display());
    let out = s.run(
        &["request", "send", "--hub", "demo-alias", "--json"],
        &json!({"version":1,"project":"demo","command":submission("r1")}).to_string(),
        &[("PATH", &path), ("FIXTURE_BIN", super::BIN)],
        0,
    );
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["data"]["created"], true);
    assert_eq!(s.json(STATUS)["requests"][0]["subject"], "alice");
    let other = grant(&s, "bob", "member");
    rpc(&s, &other, submission("other-key"), 0);
    let page = s.run(
        &[
            "request",
            "dashboard",
            "--project",
            "demo",
            "--hub",
            "demo-alias",
            "--html",
        ],
        "",
        &[("PATH", &path), ("FIXTURE_BIN", super::BIN)],
        0,
    );
    let html = String::from_utf8(page.stdout).unwrap();
    assert!(html.contains("<code>r1</code>"));
    assert!(html.contains("default-src 'none'"));
    assert!(!html.contains("other-key") && !html.contains("private") && !html.contains("<script"));
}

fn pending(s: &Site, grant: &Value, name: &str, unit: &str, priority: u16) {
    let r = rpc(s, grant, submission(name), 0);
    let mut p = plan(name, &r["request_ref"]);
    p["unit"] = unit.into();
    p["priority"] = priority.into();
    s.add(p);
}

#[test]
fn member_balancing_is_opt_in_and_charges_only_selected_work() {
    let s = Site::new();
    let a = grant(&s, "alice", "member");
    let b = grant(&s, "bob", "member");
    for u in ["m01", "m02", "m03", "m04"] {
        s.unit(u);
    }
    pending(&s, &a, "blocked", "m01", 99);
    rpc(&s, &a, json!({"action":"cancel","request_id":"blocked"}), 0);
    pending(&s, &a, "a-first", "m01", 20);
    pending(&s, &a, "a-next", "m02", 20);
    pending(&s, &b, "b-first", "m03", 20);
    pending(&s, &b, "b-next", "m04", 20);
    let before = s.json(STATUS);
    let mut args = vec!["task", "pull", "--log", "log", "--limit", "4"];
    let old = s.json(&args);
    assert_eq!(old["selected"][1]["id"], "a-next");
    assert!(old["selected"][0].get("member_load").is_none());
    args.push("--balance-members");
    let preview = s.json(&args);
    assert_eq!(s.json(STATUS), before);
    assert_eq!(preview["blocked"][0]["id"], "blocked");
    let expected = ["a-first", "b-first", "a-next", "b-next"];
    for (i, id) in expected.iter().enumerate() {
        let row = &preview["selected"][i];
        assert_eq!(row["id"], *id, "{preview}");
        assert_eq!(row["member_load"]["selected_this_round"], i / 2);
    }
    s.ok(&[
        "task",
        "configure",
        "--log",
        "log",
        "--mode",
        "auto",
        "--max-active",
        "3",
    ]);
    args.push("--apply");
    let applied = s.json(&args);
    assert_eq!(applied["selected"].as_array().unwrap().len(), 3);
    for (i, id) in expected.iter().enumerate().take(3) {
        assert_eq!(applied["selected"][i]["id"], *id);
    }
    assert!(s.json(&args)["selected"].as_array().unwrap().is_empty());
}

#[test]
fn member_balancing_keeps_priority_and_uses_live_and_archived_turns() {
    let s = Site::new();
    let a = grant(&s, "alice", "member");
    let b = grant(&s, "bob", "member");
    for u in ["m01", "m02", "m03", "m04"] {
        s.unit(u);
    }
    pending(&s, &a, "a-open", "m01", 0);
    s.assign("a-open");
    pending(&s, &a, "a-normal", "m02", 1);
    pending(&s, &b, "b-normal", "m03", 1);
    let args = [
        "task",
        "pull",
        "--log",
        "log",
        "--balance-members",
        "--limit",
        "2",
    ];
    let first = s.json(&args);
    assert_eq!(first["selected"][0]["id"], "b-normal");
    assert_eq!(first["selected"][1]["member_load"]["open_at_snapshot"], 1);
    s.ok(VOID);
    let _ = s.compact();
    let next = s.json(&args);
    assert_eq!(next["selected"][0]["id"], "b-normal");
    assert_eq!(next["selected"][1]["member_load"]["open_at_snapshot"], 0);
    assert!(next["selected"][1]["member_load"]["last_attempt_seq"].is_number());
    pending(&s, &a, "a-urgent", "m04", 2);
    assert_eq!(s.json(&args)["selected"][0]["id"], "a-urgent");
}

#[test]
fn scoped_snapshots_hide_labels_and_account_for_failure_and_missing_cost() {
    let s = Site::new();
    let (a, _, j, q) = queued(&s);
    let b = grant(&s, "bob", "member");
    let ops = grant(&s, "observer", "observer");
    rpc(&s, &b, submission("isolated"), 0);
    let run = step(&s, &j, &q, running());
    let end = step(
        &s,
        &j,
        &run,
        json!({"state":"terminal","outcome":"failed","usage":{
        "queue_seconds":11,"run_seconds":77,"cost_usd_micros":1300}}),
    );
    let mine = rpc(&s, &a, json!({"action":"dashboard"}), 0);
    assert_eq!(mine["role"], "member");
    assert_eq!(mine["summary"]["usage"]["failed_cost_usd_micros"], 1300);
    assert_eq!(
        mine["summary"]["usage"]["resource_seconds"]["accelerator"],
        616
    );
    assert_eq!(mine["summary"]["outcomes"]["failed"], 1);
    assert_eq!(mine["summary"]["unreleased_jobs"], 1);
    assert_eq!(mine["page"]["items"][0]["request_id"], "r1");
    assert!(!mine.to_string().contains("isolated"));
    let next = rpc(
        &s,
        &a,
        json!({"action":"dashboard","after":mine["page"]["next"]}),
        0,
    );
    assert_eq!(next["page"]["items"], json!([]));
    let summary = rpc(&s, &ops, json!({"action":"dashboard"}), 0);
    assert_eq!(summary["role"], "observer");
    assert_eq!(summary["summary"]["requests"], 2);
    assert!(summary.get("page").is_none());
    for forbidden in [
        "alice",
        "bob",
        "accelerator",
        "private",
        "isolated",
        "r1",
        "request_ref",
        "job_ref",
        "instance",
    ] {
        assert!(!summary.to_string().contains(forbidden), "{forbidden}");
    }
    let admin = s.json(STATUS);
    assert_eq!(
        admin["by_member"]["alice"]["usage"]["cost_usd_micros"],
        1300
    );
    assert!(admin["by_member"]["bob"]["usage"]["cost_usd_micros"].is_null());
    assert!(admin["by_member"]["alice"]["unit_usage"]["input_tokens"].is_null());
    step(&s, &j, &end, cleared());
    assert_eq!(
        rpc(&s, &ops, json!({"action":"summary"}), 0)["unreleased_jobs"],
        0
    );
    s.ok(VOID);
}

#[test]
fn queued_jobs_pin_the_delivery_and_cancelled_members_cannot_push() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    link(&s, &g);
    let a = s.assign("install");
    s.git_setup();
    let push = &[
        "repo",
        "push",
        "1",
        "--verified-by",
        "m07-codex",
        "--attempt-seq",
        &a,
    ];
    s.ok(push);
    let j = prepare(&s, &a);
    assert_eq!(j["ticket"]["head"], s.git(&["rev-parse", "HEAD"]));
    let q = step(&s, &j, &j["seq"], json!({"state":"queued"}));
    s.git(&["commit", "--allow-empty", "-q", "-m", "new version"]);
    s.ok(push);
    record(&s, &report(&j, &q, running()), false, 5);
    rpc(&s, &g, query("cancel"), 0);
    let accepted = s.git(&["--git-dir", "hub.git", "rev-parse", "refs/heads/task/1"]);
    s.git(&["commit", "--allow-empty", "-q", "-m", "cancelled"]);
    s.run(push, "", &[], 1);
    assert_eq!(
        s.git(&["--git-dir", "hub.git", "rev-parse", "refs/heads/task/1"]),
        accepted
    );
    let end = step(
        &s,
        &j,
        &q,
        json!({"state":"terminal","outcome":"cancelled"}),
    );
    step(&s, &j, &end, cleared());
    s.ok(VOID);
}

#[test]
fn archived_external_job_binds_publication_and_revoked_grants_stop_new_promotions() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    link(&s, &g);
    let a = s.assign("install");
    s.git_setup();
    s.ok(&[
        "repo",
        "push",
        "1",
        "--verified-by",
        "m07-codex",
        "--attempt-seq",
        &a,
    ]);
    let j = prepare(&s, &a);
    let queued = step(&s, &j, &j["seq"], json!({"state":"queued"}));
    let run = step(&s, &j, &queued, running());
    let end = step(&s, &j, &run, success());
    step(&s, &j, &end, cleared());
    s.done("1", &a);
    s.ok(ACCEPT);
    s.compact();
    let promote = &[
        "repo", "promote", "1", "--repo", "hub.git", "--board", "log", "--remote", "github",
    ];
    s.ok(promote);
    s.ok(&[
        "request",
        "revoke",
        "--log",
        "log",
        "--subject",
        "alice",
        "--grant-seq",
        &g["grant_seq"].to_string(),
    ]);
    s.run(promote, "", &[], 5);
    // Loss of access does not rewrite an existing historical decision.
    assert_eq!(s.status("install")["satisfies_dependencies"], true);
}

#[test]
fn altered_decision_or_governance_history_blocks_result_replay() {
    let s = Site::new();
    let (grant, a, j, q) = queued(&s);
    let run = step(&s, &j, &q, running());
    let end = step(&s, &j, &run, success());
    step(&s, &j, &end, cleared());
    s.done("1", &a);
    s.ok(ACCEPT);
    let _ = rpc(&s, &grant, query("result"), 0);
    let name = "log/events-000001.jsonl";
    let original = std::fs::read_to_string(s.path(name)).unwrap();
    for field in ["job_ref", "receipt_seq", "reconciled", "title"] {
        let mut broken = String::new();
        for line in original.lines() {
            let mut e: Value = serde_json::from_str(line).unwrap();
            match field {
                "job_ref" if e["kind"] == "accepted" => e["data"]["job_ref"] = digest("a").into(),
                "receipt_seq" if e["kind"] == "accepted" => e["data"]["receipt_seq"] = q.clone(),
                "reconciled" if e["data"]["op"] == "reported" => {
                    e["data"]["reconciled"] = true.into()
                }
                "title" if e["data"]["op"] == "submitted" => {
                    e["data"]["request"]["title"] = "changed".into()
                }
                _ => (),
            }
            broken.push_str(&e.to_string());
            broken.push('\n');
        }
        s.write(name, broken);
        let rejected = rpc(&s, &grant, query("result"), 4);
        assert_eq!(rejected["error"], "项目记录无法核对", "{field}");
        s.run(&["task", "status", "--log", "log"], "", &[], 4);
    }
    s.write(name, original);
    assert_eq!(
        rpc(&s, &grant, query("result"), 0)["result"]["passes"],
        true
    );
}

#[test]
fn job_schema_and_cas_reject_unknown_fields_and_stale_observations() {
    let s = Site::new();
    let schema = s.json(&["job", "schema", "--json"]);
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["x-octoloop"]["max_bytes"], 65536);
    let (_, _, j, q) = queued(&s);
    let base = report(&j, &q, running());
    let before = s.json(JOBS);
    let mut extra = base.clone();
    extra["observation"]["admin"] = true.into();
    record(&s, &extra, false, 2);
    let mut wrong = base.clone();
    wrong["previous_seq"] = 1.into();
    record(&s, &wrong, false, 5);
    wrong = base.clone();
    wrong["observation_sha256"] = "invalid".into();
    record(&s, &wrong, false, 5);
    wrong = base.clone();
    wrong["attempt_seq"] = 0.into();
    record(&s, &wrong, false, 5);
    assert_eq!(s.json(JOBS), before);
    assert_eq!(record(&s, &base, false, 0)["new_start"], true);
    wrong = base;
    wrong["observation_sha256"] = digest("f").into();
    record(&s, &wrong, false, 5);
}

const TRIAGE: &[&str] = &["request", "inbox", "--log", "log", "--json"];

#[test]
fn project_inbox_and_resume_separate_rejection_from_task_cancellation() {
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    let r = rpc(&s, &g, submission("r1"), 0);
    let queue = s.json(TRIAGE);
    assert_eq!(queue["count"], 1);
    assert_eq!(queue["items"][0]["action"], "review_request");
    assert!(!queue.to_string().contains("private"));
    let resume = s.run(
        &[
            "outer",
            "resume",
            "--project",
            ".",
            "--board",
            "log",
            "--json",
        ],
        "",
        &[],
        3,
    );
    let view: Value = serde_json::from_slice(&resume.stdout).unwrap();
    assert_eq!(view["task_handoff"]["request_inbox"], queue);
    rpc(&s, &g, json!({"action":"decline","request_id":"r1"}), 2);
    let reject = &[
        "request",
        "decline",
        "--log",
        "log",
        "--request-ref",
        r["request_ref"].as_str().unwrap(),
        "--reason",
        "out-of-scope",
    ];
    assert_eq!(s.json(reject)["changed"], true);
    assert_eq!(s.json(reject)["changed"], false);
    let member = rpc(&s, &g, query("get"), 0);
    assert_eq!(member["task_state"], "declined");
    assert_eq!(member["decline_reason"], "out_of_scope");
    assert_eq!(s.json(TRIAGE)["count"], 0);
    rpc(&s, &g, query("cancel"), 5);
    s.write("plan", plan("install", &r["request_ref"]).to_string());
    s.run(ADD, "", &[], 5);
    let s = Site::new();
    let (g, _, j, q) = queued(&s);
    assert_eq!(s.json(TRIAGE)["count"], 0);
    let unknown = step(&s, &j, &q, json!({"state":"unknown"}));
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "manual_review");
    let q = record(
        &s,
        &report(&j, &unknown, json!({"state":"queued"})),
        true,
        0,
    )["seq"]
        .clone();
    assert_eq!(s.json(TRIAGE)["count"], 0);
    rpc(&s, &g, query("cancel"), 0);
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "stop_and_reconcile");
    let end = step(
        &s,
        &j,
        &q,
        json!({"state":"terminal","outcome":"cancelled"}),
    );
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "verify_cleanup");
    step(&s, &j, &end, cleared());
    assert_eq!(s.json(TRIAGE)["items"][0]["action"], "void_after_cleanup");
    s.ok(VOID);
    assert_eq!(s.json(TRIAGE)["count"], 0);
}

#[cfg(unix)]
#[test]
fn project_watch_notifies_once_without_forwarding_member_content() {
    use std::os::unix::fs::PermissionsExt;
    let s = Site::new();
    let g = grant(&s, "alice", "member");
    s.write(
        "herdr",
        r#"#!/bin/sh
if [ "$1 $2" = 'agent prompt' ]; then
  printf '%s\n' "$4" >>notify
fi
exit 0
"#,
    );
    std::fs::set_permissions(s.path("herdr"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let watch = || {
        s.run(
            &[
                "outer",
                "watch",
                "log",
                "--pane",
                "w9:p1",
                "--once",
                "--quiet",
                "99999",
                "--idle-wait",
                "0",
            ],
            "",
            &[
                ("OLP_HERDR", s.path("herdr").to_str().unwrap()),
                (
                    "OLP_OUTER_WATCH_STATE",
                    s.path("cursor.json").to_str().unwrap(),
                ),
            ],
            0,
        );
        std::fs::read_to_string(s.path("notify")).unwrap_or_default()
    };
    assert!(watch().is_empty());
    let r = rpc(&s, &g, submission("sensitive-request-id"), 0);
    let once = watch();
    assert!(once.contains("request inbox"), "{once}");
    for hidden in [
        "alice",
        "sensitive-request-id",
        "private",
        r["request_ref"].as_str().unwrap(),
    ] {
        assert!(!once.contains(hidden));
    }
    assert_eq!(watch(), once);
    rpc(&s, &g, submission("r1"), 0);
    rpc(&s, &g, query("cancel"), 0);
    assert_eq!(watch(), once);
    rpc(&s, &g, submission("r2"), 0);
    assert_eq!(watch().lines().count(), 2);
}

fn scheduler_beat(s: &Site, check: &str, ok: bool) {
    let beat = json!({"v":1,"unit":"batch","hostname":"broker","macs":["02:00:00:00:00:10"],
        "sent_at":chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "nonce":format!("{check}-{ok}"),"permission":"sandboxed","worker":"scheduler",
        "checks":[{"name":"disk","ok":true},{"name":check,"ok":ok}]});
    s.run(
        &["unit", "receive", "--unit", "batch"],
        &beat.to_string(),
        &[],
        0,
    );
}
fn scheduler_site() -> Site {
    let s = Site::new();
    s.ok(&[
        "unit",
        "register",
        "batch",
        "--hostname",
        "broker",
        "--mac",
        "02:00:00:00:00:10",
        "--worker",
        "scheduler",
    ]);
    s
}
const SCHEDULER_PULL: &[&str] = &[
    "task",
    "pull",
    "--log",
    "log",
    "--scheduler-unit",
    "batch",
    "--balance-members",
    "--limit",
    "8",
];
fn enable_scheduler(s: &Site) {
    s.ok(&[
        "task",
        "configure",
        "--log",
        "log",
        "--mode",
        "auto",
        "--max-active",
        "2",
    ]);
}
#[test]
fn scheduler_unit_balances_bounded_requests_without_panes_or_model() {
    let s = scheduler_site();
    let a = grant(&s, "alice", "member");
    let b = grant(&s, "bob", "member");
    pending(&s, &a, "install", "batch", 20);
    pending(&s, &a, "later", "batch", 20);
    pending(&s, &b, "other", "batch", 20);
    s.unit("m01");
    pending(&s, &a, "unrelated", "m01", 100);
    scheduler_beat(&s, "scheduler", true);
    s.run(SCHEDULER_PULL, "", &[], 5);
    enable_scheduler(&s);
    let normal = s.json(&["task", "pull", "--log", "log", "--limit", "8"]);
    assert_eq!(normal["selected"].as_array().unwrap().len(), 1, "{normal}");
    assert_eq!(normal["selected"][0]["id"], "unrelated");
    let before = s.json(STATUS);
    let preview = s.json(SCHEDULER_PULL);
    assert_eq!(s.json(STATUS), before);
    let mut args = SCHEDULER_PULL.to_vec();
    args.push("--apply");
    let applied = s.json(&args);
    for result in [preview.clone(), applied.clone()] {
        let chosen = result["selected"].as_array().unwrap();
        assert_eq!(chosen.len(), 2, "{result}");
        assert_eq!(chosen[0]["id"], "install");
        assert_eq!(chosen[1]["id"], "other");
        assert!(
            chosen
                .iter()
                .all(|r| r["unit"] == "batch" && r["pane"].is_null())
        );
    }
    assert!(s.json(&args)["selected"].as_array().unwrap().is_empty());
    assert!(s.json(JOBS)["jobs"].as_array().unwrap().is_empty());
    let job = prepare(&s, &applied["selected"][0]["attempt_seq"].to_string());
    assert_eq!(job["phase"], "prepared");
    let q = step(&s, &job, &job["seq"], json!({"state":"queued"}));
    let start = step(&s, &job, &q, running());
    let end = step(&s, &job, &start, success());
    assert!(s.json(&args)["selected"].as_array().unwrap().is_empty());
    step(&s, &job, &end, cleared());
    s.done("1", &applied["selected"][0]["attempt_seq"].to_string());
    assert!(s.json(&args)["selected"].as_array().unwrap().is_empty());
    s.ok(ACCEPT);
    let next = s.json(&args);
    assert_eq!(next["selected"].as_array().unwrap().len(), 1, "{next}");
    assert_eq!(next["selected"][0]["id"], "later");
    let result = rpc(&s, &a, json!({"action":"result","request_id":"install"}), 0);
    assert_eq!(result["result"]["artifact_sha256"], digest("b"));
}

#[test]
fn scheduler_unit_rejects_direct_cards_ordinary_requests_and_unhealthy_worker() {
    let s = scheduler_site();
    let g = grant(&s, "alice", "member");
    let mut plain = submission("plain");
    plain["request"]
        .as_object_mut()
        .unwrap()
        .remove("resources");
    let plain = rpc(&s, &g, plain, 0);
    let mut p = plan("plain", &plain["request_ref"]);
    p["unit"] = "batch".into();
    s.add(p);
    s.add(json!({"id":"unbound","title":"only operator","body":"unrelated","unit":"batch"}));
    pending(&s, &g, "revoked", "batch", 100);
    rpc(&s, &g, json!({"action":"cancel","request_id":"revoked"}), 0);
    pending(&s, &g, "ok", "batch", 1);
    enable_scheduler(&s);
    for (check, ok) in [("octos-worker", true), ("scheduler", false)] {
        scheduler_beat(&s, check, ok);
        assert!(
            s.json(SCHEDULER_PULL)["selected"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    scheduler_beat(&s, "scheduler", true);
    s.run(
        &[
            "card",
            "dispatch",
            "batch",
            "--title",
            "manual",
            "--log",
            "log",
            "--allow-busy",
            "--skip-health",
        ],
        "manual",
        &[],
        1,
    );
    s.run(&["task", "dispatch", "ok", "--log", "log"], "", &[], 1);
    let mut pull = SCHEDULER_PULL.to_vec();
    pull.push("--apply");
    let result = s.json(&pull);
    assert_eq!(result["selected"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["selected"][0]["id"], "ok");
    s.ok(&["unit", "set-state", "batch", "offline"]);
    assert!(
        s.json(SCHEDULER_PULL)["selected"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
