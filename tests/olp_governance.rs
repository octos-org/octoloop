#[path = "support/olp_env.rs"]
mod olp_env;
#[path = "support/olp_project_cases.rs"]
mod project_cases;
#[path = "support/olp_schedule_cases.rs"]
mod schedule_cases;
#[path = "support/olp_site_cases.rs"]
mod site_cases;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_octoloop");
const UNTIL: &str = "2099-01-01T00:00:00Z";

struct Site(tempfile::TempDir);
impl Site {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        fs::write(self.path(name), text).unwrap();
    }
    fn cmd(&self, name: &str) -> Command {
        let mut c = Command::new(name);
        c.current_dir(self.0.path())
            .env("HOME", self.0.path())
            .env("OLP_UNITS_DIR", self.path("units"))
            .env("OLP_UNIT_CONF", self.path("unit.conf"))
            .env("OLP_ACTOR_KIND", "human")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
        c
    }
    fn run(&self, args: &[&str], input: &str, env: &[(&str, &str)], code: i32) -> Output {
        let mut cmd = self.cmd(BIN);
        cmd.args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut sub = cmd.spawn().unwrap();
        let _ = sub.stdin.take().unwrap().write_all(input.as_bytes());
        let out = sub.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
        out
    }
    fn ok(&self, args: &[&str]) -> String {
        String::from_utf8(self.run(args, "", &[], 0).stdout).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }
    fn other(&self, exe: &str, args: &[&str]) -> String {
        let out = self.cmd(exe).args(args).output().unwrap();
        assert!(out.status.success(), "{exe} {args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
    fn unit(&self, u: &str) {
        let host = format!("test-{u}");
        let mac = format!("aa:bb:cc:dd:ef:{:02x}", u.as_bytes().last().unwrap());
        self.ok(&["unit", "register", u, "--hostname", &host, "--mac", &mac]);
        let beat = json!({"v":1,"unit":u,"hostname":host,"macs":[mac],"sent_at":chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),"nonce":"n1",
            "agents":[{"kind":"codex","status":"idle","pane":"w1:p1"}],"reviewers":[],
            "checks":(["agent","disk","full"].map(|name|json!({"name":name,"ok":true,"detail":"ok"})))});
        self.run(&["unit", "receive"], &beat.to_string(), &[], 0);
    }
    fn init(&self, mode: &str) {
        self.other(
            "/usr/bin/ssh-keygen",
            &["-q", "-t", "ed25519", "-N", "", "-f", "key"],
        );
        let public = fs::read_to_string(self.path("key.pub")).unwrap();
        self.write(
            "allowed",
            format!("operator namespaces=\"octoloop-v1\" {public}"),
        );
        self.ok(&[
            "approval",
            "init",
            "--log",
            "log",
            "--allowed-signers",
            "allowed",
            "--require",
            mode,
        ]);
    }
    fn add(&self, plan: Value) -> Value {
        self.write("plan", plan.to_string());
        self.json(&["task", "add", "--log", "log", "--plan", "plan"])
    }
    fn risk(&self) {
        self.add(json!({"id":"install","title":"Review changes","body":"only sandbox","unit":"m07","requires_human_approval":true}));
    }
    fn request(&self, extra: &[&str]) -> String {
        let mut args = vec![
            "approval",
            "challenge",
            "install",
            "--log",
            "log",
            "--principal",
            "operator",
            "--expires-at",
            UNTIL,
        ];
        args.extend_from_slice(extra);
        self.ok(&args)
    }
    fn sign(&self, req: &str, key: &str) {
        self.write("req", req);
        if self.path("req.sig").exists() {
            fs::remove_file(self.path("req.sig")).unwrap();
        }
        self.other(
            "/usr/bin/ssh-keygen",
            &["-Y", "sign", "-n", "octoloop-v1", "-f", key, "req"],
        );
    }
    fn record(&self, code: i32) -> Output {
        self.run(
            &[
                "approval",
                "record",
                "--log",
                "log",
                "--request",
                "req",
                "--signature",
                "req.sig",
            ],
            "",
            &[],
            code,
        )
    }
    fn authorize(&self, extra: &[&str]) {
        self.sign(&self.request(extra), "key");
        self.record(0);
    }
}
const DISPATCH: &[&str] = &["task", "dispatch", "install", "--log", "log", "--json"];

