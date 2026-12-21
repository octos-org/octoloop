#![cfg(unix)]

//! Contract tests for `octoscode olp log compact|history` (SDD spec:
//! `specs/task-olp-log-compact.spec.md`): cards that are over leave the
//! log every command replays, and nothing that is still decided on it
//! changes.

#[path = "support/olp_env.rs"]
mod olp_env;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_octoloop");

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

struct Hub {
    dir: tempfile::TempDir,
}

impl Hub {
    fn new() -> Self {
        Hub {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn log(&self) -> String {
        self.path("log").to_string_lossy().into_owned()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(BIN)
            .arg("olp")
            .args(args)
            .env("OLP_UNITS_DIR", self.path("units"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let out = self.run(args, stdin);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        stdout(&out)
    }

    /// `olp card <action> --log <log> …`.
    fn card(&self, action: &str, args: &[&str]) -> Output {
        let log = self.log();
        let mut all = vec!["card", action, "--log", &log];
        all.extend_from_slice(args);
        self.run(&all, "正文\n")
    }

    /// Open a card for `unit`; its number and whether it is new.
    fn open(&self, title: &str, unit: &str, key: &str) -> (u64, bool) {
        let out = self.card(
            "open",
            &[
                "--title",
                title,
                "--unit",
                unit,
                "--skip-health",
                "--allow-busy",
                "--key",
                key,
                "--json",
            ],
        );
        assert!(out.status.success(), "{}", stderr(&out));
        let said: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
        (
            said["number"].as_u64().unwrap(),
            said["created"].as_bool().unwrap(),
        )
    }

    /// The unit's receipt and the outer loop's acceptance.
    fn settle(&self, n: u64, unit: &str) {
        let n = n.to_string();
        assert!(
            self.card("ack", &[&n, "done", "做完了", "--by", unit])
                .status
                .success()
        );
        assert!(self.card("accept", &[&n, "复验通过"]).status.success());
    }

    fn compact(&self, args: &[&str]) -> serde_json::Value {
        let log = self.log();
        let mut all = vec!["log", "compact", &log, "--json"];
        all.extend_from_slice(args);
        serde_json::from_str(self.ok(&all, "").trim()).unwrap()
    }

    /// The inbox's items, by number.
    fn items(&self) -> Vec<serde_json::Value> {
        let log = self.log();
        let report: serde_json::Value =
            serde_json::from_str(&self.ok(&["board", "inbox", &log, "--json", "--all"], ""))
                .unwrap();
        report["items"].as_array().unwrap().clone()
    }

    fn history(&self, args: &[&str]) -> Vec<serde_json::Value> {
        let log = self.log();
        let mut all = vec!["log", "history", &log, "--json"];
        all.extend_from_slice(args);
        self.ok(&all, "")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Make every event written so far `days` old.
    fn age(&self, days: i64) {
        let then = (chrono::Utc::now() - chrono::Duration::days(days))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for entry in std::fs::read_dir(self.log()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("events-") {
                continue;
            }
            let aged: String = std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .map(|line| {
                    let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
                    event["ts"] = serde_json::json!(then);
                    event.to_string() + "\n"
                })
                .collect();
            std::fs::write(&path, aged).unwrap();
        }
    }
}

/// Scenario: 已了结的卡移入归档,其余的读起来与原来一样(critical)
#[test]
fn settled_cards_move_to_the_archive_and_the_rest_reads_the_same() {
    let hub = Hub::new();
    assert_eq!(hub.open("做完并采认的", "m07", "k1"), (1, true));
    assert_eq!(hub.open("做完还没复验的", "m07", "k2"), (2, true));
    assert_eq!(hub.open("还在做的", "m08", "k3"), (3, true));
    hub.settle(1, "m07");
    assert!(
        hub.card("ack", &["2", "done", "做完了", "--by", "m07"])
            .status
            .success()
    );
    let before = hub.items();
    let whole = hub.history(&[]);
    assert_eq!(whole.len(), 6);

    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["compacted"], true, "{done}");
    assert_eq!(done["cards_archived"], serde_json::json!([1]));
    assert_eq!(
        (done["events_before"].clone(), done["events_after"].clone()),
        (6.into(), 3.into())
    );
    assert_eq!(done["upto"], 6);

    // The cards that stay are in the states they were in.
    let stay: Vec<_> = before
        .iter()
        .filter(|i| i["number"] != 1)
        .cloned()
        .collect();
    assert_eq!(hub.items(), stay);
    // Nothing was rewritten: the segment is in the archive as it was, and
    // the whole history is still there to read, numbered without a gap.
    assert!(hub.path("log/archive/events-000001.jsonl").is_file());
    assert!(!hub.path("log/events-000001.jsonl").exists());
    assert_eq!(hub.history(&[]), whole);
    let kinds: Vec<String> = hub
        .history(&["--card", "1"])
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["dispatched", "ack", "accepted"]);

    // A new card takes the next number, never an archived card's.
    assert_eq!(hub.open("新的一张", "m08", "k4"), (4, true));
    let seqs: Vec<u64> = hub
        .history(&[])
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (1..=7).collect::<Vec<_>>());
    // Compacting again right away changes nothing.
    let again = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(again["compacted"], false, "{again}");
    assert_eq!(again["upto"], 6);
    for flags in [&["--dry-run"][..], &["--if-over", "99"][..]] {
        let result = hub.compact(flags);
        assert_eq!(result["upto"], 6, "{result}");
    }
}

/// Scenario: 归档的卡保留卡号与立卡的键,之后的写入被拒收(critical)
#[test]
fn an_archived_card_keeps_its_number_and_key_and_takes_no_more_writes() {
    let hub = Hub::new();
    hub.open("做完并采认的", "m07", "k1");
    hub.open("还在做的", "m07", "k2");
    hub.settle(1, "m07");
    hub.compact(&["--keep-days", "0", "--keep", "0"]);
    let events = hub.history(&[]).len();

    // The key the card was opened with still stands for that card.
    assert_eq!(hub.open("做完并采认的", "m07", "k1"), (1, false));
    // The outer loop cannot write about it any more …
    let out = hub.card("return", &["1", "再改一下"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("已了结并归档"), "{}", stderr(&out));
    // … nor can its unit, through the hub's forced command.
    let log = hub.log();
    let out = Command::new(BIN)
        .args(["olp", "remote", "serve-log", "--unit", "m07", "--log", &log])
        .env("SSH_ORIGINAL_COMMAND", "ack 1 done")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            let _ = child
                .stdin
                .take()
                .unwrap()
                .write_all("迟到的回执\n".as_bytes());
            child.wait_with_output()
        })
        .unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("已了结并归档"), "{}", stderr(&out));
    assert_eq!(hub.history(&[]).len(), events, "nothing was written");
}

