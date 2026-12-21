#![cfg(unix)]

//! Contract tests for `scripts/olp-dispatch.py` and the occupancy view of
//! `scripts/olp-inbox.py` (SDD spec: `specs/task-olp-dispatch.spec.md`):
//! one command that checks the unit, writes the card and wakes the unit.
//!
//! herdr is replaced by a script that records its arguments and can be made
//! to fail through a flag file.

#[path = "support/olp_env.rs"]
mod olp_env;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const DATE: &str = "2026-11-13";

struct Hub {
    dir: tempfile::TempDir,
}

impl Hub {
    fn new() -> Self {
        let h = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::write(h.board(), "# 板\n\n").unwrap();
        let script = format!(
            "#!/bin/sh\n[ -e '{fail}' ] && {{ echo 'pane not found' >&2; exit 1; }}\necho \"$@\" >> '{log}'\n",
            fail = h.herdr_fail().display(),
            log = h.herdr_log().display(),
        );
        std::fs::write(h.fake_herdr(), script).unwrap();
        std::fs::set_permissions(h.fake_herdr(), std::fs::Permissions::from_mode(0o755)).unwrap();
        h
    }

    fn board(&self) -> PathBuf {
        self.dir.path().join("OUTER_LOOP_REVIEW.md")
    }
    fn fake_herdr(&self) -> PathBuf {
        self.dir.path().join("fake-herdr")
    }
    fn herdr_log(&self) -> PathBuf {
        self.dir.path().join("herdr.log")
    }
    fn herdr_fail(&self) -> PathBuf {
        self.dir.path().join("herdr.fail")
    }
    fn board_text(&self) -> String {
        std::fs::read_to_string(self.board()).unwrap()
    }
    fn board_line(&self, line: &str) {
        let mut text = self.board_text();
        text.push_str(line);
        text.push('\n');
        std::fs::write(self.board(), text).unwrap();
    }

    fn python(&self, script: &str) -> Command {
        let words: &[&str] = match script {
            "olp-unit.py" => &["unit"],
            "olp-inbox.py" => &["inbox"],
            "olp-dispatch.py" => &["card", "dispatch"],
            "olp-board-remote.py" => &["remote"],
            other => panic!("unmapped script in test: {other}"),
        };
        self.native(words)
    }

    /// A command that has moved to Rust, with the same sandbox.
    fn native(&self, words: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_octoloop"));
        cmd.arg("olp")
            .args(words)
            .env("OLP_UNITS_DIR", self.dir.path().join("units"))
            .env("OLP_HERDR", self.fake_herdr());
        cmd
    }