#[test]
fn assigned_open_cannot_bypass_health_busy_backlog_or_protection() {
    let s = Site::new();
    let open = [
        "card", "open", "--unit", "m07", "--log", "log", "--title", "first",
    ];
    s.run(&open, "text", &[], 1);
    s.unit("m07");
    s.write("leases",json!({"version":2,"expires_at":UNTIL,"cards":[],"resources":[
        {"id":"lab","generation":1,"state":"KEPT","mode":"WRITE","cards":[1],"units":["m07"],"evidence_sha256":"a".repeat(64)}]}).to_string());
    let mut pane = open.to_vec();
    pane.extend([
        "--pane",
        "w1:p1",
        "--skip-health",
        "--allow-busy",
        "--allow-backlog",
    ]);
    let out = s.run(&pane, "text", &[("OLP_PROTECT_MANIFEST", "leases")], 1);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("lab"),
        "{out:?}"
    );
    s.run(&open, "text", &[], 0);
    s.run(&open, "different", &[], 1);
    s.ok(&["card", "ack", "1", "done", "tested", "--log", "log"]);
    s.ok(&[
        "tune",
        "set",
        "log",
        "review_backlog_max",
        "1",
        "--reason",
        "capacity",
    ]);
    s.run(
        &[
            "card",
            "open",
            "--unit",
            "m08",
            "--skip-health",
            "--title",
            "other",
            "--log",
            "log",
        ],
        "body",
        &[],
        1,
    );
    s.run(
        &["card", "open", "--title", "local", "--log", "log"],
        "body",
        &[],
        0,
    );
}

#[test]
fn strict_policy_failure_refuses_dispatch_while_advisory_can_fallback() {
    let s = Site::new();
    s.unit("m07");
    let mut args = vec![
        "card",
        "dispatch",
        "auto",
        "--log",
        "log",
        "--title",
        "selection",
        "--policy",
        "/usr/bin/false",
        "--strict-policy",
    ];
    s.run(&args, "body", &[], 1);
    args.pop();
    let out = s.run(&args, "body", &[], 0);
    assert!(String::from_utf8_lossy(&out.stdout).contains("#1"));
}

#[test]
fn remote_and_local_old_attempts_cannot_cancel_rework_or_reset_its_clock() {
    let s = Site::new();
    s.run(
        &[
            "card",
            "dispatch",
            "m07",
            "--log",
            "log",
            "--title",
            "t",
            "--skip-health",
        ],
        "x",
        &[],
        0,
    );
    let remote = |line: &str, body: &str, code| {
        s.run(
            &["remote", "serve-log", "--unit", "m07", "--log", "log"],
            body,
            &[("SSH_ORIGINAL_COMMAND", line)],
            code,
        )
    };
    remote("attempt=1 ack 1 done m07:reply", "done", 0);
    s.ok(&["card", "return", "1", "missing checks", "--log", "log"]);
    remote("attempt=1 ack 1 done m07:reply", "done", 3);
    remote("attempt=7 progress 1 claimed", "", 3);
    remote("progress 1 rework 1", "", 3);
    s.run(
        &[
            "card",
            "ack",
            "1",
            "done",
            "old",
            "--attempt-seq",
            "1",
            "--log",
            "log",
        ],
        "",
        &[],
        1,
    );
    s.run(
        &["card", "ack", "1", "done", "old", "--log", "log"],
        "",
        &[],
        1,
    );
    remote("who=tool alert m07:test '#1'", "noise", 0);
    remote("usage 1", "in=50", 0);
    let inbox = || serde_json::from_slice::<Value>(&remote("inbox", "", 0).stdout).unwrap();
    let before = inbox();
    assert_eq!(before["held"][0]["returned"]["text"], "missing checks");
    assert_eq!(before["held"][0]["last_seq"], 3);
    remote("attempt=3 progress 1 rework 1", "updated", 0);
    let after = inbox();
    assert_eq!(after["held"][0]["attempt_seq"], 3);
    assert_eq!(after["held"][0]["last_seq"], 6);
    assert!(after["held"][0].get("returned").is_none());
    s.ok(&[
        "card",
        "ack",
        "1",
        "done",
        "new",
        "--attempt-seq",
        "3",
        "--log",
        "log",
    ]);
    assert!(inbox()["held"].as_array().unwrap().is_empty());
}