/// Scenario: 最近了结的、还不够久的、被回测的卡都留下
#[test]
fn recent_cards_and_cards_under_retest_stay() {
    let hub = Hub::new();
    hub.open("原卡", "m07", "k1");
    hub.settle(1, "m07");
    // Settled a moment ago: neither old enough nor outside the last ten.
    let done = hub.compact(&[]);
    assert_eq!(done["compacted"], false, "{done}");
    let done = hub.compact(&["--keep-days", "0"]);
    assert_eq!(done["compacted"], false, "{done}");
    let done = hub.compact(&["--keep", "0"]);
    assert_eq!(done["compacted"], false, "{done}");
    assert!(!hub.path("log/base.jsonl").exists());

    // A re-test of #1 on another unit is open: #1 stays.
    let log = hub.log();
    hub.ok(
        &[
            "card",
            "dispatch",
            "m08",
            "--log",
            &log,
            "--title",
            "回测 #1",
            "--verify-of",
            "1",
            "--wake",
            "w1:p1",
            "--skip-health",
            "--allow-busy",
        ],
        "回测正文\n",
    );
    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["cards_archived"], serde_json::json!([]), "{done}");
    // The re-test settled, but its unit never claimed it from its
    // delivery inbox: it is still there to be read, and both stay.
    hub.settle(2, "m08");
    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["cards_archived"], serde_json::json!([]), "{done}");
    // Claimed: both go.
    let out = Command::new(BIN)
        .args(["olp", "remote", "serve-log", "--unit", "m08", "--log", &log])
        .env("SSH_ORIGINAL_COMMAND", "progress 2 claimed")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["cards_archived"], serde_json::json!([1, 2]), "{done}");
    assert!(hub.items().is_empty());
}