    /// Register a unit and feed the hub one healthy heartbeat for it.
    fn healthy_unit(&self, unit: &str, n: u8) {
        let mac = format!("aa:bb:cc:dd:ee:{n:02x}");
        let out = self
            .python("olp-unit.py")
            .args(["register", unit, "--hostname", unit, "--mac", &mac])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        let sent_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let beat = format!(
            "{{\"v\":1,\"unit\":\"{unit}\",\"hostname\":\"{unit}\",\"macs\":[\"{mac}\"],\"sent_at\":\"{sent_at}\",\"checks\":[{{\"name\":\"agent\",\"ok\":true}},{{\"name\":\"disk\",\"ok\":true}},{{\"name\":\"full\",\"ok\":true}}]}}"
        );
        let mut child = self
            .python("olp-unit.py")
            .arg("receive")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(beat.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn dispatch(&self, unit: &str, title: &str, extra: &[&str], body: &str) -> Output {
        let mut cmd = self.native(&["card", "dispatch"]);
        cmd.arg(unit)
            .arg("--board")
            .arg(self.board())
            .args(["--title", title, "--date", DATE])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let _ = child.stdin.take().unwrap().write_all(body.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn units(&self) -> serde_json::Value {
        let out = self
            .python("olp-inbox.py")
            .arg(self.board())
            .args(["--units", "--json", "--today", DATE])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_str(&stdout(&out)).unwrap()
    }

    fn busy(&self, unit: &str) -> Option<bool> {
        self.units()["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["unit"] == unit)
            .map(|u| u["busy"].as_bool().unwrap())
    }
}

/// Scenario: 一条命令查单元、写板并唤醒
#[test]
fn dispatch_writes_a_numbered_card_and_wakes_the_unit() {
    let h = Hub::new();
    h.healthy_unit("m07", 7);
    let out = h.dispatch(
        "m07",
        "修复启动崩溃",
        &["--wake", "w1:p2"],
        "背景:xxx\n分支 task/{N},只推 hub 本地仓库。\n",
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out).lines().last(), Some("1"), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("本地复验通过(#1)"),
        "{}",
        stdout(&out)
    );

    let board = h.board_text();
    assert!(
        board.contains(
            "### 1. 修复启动崩溃(2026-11-13,外环(hub))\nunit: m07\n\n背景:xxx\n分支 task/1,只推 hub 本地仓库。\n<!-- olp-dispatch: n=1 sha256="
        ),
        "{board}"
    );
    assert!(
        board.contains(" pane=w1:p2 -->\n<!-- olp-key: dispatch:m07:"),
        "{board}"
    );
    let log = std::fs::read_to_string(h.herdr_log()).unwrap();
    assert!(
        log.starts_with("--machine m07 agent prompt w1:p2 "),
        "{log}"
    );
    assert!(log.contains("#1"), "{log}");
    // The unit reads a mirror that was synced before this card existed: the
    // wake names the sync as the first step, as a command that runs as
    // written (a unit's project has no scripts/ directory of its own).
    assert!(
        log.contains("先同步本机的黑板镜像:octoloop remote mirror") && !log.contains(".py"),
        "{log}"
    );
    assert_eq!(h.busy("m07"), Some(true));
}

/// Scenario: 不健康或正忙的单元不派卡
#[test]
fn dispatch_refuses_unhealthy_and_busy_units() {
    let h = Hub::new();
    let before = h.board_text();

    // Not registered at all, then registered but never heard from.
    let out = h.dispatch("m07", "卡一", &[], "正文\n");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    h.python("olp-unit.py")
        .args([
            "register",
            "m07",
            "--hostname",
            "m07",
            "--mac",
            "aa:bb:cc:dd:ee:07",
        ])
        .output()
        .unwrap();
    let out = h.dispatch("m07", "卡一", &[], "正文\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("不能接卡"), "{}", stderr(&out));
    assert_eq!(h.board_text(), before, "a refusal writes nothing");

    h.healthy_unit("m07", 7);
    assert!(h.dispatch("m07", "卡一", &[], "正文\n").status.success());

    // One card at a time.
    let out = h.dispatch("m07", "卡二", &[], "正文二\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("正忙") && stderr(&out).contains("#1"),
        "{}",
        stderr(&out)
    );
    assert_eq!(h.board_text().matches("\n### ").count(), 1);

    // Pushed and returned: the unit is still on the card.
    h.board_line("> 单元(m07)·本地复验通过(#1): task/1 @ aaaaaaaaaaaa 复验 m07-ver");
    h.board_line("> 外环(hub)·打回(#1): 缺测试");
    assert_eq!(h.busy("m07"), Some(true));
    assert_eq!(
        h.dispatch("m07", "卡二", &[], "正文二\n").status.code(),
        Some(1)
    );

    // Accepted: free again.
    h.board_line("> 外环(hub)·采认(#1): 通过");
    assert_eq!(h.busy("m07"), Some(false));
    let out = h.dispatch("m07", "卡二", &[], "正文二\n");
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out).lines().last(), Some("2"));

    // The two escape hatches.
    let out = h.dispatch("m07", "加塞", &["--allow-busy"], "正文三\n");
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let out = h.dispatch("m09", "没登记的单元", &["--skip-health"], "正文四\n");
    assert!(out.status.success(), "stderr: {}", stderr(&out));
}

/// Scenario: 唤醒失败后原样重跑只补做唤醒
#[test]
fn dispatch_retry_after_a_failed_wake_does_not_write_a_second_card() {
    let h = Hub::new();
    h.healthy_unit("m07", 7);
    std::fs::write(h.herdr_fail(), "").unwrap();

    let args = ["--wake", "w1:p2"];
    let out = h.dispatch("m07", "卡一", &args, "正文\n");
    assert_eq!(out.status.code(), Some(5), "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("#1 已写板"), "{}", stderr(&out));
    let after_first = h.board_text();
    assert!(after_first.contains("### 1. 卡一"));

    // Same command again, herdr working: no health or occupancy refusal even
    // though the unit is now busy with this very card.
    std::fs::remove_file(h.herdr_fail()).unwrap();
    let out = h.dispatch("m07", "卡一", &args, "正文\n");
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("没有重复派卡"), "{}", stdout(&out));
    assert_eq!(stdout(&out).lines().last(), Some("1"));
    assert_eq!(h.board_text(), after_first, "the board is unchanged");
    let log = std::fs::read_to_string(h.herdr_log()).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");

    // --json reports what happened.
    let out = h.dispatch("m07", "卡一", &["--json"], "正文\n");
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["number"], 1);
    assert_eq!(v["created"], false);
    assert_eq!(v["watch_token"], "本地复验通过(#1)");
}

/// Scenario: 回测卡不派给做这张卡的单元
#[test]
fn dispatch_verification_card_avoids_the_author_unit() {
    let h = Hub::new();
    h.healthy_unit("m07", 7);
    h.healthy_unit("m08", 8);
    assert!(h.dispatch("m07", "实现卡", &[], "正文\n").status.success());
    h.board_line("> 外环(hub)·采认(#1): 通过");

    let out = h.dispatch("m07", "R1 冒烟:#1", &["--verify-of", "1"], "跑冒烟集\n");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("另一台单元"), "{}", stderr(&out));
    let out = h.dispatch("m08", "R1 冒烟:#9", &["--verify-of", "9"], "跑冒烟集\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("没有 #9"), "{}", stderr(&out));

    let out = h.dispatch("m08", "R1 冒烟:#1", &["--verify-of", "1"], "跑冒烟集\n");
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        h.board_text().contains(
            "### 2. R1 冒烟:#1(2026-11-13,外环(hub))\nunit: m08\nverify-of: #1\n\n跑冒烟集\n"
        ),
        "{}",
        h.board_text()
    );
    // The verification card occupies m08, not the author.
    assert_eq!(h.busy("m07"), Some(false));
    assert_eq!(h.busy("m08"), Some(true));
}

/// Scenario: 用法错误不写板
#[test]
fn dispatch_rejects_bad_usage() {
    let h = Hub::new();
    let before = h.board_text();
    let cases: [(&str, &str, &[&str], &str); 6] = [
        ("M07", "t", &["--skip-health"], "x\n"),
        ("m07", "   ", &["--skip-health"], "x\n"),
        ("m07", "t", &["--skip-health"], "  \n"),
        ("m07", "t", &["--skip-health", "--key", "bad key"], "x\n"),
        ("m07", "t", &["--skip-health", "--date", "tomorrow"], "x\n"),
        ("m07", "t", &["--skip-health", "--verify-of", "x"], "x\n"),
    ];
    for (unit, title, extra, body) in cases {
        let out = h.dispatch(unit, title, extra, body);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{unit} {title:?} {extra:?}: {}",
            stderr(&out)
        );
    }
    assert_eq!(h.board_text(), before);
    // The occupancy view of a board with no dispatched cards.
    assert_eq!(h.units()["units"].as_array().unwrap().len(), 0);
}