#[test]
fn human_attribution_never_grants_approval_and_remote_cannot_write_it() {
    let s = Site::new();
    s.init("all");
    s.unit("m07");
    s.risk();
    s.run(DISPATCH, "", &[], 5);
    s.run(
        &[
            "card",
            "open",
            "--unit",
            "m07",
            "--title",
            "direct",
            "--skip-health",
            "--log",
            "log",
        ],
        "body",
        &[],
        1,
    );
    s.run(
        &["remote", "serve-log", "--unit", "m07", "--log", "log"],
        "",
        &[("SSH_ORIGINAL_COMMAND", "who=human approval record")],
        3,
    );
    s.run(
        &[
            "approval",
            "init",
            "--log",
            "log",
            "--allowed-signers",
            "allowed",
        ],
        "",
        &[],
        5,
    );
    let req = s.request(&[]);
    s.other(
        "/usr/bin/ssh-keygen",
        &["-q", "-t", "ed25519", "-N", "", "-f", "wrong"],
    );
    s.sign(&req, "wrong");
    s.record(5);
    s.sign(&req, "key");
    s.write("req", req.replace("2099", "2098"));
    s.record(5);
    s.write("req", &req);
    let first = s.record(0);
    assert_eq!(first.stdout, s.record(0).stdout);
    let trust = fs::read(s.path("allowed")).unwrap();
    s.write("allowed", "operator bogus");
    s.run(DISPATCH, "", &[], 5);
    s.write("allowed", trust);
    s.ok(&[
        "approval", "revoke", "install", "--log", "log", "--reason", "changed",
    ]);
    s.record(5);
    s.ok(&["log", "compact", "log", "--keep", "0", "--keep-days", "0"]);
    s.run(DISPATCH, "", &[], 5);
    s.authorize(&[]);
    let out = s.json(DISPATCH);
    assert_eq!(out["number"], 1);
    assert!(out["attempt_seq"].is_u64());
    s.run(
        &["card", "ack", "1", "done", "legacy", "--log", "log"],
        "",
        &[],
        1,
    );
    let retry = s.json(DISPATCH);
    assert_eq!(retry["created"], false);
    assert_eq!(retry["attempt_seq"], out["attempt_seq"]);
}

#[test]
fn one_project_signature_cannot_approve_a_sibling_or_a_changed_plan() {
    let s = Site::new();
    s.init("marked");
    s.risk();
    s.sign(&s.request(&[]), "key");
    s.ok(&[
        "approval",
        "init",
        "--log",
        "b",
        "--allowed-signers",
        "allowed",
    ]);
    s.ok(&["task", "add", "--log", "b", "--plan", "plan"]);
    s.run(
        &[
            "approval",
            "record",
            "--log",
            "b",
            "--request",
            "req",
            "--signature",
            "req.sig",
        ],
        "",
        &[],
        5,
    );
    s.write(
        "plan",
        json!({"id":"install","title":"other","body":"different","unit":"m07"}).to_string(),
    );
    s.run(
        &["task", "add", "--log", "log", "--plan", "plan"],
        "",
        &[],
        5,
    );
    s.run(
        &[
            "approval",
            "challenge",
            "install",
            "--log",
            "log",
            "--principal",
            "operator",
            "--expires-at",
            "2020-01-01T00:00:00Z",
        ],
        "",
        &[],
        5,
    );
}