/// Scenario: 试运行与体积不够时什么都不写
#[test]
fn a_dry_run_and_a_small_log_write_nothing() {
    let hub = Hub::new();
    hub.open("做完并采认的", "m07", "k1");
    hub.settle(1, "m07");
    let done = hub.compact(&["--keep-days", "0", "--keep", "0", "--dry-run"]);
    assert_eq!(done["cards_archived"], serde_json::json!([1]), "{done}");
    assert_eq!(
        (done["compacted"].clone(), done["dry_run"].clone()),
        (false.into(), true.into())
    );
    let done = hub.compact(&["--keep-days", "0", "--keep", "0", "--if-over", "1"]);
    assert_eq!(done["compacted"], false, "{done}");
    assert!(done["skipped"].as_str().is_some(), "{done}");
    assert!(!hub.path("log/base.jsonl").exists());
    assert!(!hub.path("log/archive").exists());
    assert_eq!(hub.items().len(), 1);
}

/// Scenario: 没回答的提问不随旧事件归档
#[test]
fn an_open_question_is_not_archived_with_old_events() {
    let hub = Hub::new();
    hub.open("一张卡", "m07", "k1");
    let log = hub.log();
    let ask = |id: &str, request: &str| {
        let out = Command::new(BIN)
            .args(["olp", "remote", "serve-log", "--unit", "m07", "--log", &log])
            .env("SSH_ORIGINAL_COMMAND", format!("question {request} {id}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                let _ = child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all("用哪个版本\n".as_bytes());
                child.wait_with_output()
            })
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
    };
    ask("q-1111", "ask");
    ask("q-2222", "ask");
    ask("q-2222", "answer");
    let questions = || {
        let report: serde_json::Value =
            serde_json::from_str(&hub.ok(&["board", "inbox", &log, "--json", "--all"], ""))
                .unwrap();
        report["questions"].clone()
    };
    let open = questions();
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");

    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    // The answered question and its answer go; the open one and the card stay.
    assert_eq!(
        (done["events_before"].clone(), done["events_after"].clone()),
        (4.into(), 2.into())
    );
    assert_eq!(questions(), open);
    let count = hub.history(&[]).len();
    ask("q-2222", "ask");
    ask("q-2222", "answer");
    assert_eq!(questions(), open);
    assert_eq!(hub.history(&[]).len(), count);
}

/// Scenario: 外环值守在日志长大后自己压缩,不重复尝试
#[test]
fn the_outer_watcher_compacts_a_log_that_grew_large() {
    let hub = Hub::new();
    for n in 1..=12u64 {
        hub.open(&format!("第 {n} 张"), "m07", &format!("k{n}"));
        hub.settle(n, "m07");
    }
    hub.open("还在做的", "m08", "k13");
    hub.age(30);
    // Over a mebibyte: one more old event about no card.
    let segment = hub.path("log/events-000001.jsonl");
    let then = (chrono::Utc::now() - chrono::Duration::days(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let big = serde_json::json!({
        "seq": 38, "ts": then, "kind": "note", "actor": "外环(hub)",
        "data": { "text": "x".repeat(1_100_000) },
    });
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&segment)
        .unwrap();
    writeln!(file, "{big}").unwrap();
    drop(file);

    let herdr = hub.path("fake-herdr");
    std::fs::write(&herdr, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o755)).unwrap();
    let log = hub.log();
    let watch = |mib: &str| {
        let out = Command::new(BIN)
            .args([
                "olp",
                "outer",
                "watch",
                &log,
                "--pane",
                "w9:p1",
                "--once",
                "--quiet",
                "999999",
                "--idle-wait",
                "0",
            ])
            .env("OLP_HERDR", &herdr)
            .env("OLP_UNITS_DIR", hub.path("units"))
            .env("OLP_OUTER_WATCH_STATE", hub.path("cursor.json"))
            .env("OLP_LOG_COMPACT_MIB", mib)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    };
    // Turned off: the log is left alone.
    assert!(!watch("0").contains("已压缩日志"));
    assert!(!hub.path("log/base.jsonl").exists());

    let said = watch("1");
    assert!(said.contains("已压缩日志:归档 2 张卡"), "{said}");
    // The ten most recently settled and the open card are still there.
    let left: Vec<u64> = hub
        .items()
        .iter()
        .map(|i| i["number"].as_u64().unwrap())
        .collect();
    assert_eq!(left, (3..=13).collect::<Vec<_>>());
    assert_eq!(hub.history(&[]).len(), 38);
    // Small again: the next round does not try.
    assert!(!watch("1").contains("已压缩日志"));
}