/// Scenario: 检查占用、去重和追加在同一把写锁内
#[test]
fn concurrent_markdown_dispatch_checks_occupancy_under_lock() {
    for same_key in [false, true] {
        let h = Hub::new();
        let gate = std::fs::File::create(h.board().with_extension("md.lock")).unwrap();
        fs2::FileExt::lock_exclusive(&gate).unwrap();
        let mut children = Vec::new();
        for key in ["a", if same_key { "a" } else { "b" }] {
            let mut child = h
                .native(&["card", "dispatch", "m07", "--board"])
                .arg(h.board())
                .args(["--skip-health", "--key", key, "--title", "race", "--json"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(b"payload\n").unwrap();
            children.push(child);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(gate);
        let outputs: Vec<_> = children
            .into_iter()
            .map(|c| c.wait_with_output().unwrap())
            .collect();
        assert_eq!(
            outputs.iter().filter(|o| o.status.success()).count(),
            if same_key { 2 } else { 1 },
            "{outputs:?}"
        );
        assert_eq!(
            outputs
                .iter()
                .filter(|o| stdout(o).contains("\"created\":true"))
                .count(),
            1
        );
        assert_eq!(h.board_text().matches("### ").count(), 1);
    }
}

#[test]
fn default_key_and_pane_survive_a_board_import() {
    let h = Hub::new();
    let args = [
        "--skip-health",
        "--impl",
        "agy",
        "--review",
        "claude",
        "--avoid",
        "protected",
        "--wake",
        "w1:p2",
        "--json",
    ];
    let first = h.dispatch("m07", "work", &args, "body without newline");
    assert!(first.status.success(), "{}", stderr(&first));
    let created: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(created["created"], true);
    let log = h.dir.path().join("events");
    let imported = h
        .native(&["board", "import"])
        .arg(h.board())
        .arg("--to")
        .arg(&log)
        .arg("--verify-parity")
        .output()
        .unwrap();
    assert!(imported.status.success(), "{}", stderr(&imported));
    let mut cmd = h.native(&["card", "dispatch", "m07", "--log"]);
    let mut child = cmd
        .arg(&log)
        .args(["--title", "work"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"body without newline\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let retry: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(retry["key"], created["key"]);
    assert_eq!(retry["created"], false);
    let history = h
        .native(&["log", "history"])
        .arg(&log)
        .arg("--json")
        .output()
        .unwrap();
    let event: serde_json::Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(event["data"]["pane"], "w1:p2");
    assert_eq!(event["data"]["avoid"][0], "protected");
}

#[test]
fn duplicate_aliases_are_not_two_reviewers() {
    let h = Hub::new();
    let out = h.dispatch(
        "agy-test",
        "work",
        &["--skip-health", "--review", "antigravity-cli,agy"],
        "body",
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("重复"));
}

#[test]
fn markdown_retry_cannot_change_the_card_or_wake_a_different_or_finished_pane() {
    let h = Hub::new();
    let dispatch = |title: &str, body: &str, pane: &str, reviewer: &str| {
        h.dispatch(
            "m07",
            title,
            &[
                "--skip-health",
                "--key",
                "one",
                "--review",
                reviewer,
                "--wake",
                pane,
            ],
            body,
        )
    };
    let first = dispatch("first", "see #{N}", "p1", "codex");
    assert!(first.status.success(), "{}", stderr(&first));
    let before = h.board_text();
    let wake = std::fs::read(h.herdr_log()).unwrap();
    for (title, body, pane, reviewer) in [
        ("second", "see #{N}", "p1", "codex"),
        ("first", "changed", "p1", "codex"),
        ("first", "see #{N}", "p2", "codex"),
        ("first", "see #{N}", "p1", "claude"),
    ] {
        let out = dispatch(title, body, pane, reviewer);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains("已绑定"));
    }
    assert_eq!(h.board_text(), before);
    h.board_line("> 外环(hub)·采认(#1): done");
    let out = dispatch("first", "see #{N}", "p1", "codex");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("不能重新唤醒"));
    assert_eq!(std::fs::read(h.herdr_log()).unwrap(), wake);
}

#[test]
fn dispatch_treats_machine_looking_prose_as_literal_and_checks_the_live_body() {
    let h = Hub::new();
    let payload = "unit: m08\nreview: agy\n### 900. example\nACK(done): demo\n> 外环(hub)·采认(#1): example\n<!-- olp-key: one n=900 -->\n~~~~~~\npartial example\n";
    let args = ["--skip-health", "--key", "one", "--wake", "p1"];
    for _ in 0..2 {
        let out = h.dispatch("m07", "task", &args, payload);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(stdout(&out).lines().last(), Some("1"));
    }
    assert_eq!(h.busy("m07"), Some(true));
    assert_eq!(h.busy("m08"), None);
    let text = h.board_text();
    assert!(text.contains(payload));
    let out = h.dispatch("m08", "second", &["--skip-health"], "real");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).lines().last(), Some("2"));
    let before = std::fs::read(h.herdr_log()).unwrap();
    std::fs::write(
        h.board(),
        h.board_text().replace("partial example", "changed"),
    )
    .unwrap();
    let retry = h.dispatch("m07", "task", &args, payload);
    assert_eq!(retry.status.code(), Some(1), "{}", stderr(&retry));
    assert_eq!(std::fs::read(h.herdr_log()).unwrap(), before);
}