#[test]
fn terminal_registration_secrets_never_reach_duty_children_or_execution_plans() {
    let s = Site::new();
    let token = "abcdefghijABCDEFGH123456";
    s.run(
        &[
            "outer-duty",
            "hold",
            "--project",
            ".",
            "--",
            "/bin/sh",
            "-c",
            "test -n \"$OLP_DUTY_LEASE\" && test -z \"$OSC7577_TOKEN$PROGRAM_RESUME_TOKEN\"",
        ],
        "",
        &[("OSC7577_TOKEN", token), ("PROGRAM_RESUME_TOKEN", token)],
        0,
    );
    for key in [
        "OSC7577_TOKEN",
        "OSC7577_FUTURE",
        "PROGRAM_RESUME_TOKEN",
        "REX_TOKEN",
        "HERDR_ENV",
    ] {
        s.write(
            "plan",
            json!({"version":1,"id":"x","program":"/bin/sh","cwd":s.0.path(),
            "expires_at":UNTIL,"timeout_secs":15,"pass_env":[key]})
            .to_string(),
        );
        s.run(&["exec", "check", "plan"], "", &[(key, token)], 2);
    }
}

impl Site {
    fn git(&self, args: &[&str]) -> String {
        self.other("git", args)
    }
    fn accepted_install(&self) -> String {
        self.init("marked");
        self.unit("m07");
        self.risk();
        self.authorize(&[]);
        let a = self.json(DISPATCH)["attempt_seq"].to_string();
        self.git_setup();
        self.run(
            &["repo", "push", "1", "--verified-by", "m07-codex"],
            "",
            &[],
            1,
        );
        self.ok(&[
            "repo",
            "push",
            "1",
            "--verified-by",
            "m07-codex",
            "--attempt-seq",
            &a,
        ]);
        self.ok(&[
            "card",
            "ack",
            "1",
            "done",
            "passed",
            "--log",
            "log",
            "--attempt-seq",
            &a,
        ]);
        self.ok(&["card", "accept", "1", "review", "--log", "log"]);
        a
    }
    fn git_setup(&self) {
        self.git(&["init", "-q", "-b", "task/1"]);
        self.git(&["commit", "--allow-empty", "-q", "-m", "test"]);
        self.ok(&["repo", "init", "hub.git", "--board", "log"]);
        self.ok(&[
            "repo",
            "connect-local",
            "--repo",
            "hub.git",
            "--unit",
            "m07",
        ]);
        self.git(&["init", "--bare", "-q", "publish.git"]);
        self.git(&[
            "--git-dir",
            "hub.git",
            "remote",
            "add",
            "github",
            self.path("publish.git").to_str().unwrap(),
        ]);
    }
}

#[test]
fn promotion_requires_a_distinct_signature_bound_to_attempt_head_and_exact_destination() {
    let s = Site::new();
    let a = s.accepted_install();
    let promote = [
        "repo", "promote", "1", "--repo", "hub.git", "--board", "log", "--remote", "github",
    ];
    s.run(&promote, "", &[], 5);
    let compact = s.json(&[
        "log",
        "compact",
        "log",
        "--keep-days",
        "0",
        "--keep",
        "0",
        "--json",
    ]);
    assert_eq!(compact["cards_archived"], json!([1]));
    let request = ["--promote", "--repo", "hub.git", "--remote", "github"];
    let req = s.request(&request);
    let op = serde_json::from_str::<Value>(&req).unwrap()["operation"].clone();
    assert_eq!(op["attempt_seq"].to_string(), a);
    assert_eq!(op["head"], s.git(&["rev-parse", "HEAD"]));
    s.sign(&req, "key");
    s.record(0);
    s.git(&[
        "--git-dir",
        "hub.git",
        "remote",
        "set-url",
        "github",
        s.path("elsewhere.git").to_str().unwrap(),
    ]);
    s.run(&promote, "", &[], 5);
    s.git(&[
        "--git-dir",
        "hub.git",
        "remote",
        "set-url",
        "github",
        s.path("publish.git").to_str().unwrap(),
    ]);
    s.ok(&promote);
    assert_eq!(
        op["head"],
        s.git(&["--git-dir", "publish.git", "rev-parse", "refs/heads/task/1"])
    );
}