/// Scenario: 属于上级卡的本地卡在交付之前不归档
#[test]
fn local_cards_of_an_upper_card_stay_until_it_is_delivered() {
    let hub = Hub::new();
    let log = hub.log();
    for title in ["本地卡甲", "本地卡乙"] {
        hub.ok(
            &[
                "relay",
                "open",
                "5",
                "m07",
                "--log",
                &log,
                "--title",
                title,
                "--skip-health",
                "--allow-busy",
            ],
            "正文\n",
        );
    }
    hub.settle(1, "m07");
    hub.settle(2, "m07");
    // Settled and old enough, but the delivery upward still has to read them.
    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["cards_archived"], serde_json::json!([]), "{done}");

    // Deliver (no code: neither card pushed a branch), from a work clone.
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", stderr(&out));
    };
    let (work, bare) = (hub.path("work"), hub.path("r.git"));
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    git(
        hub.dir.path(),
        &["init", "-q", "--bare", bare.to_str().unwrap()],
    );
    for remote in ["low", "hub"] {
        git(&work, &["remote", "add", remote, bare.to_str().unwrap()]);
    }
    git(&work, &["push", "-q", "hub", "main"]);
    let said = hub.ok(
        &[
            "relay",
            "deliver",
            "5",
            "--log",
            &log,
            "--repo",
            work.to_str().unwrap(),
        ],
        "",
    );
    assert!(said.contains("回执由主持发"), "{said}");

    // Delivered: the cards go, the record that they were delivered stays.
    let done = hub.compact(&["--keep-days", "0", "--keep", "0"]);
    assert_eq!(done["cards_archived"], serde_json::json!([1, 2]), "{done}");
    let kept: Vec<String> = std::fs::read_dir(hub.path("log"))
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
        .collect();
    assert!(kept.concat().contains("\"kind\":\"relayed\""), "{kept:?}");
}

/// Scenario: 作废派卡、缺失归档段不能在压缩后被误判成功
#[test]
fn void_retry_and_missing_archive_are_rejected_after_compaction() {
    let h = Hub::new();
    let dispatch = || {
        h.run(
            &[
                "card",
                "dispatch",
                "m07",
                "--skip-health",
                "--log",
                &h.log(),
                "--key",
                "work",
                "--title",
                "task",
            ],
            "body\n",
        )
    };
    assert!(dispatch().status.success());
    assert!(h.card("void", &["1", "stop"]).status.success());
    for pass in 0..2 {
        if pass > 0 {
            h.compact(&["--keep", "0", "--keep-days", "0"]);
        }
        let out = dispatch();
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains("作废"), "{}", stderr(&out));
    }
    assert_eq!(h.history(&[]).len(), 2);
    std::fs::rename(h.path("log/archive"), h.path("missing")).unwrap();
    let out = h.run(&["log", "history", &h.log(), "--json"], "");
    assert!(!out.status.success());
    assert!(stderr(&out).contains("归档历史缺失"), "{}", stderr(&out));
    let dry = h.run(&["log", "compact", &h.log(), "--dry-run", "--json"], "");
    assert_eq!(dry.status.code(), Some(4), "{}", stderr(&dry));
    assert!(stderr(&dry).contains("归档历史缺失"), "{}", stderr(&dry));
    assert!(!dispatch().status.success());
}

