#![cfg(unix)]

//! Contract tests for `scripts/olp-board-archive.py` (SDD spec:
//! `specs/task-olp-board-archive.spec.md`): closed board entries move to an
//! archive file and leave a numbered stub behind.

#[path = "support/olp_env.rs"]
mod olp_env;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn archive(board: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_octoloop"));
    cmd.args(["olp", "board", "archive"]).arg(board).args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn heading_numbers(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|l| l.strip_prefix("### "))
        .filter_map(|rest| {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse().ok()
        })
        .collect()
}

const BOARD: &str = "\
# 外环审查通道

> 前言:外环只追加带日期的条目。

---

### 1. 第一条(2026-09-18,外环(claude))

背景与修法。

ACK(done): commit abc123,测试通过

> 外环(claude)·R2 记档(#1): 复验通过
> 外环(claude)·采认(#1): 通过

### 2. 第二条(2026-09-19,外环(claude))

正文二。

ACK(blocked): 等上游

### 3. 第三条(2026-09-20,外环(gpt))

正文三。

ACK(wontdo): 与 #2 重复
> 外环(gpt)·打回(#3): 重复,整改另立条目

## 小节标题

小节正文。

### 4. 第四条(2026-09-21,外环(gpt))

没有 ACK。

### 5. 第五条(2026-09-22,外环(gpt))

正文五。

ACK(done): commit def456
> 外环(gpt)·采认(#5): 通过
";

fn board_in(dir: &Path) -> PathBuf {
    let board = dir.join("OUTER_LOOP_REVIEW.md");
    std::fs::write(&board, BOARD).unwrap();
    board
}

/// Scenario: 已闭环条目移入归档并留编号桩
#[test]
fn board_archive_moves_closed_entries_and_leaves_numbered_stubs() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let listed = stdout(&out);
    for n in ["#1 ", "#3 ", "#5 "] {
        assert!(listed.contains(&format!("archived {n}")), "{listed}");
    }

    let text = read(&board);
    let expected = "\
# 外环审查通道

> 前言:外环只追加带日期的条目。

---

### 1. 第一条(2026-09-18,外环(claude))
ACK(done): commit abc123,测试通过
> 外环(claude)·采认(#1): 通过
<!-- olp-archived: OUTER_LOOP_REVIEW.archive.md -->

### 2. 第二条(2026-09-19,外环(claude))

正文二。

ACK(blocked): 等上游

### 3. 第三条(2026-09-20,外环(gpt))
ACK(wontdo): 与 #2 重复
> 外环(gpt)·打回(#3): 重复,整改另立条目
<!-- olp-archived: OUTER_LOOP_REVIEW.archive.md -->

## 小节标题

小节正文。

### 4. 第四条(2026-09-21,外环(gpt))

没有 ACK。

### 5. 第五条(2026-09-22,外环(gpt))
ACK(done): commit def456
> 外环(gpt)·采认(#5): 通过
<!-- olp-archived: OUTER_LOOP_REVIEW.archive.md -->

";
    assert_eq!(text, expected);
    // Numbers stay on the board, so the next number is still max + 1.
    assert_eq!(heading_numbers(&text), vec![1, 2, 3, 4, 5]);

    let archived = read(&dir.path().join("OUTER_LOOP_REVIEW.archive.md"));
    for needle in [
        "<!-- olp-archived-entry: 1 at ",
        "背景与修法。",
        "> 外环(claude)·R2 记档(#1): 复验通过",
        "<!-- olp-archived-entry: 3 at ",
        "正文三。",
        "<!-- olp-archived-entry: 5 at ",
        "正文五。",
    ] {
        assert!(
            archived.contains(needle),
            "archive lacks {needle:?}: {archived}"
        );
    }
    assert!(
        !archived.contains("正文二。"),
        "open entries stay on the board"
    );
    assert!(!archived.contains("没有 ACK。"));
}

/// Scenario: 最近的条目原样保留
#[test]
fn board_archive_keeps_the_most_recent_entries_intact() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    // The two most recent entries are #4 and #5; #5 is closed but protected.
    let out = archive(&board, &["--keep", "2"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = read(&board);
    assert!(text.contains("正文五。"), "{text}");
    assert!(!text.contains("背景与修法。"), "{text}");
    assert!(!text.contains("正文三。"), "{text}");

    // The default keeps ten: nothing on this five-entry board is archived.
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let out = archive(&board, &[], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(read(&board), BOARD);
    assert!(!dir.path().join("OUTER_LOOP_REVIEW.archive.md").exists());
}

/// Scenario: 重跑幂等,中断后不重复归档
#[test]
fn board_archive_rerun_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let archive_path = dir.path().join("OUTER_LOOP_REVIEW.archive.md");
    // An interrupted earlier run: #1 reached the archive, the board was not
    // replaced.
    std::fs::write(
        &archive_path,
        "# 黑板归档\n\n<!-- olp-archived-entry: 1 at 2026-11-01T00:00:00Z -->\n### 1. 第一条\nearlier copy\n\n",
    )
    .unwrap();

    assert!(archive(&board, &["--keep", "0"], &[]).status.success());
    let first_board = read(&board);
    let first_archive = read(&archive_path);
    assert_eq!(
        first_archive.matches("<!-- olp-archived-entry: 1 ").count(),
        2,
        "{first_archive}"
    );
    assert!(first_archive.contains("earlier copy"));
    assert!(first_archive.contains("背景与修法。"));
    assert!(first_archive.contains("<!-- olp-archived-entry: 3 "));

    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains("没有可归档的条目"),
        "{}",
        stdout(&out)
    );
    assert_eq!(read(&board), first_board);
    assert_eq!(read(&archive_path), first_archive);
}

/// Scenario: dry-run 不写任何文件
#[test]
fn board_archive_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let out = archive(&board, &["--keep", "0", "--dry-run"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let listed = stdout(&out);
    assert!(listed.contains("would archive #1 "), "{listed}");
    assert!(listed.contains("would archive #3 "), "{listed}");
    assert!(!listed.contains("#2 "), "{listed}");
    assert_eq!(read(&board), BOARD);
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["OUTER_LOOP_REVIEW.md"], "no lock, no archive");
}

/// Scenario: 闭环判定只看围栏外本卡的最新有效事件
#[test]
fn board_archive_follows_latest_event_outside_code_fences() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let text = "\
### 1. 围栏里的标题和 ACK 不算

```
### 99. 示例条目
ACK(done): 这是示例
> 外环(hub)·采认(#1): 示例
```

### 2. 先 done 后 blocked

ACK(done): 初版
> 外环(hub)·采认(#2): 初版通过
ACK(blocked): 复验打回后卡住

### 3. 旧格式

ACK: 旧格式不算闭环

### 4. 先 blocked 后 done

ACK(blocked): 等依赖
正文。
ACK(done): 依赖到位,commit 123
<!-- olp-key: m07:card-4 n=4 -->
> 外环(hub)·采认(#4): 复验通过
";
    std::fs::write(&board, text).unwrap();
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(
        stdout(&out).matches("archived #").count(),
        1,
        "{}",
        stdout(&out)
    );

    let after = read(&board);
    assert!(after.starts_with(
        "### 1. 围栏里的标题和 ACK 不算\n\n```\n### 99. 示例条目\nACK(done): 这是示例\n> 外环(hub)·采认(#1): 示例\n```\n\n### 2. 先 done 后 blocked\n"
    ));
    assert!(after.contains("ACK: 旧格式不算闭环"));
    // The stub keeps every ACK line of the entry, in order, and the
    // idempotency marker a keyed append left behind.
    assert!(
        after.ends_with(
            "### 4. 先 blocked 后 done\nACK(blocked): 等依赖\nACK(done): 依赖到位,commit 123\n<!-- olp-key: m07:card-4 n=4 -->\n> 外环(hub)·采认(#4): 复验通过\n<!-- olp-archived: board.archive.md -->\n\n"
        ),
        "{after}"
    );
}

/// Scenario: 多机部署的卡按外环的结论闭环,给机器读的行留在板上
#[test]
fn board_archive_follows_outer_verdicts_and_keeps_machine_lines() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    // Cluster-style cards have no ACK under the entry: the unit's push
    // record and the outer loop's verdict are appended at the end of the
    // board, physically under the last entry.
    let verdicts = "\
> 单元(m07)·本地复验通过(#1): task/1 @ aaaaaaaaaaaa 复验 m07-ver
> 外环(hub)·采认(#1): 通过
> 单元(m08)·本地复验通过(#2): task/2 @ bbbbbbbbbbbb 复验 m08-ver
> 外环(hub)·采认(#2): 通过
> 单元(m08)·本地复验通过(#2): task/2 @ cccccccccccc 复验 m08-ver
> 内环(m07)·#5 ACK(done): commit x
> 外环(hub)·打回(#5): 缺测试
> 外环(hub)·采认(#6): 通过
";
    let text = format!(
        "\
### 1. 已采认
unit: m07

正文一。
<!-- olp-key: hub:card-1 n=1 -->

### 2. 采认之后单元又推送
unit: m08

正文二。

### 3. 被作废

正文三。

### 4. 改判作废 #3
> 外环(hub)·改判(作废 #3): 以本条为准

正文四。

### 5. 被打回
unit: m07

正文五。

### 6. 已采认的尾卡

正文六。

{verdicts}"
    );
    std::fs::write(&board, &text).unwrap();
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let listed = stdout(&out);
    for n in ["#1 ", "#3 ", "#6 "] {
        assert!(listed.contains(&format!("archived {n}")), "{listed}");
    }
    assert_eq!(listed.matches("archived #").count(), 3, "{listed}");

    let after = read(&board);
    let expected = format!(
        "\
### 1. 已采认
unit: m07
<!-- olp-key: hub:card-1 n=1 -->
<!-- olp-archived: board.archive.md -->

### 2. 采认之后单元又推送
unit: m08

正文二。

### 3. 被作废
<!-- olp-archived: board.archive.md -->

### 4. 改判作废 #3
> 外环(hub)·改判(作废 #3): 以本条为准

正文四。

### 5. 被打回
unit: m07

正文五。

### 6. 已采认的尾卡
{verdicts}<!-- olp-archived: board.archive.md -->

"
    );
    assert_eq!(after, expected);
    let archived = read(&dir.path().join("board.archive.md"));
    for body in ["正文一。", "正文三。", "正文六。"] {
        assert!(archived.contains(body), "{archived}");
    }
}

fn inbox_json(board: &Path, args: &[&str]) -> serde_json::Value {
    let out = Command::new(env!("CARGO_BIN_EXE_octoloop"))
        .args(["olp", "inbox"])
        .arg(board)
        .args(["--json", "--today", "2026-11-18"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
}

fn dispatch_to(board: &Path, unit: &str) -> Output {
    let mut dispatch = Command::new(env!("CARGO_BIN_EXE_octoloop"))
        .args(["olp", "card", "dispatch"])
        .args([unit, "--title", "新任务", "--skip-health", "--board"])
        .arg(board)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    dispatch
        .stdin
        .take()
        .unwrap()
        .write_all(b"new work\n")
        .unwrap();
    dispatch.wait_with_output().unwrap()
}

/// Scenario: 归档保持收件箱、单元占用和派单结果一致
#[test]
fn board_archive_preserves_open_work_and_unit_occupancy() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let history =
        "## Historical record\n### 7. 历史卡\nunit: m07\n> 外环(hub)·采认(#1): 旧记录\n## Active\n";
    std::fs::write(
        &board,
        format!(
            "## Active\n\
             ### 1. 等返工\nunit: m01\n\
             ### 2. 裸 ACK\nunit: m02\nACK(done): 已提交\n\
             ### 3. 具名 ACK\nunit: m03\n\
             ### 4. 已采认\nunit: m04\n可归档正文\n\
             > 外环(hub)·打回(#1): 缺证据\n\
             > 内环(m03)·#3 ACK(done): 已提交\n\
             > 外环(hub)·采认(#4): 已复验\n\
             ### 5. 搁置\nunit: m05\n> 外环(hub)·搁置(#5) 至 2099-01-01: 等依赖\n\
             ### 6. 旧版提前归档的返工卡\nunit: m06\n\
             > 外环(hub)·打回(#6): 需返工\n<!-- olp-archived: previous.archive.md -->\n{history}"
        ),
    )
    .unwrap();
    let pending = inbox_json(&board, &[]);
    let units = inbox_json(&board, &["--units"]);
    let held = units["units"].as_array().unwrap();
    assert_eq!(held.len(), 6);
    for u in held {
        assert_eq!(u["busy"], u["unit"] != "m04", "{u}");
    }
    assert_eq!(
        pending["counts"],
        serde_json::json!({
            "inbox": 2, "working": 2, "settled": 1, "snoozed": 1
        })
    );
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).matches("archived #").count(), 1);
    assert!(stdout(&out).contains("archived #4 "));
    assert!(read(&board).ends_with(history));
    assert_eq!(inbox_json(&board, &[]), pending);
    assert_eq!(inbox_json(&board, &["--units"]), units);

    let refused = dispatch_to(&board, "m01");
    assert_eq!(refused.status.code(), Some(1), "{}", stderr(&refused));
    assert!(stderr(&refused).contains("#1"), "{}", stderr(&refused));
}

/// Scenario: 旧板末尾继续接收派卡与回执
#[test]
fn board_inbox_reads_dispatches_appended_after_trailing_history_heading() {
    if !Command::new("sh")
        .args(["-c", "command -v flock >/dev/null 2>&1"])
        .status()
        .unwrap()
        .success()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    std::fs::write(
        &board,
        "## Active\n## Historical record\n旧版没有在末尾追加 Active 标题。\n\
         ### 1. 升级前追加的卡\nunit: m01\nACK(done): 待复验\n",
    )
    .unwrap();
    let added = dispatch_to(&board, "m02");
    assert!(added.status.success(), "{}", stderr(&added));
    let view = inbox_json(&board, &[]);
    assert_eq!(view["items"][0]["number"], 1);
    assert_eq!(view["items"][0]["partition"], "inbox");
    assert_eq!(view["items"][1]["number"], 2);
    assert_eq!(view["items"][1]["partition"], "working");
    let units = inbox_json(&board, &["--units"]);
    for (i, unit) in ["m01", "m02"].iter().enumerate() {
        assert_eq!(units["units"][i]["unit"], *unit);
        assert_eq!(units["units"][i]["busy"], true);
    }

    std::fs::OpenOptions::new()
        .append(true)
        .open(&board)
        .unwrap()
        .write_all("> 外环(hub)·采认(#1): 复验通过\n".as_bytes())
        .unwrap();
    let after = inbox_json(&board, &["--units"]);
    assert_eq!(after["units"][0]["busy"], false);
    assert_eq!(after["units"][1]["busy"], true);
}

/// Scenario: 归档桩保留紧邻编号键的原始投递绑定
#[test]
fn board_archive_keeps_only_complete_adjacent_dispatch_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let hash = "a".repeat(64);
    let marker = |pane: &str| format!("<!-- olp-dispatch: n=1 sha256={hash} pane={pane} -->");
    let binding = format!("{}\n<!-- olp-key: original n=1 -->", marker("w1:p2"));
    let examples = format!(
        "```\n{}\n<!-- olp-key: code n=1 -->\n```\n> {}\n<!-- olp-key: quote n=1 -->\n{}\n<!-- olp-key: wrong n=8 -->\n{}\n",
        marker("fenced"),
        marker("quoted"),
        marker("wrong-card"),
        marker("detached")
    );
    std::fs::write(
        &board,
        format!(
            "### 1. 示例\nunit: m01\n正文\n{binding}\n{examples}\n> 外环(hub)·采认(#1): 完成\n"
        ),
    )
    .unwrap();
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stub = read(&board);
    assert!(stub.contains(&binding), "{stub}");
    assert_eq!(stub.matches("<!-- olp-dispatch:").count(), 1, "{stub}");
}

/// Scenario: 采集要读的单元信号留在桩里,先归档后采集也不漏
#[test]
fn board_archive_keeps_unit_signals_for_the_harvest() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let signals = "\
> 单元(m01)·负哨(#1): stalled_no_progress turn=t1 age=120s activity=no_events
> 单元(m01)·- 2026-11-13 11:08:36 MCP(ask_outer) timeout: id=0a06174e2d90 no answer in 90s
> 单元(m01)·- 2026-11-13 11:09:00 MCP(ask_outer) blocked: reason=设备连不上 needs=换设备
";
    let noise = "\
> 单元(m01)·- 2026-11-13 11:06:57 MCP(ask_outer) ask: id=d68b85bb80d0 question=中文还是英文
> 单元(m01)·- 2026-11-13 11:07:04 MCP(ask_outer) answer: id=d68b85bb80d0 answered (4 chars)
> 单元(m01)·断网期间的一条进度
";
    let text =
        format!("### 1. 一张卡\nunit: m01\n\n正文。\n{noise}{signals}> 外环(hub)·采认(#1): 通过\n");
    std::fs::write(&board, &text).unwrap();
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));

    let stub = read(&board);
    for line in signals.lines() {
        assert!(stub.contains(line), "the stub keeps {line:?}:\n{stub}");
    }
    for line in noise.lines() {
        assert!(!stub.contains(line), "the stub drops {line:?}:\n{stub}");
    }
    assert!(!stub.contains("正文。"), "{stub}");
    let archived = read(&dir.path().join("board.archive.md"));
    assert!(archived.contains("正文。"), "{archived}");
}

/// Scenario: 归档期间板被改动则不替换
#[test]
fn board_archive_aborts_when_board_changes_underneath() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let late_ack = "ACK(done): 内环在归档期间原地写入\n";
    let out = archive(
        &board,
        &["--keep", "0"],
        &[("OLP_BOARD_ARCHIVE_TEST_CONCURRENT_EDIT", late_ack)],
    );
    assert_eq!(out.status.code(), Some(4), "stderr: {}", stderr(&out));
    // The concurrent write survives and nothing was stubbed.
    assert_eq!(read(&board), format!("{BOARD}{late_ack}"));
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".olp-archive-"))
        .collect();
    assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");

    // The rerun completes without duplicating what already reached the archive.
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let archived = read(&dir.path().join("OUTER_LOOP_REVIEW.archive.md"));
    assert_eq!(archived.matches("<!-- olp-archived-entry: 1 ").count(), 1);
    assert!(read(&board).contains(late_ack));
}

/// Scenario: 与写板助手共用一把锁
#[test]
fn board_archive_serialises_with_board_append() {
    let has_flock = Command::new("sh")
        .arg("-c")
        .arg("command -v flock >/dev/null 2>&1")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !has_flock {
        eprintln!("SKIP (explicit): host has no flock on PATH; olp-board-append.sh needs it");
        return;
    }
    const WRITERS: usize = 30;
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());

    let appenders: Vec<_> = (0..WRITERS)
        .map(|i| {
            let board = board.clone();
            std::thread::spawn(move || {
                let mut child = Command::new(env!("CARGO_BIN_EXE_octoloop"))
                    .args(["olp", "board", "append"])
                    .arg(&board)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(format!("### {}. concurrent-{i}\n", 100 + i).as_bytes())
                    .unwrap();
                assert!(child.wait().unwrap().success());
            })
        })
        .collect();
    // The appends are new open entries: a bare line would belong to the
    // last entry on the board and rightly move to the archive with it.
    // Archive repeatedly while the appends land. An archive pass may lose the
    // race to an append that slipped in before it took the lock — that is
    // exit 0 either way; exit 4 would mean an append landed INSIDE the pass.
    for _ in 0..5 {
        let out = archive(&board, &["--keep", "0"], &[]);
        assert!(out.status.success(), "stderr: {}", stderr(&out));
    }
    for h in appenders {
        h.join().unwrap();
    }

    let text = read(&board);
    for i in 0..WRITERS {
        assert_eq!(
            text.matches(&format!("concurrent-{i}\n")).count(),
            1,
            "append {i} must survive exactly once"
        );
    }
    assert!(text.contains("<!-- olp-archived: OUTER_LOOP_REVIEW.archive.md -->"));
}

/// Scenario: 用法错误不触碰任何文件
#[test]
fn board_archive_rejects_bad_usage() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.md");
    let out = archive(&missing, &[], &[]);
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));

    let board = board_in(dir.path());
    for args in [
        vec!["--keep", "-1"],
        vec!["--archive", board.to_str().unwrap(), "--keep", "0"],
        vec!["--no-such-flag"],
    ] {
        let out = archive(&board, &args, &[]);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
    }
    assert_eq!(read(&board), BOARD);
    assert!(!dir.path().join("OUTER_LOOP_REVIEW.md.lock").exists());
    assert!(!dir.path().join("OUTER_LOOP_REVIEW.archive.md").exists());
}

/// Scenario: 时间戳和小数子标题不被误判为卡条目
#[test]
fn board_archive_ignores_timestamp_and_dotted_subheadings() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let text = "\
# 黑板

### 6. 已采认的卡
unit: m07
这是第六张卡的正文
> 外环(hub)·采认(#6): 通过

### 06:14Z 巡检日志
ACK(done): 不是卡条目

### 411. 主卡
unit: m08
主卡仍在办

### 411.2 补充说明
ACK(done): 子节也不是卡条目
";
    std::fs::write(&board, text).unwrap();
    // --keep 1 keeps only the single most recent real card (#411), so #6 is archived
    // while `### 06:14Z …` and `### 411.2 …` are never treated as cards.
    let out = archive(&board, &["--keep", "1"], &[]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));

    let after = read(&board);
    assert!(
        after.contains("### 6. 已采认的卡\nunit: m07\n> 外环(hub)·采认(#6): 通过\n<!-- olp-archived: board.archive.md -->"),
        "{after}"
    );
    assert!(!after.contains("这是第六张卡的正文"), "{after}");
    assert!(
        after.contains("### 06:14Z 巡检日志\nACK(done): 不是卡条目\n"),
        "{after}"
    );
    assert!(
        after.contains("### 411. 主卡\nunit: m08\n主卡仍在办\n"),
        "{after}"
    );
    assert!(
        after.contains("### 411.2 补充说明\nACK(done): 子节也不是卡条目\n"),
        "{after}"
    );
    let archived = read(&dir.path().join("board.archive.md"));
    assert!(
        archived.contains("<!-- olp-archived-entry: 6 "),
        "{archived}"
    );
    // The archive's own wall-clock stamp can legitimately end in 06:14Z.
    for part in ["### 06:14Z", "### 411.2", "不是卡条目", "子节也不是卡条目"] {
        assert!(!archived.contains(part), "{archived}");
    }
}

/// Scenario: 归档重试发现同卡正文已变，保留两个版本
#[test]
fn board_archive_retries_by_content_after_concurrent_body_edit() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let archive_path = dir.path().join("board.archive.md");
    std::fs::write(
        &board,
        "## Active\n### 1. title\nbefore\nACK(done): tested\n> 外环(hub)·采认(#1): ok\n",
    )
    .unwrap();
    let retry = archive(
        &board,
        &["--keep", "0"],
        &[(
            "OLP_BOARD_ARCHIVE_TEST_CONCURRENT_EDIT",
            "new text after the verdict\n",
        )],
    );
    assert_eq!(retry.status.code(), Some(4));
    assert!(read(&board).contains("new text"));
    for _ in 0..2 {
        let out = archive(&board, &["--keep", "0"], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    let text = read(&archive_path);
    assert_eq!(text.matches("new text after the verdict").count(), 1);
    assert_eq!(text.matches("<!-- olp-archived-entry: 1 ").count(), 2);
    assert!(read(&board).contains("olp-archived:"));
}

#[test]
fn markdown_archive_requires_current_protection_and_preserves_card_keys() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let manifest = dir.path().join("retain.json");
    let text = "## Active\n### 1. keep\nprotected body\n<!-- olp-key: k1 n=1 -->\n> 外环(hub)·采认(#1): ok\n### 2. move\nolder body\n> 外环(hub)·采认(#2): ok\n";
    std::fs::write(&board, text).unwrap();
    let args = [
        "--keep",
        "0",
        "--protect-manifest",
        manifest.to_str().unwrap(),
    ];
    assert_eq!(archive(&board, &args, &[]).status.code(), Some(4));
    assert_eq!(read(&board), text);
    std::fs::write(
        &manifest,
        r#"{"version":1,"expires_at":"2099-01-01T00:00:00Z","cards":[],"keys":["k1"]}"#,
    )
    .unwrap();
    let out = archive(&board, &args, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(read(&board).contains("protected body"));
    assert_eq!(octoloop::olp::append::number_for_key(&board, "k1"), Some(1));
    assert!(!read(&board).contains("older body"));
    assert!(read(&dir.path().join("board.archive.md")).contains("older body"));
}

#[test]
fn watchers_exit_on_timeout_and_settled_cards() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    std::fs::write(
        &board,
        "## Active\n### 1. test\nACK(done): verified\n> 外环(hub)·采认(#1): test\n",
    )
    .unwrap();
    for (n, code) in [("1", 3), ("2", 124)] {
        let out = Command::new(env!("CARGO_BIN_EXE_octoloop"))
            .args(["board", "watch"])
            .arg(&board)
            .args([
                "verified",
                "--until-settled",
                n,
                "--timeout",
                "1",
                "--interval",
                "30",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{}", stderr(&out));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn archive_refuses_hard_links_to_the_live_board() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("active.md");
    let history = dir.path().join("copy.md");
    std::fs::write(&board, BOARD).unwrap();
    std::fs::hard_link(&board, &history).unwrap();
    let out = archive(
        &board,
        &["--archive", history.to_str().unwrap(), "--keep", "0"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(read(&board), BOARD);
}

#[test]
fn archive_preserves_pending_and_cross_card_conversations() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let text = "## Active\n### 1. open question\n> 单元(a)·- MCP(ask_outer) ask: id=q111 question=still waiting\n> 外环(hub)·采认(#1): ok\n### 2. answered\n> 单元(b)·- MCP(ask_outer) ask: id=q111 question=closed\n> 外环(hub)·采认(#2): ok\n### 3. answer\n> 单元(b)·- MCP(ask_outer) answer: id=q111\n> 外环(hub)·采认(#3): ok\n### 4. other\ncan move\n> 外环(hub)·采认(#4): ok\n";
    std::fs::write(&board, text).unwrap();
    let out = archive(&board, &["--keep", "0"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let remaining = read(&board);
    assert!(remaining.contains("still waiting"));
    assert!(remaining.contains("question=closed"));
    assert!(remaining.contains("answer: id=q111"));
    assert!(!remaining.contains("can move"));
    let report = Command::new(env!("CARGO_BIN_EXE_octoloop"))
        .args(["board", "inbox"])
        .arg(&board)
        .arg("--json")
        .output()
        .unwrap();
    let inbox: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(inbox["questions"].as_array().unwrap().len(), 1, "{inbox}");
    assert_eq!(inbox["questions"][0]["unit"], "a");
}

#[test]
fn markdown_boundary_identifies_the_replacement_and_excludes_partial_lines() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let original = "## Active\n### 1. test\nold\n> 外环(hub)·采认(#1): ok\n### 2. active\npartial";
    std::fs::write(&board, original).unwrap();
    let boundary = |dry: bool| {
        let mut flags = vec!["--keep", "0", "--json"];
        if dry {
            flags.push("--dry-run");
        }
        let out = archive(&board, &flags, &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let trial = boundary(true);
    assert_eq!(read(&board), original);
    assert!(trial["after"].is_null());
    let cut = boundary(false);
    assert_eq!(cut["before"], trial["before"]);
    assert_eq!(cut["changed"], true);
    assert_eq!(cut["cards"], serde_json::json!([1]));
    assert_ne!(cut["before"]["file_id"], cut["after"]["file_id"]);
    let current = read(&board);
    for (name, text) in [("before", original), ("after", current.as_str())] {
        let checkpoint = &cut[name];
        let prefix = text.strip_suffix("partial").unwrap();
        assert_eq!(checkpoint["bytes"], text.len());
        assert_eq!(checkpoint["end_byte"], prefix.len());
        assert_eq!(checkpoint["end_line"], prefix.lines().count());
        assert_eq!(
            checkpoint["prefix_sha256"],
            format!("{:x}", Sha256::digest(prefix.as_bytes()))
        );
    }
    let replay = boundary(false);
    assert_eq!(replay["changed"], false);
    assert_eq!(replay["after"], cut["after"]);
}

#[test]
fn archive_ignores_an_empty_site_path_but_checks_the_explicit_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let text = "## Active\n### 1. task\nold body\n> 外环(hub)·采认(#1): accepted\n";
    std::fs::write(&board, text).unwrap();
    let env = [("OLP_PROTECT_MANIFEST", "")];
    let absent = dir.path().join("absent");
    let bad = archive(
        &board,
        &[
            "--keep",
            "0",
            "--protect-manifest",
            absent.to_str().unwrap(),
        ],
        &env,
    );
    assert_eq!(bad.status.code(), Some(4));
    assert_eq!(read(&board), text);
    let out = archive(&board, &["--keep", "0"], &env);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!read(&board).contains("old body"));
}

#[test]
fn board_watch_rejects_a_log_directory_without_polling() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_octoloop"))
        .args(["board", "watch"])
        .arg(dir.path())
        .args(["signal", "--timeout", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("octoloop log tail"));
}

#[test]
fn archive_and_appends_through_a_symlink_keep_one_board_and_one_lock() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let alias = dir.path().join("link.md");
    let history = dir.path().join("board.archive.md");
    std::fs::write(
        &board,
        "### 1. old\nunique original\n> 外环(hub)·采认(#1): ok\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("board.md", &alias).unwrap();

    let numbers = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..12)
            .map(|i| {
                let target = if i % 2 == 0 { &alias } else { &board };
                scope.spawn(move || {
                    let mut proc = Command::new(env!("CARGO_BIN_EXE_octoloop"))
                        .args(["board", "append", "--key", &format!("new-{i}")])
                        .arg(target)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap();
                    writeln!(proc.stdin.take().unwrap(), "### {{N}}. new-{i}").unwrap();
                    let out = proc.wait_with_output().unwrap();
                    assert!(out.status.success(), "{}", stderr(&out));
                    stdout(&out).trim().parse::<u64>().unwrap()
                })
            })
            .collect();
        let out = archive(&alias, &["--keep", "0"], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
    });
    assert_eq!(numbers, (2..=13).collect());
    assert!(alias.is_symlink());
    assert!(!dir.path().join("link.md.lock").exists());
    assert!(dir.path().join("board.md.lock").exists());
    assert!(read(&history).contains("unique original"));
    assert_eq!(read(&board), read(&alias));
    assert_eq!(heading_numbers(&read(&board)), (1..=13).collect::<Vec<_>>());
    assert!(!read(&board).contains("unique original"));
}

#[test]
fn archive_refuses_lock_collisions_and_dangling_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let lock = dir.path().join("OUTER_LOOP_REVIEW.md.lock");
    let dangling = dir.path().join("archive.md");
    std::os::unix::fs::symlink("unintended.md", &dangling).unwrap();
    for path in [&lock, &dangling] {
        let out = archive(
            &board,
            &["--keep", "0", "--archive", path.to_str().unwrap()],
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert_eq!(read(&board), BOARD);
    }
    assert!(!lock.exists());
    assert!(!dir.path().join("unintended.md").exists());
}

#[test]
fn archive_keeps_cross_card_progress_unbounded_messages_and_partial_tails() {
    let dir = tempfile::tempdir().unwrap();
    let board = dir.path().join("board.md");
    let body = "## Active\n### 1. open\nunit: m07\n### 2. archive\nmove this body\n> 单元(m07)·进度(#1): claimed\n> 单元(m07)·进度(#1): undelivered\n<!-- olp-key: missed -->\n> 外环(hub)·采认(#2): ok\n### 3. keep report\n> 外环(hub)·采认(#3): ok\nreport line 1\nreport line 2\n<!-- olp-key: daily -->\n### 4. partial\n> 外环(hub)·采认(#4): ok\nnew tail";
    std::fs::write(&board, body).unwrap();
    let out = archive(&board, &["--keep", "0", "--json"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["cards"], serde_json::json!([2]), "{data}");
    assert_eq!(data["retained"]["3"], "unbounded_message");
    assert_eq!(data["retained"]["4"], "incomplete_line");
    let after = read(&board);
    assert!(!after.contains("move this body"));
    for part in [
        "进度(#1): claimed",
        "进度(#1): undelivered\n<!-- olp-key: missed -->",
        "report line 1\nreport line 2\n<!-- olp-key: daily -->",
    ] {
        assert!(after.contains(part), "{after}");
    }
    assert!(after.ends_with("new tail"));
    assert_eq!(
        data["after"]["bytes"].as_u64().unwrap() - data["after"]["end_byte"].as_u64().unwrap(),
        8
    );
}

#[test]
fn either_markdown_capacity_threshold_can_trigger_a_guarded_archive() {
    let dir = tempfile::tempdir().unwrap();
    let board = board_in(dir.path());
    let measure = |lines: usize, bytes: usize| {
        let out = archive(
            &board,
            &[
                "--keep",
                "0",
                "--dry-run",
                "--json",
                "--if-over-lines",
                &lines.to_string(),
                "--if-over-bytes",
                &bytes.to_string(),
            ],
            &[],
        );
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let (lines, bytes) = (BOARD.lines().count(), BOARD.len());
    let skipped = measure(lines + 1, bytes + 1);
    assert_eq!(skipped["threshold_met"], false);
    assert_eq!(skipped["cards"], serde_json::json!([]));
    for ready in [measure(lines, bytes + 1), measure(lines + 1, bytes)] {
        assert_eq!(ready["threshold_met"], true);
        assert_eq!(ready["cards"], serde_json::json!([1, 3, 5]));
        assert_eq!(ready["lines"], lines);
    }
    for args in [
        vec!["--if-over-lines", "0"],
        vec!["--if-over-bytes", "-1"],
        vec!["--if-over-lines", "1", "--if-over-lines", "2"],
    ] {
        assert_eq!(archive(&board, &args, &[]).status.code(), Some(2));
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(read(&board), BOARD);
}