#[test]
fn signed_promotion_uses_system_git_and_one_repository_destination() {
    use std::os::unix::fs::PermissionsExt;
    let s = Site::new();
    s.accepted_install();
    let target = s.path("publish.git");
    let other = s.path("elsewhere.git");
    s.git(&["init", "--bare", "-q", "elsewhere.git"]);
    let challenge = [
        "approval",
        "challenge",
        "install",
        "--log",
        "log",
        "--principal",
        "operator",
        "--expires-at",
        UNTIL,
        "--promote",
        "--repo",
        "hub.git",
        "--remote",
        "github",
    ];
    let promote = [
        "repo", "promote", "1", "--repo", "hub.git", "--board", "log",
    ];
    let reference = s.json(&challenge);
    let marker = s.path("unexpected-tool");
    for tool in ["git", "ssh-keygen"] {
        s.write(
            tool,
            "#!/bin/sh\nprintf used > \"$HOME/unexpected-tool\"\nexit 72\n",
        );
        fs::set_permissions(s.path(tool), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin", s.0.path().display());
    let config_key = format!("url.{}.insteadOf", other.display());
    let env = [
        ("PATH", path.as_str()),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", config_key.as_str()),
        ("GIT_CONFIG_VALUE_0", target.to_str().unwrap()),
    ];
    let req = String::from_utf8(s.run(&challenge, "", &env, 0).stdout).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&req).unwrap()["operation"],
        reference["operation"]
    );
    s.sign(&req, "key");
    s.record(0);
    s.run(&promote, "", &env, 0);
    assert!(!marker.exists());
    assert_eq!(
        s.git(&["--git-dir", "publish.git", "rev-parse", "refs/heads/task/1"]),
        reference["operation"]["head"]
    );
    assert_eq!(s.git(&["--git-dir", "elsewhere.git", "for-each-ref"]), "");
    // Any second push URL or an embedded line break fails before signing.
    for url in [target.to_str().unwrap(), other.to_str().unwrap()] {
        s.git(&[
            "--git-dir",
            "hub.git",
            "remote",
            "set-url",
            "--push",
            "--add",
            "github",
            url,
        ]);
    }
    s.run(&challenge, "", &env, 5);
    s.git(&[
        "--git-dir",
        "hub.git",
        "config",
        "--replace-all",
        "remote.github.pushurl",
        "invalid\n",
    ]);
    s.run(&challenge, "", &env, 5);
}

#[test]
fn signed_promotion_checks_the_push_url_even_when_the_fetch_url_has_the_expected_head() {
    let s = Site::new();
    s.accepted_install();
    let publish = s.path("publish.git");
    s.git(&["init", "--bare", "-q", "mirror.git"]);
    s.git(&[
        "--git-dir",
        "hub.git",
        "remote",
        "set-url",
        "--push",
        "github",
        publish.to_str().unwrap(),
    ]);
    s.git(&[
        "--git-dir",
        "hub.git",
        "remote",
        "set-url",
        "github",
        s.path("mirror.git").to_str().unwrap(),
    ]);
    s.authorize(&["--promote", "--repo", "hub.git", "--remote", "github"]);
    let promote = [
        "repo", "promote", "1", "--repo", "hub.git", "--board", "log",
    ];
    let reference = "refs/heads/task/1";
    let head = s.git(&["rev-parse", "HEAD"]);
    // The fetch mirror is still empty. A real push succeeds immediately.
    s.ok(&promote);
    assert_eq!(
        s.git(&["--git-dir", "publish.git", "rev-parse", reference]),
        head
    );
    assert_eq!(s.git(&["--git-dir", "mirror.git", "for-each-ref"]), "");
    // The mirror and local tracking ref agree, but the published ref has
    // since been deleted. A retry must recreate it on the approved target.
    s.git(&["push", "-q", "mirror.git", reference]);
    s.git(&["--git-dir", "publish.git", "update-ref", "-d", reference]);
    s.ok(&promote);
    assert_eq!(
        s.git(&["--git-dir", "publish.git", "rev-parse", reference]),
        head
    );
    assert_eq!(s.git(&["--git-dir", "hub.git", "remote"]), "github");

    // The signed push URL comes from expanding "publish". A second
    // expansion during readback would redirect us to the mirror.
    s.git(&[
        "--git-dir",
        "hub.git",
        "config",
        "remote.github.pushurl",
        "publish",
    ]);
    s.git(&[
        "--git-dir",
        "hub.git",
        "config",
        &format!("url.{}.insteadOf", publish.display()),
        "publish",
    ]);
    s.git(&[
        "--git-dir",
        "hub.git",
        "config",
        &format!("url.{}.insteadOf", s.path("mirror.git").display()),
        publish.to_str().unwrap(),
    ]);
    s.git(&["--git-dir", "publish.git", "update-ref", "-d", reference]);
    let denied = s.run(&promote, "", &[], 5);
    assert!(String::from_utf8_lossy(&denied.stderr).contains("回读地址"));
    assert_eq!(s.git(&["--git-dir", "publish.git", "for-each-ref"]), "");
}

