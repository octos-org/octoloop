//! End-to-end failure and recovery scenarios. Every CLI child has a private HOME.
#[path = "support/olp_env.rs"]
mod olp_env;

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Site(tempfile::TempDir);

impl Site {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self, s: &str) -> PathBuf {
        self.0.path().join(s)
    }
    fn text(&self, s: &str) -> String {
        fs::read_to_string(self.path(s)).unwrap()
    }
    fn write(&self, s: &str, data: impl AsRef<[u8]>) {
        fs::write(self.path(s), data).unwrap();
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_octoloop"));
        cmd.current_dir(self.0.path())
            .env("HOME", self.0.path())
            .env("OLP_WATCH_DIR", self.path("runtime"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
    fn run(&self, args: &[&str], input: &str, code: i32) -> Output {
        let mut child = self.cmd(args).stdin(Stdio::piped()).spawn().unwrap();
        if !input.is_empty() {
            let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        out
    }
    fn json(&self, args: &[&str], input: &str, code: i32) -> Value {
        let out = self.run(args, input, code);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e} - {out:?}"))
    }
    fn ok(&self, args: &[&str]) -> Value {
        self.json(args, "", 0)
    }
    fn board(&self) {
        self.write(
            "b.md",
            "## Active\n### 1. ready\nunit: m07\nunique body\n> 外环(hub)·采认(#1): ok\n",
        );
    }
    #[cfg(debug_assertions)]
    fn interrupt(&self, point: &str) {
        let out = self
            .cmd(&["board", "archive", "b.md", "--keep", "0", "--json"])
            .env("OLP_TEST_ARCHIVE_STOP", point)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(5), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(point));
        assert_eq!(
            self.ok(&["board", "recover", "b.md", "--check"])["phase"],
            "PREPARED"
        );
    }
    // Release builds omit fault injection. Reconstruct the same two
    // durable on-disk arrangements using a completed exchange of real inodes.
    #[cfg(not(debug_assertions))]
    fn interrupt(&self, point: &str) {
        use sha2::{Digest, Sha256};
        let path = "b.md.olp-state/journal.json";
        let readers = self.ok(&["board", "recover", "b.md", "--check"])["readers"].clone();
        self.ok(&["board", "archive", "b.md", "--keep", "0", "--json"]);
        let mut record = serde_json::from_str::<Value>(&self.text(path)).unwrap()["record"].clone();
        record["readers"] = readers;
        record["pending"] = record["committed"].take();
        record["generation"] = json!(0);
        if point == "prepared" {
            let slot = self
                .path("b.md.olp-state")
                .join(record["pending"]["slot"].as_str().unwrap());
            fs::rename(self.path("b.md"), self.path("swap")).unwrap();
            fs::rename(&slot, self.path("b.md")).unwrap();
            fs::rename(self.path("swap"), slot).unwrap();
        }
        let checksum = format!("{:x}", Sha256::digest(serde_json::to_vec(&record).unwrap()));
        self.write(
            path,
            json!({"record":record,"checksum":checksum}).to_string(),
        );
        assert_eq!(
            self.ok(&["board", "recover", "b.md", "--check"])["phase"],
            "PREPARED"
        );
    }
    fn note(&self, k: &str) -> Value {
        self.json(
            &["log", "note", "log", "--key", k, "--json"],
            &format!("{k} body"),
            0,
        )
    }
}

#[test]
fn prepared_archive_aborts_without_advancing_generation() {
    let site = Site::new();
    site.board();
    let old = site.text("b.md");
    site.interrupt("prepared");
    assert_eq!(site.text("b.md"), old);
    site.run(&["board", "archive", "b.md", "--dry-run"], "", 5);
    let r = site.ok(&["board", "recover", "b.md"]);
    assert_eq!(r["generation"], 0);
    assert_eq!(r["phase"], "INITIAL");
    let committed = site.ok(&["board", "archive", "b.md", "--keep", "0", "--json"]);
    assert_eq!(committed["after"]["generation"], 1);
    assert_eq!(site.text("b.archive.md").matches("unique body").count(), 1);
}

#[test]
fn exchange_recovers_once_and_detects_late_writes_on_the_old_inode() {
    let site = Site::new();
    site.board();
    let mut old = fs::OpenOptions::new()
        .append(true)
        .open(site.path("b.md"))
        .unwrap();
    site.interrupt("exchanged");
    assert!(!site.text("b.md").contains("unique body"));
    site.run(&["board", "append", "b.md"], "after exchange\n", 0);
    let report = site.ok(&["board", "recover", "b.md"]);
    assert_eq!(report["phase"], "COMMITTED");
    assert_eq!(report["generation"], 1);
    writeln!(old, "late response").unwrap();
    old.sync_all().unwrap();
    site.run(&["board", "append", "b.md"], "must be refused", 5);
    let slot = report["committed"]["slot"].as_str().unwrap();
    assert!(
        site.text(&format!("b.md.olp-state/{slot}"))
            .contains("late response")
    );
    assert!(!site.text("b.md").contains("must be refused"));
}

#[test]
fn exchanged_archive_requires_valid_history_or_explicit_verified_rollback() {
    let site = Site::new();
    site.board();
    let before = site.text("b.md");
    site.interrupt("exchanged");
    site.write("b.archive.md", "truncated");
    site.run(&["board", "recover", "b.md"], "", 5);
    site.run(&["board", "append", "b.md"], "no", 5);
    let restored = site.ok(&["board", "recover", "b.md", "--restore"]);
    assert_eq!(restored["generation"], 0);
    assert_eq!(site.text("b.md"), before);
    site.run(&["board", "recover", "b.md", "--restore"], "", 5);
}

#[test]
fn ambiguous_archive_never_overwrites_either_side() {
    let site = Site::new();
    site.board();
    site.interrupt("exchanged");
    let state = site.ok(&["board", "recover", "b.md", "--check"]);
    let slot = state["pending"]["slot"].as_str().unwrap();
    site.write("b.md", "external edit\n");
    for flag in ["--json", "--restore"] {
        site.run(&["board", "recover", "b.md", flag], "", 5);
    }
    assert_eq!(site.text("b.md"), "external edit\n");
    assert!(
        site.text(&format!("b.md.olp-state/{slot}"))
            .contains("unique body")
    );
    site.write("b.md.olp-state/journal.json", "{");
    site.run(&["board", "append", "b.md"], "no", 4);
    assert_eq!(site.text("b.md.olp-state/journal.json"), "{");
}

#[test]
fn four_markdown_readers_never_skip_an_unconfirmed_generation() {
    let site = Site::new();
    site.board();
    let ids = ["one", "two", "three", "four"];
    for id in ids {
        site.ok(&["reader", "register", "b.md", id]);
    }
    let short = site.ok(&["reader", "tail", "b.md", "one", "--limit", "1"]);
    site.run(
        &["reader", "pause", "b.md", "one", "--receipt", "-"],
        &short.to_string(),
        5,
    );
    let mut prior = Value::Null;
    for id in ids {
        let page = site.ok(&["reader", "tail", "b.md", id]);
        assert!(page["text"].as_str().unwrap().contains("unique body"));
        if id == "four" {
            site.run(&["board", "archive", "b.md", "--keep", "0"], "", 5);
            assert!(!site.path("b.archive.md").exists());
        }
        prior = site.json(
            &["reader", "pause", "b.md", id, "--receipt", "-"],
            &page.to_string(),
            0,
        );
    }
    site.run(&["board", "append", "b.md"], "not yet", 5);
    site.interrupt("exchanged");
    site.run(&["reader", "status", "b.md"], "", 5);
    site.ok(&["board", "recover", "b.md"]);
    let state = site.ok(&["reader", "status", "b.md"]);
    assert_eq!(state["boundary"]["generation"], 1);
    site.run(
        &["reader", "resume", "b.md", "four", "--receipt", "-"],
        &prior["resume_receipt"].to_string(),
        5,
    );
    for id in ids {
        let receipt = &state["readers"][id]["resume_receipt"];
        if id == "four" {
            site.run(&["board", "append", "b.md"], "not yet", 5);
            let now = site.ok(&["reader", "status", "b.md"]);
            assert_eq!(now["readers"]["one"]["paused"], false);
            assert_eq!(now["readers"]["four"]["paused"], true);
        }
        site.json(
            &["reader", "resume", "b.md", id, "--receipt", "-"],
            &receipt.to_string(),
            0,
        );
    }
    site.run(&["board", "append", "b.md"], "after cutover\n", 0);
    for id in ids {
        let after = site.ok(&["reader", "tail", "b.md", id]);
        assert_eq!(after["text"], "after cutover\n");
    }
}

#[test]
fn a_late_reader_resumes_at_the_committed_prefix_and_keeps_external_appends() {
    let s = Site::new();
    s.board();
    for id in ["fast", "slow"] {
        s.ok(&["reader", "register", "b.md", id]);
    }
    for id in ["fast", "slow"] {
        let page = s.ok(&["reader", "tail", "b.md", id]);
        s.json(
            &["reader", "pause", "b.md", id, "--receipt", "-"],
            &page.to_string(),
            0,
        );
    }
    s.ok(&["board", "archive", "b.md", "--keep", "0", "--json"]);
    let state = s.ok(&["reader", "status", "b.md"]);
    let resume = |id, receipt: &Value, rc| {
        s.run(
            &["reader", "resume", "b.md", id, "--receipt", "-"],
            &receipt.to_string(),
            rc,
        )
    };
    resume("fast", &state["readers"]["fast"]["resume_receipt"], 0);
    let saved = &state["readers"]["slow"]["resume_receipt"];
    let append = |text: &str| {
        fs::OpenOptions::new()
            .append(true)
            .open(s.path("b.md"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    };
    let ack = "ACK(done): 外部确认\n";
    append(ack);
    let now = s.ok(&["reader", "status", "b.md"]);
    assert_eq!(now["readers"]["slow"]["lag_bytes"], ack.len());
    assert_eq!(now["readers"]["slow"]["resume_receipt"], *saved);
    let mut forged = saved.clone();
    forged["boundary"] = now["boundary"].clone();
    resume("slow", &forged, 5);
    s.run(&["board", "append", "b.md"], "too early\n", 5);

    let original = s.text("b.md");
    let mut changed = original.as_bytes().to_vec();
    changed[0] ^= 1;
    s.write("b.md", changed);
    resume("slow", saved, 4);
    s.write("b.md", &original);
    #[cfg(unix)]
    {
        fs::rename(s.path("b.md"), s.path("original")).unwrap();
        s.write("b.md", &original);
        resume("slow", saved, 4);
        fs::rename(s.path("original"), s.path("b.md")).unwrap();
    }

    append("partial");
    resume("slow", saved, 0);
    for id in ["fast", "slow"] {
        let page = s.ok(&["reader", "tail", "b.md", id]);
        assert_eq!(page["text"], ack);
        s.json(
            &["reader", "ack", "b.md", id, "--receipt", "-"],
            &page.to_string(),
            0,
        );
        assert_eq!(s.ok(&["reader", "tail", "b.md", id])["text"], "");
    }
    append(" line\n");
    s.run(&["board", "append", "b.md"], "native\n", 0);
    for id in ["fast", "slow"] {
        assert_eq!(
            s.ok(&["reader", "tail", "b.md", id])["text"],
            "partial line\nnative\n"
        );
    }
}

#[test]
fn markdown_reader_acks_only_complete_unchanged_lines() {
    let site = Site::new();
    site.write("b.md", "abc\nunfinished");
    site.ok(&["reader", "register", "b.md", "work"]);
    let page = site.ok(&["reader", "tail", "b.md", "work"]);
    assert_eq!(page["text"], "abc\n");
    let proof = page["receipt"].to_string();
    site.ok(&["reader", "ack", "b.md", "work", "--receipt", &proof]);
    site.run(
        &["reader", "ack", "b.md", "work", "--receipt", &proof],
        "",
        5,
    );
    site.write("b.md", "abc\nunfinished\n");
    assert_eq!(
        site.ok(&["reader", "tail", "b.md", "work"])["text"],
        "unfinished\n"
    );
    site.write("b.md", "xyz\nunfinished\n");
    site.run(&["reader", "tail", "b.md", "work"], "", 4);
}

#[test]
fn registered_log_readers_resume_across_compaction_and_refuse_stale_receipts() {
    let site = Site::new();
    site.note("a");
    site.note("b");
    let reg = site.ok(&["reader", "register", "log", "first"]);
    site.ok(&["reader", "register", "log", "other"]);
    let page = site.ok(&["reader", "tail", "log", "first", "--limit", "1"]);
    assert_eq!(page["next_seq"], 1);
    let proof = page["receipt"].to_string();
    site.run(
        &["reader", "ack", "log", "other", "--receipt", &proof],
        "",
        5,
    );
    let mut bad = page["receipt"].clone();
    bad["cursor"] = json!("f".repeat(64));
    site.run(
        &[
            "reader",
            "ack",
            "log",
            "first",
            "--receipt",
            &bad.to_string(),
        ],
        "",
        4,
    );
    site.run(
        &["log", "compact", "log", "--keep-hours", "0", "--keep", "0"],
        "",
        0,
    );
    site.ok(&["reader", "ack", "log", "first", "--receipt", &proof]);
    site.run(
        &["reader", "ack", "log", "first", "--receipt", &proof],
        "",
        5,
    );
    site.note("c");
    let status = site.ok(&["reader", "status", "log"]);
    assert_eq!(status["readers"]["other"]["lag"], 3);
    assert_eq!(status["readers"]["first"]["lag"], 2);
    assert_eq!(
        site.ok(&["reader", "tail", "log", "first"])["events"][0]["key"],
        "b"
    );
    site.ok(&[
        "reader",
        "unregister",
        "log",
        "first",
        "--registration",
        reg["registration"].as_str().unwrap(),
    ]);
    site.ok(&["reader", "register", "log", "first"]);
    site.run(
        &["reader", "ack", "log", "first", "--receipt", &proof],
        "",
        5,
    );
}

fn manifest(state: &str, n: u64) -> Value {
    let observation = |s: &str| {
        json!({"source":s,"state":"ABSENT","generation":n,
        "observed_at":"2020-01-01T00:00:00Z","expires_at":"2099-01-01T00:00:00Z","evidence_sha256":"b".repeat(64)})
    };
    json!({"version":2,"cards":[],"expires_at":"2099-01-01T00:00:00Z",
        "resources":[{"id":"lab-a","mode":"WRITE","state":state,"generation":n,
        "cards":[1],"units":["m07"],"keys":["daily"],"evidence_sha256":"a".repeat(64),
        "observations":[observation("host"),observation("controller")]}]})
}

#[cfg(unix)]
#[test]
fn hooks_and_local_pack_prefer_the_matching_stable_octoloop_link() {
    use std::os::unix::fs::symlink;
    let s = Site::new();
    s.board();
    let exe = env!("CARGO_BIN_EXE_octoloop");
    for dir in ["shadow", "bin"] {
        fs::create_dir(s.path(dir)).unwrap();
    }
    symlink("/bin/false", s.path("shadow/octoloop")).unwrap();
    symlink(exe, s.path("shadow/octoscode")).unwrap();
    symlink(exe, s.path("bin/octoloop")).unwrap();
    let paths = std::env::join_paths(
        [s.path("shadow"), s.path("bin")]
            .into_iter()
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        let out = s.cmd(args).env("PATH", &paths).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(s.0.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let init = &["repo", "init", "hub.git", "--board", "b.md"];
    invoke(init);
    git(&["init", "-q"]);
    invoke(&[
        "repo",
        "connect-local",
        "--unit",
        "m07",
        "--repo",
        "hub.git",
    ]);
    let stable = s.path("bin/octoloop");
    for hook in ["pre-receive", "post-receive"] {
        assert!(
            s.text(&format!("hub.git/hooks/{hook}"))
                .contains(stable.to_str().unwrap())
        );
    }
    for pack in ["receivepack", "uploadpack"] {
        let command = git(&["config", "--get", &format!("remote.hub.{pack}")]);
        assert_eq!(
            shlex::split(command.trim()).unwrap()[0],
            stable.to_str().unwrap()
        );
    }
    fs::remove_file(stable).unwrap();
    invoke(init);
    assert!(
        s.text("hub.git/hooks/pre-receive")
            .contains("shadow/octoscode")
    );
}

#[test]
fn protection_v2_requires_agreeing_live_observers_and_resolved_grants() {
    let s = Site::new();
    s.board();
    s.note("daily");
    let inspect = [
        "resource",
        "status",
        "--protect-manifest",
        "leases",
        "--json",
    ];
    for (state, reason) in [
        ("HELD", "HELD"),
        ("KEPT", "KEPT"),
        ("same", "two_observations_required"),
        ("expired", "observation_mismatch"),
        ("disagree", "observation_mismatch"),
        ("stale", "observation_mismatch"),
        ("PENDING", "grant_unresolved"),
        ("UNKNOWN", "grant_unresolved"),
        ("CONSUMED", "grant_unresolved"),
    ] {
        let mut m = manifest("ABSENT", 8);
        let r = &mut m["resources"][0];
        match state {
            "HELD" | "KEPT" => r["state"] = json!(state),
            "same" => r["observations"][1]["source"] = json!("host"),
            "expired" => r["observations"][1]["expires_at"] = json!("2020-01-03T00:00:00Z"),
            "disagree" => r["observations"][1]["state"] = json!("KEPT"),
            "stale" => r["observations"][1]["generation"] = json!(7),
            _ => r["grants"] = json!({"t1":state}),
        }
        s.write("leases", m.to_string());
        let info = s.ok(&inspect);
        assert_eq!(info["resources"][0]["reason"], reason, "{state}");
        assert_eq!(info["cards"], json!([1]));
        let a = s.ok(&[
            "board",
            "archive",
            "b.md",
            "--keep",
            "0",
            "--protect-manifest",
            "leases",
            "--json",
        ]);
        assert_eq!(a["changed"], false);
        let c = s.ok(&[
            "log",
            "compact",
            "log",
            "--keep-hours",
            "0",
            "--keep",
            "0",
            "--protect-manifest",
            "leases",
            "--json",
        ]);
        assert_eq!(c["compacted"], false);
        s.run(
            &[
                "card",
                "dispatch",
                "m07",
                "--log",
                "log",
                "--title",
                "device",
                "--skip-health",
                "--allow-busy",
                "--resource",
                "lab-a",
                "--generation",
                "8",
                "--protect-manifest",
                "leases",
            ],
            "job",
            1,
        );
    }
    let mut m = manifest("ABSENT", 8);
    m["resources"][0]["grants"] = json!({"t1":"COMPLETED","t2":"REVOKED"});
    s.write("leases", m.to_string());
    assert_eq!(s.ok(&inspect)["cards"], json!([]));
    let a = s.ok(&[
        "board",
        "archive",
        "b.md",
        "--keep",
        "0",
        "--protect-manifest",
        "leases",
        "--json",
    ]);
    assert_eq!(a["after"]["generation"], 1);
    let c = s.ok(&[
        "log",
        "compact",
        "log",
        "--keep-hours",
        "0",
        "--keep",
        "0",
        "--protect-manifest",
        "leases",
        "--json",
    ]);
    assert_eq!(c["compacted"], true);
}

fn unassigned_resource() -> Value {
    let mut idle = manifest("ABSENT", 3)["resources"][0].take();
    idle["id"] = json!("spare");
    idle["units"] = json!(["m99"]);
    idle["cards"] = json!([]);
    idle["keys"] = json!([]);
    idle["observations"] = json!([]);
    idle
}

#[test]
fn an_unreleased_spare_fences_its_own_dispatch_and_keeps_unmapped_history_safe() {
    let s = Site::new();
    s.board();
    s.note("audit");
    let mut m = manifest("ABSENT", 8);
    m["resources"] = json!([unassigned_resource()]);
    s.write("leases", m.to_string());
    let status = s.ok(&["resource", "status", "--protect-manifest", "leases"]);
    assert_eq!(
        status["resources"][0]["reason"],
        "two_observations_required"
    );
    assert_eq!(status["resources"][0]["protected"], true);
    assert_eq!(status["retention_blockers"], json!(["spare"]));
    let old = s.text("b.md");
    s.run(
        &[
            "board",
            "archive",
            "b.md",
            "--keep",
            "0",
            "--protect-manifest",
            "leases",
        ],
        "",
        4,
    );
    s.run(
        &[
            "log",
            "compact",
            "log",
            "--keep",
            "0",
            "--keep-hours",
            "0",
            "--protect-manifest",
            "leases",
        ],
        "",
        5,
    );
    assert_eq!(s.text("b.md"), old);
    assert!(!s.path("log/base.jsonl").exists());

    for (flag, path) in [("--board", "b.md"), ("--log", "log")] {
        let dispatch = |unit, binding: &[&str], code| {
            let mut args = vec![
                "card",
                "dispatch",
                unit,
                flag,
                path,
                "--title",
                "job",
                "--skip-health",
                "--allow-busy",
                "--protect-manifest",
                "leases",
            ];
            args.extend_from_slice(binding);
            s.run(&args, "job\n", code);
        };
        dispatch("m99", &[], 1);
        dispatch("m08", &["--resource", "spare", "--generation", "3"], 1);
        dispatch("m08", &[], 0);
    }
    m["resources"][0]["observations"] =
        manifest("ABSENT", 3)["resources"][0]["observations"].take();
    s.write("leases", m.to_string());
    let clear = s.ok(&["resource", "status", "--protect-manifest", "leases"]);
    assert_eq!(clear["retention_blockers"], json!([]));
    assert_eq!(clear["resources"][0]["protected"], false);
    s.run(
        &[
            "board",
            "archive",
            "b.md",
            "--keep",
            "0",
            "--protect-manifest",
            "leases",
        ],
        "",
        0,
    );
    s.run(
        &[
            "log",
            "compact",
            "log",
            "--keep",
            "0",
            "--keep-hours",
            "0",
            "--protect-manifest",
            "leases",
        ],
        "",
        0,
    );
}

#[test]
fn each_resource_generation_can_back_only_one_dispatch_in_either_store() {
    for (flag, path) in [("--board", "b.md"), ("--log", "log")] {
        let s = Site::new();
        s.write("b.md", "## Active\n");
        s.write("leases", manifest("ABSENT", 8).to_string());
        let dispatch = |key: &str, n: &str, code| {
            s.run(
                &[
                    "card",
                    "dispatch",
                    "m07",
                    flag,
                    path,
                    "--title",
                    "device",
                    "--skip-health",
                    "--allow-busy",
                    "--key",
                    key,
                    "--resource",
                    "lab-a",
                    "--generation",
                    n,
                    "--protect-manifest",
                    "leases",
                    "--json",
                ],
                "operate\n",
                code,
            )
        };
        s.run(
            &[
                "card",
                "dispatch",
                "m07",
                flag,
                path,
                "--title",
                "device",
                "--skip-health",
                "--protect-manifest",
                "leases",
            ],
            "no resource",
            1,
        );
        dispatch("x", "7", 1);
        dispatch("x", "8", 0);
        let retry = dispatch("x", "8", 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&retry.stdout).unwrap()["created"],
            false
        );
        dispatch("y", "8", 1);
        s.write("leases", manifest("ABSENT", 7).to_string());
        dispatch("y", "7", 1);
        s.write("leases", manifest("KEPT", 8).to_string());
        dispatch("x", "8", 1);
        s.write("leases", manifest("ABSENT", 9).to_string());
        dispatch("x", "9", 1);
        dispatch("y", "9", 0);
        if flag == "--board" {
            s.run(
                &["board", "import", "b.md", "--to", "log", "--verify-parity"],
                "",
                0,
            );
        }
        let page = s.ok(&["log", "lookup", "log", "--key", "x", "--json"]);
        assert_eq!(
            page["events"][0]["data"]["resource"],
            json!({"id":"lab-a","generation":8})
        );
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn invalid_or_shadowed_resource_evidence_cannot_relax_site_protection() {
    let s = Site::new();
    let args = [
        "resource",
        "status",
        "--protect-manifest",
        "extra",
        "--json",
    ];
    s.write("site", manifest("KEPT", 1).to_string());
    s.write("extra", manifest("ABSENT", 2).to_string());
    let out = s
        .cmd(&args)
        .env("OLP_PROTECT_MANIFEST", s.path("site"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    let mut bad = manifest("HELD", 2);
    bad["resources"][0]["evidence_sha256"] = json!("not-a-sha");
    s.write("extra", bad.to_string());
    s.run(&args, "", 4);
    s.write("extra", manifest("KEPT", 2).to_string());
    s.run(
        &[
            "card",
            "dispatch",
            "m07",
            "--board",
            "extra",
            "--skip-health",
            "--title",
            "x",
            "--resource",
            "lab-a",
        ],
        "job",
        2,
    );
}

impl Site {
    fn compact(&self) -> Value {
        self.ok(&[
            "log",
            "compact",
            "log",
            "--keep-hours",
            "0",
            "--keep",
            "0",
            "--json",
        ])
    }
    fn linked(&self, card: &str, key: &str, code: i32) -> Value {
        let res = self.run(
            &["log", "note", "log", "--key", key, "--card", card, "--json"],
            "handoff\n### 444. fake\n",
            code,
        );
        if code != 0 {
            return Value::Null;
        }
        serde_json::from_slice(&res.stdout).unwrap()
    }
    fn open(&self) {
        self.run(
            &[
                "card",
                "dispatch",
                "m07",
                "--log",
                "log",
                "--title",
                "open",
                "--skip-health",
                "--key",
                "open-one",
            ],
            "body",
            0,
        );
    }
}

#[test]
fn linked_messages_roll_while_open_card_and_retry_identity_survive() {
    let site = Site::new();
    site.open();
    let first = site.linked("1", "daily", 0);
    site.linked("2", "wrong", 1);
    site.linked("2", "daily", 1);
    site.run(
        &["log", "note", "log", "--key", "daily"],
        "handoff\n### 444. fake\n",
        1,
    );
    let render = || String::from_utf8(site.run(&["board", "render", "log"], "", 0).stdout).unwrap();
    assert!(render().contains("消息关联 #1\n"));
    site.write(
        "protect",
        json!({"version":1,"expires_at":"2099-01-01T00:00:00Z","cards":[1]}).to_string(),
    );
    let protected = site.ok(&[
        "log",
        "compact",
        "log",
        "--keep-hours",
        "0",
        "--keep",
        "0",
        "--protect-manifest",
        "protect",
        "--json",
    ]);
    assert_eq!(protected["compacted"], false);
    assert!(render().contains("handoff"));
    let summary = site.compact();
    assert_eq!(summary["retained_by"]["messages_rolled"], 1);
    assert!(render().contains("open") && !render().contains("handoff"));
    let retry = site.linked("1", "daily", 0);
    assert_eq!(retry["seq"], first["seq"]);
    assert_eq!(retry["created"], false);
    let page = site.ok(&["log", "lookup", "log", "--card", "1", "--json"]);
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "daily")
    );
    assert_eq!(page["indexed_segments"], 1);
}

#[test]
fn generation_lookup_paginates_with_middle_anchors_and_separate_live_range() {
    let s = Site::new();
    s.open();
    for n in 0..2 {
        s.note(&format!("daily-{n}"));
        s.linked("1", &format!("h-{n}"), 0);
        s.note(&format!("end-{n}"));
    }
    s.compact();
    s.note("gen-2");
    s.compact();
    let live = s.note("live");
    let q = |n: &str| s.ok(&["log", "lookup", "log", "--generation", n, "--json"]);
    assert_eq!(q("2")["events"][0]["key"], "gen-2");
    assert_eq!(q("3")["events"][0]["key"], "live");
    assert_eq!(q("1")["active_generation"], 3);
    assert_eq!(q("4")["next_seq"], live["seq"]);
    let first = s.ok(&[
        "log",
        "lookup",
        "log",
        "--card",
        "1",
        "--generation",
        "1",
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(first["has_more"], true);
    let second = s.ok(&[
        "log",
        "lookup",
        "log",
        "--card",
        "1",
        "--generation",
        "1",
        "--after-seq",
        &first["next_seq"].to_string(),
        "--cursor",
        first["next_cursor"].as_str().unwrap(),
        "--json",
    ]);
    assert_eq!(second["next_seq"], live["seq"]);
    let events = second["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["key"] == "h-0"));
    assert_eq!(events.last().unwrap()["key"], "h-1");
    assert_eq!(second["next_cursor"], q("4")["next_cursor"]);
    let miss = s.ok(&[
        "log",
        "lookup",
        "log",
        "--key",
        "h-1",
        "--generation",
        "2",
        "--json",
    ]);
    assert_eq!(miss["events"], json!([]));
    s.run(&["log", "lookup", "log", "--generation", "0"], "", 2);
}

#[test]
fn missing_or_invalid_postings_replay_but_modified_source_fails_closed() {
    let s = Site::new();
    for key in ["alpha", "beta", "gamma"] {
        s.note(key);
    }
    s.compact();
    let query = ["log", "lookup", "log", "--key", "beta", "--json"];
    let result = s.ok(&query);
    assert_eq!(result["indexed_segments"], 1);
    assert_eq!(result["events"][0]["key"], "beta");
    let index = "log/index/through-3.json";
    let good = s.text(index);
    s.write(index, "{}");
    let fallback = s.ok(&query);
    assert_eq!(fallback["indexed_segments"], 0);
    assert_eq!(fallback["events"], result["events"]);
    fs::remove_file(s.path(index)).unwrap();
    assert_eq!(s.ok(&query), fallback);
    s.write(index, good);
    let raw = "log/archive/events-000001.jsonl";
    s.write(raw, s.text(raw).replace("beta body", "other body"));
    assert_eq!(s.json(&query, "", 4)["gap"], true);
}

#[test]
fn lossless_import_binds_archive_revisions_and_never_replays_historical_actions() {
    let s = Site::new();
    s.board();
    s.run(&["board", "archive", "b.md", "--keep", "0"], "", 0);
    let stub = s.text("b.md");
    let raw = s.text("b.archive.md");
    let one = raw.split_once("<!-- olp-archived-entry: ").unwrap().1;
    let old=one.replace("unique body","old body\n<!-- olp-key: historic -->\nACK(done): historical\n> 外环(hub)·退回(#1): historical");
    let both = format!(
        "{}<!-- olp-archived-entry: {old}<!-- olp-archived-entry: {one}",
        raw.split_once("<!-- olp-archived-entry: ").unwrap().0
    );
    s.write("b.archive.md", &both);
    let flags = [
        "board",
        "import",
        "b.md",
        "--to",
        "log",
        "--lossless",
        "--json",
    ];
    let absent = s.json(&flags, "", 5);
    assert!(absent["differences"].to_string().contains("--archive"));
    let mut args = flags.to_vec();
    args.extend(["--archive", "b.archive.md", "--dry-run"]);
    let report = s.ok(&args);
    assert_eq!(report["archive_snapshots"], 2);
    assert!(!s.path("log").exists());
    args.pop();
    let actual = s.ok(&args);
    assert_eq!(actual["archives"], report["archives"]);
    assert_eq!(actual["written"], true);
    assert_eq!(s.text("b.md"), stub);
    let page = s.ok(&["log", "lookup", "log", "--card", "1", "--json"]);
    let list = page["events"].as_array().unwrap();
    let archived: String = list
        .iter()
        .filter(|e| e["kind"] == "archive_snapshot")
        .map(|e| e["data"]["raw"].as_str().unwrap())
        .collect();
    assert_eq!(archived, both);
    assert!(
        !list
            .iter()
            .any(|e| e["kind"] == "ack" || e["kind"] == "returned")
    );
    let render = s.run(&["board", "render", "log"], "", 0);
    assert!(
        !String::from_utf8(render.stdout)
            .unwrap()
            .contains("historical")
    );
    s.run(&["log", "note", "log", "--key", "historic"], "collision", 1);
    assert_eq!(
        s.ok(&["log", "lookup", "log", "--key", "historic", "--json"])["events"][0]["kind"],
        "archive_key"
    );
    s.compact();
    let all = s.ok(&["log", "tail", "log", "--json"]);
    assert!(
        all["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "source_snapshot" && e["data"]["raw"] == stub)
    );
}

#[test]
fn lossless_import_blocks_partial_wrong_and_ambiguous_sources_before_writing() {
    let s = Site::new();
    s.board();
    s.run(&["board", "archive", "b.md", "--keep", "0"], "", 0);
    let a = s.text("b.archive.md");
    let args = [
        "board",
        "import",
        "b.md",
        "--to",
        "log",
        "--archive",
        "b.archive.md",
        "--json",
    ];
    for bad in [
        a.replace("### 1. ready", "### 1. different"),
        a.replace("entry: 1", "entry: 9"),
        a.trim_end().to_string(),
        a.replace("unique body", "<!-- olp-key: conflict n=2 -->"),
        a.replace("unit: m07", "unit: m08"),
    ] {
        s.write("b.archive.md", bad);
        let report = s.json(&args, "", 5);
        assert_eq!(report["parity"], false);
        assert!(!s.path("log").exists());
    }
}

#[test]
fn import_heading_decisions_are_line_bound_and_never_change_lifecycle_silently() {
    let s = Site::new();
    let original =
        "## Active\r\n### 1. title\r\nunit: m07\r\n## Context\r\nfirst\r\n### More\r\nsecond\r\n";
    s.write("b.md", original);
    let mut args = vec![
        "board",
        "import",
        "b.md",
        "--to",
        "log",
        "--lossless",
        "--json",
    ];
    let report = s.json(&args, "", 5);
    assert!(
        report["differences"]
            .to_string()
            .contains("--body-heading 4")
    );
    args.extend([
        "--body-heading",
        "4",
        "--body-heading",
        "6",
        "--source-sha256",
        report["source_sha256"].as_str().unwrap(),
    ]);
    s.write("b.md", original.replace("first", "edited"));
    s.run(&args, "", 5);
    s.write("b.md", original);
    args.extend(["--body-heading", "2"]);
    s.run(&args, "", 5);
    args.truncate(args.len() - 2);
    assert!(!s.path("log").exists());
    let accepted = s.ok(&args);
    assert_eq!(accepted["body_headings"], json!([4, 6]));
    let page = s.ok(&["log", "tail", "log", "--json"]);
    assert!(
        page["events"][0]["data"]["body"]
            .as_str()
            .unwrap()
            .contains("second")
    );
    assert_eq!(page["events"][1]["data"]["raw"], original);
    let changed = "## Active\n### 1. title\nunit: m07\n## Sub\nACK(done): ambiguous\n";
    s.write("new.md", changed);
    let rejected = s.json(
        &[
            "board",
            "import",
            "new.md",
            "--to",
            "wrong",
            "--body-heading",
            "4",
            "--json",
        ],
        "",
        5,
    );
    assert_eq!(rejected["written"], false);
    assert!(!s.path("wrong").exists());
}

#[test]
fn one_log_consumer_fans_out_and_restarts_without_forgetting_pending_notifications() {
    let s = Site::new();
    s.open();
    let daily = s.ok(&["watch", "subscribe", "log", "notice", "--key", "daily"]);
    let card = s.ok(&["watch", "subscribe", "log", "card", "--card", "1"]);
    s.run(&["watch", "subscribe", "log", "card", "--card", "1"], "", 5);
    let first = s.linked("1", "daily", 0);
    let later = s.ok(&["watch", "subscribe", "log", "late", "--key", "daily"]);
    assert_eq!(later["seq"], first["seq"]);
    let other = s.linked("1", "after", 0);
    s.compact();
    let tick = || s.ok(&["watch", "serve", "log", "--once"]);
    assert_eq!(tick()["pending"], 2);
    assert_eq!(tick()["pending"], 2);
    let poll = |name| s.ok(&["watch", "poll", "log", name]);
    assert_eq!(poll("late")["notices"], json!([]));
    let event = poll("notice");
    assert_eq!(event["notices"][0]["first"], first["seq"]);
    let both = poll("card");
    assert_eq!(both["notices"][0]["hits"], 2);
    assert_eq!(both["notices"][0]["last"], other["seq"]);
    let token = daily["registration"].as_str().unwrap();
    s.run(
        &[
            "watch",
            "unsubscribe",
            "log",
            "notice",
            "--registration",
            token,
        ],
        "",
        5,
    );
    for (reg, n, code) in [
        (card["registration"].as_str().unwrap(), "1", 5),
        (token, "2", 5),
        (token, "1", 0),
        (token, "1", 0),
    ] {
        s.run(
            &[
                "watch",
                "ack",
                "log",
                "notice",
                "--registration",
                reg,
                "--through",
                n,
            ],
            "",
            code,
        );
    }
    s.ok(&[
        "watch",
        "unsubscribe",
        "log",
        "notice",
        "--registration",
        token,
    ]);
    assert_eq!(poll("card"), both);
    assert_eq!(
        s.ok(&["log", "status", "log", "--json"])["subscriptions"]["pending"],
        1
    );
}

#[test]
fn watch_rollover_drains_the_old_generation_and_arms_identical_lines_on_the_new_one() {
    let s = Site::new();
    s.board();
    s.ok(&[
        "watch",
        "subscribe",
        "b.md",
        "critical",
        "--token",
        "unique body",
    ]);
    s.write(
        "b.md",
        s.text("b.md")
            .replace("unique body", "unique body\nunique body"),
    );
    let poll = || s.ok(&["watch", "poll", "b.md", "critical"]);
    s.run(
        &["board", "archive", "b.md", "--keep", "0", "--dry-run"],
        "",
        0,
    );
    assert_eq!(poll()["through"], 0);
    s.run(&["board", "archive", "b.md", "--keep", "0"], "", 0);
    assert_eq!(poll()["notices"][0]["generation"], 0);
    assert_eq!(poll()["notices"][0]["hits"], 1);
    let tick = || s.ok(&["watch", "serve", "b.md", "--once"]);
    s.write("b.md", format!("{}unique body", s.text("b.md")));
    assert_eq!(tick()["pending"], 1);
    s.write("b.md", format!("{}\n", s.text("b.md")));
    assert_eq!(tick()["pending"], 2);
    assert_eq!(tick()["pending"], 2);
    assert_eq!(poll()["notices"][1]["generation"], 1);
}

#[test]
fn subscription_selectors_do_not_leak_and_serving_is_exclusive_across_sessions() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let s = Site::new();
    s.write("b.md", "## Active\n### 1. unfinished\n");
    s.ok(&[
        "watch",
        "subscribe",
        "b.md",
        "job",
        "--token",
        "secret-token",
        "--until-settled",
        "1",
    ]);
    let mut child = Child(
        s.cmd(&[
            "watch",
            "serve",
            "b.md",
            "--session",
            "first",
            "--interval",
            "60",
            "--timeout",
            "30",
        ])
        .spawn()
        .unwrap(),
    );
    let start = std::time::Instant::now();
    let list = loop {
        let list = s.ok(&["watch", "list", "--json"]);
        if list["count"] == 1 {
            break list;
        }
        assert!(start.elapsed().as_secs() < 10 && child.0.try_wait().unwrap().is_none());
        std::thread::sleep(std::time::Duration::from_millis(30));
    };
    assert!(!list.to_string().contains("secret-token"));
    let out = s
        .cmd(&["watch", "serve", "b.md", "--session", "second", "--once"])
        .env("OLP_WATCH_DIR", s.path("different"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    s.ok(&[
        "watch",
        "stop",
        list["watchers"][0]["id"].as_str().unwrap(),
        "--json",
    ]);
    assert!(child.0.wait().unwrap().success());
    s.write(
        "b.md",
        format!("{}> 外环(hub)·采认(#1): secret-token\n", s.text("b.md")),
    );
    let report = s.ok(&[
        "watch",
        "serve",
        "b.md",
        "--interval",
        "1",
        "--timeout",
        "4",
    ]);
    assert_eq!(report["active"], 0);
    let last = s.ok(&["watch", "poll", "b.md", "job"]);
    assert_eq!(last["ended"], "settled");
    assert_eq!(last["through"], 1);
    assert!(!last.to_string().contains("secret-token"));
}

#[test]
fn corrupted_log_anchor_does_not_advance_subscription_or_erase_pending_work() {
    let s = Site::new();
    s.note("initial");
    s.ok(&["watch", "subscribe", "log", "wait", "--key", "next"]);
    s.note("next");
    let tick = ["watch", "serve", "log", "--once"];
    s.ok(&tick);
    let before = s.text("log/.olp-watch/subscriptions.json");
    let file = "log/events-000001.jsonl";
    s.write(file, s.text(file).replace("next body", "altered"));
    s.run(&tick, "", 4);
    assert_eq!(s.text("log/.olp-watch/subscriptions.json"), before);
    assert_eq!(s.ok(&["watch", "poll", "log", "wait"])["through"], 1);
}

#[test]
fn status_verifies_four_reader_watermarks_and_reports_local_compaction_outcomes() {
    let s = Site::new();
    s.open();
    s.note("daily");
    for name in ["pin", "boardgo", "requests", "copilot"] {
        s.ok(&["reader", "register", "log", name]);
    }
    let p = s.ok(&["reader", "tail", "log", "pin", "--limit", "1"]);
    s.ok(&["reader", "ack", "log", "pin", "--receipt", &p.to_string()]);
    let status = || s.ok(&["log", "status", "log", "--json"]);
    let initial = status();
    assert_eq!(initial["readers"]["count"], 4);
    assert_eq!(initial["readers"]["max_lag"], initial["head_seq"]);
    assert_eq!(
        initial["readers"]["lag"]["pin"],
        initial["head_seq"].as_u64().unwrap() - 1
    );
    assert_eq!(initial["outstanding"]["oldest_seq"], 1);
    assert!(initial["outstanding"]["oldest_at"].is_string());
    s.run(
        &[
            "log",
            "compact",
            "log",
            "--keep-hours",
            "0",
            "--keep",
            "0",
            "--dry-run",
        ],
        "",
        0,
    );
    assert_eq!(status()["compactions"]["attempts"], 0);
    s.write(
        "p",
        json!({"version":1,"cards":[1],"keys":["daily"],"expires_at":"2099-01-01T00:00:00Z"})
            .to_string(),
    );
    s.run(
        &[
            "log",
            "compact",
            "log",
            "--keep-hours",
            "0",
            "--keep",
            "0",
            "--protect-manifest",
            "p",
        ],
        "",
        0,
    );
    s.write("p", "bad");
    s.run(&["log", "compact", "log", "--protect-manifest", "p"], "", 5);
    let counts = status()["compactions"].clone();
    assert_eq!(counts["attempts"], 2);
    assert_eq!(counts["skipped"], 1);
    assert_eq!(counts["failed"], 1);
    assert_eq!(counts["retained_by"]["manifest_keys"], 1);
    assert!(!counts.to_string().contains("daily"));
    s.compact();
    assert_eq!(status()["compactions"]["compacted"], 1);
    assert_eq!(status()["readers"], initial["readers"]);
    let mut registry: Value = serde_json::from_str(&s.text("log/readers.json")).unwrap();
    registry["readers"]["pin"]["cursor"] = json!("f".repeat(64));
    s.write("log/readers.json", registry.to_string());
    let degraded = status();
    assert_eq!(degraded["readers"]["valid"], false);
    assert!(degraded["readers"]["max_lag"].is_null());
    assert_eq!(degraded["active_generation"], 2);
}

#[cfg(unix)]
mod execution {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    impl Site {
        fn script(&self, name: &str, text: &str) {
            self.write(name, text);
            fs::set_permissions(self.path(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        fn plan(&self, id: &str, body: &str) -> Value {
            self.script("action", &format!("#!/bin/sh\n{body}\n"));
            let spec = json!({"version":1,"id":id,"expires_at":"2099-01-01T00:00:00Z",
                "cwd":self.0.path(),"program":self.path("action"),"timeout_secs":5,"args":[]});
            self.write("plan", spec.to_string());
            spec
        }
        fn exec_cmd(&self, verb: &str) -> Command {
            let mut cmd = self.cmd(&["exec", verb, "plan", "--ledger", "ledger", "--json"]);
            cmd.env("HDC_SERIAL", "serial-42")
                .env("DONT_PASS", "private-secret");
            cmd
        }
        fn exec(&self, verb: &str, rc: i32) -> Value {
            let out = self.exec_cmd(verb).output().unwrap();
            assert_eq!(out.status.code(), Some(rc), "{verb}: {out:?}");
            assert!(!String::from_utf8_lossy(&out.stdout).contains("serial-42"));
            assert!(!String::from_utf8_lossy(&out.stdout).contains("private-secret"));
            serde_json::from_slice(&out.stdout).unwrap()
        }
        fn result(&self, id: &str) -> Value {
            self.ok(&["exec", "status", id, "--ledger", "ledger"])
        }
    }

    #[test]
    fn explicit_environment_and_pinned_native_tools_survive_without_ambient_path_or_secrets() {
        let s = Site::new();
        let mut plan = s.plan(
            "ticket",
            r#"test -f ledger/ticket/consumed.json || exit 7
test -z "$DONT_PASS" || exit 8
test -z "$HOME" || exit 9
test "$PATH" = /dev/null || exit 10
"$OLP_TOOL_PROBE" "$1"
printf private-secret"#,
        );
        s.script(
            "probe",
            "#!/bin/sh\nprintf '%s %s' \"$HDC_SERIAL\" \"$1\" > ran\n",
        );
        plan["pass_env"] = json!(["HDC_SERIAL"]);
        plan["tools"] = json!({"PROBE":{"path":s.path("probe")}});
        plan["args"] = json!(["a b; $(should-stay-literal)"]);
        s.write("plan", plan.to_string());
        let check = s.exec("check", 0);
        assert_eq!(check["executed"], false);
        assert!(!s.path("ledger").exists() && !s.path("ran").exists());
        let mut absent = s.exec_cmd("issue");
        assert_eq!(
            absent
                .env_remove("HDC_SERIAL")
                .output()
                .unwrap()
                .status
                .code(),
            Some(5)
        );
        s.exec("issue", 0);
        s.exec("issue", 5);
        assert_eq!(
            s.exec_cmd("run")
                .env("HDC_SERIAL", "changed")
                .output()
                .unwrap()
                .status
                .code(),
            Some(5)
        );
        let probe = s.text("probe");
        s.script("probe", "#!/bin/sh\nexit 9\n");
        s.exec("run", 5);
        s.script("probe", &probe);
        assert_eq!(s.result("ticket")["state"], "PENDING");
        assert_eq!(s.exec("run", 0)["state"], "COMPLETED");
        assert_eq!(s.text("ran"), "serial-42 a b; $(should-stay-literal)");
        s.exec("run", 5);
        for file in ["issued", "consumed", "result"] {
            let text = s.text(&format!("ledger/ticket/{file}.json"));
            for secret in ["private-secret", "serial-42", "should-stay-literal"] {
                assert!(!text.contains(secret));
            }
        }
    }

    #[test]
    fn concurrent_consumers_cannot_start_the_same_program_twice_or_select_another_ledger() {
        let s = Site::new();
        s.plan("once", "printf x >> ran\n/bin/sleep 0.15");
        s.exec("issue", 0);
        assert_eq!(
            s.exec_cmd("run")
                .env("OLP_EXEC_LEDGER", s.path("unrelated"))
                .output()
                .unwrap()
                .status
                .code(),
            Some(5)
        );
        let mut workers = vec![];
        for _ in 0..8 {
            workers.push(s.exec_cmd("run").spawn().unwrap());
        }
        let mut codes: Vec<i32> = workers
            .into_iter()
            .map(|mut p| p.wait().unwrap().code().unwrap())
            .collect();
        codes.sort_unstable();
        assert_eq!(codes, [0, 5, 5, 5, 5, 5, 5, 5]);
        assert_eq!(s.text("ran"), "x");
        assert_eq!(s.result("once")["state"], "COMPLETED");
        s.run(&["exec", "revoke", "once", "--ledger", "ledger"], "", 5);
    }

    #[test]
    fn no_child_on_consumption_io_failure_or_partial_receipt() {
        let s = Site::new();
        s.plan("io", "printf x >> ran");
        s.exec("issue", 0);
        // Make just this child's writes fail with EFBIG, even as root.
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f 0 || exit 27; exec \"$@\"",
                "local",
                env!("CARGO_BIN_EXE_octoloop"),
                "exec",
                "run",
                "plan",
                "--ledger",
                "ledger",
                "--json",
            ])
            .current_dir(s.0.path())
            .env("HOME", s.0.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        assert_eq!(s.text("ledger/io/consumed.json"), "");
        s.exec("run", 5);
        assert!(!s.path("ran").exists());
        s.run(&["exec", "status", "io", "--ledger", "ledger"], "", 4);
    }

    #[test]
    fn spawn_failure_crash_nonzero_and_timeout_all_remain_spent() {
        let s = Site::new();
        for (id, body, state, rc) in [
            ("bad", "bad", "SPAWN_FAILED", 4),
            ("crash", "kill -KILL $$", "CRASHED", 4),
            ("exit", "exit 17", "FAILED", 1),
            ("actual127", "exit 127", "FAILED", 1),
            ("slow", "/bin/sleep 4", "TIMEOUT_UNKNOWN", 4),
        ] {
            let mut p = s.plan(id, body);
            if id == "bad" {
                s.script("action", "#!/nonexistent/olp-interpreter\ntrue\n");
            }
            if id == "slow" {
                p["timeout_secs"] = json!(1);
                s.write("plan", p.to_string());
            }
            s.exec("issue", 0);
            let run = s.exec("run", rc);
            assert_eq!(run["state"], state);
            let recorded = s.result(id);
            assert_eq!(recorded["state"], state);
            if matches!(id, "bad" | "actual127") {
                let exit = if id == "bad" { Value::Null } else { json!(127) };
                assert_eq!(run["exit_code"], exit);
                assert_eq!(recorded["result"]["exit_code"], exit);
            }
            s.exec("run", 5);
        }
    }

    #[test]
    fn invalid_expired_or_revoked_plans_do_not_execute() {
        let s = Site::new();
        let spec = s.plan("deny", "printf x >> ran");
        for (key, invalid, rc) in [
            ("expires_at", json!("2020-01-01T00:00:00Z"), 5),
            ("program", json!("action"), 2),
            ("pass_env", json!(["DYLD_INSERT_LIBRARIES"]), 2),
            ("tools", json!({"AWK":{"path":s.path("missing-awk")}}), 5),
            ("program_sha256", json!("0".repeat(64)), 5),
        ] {
            let mut p = spec.clone();
            p[key] = invalid;
            s.write("plan", p.to_string());
            s.exec("issue", rc);
        }
        s.write("plan", spec.to_string());
        s.exec("issue", 0);
        s.ok(&["exec", "revoke", "deny", "--ledger", "ledger"]);
        assert_eq!(s.result("deny")["state"], "REVOKED");
        s.exec("run", 5);
        assert!(!s.path("ran").exists());
    }

    #[test]
    fn held_generation_and_pending_site_grant_are_required_before_any_device_bound_action() {
        let s = Site::new();
        let mut spec = s.plan("go", "printf x >> ran");
        spec["resource"] = json!({"id":"lab-a","generation":8,"unit":"m07","card":1,
            "evidence_sha256":"a".repeat(64),"capabilities":["native_probe"]});
        s.write("plan", spec.to_string());
        let mut grant = manifest("HELD", 8);
        let r = &mut grant["resources"][0];
        r["grants"] = json!({"go":"PENDING"});
        r["capabilities"] = json!(["native_probe"]);
        r["observations"] = json!([]);
        let authorize = |verb: &str, g: &Value, code| {
            s.write("leases", g.to_string());
            let out = s
                .exec_cmd(verb)
                .args(["--protect-manifest", "leases"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(code), "{verb}: {out:?}");
        };
        s.exec("issue", 5);
        authorize("issue", &grant, 0);
        for (key, invalid) in [
            ("generation", json!(9)),
            ("state", json!("KEPT")),
            ("mode", json!("OBSERVE")),
            ("grants", json!({"go":"CONSUMED"})),
            ("grants", json!({"go":"PENDING","other":"PENDING"})),
            ("grants", json!({"go":"PENDING","other":"UNKNOWN"})),
            ("grants", json!({"go":"PENDING","other":"CONSUMED"})),
            ("units", json!(["other"])),
            ("capabilities", json!([])),
            ("evidence_sha256", json!("c".repeat(64))),
        ] {
            let mut g = grant.clone();
            g["resources"][0][key] = invalid;
            authorize("run", &g, 5);
            assert_eq!(s.result("go")["state"], "PENDING");
        }
        assert!(!s.path("ran").exists());
        authorize("run", &grant, 0);
        authorize("run", &grant, 5);
        assert_eq!(s.text("ran"), "x");
    }
    #[test]
    fn an_unmapped_lease_allows_unrelated_execution_but_fences_shared_grants_and_units() {
        let s = Site::new();
        let mut plan = s.plan("go", "printf x >> ran");
        plan["resource"] = json!({"id":"lab-a","generation":8,"unit":"m07","card":1,
            "evidence_sha256":"a".repeat(64)});
        s.write("plan", plan.to_string());
        let mut m = manifest("HELD", 8);
        m["resources"][0]["grants"] = json!({"go":"PENDING"});
        m["resources"][0]["observations"] = json!([]);
        m["resources"]
            .as_array_mut()
            .unwrap()
            .push(unassigned_resource());
        let invoke = |verb, evidence: &Value, rc| {
            s.write("leases", evidence.to_string());
            let out = s
                .exec_cmd(verb)
                .env("OLP_PROTECT_MANIFEST", s.path("leases"))
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(rc), "{out:?}");
        };
        let mut conflict = m.clone();
        conflict["resources"][1]["units"] = json!(["m07"]);
        invoke("issue", &conflict, 5);
        let mut collision = m.clone();
        collision["resources"][1]["grants"] = json!({"go":"PENDING"});
        invoke("issue", &collision, 5);
        invoke("issue", &m, 0);
        invoke("run", &m, 0);
        assert_eq!(s.text("ran"), "x");
    }

    fn running(pids: &str) -> usize {
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", pids.trim()])
            .output()
            .unwrap();
        assert!(
            out.status.success() || (out.status.code() == Some(1) && out.stderr.is_empty()),
            "{out:?}"
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .filter(|stat| !stat.starts_with('Z'))
            .count()
    }

    fn assert_stopped(pids: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while running(pids) != 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "action still running: {pids}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn start_tree(s: &Site) -> (std::process::Child, String) {
        let mut plan = s.plan(
            "interrupted",
            r#"trap '' HUP
/bin/sleep 30 &
kid=$!
printf '%s,%s\n' "$$" "$kid" > marker
/bin/mv marker started
wait "$kid"
printf y >> finished"#,
        );
        plan["timeout_secs"] = json!(45);
        s.write("plan", plan.to_string());
        s.exec("issue", 0);
        let mut worker = s.exec_cmd("run").spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !s.path("started").exists() {
            assert!(std::time::Instant::now() < deadline && worker.try_wait().unwrap().is_none());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pids = s.text("started");
        assert_eq!(running(&pids), 2);
        assert_eq!(s.result("interrupted")["state"], "IN_PROGRESS");
        (worker, pids)
    }

    #[test]
    fn background_descendants_stop_on_success_and_timeout() {
        for (id, end, state, rc) in [
            ("done", "exit 0", "COMPLETED", 0),
            ("timeout", "wait", "TIMEOUT_UNKNOWN", 4),
        ] {
            let s = Site::new();
            let mut plan = s.plan(
                id,
                &format!("/bin/sleep 30 >/dev/null 2>&1 &\nprintf '%s' $! > kid\n{end}"),
            );
            if id == "timeout" {
                plan["timeout_secs"] = json!(2);
                s.write("plan", plan.to_string());
            }
            s.exec("issue", 0);
            assert_eq!(s.exec("run", rc)["state"], state);
            assert_stopped(&s.text("kid"));
            s.exec("run", 5);
        }
    }

    fn guard_pid(worker: &std::process::Child, pids: &str) -> rustix::process::Pid {
        use rustix::process::{Pid, getpgid, getpgrp};
        let action = Pid::from_raw(pids.split(',').next().unwrap().parse().unwrap()).unwrap();
        let leader = getpgid(Some(action)).unwrap();
        assert_ne!(leader, action);
        assert_ne!(leader, getpgrp());
        // Confirm this is a child of our own wrapper before signalling it.
        let parent = Command::new("ps")
            .args(["-o", "ppid=", "-p", &leader.as_raw_pid().to_string()])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(parent.stdout).unwrap().trim(),
            worker.id().to_string()
        );
        leader
    }

    #[test]
    fn a_stopped_guard_still_fences_hup_ignoring_workers_on_parent_death() {
        use rustix::process::{Signal, kill_process};
        let s = Site::new();
        let (mut worker, pids) = start_tree(&s);
        let leader = guard_pid(&worker, &pids);
        let id = leader.as_raw_pid().to_string();
        let stopped = || {
            let ps = Command::new("ps")
                .args(["-o", "stat=", "-p", &id])
                .output()
                .unwrap();
            String::from_utf8_lossy(&ps.stdout).trim().starts_with('T')
        };
        kill_process(leader, Signal::STOP).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !stopped() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        worker.kill().unwrap();
        worker.wait().unwrap();
        // Job control can already have sent HUP + CONT to the orphan group.
        if stopped() {
            let _ = kill_process(leader, Signal::CONT);
        }
        assert_stopped(&id);
        assert_stopped(&pids);
        assert!(!s.path("finished").exists());
        assert_eq!(s.result("interrupted")["state"], "INTERRUPTED_UNKNOWN");
        s.exec("run", 5);
    }

    #[test]
    fn loss_of_the_guard_terminates_the_group_and_records_a_crash() {
        use rustix::process::{Signal, kill_process};
        let s = Site::new();
        let (worker, pids) = start_tree(&s);
        let leader = guard_pid(&worker, &pids);
        kill_process(leader, Signal::KILL).unwrap();
        assert_stopped(&pids);
        let out = worker.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        assert_eq!(s.result("interrupted")["state"], "CRASHED");
        assert!(!s.path("finished").exists());
        s.exec("run", 5);
    }

    #[test]
    fn a_dead_worker_or_missing_result_never_reopens_the_grant() {
        let s = Site::new();
        let (mut worker, pids) = start_tree(&s);
        worker.kill().unwrap();
        worker.wait().unwrap();
        assert_stopped(&pids);
        assert_eq!(s.result("interrupted")["state"], "INTERRUPTED_UNKNOWN");
        s.exec("run", 5);
        assert!(!s.path("finished").exists());
        s.plan(
            "lost",
            "printf x >> seen\n/bin/mkdir ledger/lost/result.json",
        );
        s.exec("issue", 0);
        let error = s.exec("run", 4);
        assert!(error["error"].as_str().unwrap().contains("已消费"));
        s.exec("run", 5);
        assert_eq!(s.text("seen"), "x");
    }
}

#[cfg(unix)]
mod merge {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Forge {
        s: Site,
        head: String,
        base: String,
        merged: String,
        tip: String,
    }
    impl Forge {
        fn new() -> Self {
            let s = Site::new();
            // No network or credentials. The PATH in this child contains
            // exactly one executable, which rejects every non-GET request.
            s.write("gh",r#"#!/bin/sh
test "$#" = 6 && test "$1 $2 $3 $4 $5" = "api --hostname github.com --method GET" || exit 67
printf '%s\n' "$6" >> gets
case "$6" in
  repos/team/demo/pulls/73) /bin/cat pr ;;
  repos/team/demo/git/ref/heads/*) /bin/cat ref; if test -f next-ref; then /bin/mv next-ref ref; fi ;;
  repos/team/demo/compare/*) path=`printf '%s' "${6##*/}"`; /bin/cat "${path%%\?*}";;
  *) exit 77 ;;
esac
"#);
            fs::set_permissions(s.path("gh"), fs::Permissions::from_mode(0o700)).unwrap();
            let f = Self {
                s,
                head: "a".repeat(40),
                base: "b".repeat(40),
                merged: "c".repeat(40),
                tip: "d".repeat(40),
            };
            f.pull("main", false);
            f
        }
        fn pull(&self, branch: &str, done: bool) {
            let time = if done {
                json!(chrono::Utc::now().to_rfc3339())
            } else {
                Value::Null
            };
            let pr = json!({"number":73,"head":{"sha":self.head},
                "base":{"repo":{"full_name":"team/demo","id":49},"ref":branch,"sha":self.base},
                "state":if done{"closed"}else{"open"},"draft":false,"merged":done,
                "mergeable":true,"merged_at":time,
                "merge_commit_sha":if done{self.merged.clone()}else{"e".repeat(40)}});
            self.s.write("pr", pr.to_string());
            self.s.write(
                "ref",
                self.reference(branch, if done { &self.tip } else { &self.base }),
            );
            self.compare(&self.base, &self.merged, true);
            self.compare(&self.merged, &self.tip, true);
        }
        fn reference(&self, branch: &str, tip: &str) -> String {
            json!({"ref":format!("refs/heads/{branch}"),"object":{"type":"commit","sha":tip}})
                .to_string()
        }
        fn compare(&self, origin: &str, target: &str, ok: bool) {
            self.s.write(
                &format!("{origin}...{target}"),
                json!({"status":if ok{"ahead"}else{"diverged"},
                "behind_by":if ok{0}else{1},"ahead_by":3,"base_commit":{"sha":origin},
                "merge_base_commit":{"sha":origin}})
                .to_string(),
            );
        }
        fn invoke(
            &self,
            head: &str,
            branch: Option<&str>,
            after: Option<(&str, &str)>,
            code: i32,
        ) -> Value {
            let mut cmd = self.s.cmd(&[
                "repo",
                "verify-merge",
                if after.is_some() { "after" } else { "before" },
                "--repository",
                "team/demo",
                "--pr",
                "73",
                "--head",
                head,
                "--receipt",
                "frozen",
                "--json",
            ]);
            cmd.env("PATH", self.s.0.path())
                .env_remove("GITHUB_TOKEN")
                .env_remove("GH_TOKEN");
            if let Some(branch) = branch {
                cmd.args(["--base", branch]);
            }
            if let Some((digest, sha)) = after {
                cmd.args(["--receipt-sha256", digest, "--merge-sha", sha]);
            }
            let out = cmd.output().unwrap();
            assert_eq!(out.status.code(), Some(code), "{out:?}");
            serde_json::from_slice(&out.stdout).unwrap()
        }
        fn preflight(&self, branch: Option<&str>) -> String {
            self.invoke(&self.head, branch, None, 0)["receipt_sha256"]
                .as_str()
                .unwrap()
                .to_string()
        }
    }

    #[test]
    fn preflight_rejects_stacked_wrong_repository_or_changed_heads_and_requires_full_sha() {
        let f = Forge::new();
        f.invoke(&f.head[..12], None, None, 2);
        assert!(!f.s.path("gets").exists());
        f.pull("old-stack", false);
        f.invoke(&f.head, None, None, 5);
        f.pull("main", false);
        let original = f.s.text("pr");
        for bad in [
            original.replace(&f.head, &"f".repeat(40)),
            original.replace("team/demo", "other/repo"),
            original.replace("\"number\":73", "\"number\":72"),
            original.replace("\"draft\":false", "\"draft\":true"),
            original.replace("\"mergeable\":true", "\"mergeable\":null"),
        ] {
            f.s.write("pr", bad);
            f.invoke(&f.head, None, None, 5);
        }
        assert!(!f.s.path("frozen").exists());
        f.pull("release/v1", false);
        let _ = f.preflight(Some("release/v1"));
        f.invoke(&f.head, Some("release/v1"), None, 5);
        assert_eq!(
            serde_json::from_str::<Value>(&f.s.text("frozen")).unwrap()["base"],
            "release/v1"
        );
    }

    #[test]
    fn postflight_binds_actual_integration_sha_to_both_branch_history_and_preflight() {
        let f = Forge::new();
        let digest = f.preflight(None);
        let post = |code| f.invoke(&f.head, None, Some((&digest, &f.merged)), code);
        post(5);
        f.pull("old-stack", true);
        post(5);
        f.pull("main", true);
        f.invoke(&f.head, None, Some((&digest, &f.head)), 5);
        f.invoke(&f.head, Some("old-stack"), Some((&digest, &f.merged)), 5);
        f.compare(&f.merged, &f.tip, false);
        post(5);
        f.pull("main", true);
        f.compare(&f.base, &f.merged, false);
        post(5);
        f.pull("main", true);
        f.s.write("next-ref", f.reference("main", &"d0".repeat(20)));
        post(75);
        f.pull("main", true);
        let result = post(0);
        assert_eq!(result["merge_sha"], f.merged);
        assert_eq!(result["target_sha"], f.tip);
        assert_eq!(result["before_sha"], f.base);
        let receipt = f.s.text("frozen");
        f.s.write("frozen", receipt.replace("team/demo", "other/repo"));
        post(5);
        assert!(!f.s.text("gets").contains("/merge\n"));
    }

    #[test]
    fn github_check_refuses_api_errors_reused_names_and_stale_receipts() {
        use sha2::{Digest, Sha256};
        let f = Forge::new();
        let digest = f.preflight(None);
        f.pull("main", true);
        f.s.write("pr", f.s.text("pr").replace("\"id\":49", "\"id\":50"));
        f.invoke(&f.head, None, Some((&digest, &f.merged)), 5);
        f.s.write("pr", "{}");
        f.invoke(&f.head, None, Some((&digest, &f.merged)), 4);
        f.pull("main", true);
        let mut receipt: Value = serde_json::from_str(&f.s.text("frozen")).unwrap();
        receipt["observed_at"] = json!(1);
        receipt["expires_at"] = json!(6);
        let raw = receipt.to_string();
        f.s.write("frozen", &raw);
        let stale = format!("{:x}", Sha256::digest(raw));
        let gets = f.s.text("gets");
        f.invoke(&f.head, None, Some((&stale, &f.merged)), 5);
        assert_eq!(f.s.text("gets"), gets);
    }
}

#[test]
fn bounded_markdown_notes_roll_independently_and_round_trip_even_with_protocol_examples() {
    let s = Site::new();
    s.write("b.md", "## Active\n### 1. open\nunit: m07\ncard body\n");
    let msg = "daily\r\n### 99. example\nACK(done): example\n~~~\n<!-- olp-key: bogus -->\n<!-- olp-archived-entry: 99 at 2022-01-01T00:00:00Z -->";
    let note = [
        "board", "note", "b.md", "--key", "daily", "--card", "1", "--json",
    ];
    assert_eq!(s.json(&note, msg, 0)["created"], true);
    s.run(&["board", "append", "b.md"], "unrelated tail\n", 0);
    let before = s.text("b.md");
    let mut args = vec!["board", "archive", "b.md", "--json", "--keep-hours", "72"];
    let recent = s.ok(&args);
    assert_eq!(recent["changed"], false);
    assert_eq!(recent["retained_messages"]["within_window"], 1);
    *args.last_mut().unwrap() = "0";
    args.extend(["--protect-manifest", "keep"]);
    for (cards, keys, reason) in [
        (json!([1]), json!([]), "manifest_card"),
        (json!([]), json!(["daily"]), "manifest_key"),
    ] {
        s.write(
            "keep",
            json!({"version":1,"expires_at":"2099-01-01T00:00:00Z","cards":cards,"keys":keys})
                .to_string(),
        );
        assert_eq!(s.ok(&args)["retained_messages"][reason], 1);
    }
    args.truncate(6);
    args.extend(["--dry-run", "--if-over-bytes", "2"]);
    assert_eq!(s.ok(&args)["messages"], 1);
    assert_eq!(s.text("b.md"), before);
    args.truncate(6);
    let rolled = s.ok(&args);
    assert_eq!(rolled["messages"], 1);
    assert_eq!(rolled["cards"], json!([]));
    assert_eq!(rolled["after"]["generation"], 1);
    let stub = s.text("b.md");
    assert!(
        stub.contains("card body")
            && stub.contains("unrelated tail")
            && !stub.contains("99. example")
    );
    assert!(s.text("b.archive.md").contains(msg));
    assert_eq!(s.json(&note, msg, 0)["created"], false);
    s.run(&note, "new content", 1);
    assert_eq!(s.ok(&args)["messages"], 0);
    let report = s.ok(&[
        "board",
        "import",
        "b.md",
        "--to",
        "log",
        "--archive",
        "b.archive.md",
        "--json",
    ]);
    assert_eq!(report["archives"][0]["messages"], 1);
    assert_eq!(report["cards"], 1);
    assert_eq!(report["keys"], 1);
    let page = s.ok(&["log", "lookup", "log", "--key", "daily", "--json"]);
    assert_eq!(page["events"][0]["data"]["text"], msg);
    assert_eq!(page["events"][0]["data"]["message_card"], 1);
    let visible = String::from_utf8(s.run(&["board", "render", "log"], "", 0).stdout).unwrap();
    assert!(visible.contains("olp-note-archive: b.archive.md") && !visible.contains("99. example"));
    s.compact();
    assert_eq!(
        s.json(
            &[
                "log", "note", "log", "--card", "1", "--key", "daily", "--json"
            ],
            msg,
            0
        )["created"],
        false
    );
}

#[test]
fn markdown_window_protects_unknown_or_recent_lifecycle_times_even_outside_the_card() {
    let s = Site::new();
    let heading = "(2020-01-01T00:00:00Z,hub)";
    let recent = chrono::Utc::now().to_rfc3339();
    let old = "2020-01-01T01:00:00Z";
    s.write("b.md",format!("## Active\n### 1. old{heading}\nold body\n### 2. young{heading}\nyoung body\n### 3. unknown\nunknown body\n## Verdicts\n> 外环(hub)·采认(#1): ok <!-- olp-ts: {old} -->\n> 外环(hub)·采认(#2): ok <!-- olp-ts: {recent} -->\n> 外环(hub)·采认(#3): ok\n"));
    let args = [
        "board",
        "archive",
        "b.md",
        "--keep",
        "0",
        "--keep-hours",
        "72",
        "--json",
    ];
    let r = s.ok(&args);
    assert_eq!(r["cards"], json!([1]), "{r}");
    assert_eq!(r["retained"]["2"], "within_window");
    assert_eq!(r["retained"]["3"], "unknown_time");
    let data = s.text("b.md");
    assert!(
        data.contains("young body") && data.contains("unknown body") && !data.contains("old body")
    );
}

#[test]
fn invalid_note_boundaries_cannot_be_archived_or_converted_into_a_new_card() {
    let s = Site::new();
    s.board();
    let args = ["board", "note", "b.md", "--key", "one"];
    s.run(&args, "important", 0);
    let edited = s.text("b.md").replace("important", "changed");
    s.write("b.md", &edited);
    s.run(&args, "important", 4);
    s.run(
        &[
            "board",
            "archive",
            "b.md",
            "--keep",
            "0",
            "--keep-hours",
            "0",
        ],
        "",
        4,
    );
    s.run(
        &["board", "import", "b.md", "--to", "log", "--verify-parity"],
        "",
        5,
    );
    assert_eq!(s.text("b.md"), edited);
    assert!(!s.path("b.archive.md").exists() && !s.path("log").exists());
}

#[test]
fn subscription_ttl_interrupts_a_long_poll_period_and_keeps_unacknowledged_notices() {
    let s = Site::new();
    s.write("b.md", "## Active\n");
    s.ok(&[
        "watch",
        "subscribe",
        "b.md",
        "brief",
        "--token",
        "ping",
        "--ttl",
        "2",
    ]);
    s.write("b.md", "## Active\nping\n");
    let start = std::time::Instant::now();
    let r = s.ok(&[
        "watch",
        "serve",
        "b.md",
        "--interval",
        "60",
        "--timeout",
        "9",
    ]);
    assert_eq!(r["closed"], 1);
    assert!(start.elapsed().as_secs() < 7);
    let p = s.ok(&["watch", "poll", "b.md", "brief"]);
    assert_eq!(p["ended"], "expired");
    assert_eq!(p["notices"][0]["hits"], 1);
}

#[test]
fn returned_unit_cards_do_not_end_subscriptions_before_rework_is_accepted() {
    let s = Site::new();
    s.open();
    s.ok(&["watch", "subscribe", "log", "card", "--card", "1"]);
    let event = |kind: &str| {
        let file = "log/events-000001.jsonl";
        let mut data = s.text(file);
        let n = data.lines().count() + 1;
        data.push_str(&format!(
            "{}\n",
            json!({"seq":n,"ts":"2026-01-01T00:00:00Z","kind":kind,"card":1,"actor":"outer"})
        ));
        s.write(file, data);
        s.ok(&["watch", "serve", "log", "--once"])
    };
    assert_eq!(event("returned")["active"], 1);
    assert_eq!(event("accepted")["closed"], 1);
    let p = s.ok(&["watch", "poll", "log", "card"]);
    assert_eq!(p["ended"], "settled");
    assert_eq!(p["through"], 2);
}

#[test]
fn unknown_prose_after_a_timestamped_verdict_is_protected_by_the_time_window() {
    let s = Site::new();
    s.write("b.md","## Active\n### 1. card(2020-01-01T00:00:00Z,hub)\nold body\n> 外环(hub)·采认(#1): done <!-- olp-ts: 2020-01-02T00:00:00Z -->\nnew daily report without a marker\n");
    let r = s.ok(&[
        "board",
        "archive",
        "b.md",
        "--keep",
        "0",
        "--keep-hours",
        "72",
        "--json",
    ]);
    assert_eq!(r["retained"]["1"], "unbounded_message");
    assert!(!s.path("b.archive.md").exists());
}

#[test]
fn mixed_card_and_note_archive_preserves_the_full_history_and_rejects_links_to_stubs() {
    let s = Site::new();
    s.write("b.md","## Active\n### 1. old(2020-01-01T00:00:00Z,hub)\nunit: m07\nold body\n> 外环(hub)·采认(#1): ok <!-- olp-ts: 2020-01-02T00:00:00Z -->\n");
    s.run(
        &["board", "note", "b.md", "--key", "handoff", "--card", "1"],
        "report",
        0,
    );
    let r = s.ok(&[
        "board",
        "archive",
        "b.md",
        "--keep",
        "0",
        "--keep-hours",
        "0",
        "--json",
    ]);
    assert_eq!(r["cards"], json!([1]));
    assert_eq!(r["messages"], 1);
    let summary = s.ok(&[
        "board",
        "import",
        "b.md",
        "--to",
        "log",
        "--archive",
        "b.archive.md",
        "--json",
    ]);
    assert_eq!(summary["archive_snapshots"], 2);
    s.linked("1", "new", 1);
    let page = s.ok(&["log", "tail", "log", "--json"]);
    let restored: String = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "archive_snapshot")
        .map(|e| e["data"]["raw"].as_str().unwrap())
        .collect();
    assert_eq!(restored, s.text("b.archive.md"));
}