/// Scenario: 四个游标跨压缩补齐历史，不接受其他日志或超过末尾的游标
#[test]
fn tail_consumers_resume_across_compaction_and_verify_identity() {
    let h = Hub::new();
    for n in 1..=4 {
        h.open(&format!("task {n}"), "m07", &format!("k{n}"));
        h.settle(n, "m07");
    }
    let page = |after: u64, limit: usize, cursor: Option<&str>| {
        let log = h.log();
        let after = after.to_string();
        let limit = limit.to_string();
        let mut args = vec![
            "log",
            "tail",
            &log,
            "--after-seq",
            &after,
            "--limit",
            &limit,
            "--json",
        ];
        if let Some(hash) = cursor {
            args.extend(["--cursor", hash]);
        }
        serde_json::from_str::<serde_json::Value>(&h.ok(&args, "")).unwrap()
    };
    let first: Vec<_> = (1..=4).map(|limit| page(0, limit, None)).collect();
    h.compact(&["--keep", "0", "--keep-days", "0"]);
    h.open("new", "m07", "k5");
    let history = h.history(&[]);
    for mut batch in first {
        let origin = batch["log_id"].clone();
        let mut rows = batch["events"].as_array().unwrap().clone();
        for _ in 0..15 {
            batch = page(
                batch["next_seq"].as_u64().unwrap(),
                2,
                batch["next_cursor"].as_str(),
            );
            assert_eq!(batch["log_id"], origin);
            rows.extend(batch["events"].as_array().unwrap().clone());
            if !batch["has_more"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(batch["next_seq"], batch["head_seq"]);
        assert_eq!(rows, history);
        assert_eq!(
            page(13, 1, batch["next_cursor"].as_str())["events"],
            serde_json::json!([])
        );
    }
    let matched: serde_json::Value =
        serde_json::from_str(&h.ok(&["log", "lookup", &h.log(), "--key", "k2", "--json"], ""))
            .unwrap();
    assert_eq!(matched["events"][0]["card"], 2);
    for (after, hash) in [("99", "a".repeat(64)), ("2", "0".repeat(64))] {
        let out = h.run(
            &[
                "log",
                "tail",
                &h.log(),
                "--after-seq",
                after,
                "--cursor",
                &hash,
                "--json",
            ],
            "",
        );
        assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
        let bad: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(bad["gap"], true);
        assert!(bad.get("next_seq").is_none());
    }
}

/// Scenario: 外部保护清单过期、缺失或无法解析时终止压缩
#[test]
fn compaction_respects_retention_manifest_and_hours() {
    let h = Hub::new();
    for n in 1..=3 {
        h.open(&format!("task{n}"), "m07", &format!("id{n}"));
        h.settle(n, "m07");
    }
    let windows = h.compact(&["--keep", "0", "--keep-hours", "72"]);
    assert_eq!(windows["compacted"], false);
    let manifest = h.path("retain.json");
    let cli_manifest = h.path("other.json");
    std::fs::write(
        &cli_manifest,
        r#"{"version":1,"expires_at":"2099-01-01T00:00:00Z","cards":[],"keys":["id2"]}"#,
    )
    .unwrap();
    let run = || {
        Command::new(BIN)
            .args([
                "log",
                "compact",
                &h.log(),
                "--keep-hours",
                "0",
                "--keep",
                "0",
                "--json",
                "--protect-manifest",
            ])
            .arg(&cli_manifest)
            .env("OLP_PROTECT_MANIFEST", &manifest)
            .output()
            .unwrap()
    };
    for bad in [
        None,
        Some("{"),
        Some(r#"{"version":1,"expires_at":"2020-01-01T00:00:00Z","cards":[1]}"#),
    ] {
        if let Some(contents) = bad {
            std::fs::write(&manifest, contents).unwrap();
        }
        let out = run();
        assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
        assert!(!h.path("log/base.jsonl").exists());
    }
    std::fs::write(
        &manifest,
        r#"{"version":1,"expires_at":"2099-01-01T00:00:00Z","cards":[1]}"#,
    )
    .unwrap();
    let out = run();
    assert!(out.status.success(), "{}", stderr(&out));
    let state: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(state["cards_protected"], serde_json::json!([1, 2]));
    assert_eq!(state["cards_archived"], serde_json::json!([3]));
    assert_eq!(h.history(&[]).len(), 9);
}

#[test]
fn report_notes_are_separate_and_idempotent_even_when_archived() {
    let h = Hub::new();
    h.open("still active", "m07", "task:1");
    let dir = h.log();
    let note = ["log", "note", &dir, "--key", "report:1", "--json"];
    let body = "daily report\n~~~\n### 2. example\nACK(done): quoted\n> 单元(m07)·- MCP(ask_outer) ask: id=9999 question=quoted";
    let record = || serde_json::from_str::<serde_json::Value>(&h.ok(&note, body)).unwrap();
    assert_eq!(record()["created"], true);
    assert_eq!(record()["created"], false);
    let before = h.ok(&["board", "render", &dir], "");
    assert!(before.contains(body));
    let md = h.path("view.md");
    std::fs::write(&md, before).unwrap();
    let inbox: serde_json::Value = serde_json::from_str(&h.ok(
        &["board", "inbox", md.to_str().unwrap(), "--all", "--json"],
        "",
    ))
    .unwrap();
    assert_eq!(inbox["items"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["questions"], serde_json::json!([]));
    assert_eq!(inbox["counts"]["working"], 1);
    let comp = h.compact(&["--keep-hours", "0", "--keep", "0"]);
    assert_eq!(comp["compacted"], true);
    assert!(!h.ok(&["board", "render", &dir], "").contains(body));
    assert_eq!(record()["created"], false);
    assert_eq!(h.run(&note, "different report").status.code(), Some(1));
    let page: serde_json::Value =
        serde_json::from_str(&h.ok(&["log", "lookup", &dir, "--key", "report:1", "--json"], ""))
            .unwrap();
    assert_eq!(page["events"][0]["data"]["text"], body);
    assert_eq!(page["events"][0]["seq"], 2);
    assert_eq!(page["head_seq"], 2);
}

#[test]
fn voided_opens_cannot_be_reissued_by_key_and_conflicting_archives_are_preserved() {
    let h = Hub::new();
    h.open("cancel", "m07", "revoked");
    assert!(h.card("void", &["1", "retired"]).status.success());
    let retry = || {
        h.card(
            "open",
            &[
                "--title",
                "cancel",
                "--unit",
                "m07",
                "--skip-health",
                "--key",
                "revoked",
                "--json",
            ],
        )
    };
    assert_eq!(retry().status.code(), Some(1));
    let archive = h.path("log/archive");
    std::fs::create_dir_all(&archive).unwrap();
    let unexpected = archive.join("events-000001.jsonl");
    std::fs::write(&unexpected, "external copy\n").unwrap();
    let out = h.run(
        &[
            "log",
            "compact",
            &h.log(),
            "--keep",
            "0",
            "--keep-hours",
            "0",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&unexpected).unwrap(),
        "external copy\n"
    );
    assert!(!h.path("log/base.jsonl").exists());
    std::fs::remove_file(unexpected).unwrap();
    assert_eq!(
        h.compact(&["--keep-hours", "0", "--keep", "0"])["compacted"],
        true
    );
    let out = retry();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("已作废"));
}

#[test]
fn empty_protection_variable_does_not_mask_an_explicit_manifest() {
    let h = Hub::new();
    h.open("one", "m07", "k1");
    h.settle(1, "m07");
    let run = |args: &[&str]| {
        Command::new(BIN)
            .args([
                "log",
                "compact",
                &h.log(),
                "--keep-hours",
                "0",
                "--keep",
                "0",
                "--json",
            ])
            .args(args)
            .env("OLP_PROTECT_MANIFEST", "")
            .output()
            .unwrap()
    };
    let absent = h.path("missing");
    assert_eq!(
        run(&["--protect-manifest", absent.to_str().unwrap()])
            .status
            .code(),
        Some(5)
    );
    assert!(!h.path("log/base.jsonl").exists());
    let ok = run(&[]);
    assert!(ok.status.success(), "{}", stderr(&ok));
    assert!(h.path("log/base.jsonl").is_file());
}

#[test]
fn filtered_history_acknowledges_scanned_non_matches_but_never_skips_a_match() {
    let h = Hub::new();
    h.open("other", "m07", "one");
    h.settle(1, "m07");
    let lookup = |after: u64, hash: Option<&str>| {
        let log = h.log();
        let after = after.to_string();
        let mut args = vec![
            "log",
            "lookup",
            &log,
            "--card",
            "2",
            "--after-seq",
            &after,
            "--limit",
            "1",
            "--json",
        ];
        if let Some(cursor) = hash {
            args.extend(["--cursor", cursor]);
        }
        serde_json::from_str::<serde_json::Value>(&h.ok(&args, "")).unwrap()
    };
    let mut batch = lookup(0, None);
    assert_eq!(batch["events"], serde_json::json!([]));
    assert_eq!(batch["next_seq"], batch["head_seq"]);
    assert_eq!(batch["next_seq"], 3);
    assert!(batch["next_cursor"].is_string());
    h.compact(&["--keep", "0", "--keep-hours", "0"]);
    h.open("target", "m07", "two");
    h.settle(2, "m07");
    h.open("after", "m07", "three");
    for seq in 4..=6 {
        batch = lookup(
            batch["next_seq"].as_u64().unwrap(),
            batch["next_cursor"].as_str(),
        );
        assert_eq!(batch["events"][0]["seq"], seq);
        assert_eq!(batch["has_more"], seq < 6);
    }
    assert_eq!(batch["next_seq"], 7);
    let empty = lookup(7, batch["next_cursor"].as_str());
    assert_eq!(empty["events"], serde_json::json!([]));
    assert_eq!(empty["next_cursor"], batch["next_cursor"]);
}

#[test]
fn retention_uses_every_event_clock_even_when_the_last_event_is_old() {
    let hub = Hub::new();
    for n in 1..=3 {
        hub.open(&format!("task{n}"), "m07", &format!("key:{n}"));
        hub.settle(n, "m07");
    }
    hub.age(30);
    let path = hub.path("log/events-000001.jsonl");
    let mut lines = String::new();
    for line in std::fs::read_to_string(&path).unwrap().lines() {
        let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
        if event["kind"] == "dispatched" {
            match event["card"].as_u64() {
                Some(1) => event["ts"] = serde_json::json!(chrono::Utc::now().to_rfc3339()),
                Some(2) => event["ts"] = serde_json::json!("unknown"),
                _ => (),
            }
        }
        lines.push_str(&event.to_string());
        lines.push('\n');
    }
    std::fs::write(&path, lines).unwrap();
    let result = hub.compact(&["--keep-hours", "72", "--keep", "0"]);
    assert_eq!(result["cards_archived"], serde_json::json!([3]));
    assert_eq!(result["retained_by"]["within_window"], 1);
    assert_eq!(result["retained_by"]["unknown_time"], 1);
    assert_eq!(hub.items().len(), 2);
}

#[test]
fn dispatch_retries_verify_content_and_roles_before_and_after_compaction() {
    let h = Hub::new();
    let dispatch = |body: &str, review: &str| {
        h.run(
            &[
                "card",
                "dispatch",
                "m07",
                "--skip-health",
                "--log",
                &h.log(),
                "--key",
                "one",
                "--title",
                "dispatch",
                "--review",
                review,
                "--json",
            ],
            body,
        )
    };
    let out = dispatch("original", "codex");
    assert!(out.status.success(), "{}", stderr(&out));
    h.settle(1, "m07");
    for archived in [false, true] {
        if archived {
            let report = h.compact(&["--keep", "0", "--keep-days", "0"]);
            assert_eq!(report["cards_archived"], serde_json::json!([1]));
        }
        let retry = dispatch("original\n", "codex");
        assert!(retry.status.success(), "{}", stderr(&retry));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&retry.stdout).unwrap()["created"],
            false
        );
        for conflict in [dispatch("new", "codex"), dispatch("original", "claude")] {
            assert_eq!(conflict.status.code(), Some(1), "{}", stderr(&conflict));
            assert!(
                stderr(&conflict).contains("已绑定"),
                "{}",
                stderr(&conflict)
            );
        }
        assert_eq!(h.history(&[]).len(), 3);
    }
}

#[test]
fn status_reports_the_true_head_and_live_bytes_when_no_events_remain() {
    let h = Hub::new();
    h.open("done", "m07", "original");
    h.settle(1, "m07");
    let status = || {
        serde_json::from_str::<serde_json::Value>(&h.ok(&["log", "status", &h.log(), "--json"], ""))
            .unwrap()
    };
    let before = status();
    assert_eq!(before["head_seq"], 3);
    assert_eq!(before["active_events"], 3);
    assert_eq!(before["base_bytes"], 0);
    assert_eq!(before["archive_upto"], 0);
    assert!(before["last_compaction_at"].is_null());
    h.compact(&["--keep-days", "0", "--keep", "0"]);
    let lock = h.path("log/events.lock");
    std::fs::remove_file(&lock).unwrap();
    let after = status();
    assert_eq!(after["head_seq"], 3);
    assert_eq!(after["archive_upto"], 3);
    assert_eq!(after["archived_cards"], 1);
    assert_eq!(after["active_events"], 0);
    assert_eq!(after["segment_bytes"], 0);
    assert_eq!(
        after["active_bytes"],
        h.path("log/base.jsonl").metadata().unwrap().len()
    );
    assert!(after["last_compaction_at"].is_string());
    assert!(!lock.exists());
}