#[test]
fn return_between_git_receive_hooks_does_not_register_a_stale_delivery() {
    let s = Site::new();
    s.run(
        &[
            "card",
            "open",
            "--unit",
            "m07",
            "--skip-health",
            "--title",
            "t",
            "--log",
            "log",
        ],
        "text",
        &[],
        0,
    );
    s.git_setup();
    let head = s.git(&["rev-parse", "HEAD"]);
    let line = format!("{} {head} refs/heads/task/1\n", "0".repeat(40));
    let verified = format!("olp-verified={head}:m07-codex");
    let env = [
        ("OLP_UNIT", "m07"),
        ("GIT_DIR", "hub.git"),
        ("GIT_PUSH_OPTION_COUNT", "2"),
        ("GIT_PUSH_OPTION_0", verified.as_str()),
        ("GIT_PUSH_OPTION_1", "olp-attempt=1"),
    ];
    s.run(&["repo", "hook", "pre-receive"], &line, &env, 0);
    s.ok(&["card", "return", "1", "revision", "--log", "log"]);
    let late = s.run(&["repo", "hook", "post-receive"], &line, &env, 0);
    assert!(
        String::from_utf8_lossy(&late.stderr).contains("登记失败"),
        "{late:?}"
    );
    s.run(&["repo", "hook", "pre-receive"], &line, &env, 1);
    let output = fs::read_to_string(s.path("log/events-000001.jsonl")).unwrap();
    assert_eq!(output.lines().count(), 2);
    assert!(!output.contains("pushed"));
}

#[test]
fn stale_dispatch_identity_is_not_advanced_by_a_retry_or_by_compaction() {
    let s = Site::new();
    let dispatch = [
        "card",
        "dispatch",
        "m07",
        "--log",
        "log",
        "--skip-health",
        "--title",
        "t",
        "--json",
    ];
    let sent = || serde_json::from_slice::<Value>(&s.run(&dispatch, "x", &[], 0).stdout).unwrap();
    assert_eq!(sent()["attempt_seq"], 1);
    s.ok(&[
        "card", "ack", "1", "done", "initial", "--log", "log", "--key", "ack",
    ]);
    s.ok(&["card", "return", "1", "revise", "--log", "log"]);
    assert_eq!(sent()["attempt_seq"], 1);
    s.ok(&[
        "card",
        "ack",
        "1",
        "done",
        "updated",
        "--log",
        "log",
        "--key",
        "ack",
        "--attempt-seq",
        "3",
    ]);
    s.ok(&["card", "accept", "1", "review", "--log", "log"]);
    s.ok(&["log", "compact", "log", "--keep-days", "0", "--keep", "0"]);
    assert_eq!(sent()["attempt_seq"], 1);
    let out = s.run(
        &[
            "card",
            "ack",
            "1",
            "done",
            "initial",
            "--log",
            "log",
            "--attempt-seq",
            "1",
        ],
        "",
        &[],
        1,
    );
    assert!(!out.status.success());
}
