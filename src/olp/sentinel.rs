//! `octoscode olp board watch <板> <token>` — the board sentinel: fire when
//! a line appended after arming contains the token.
//!
//! Only lines added since the baseline are looked at (old text — a card
//! quoting the token, an earlier ACK of the same number — can never fire),
//! and the match is a plain substring (any prefix shape counts). Lines that
//! contain a `--skip-signature` are left out, so the outer loop's own notes
//! do not trip its own sentinel. Replacements retain matching lines by
//! content and occurrence count, so the first new match survives rollover.
//!
//! Without `--harvest` it exits 0 on the first hit. With `--harvest <repo>`
//! it runs the evolution harvest on each hit, reports, moves the baseline
//! and keeps watching.
//!
//! Exit codes: 0 hit (prints `BOARD-SIGNAL: <token>` and up to 3 lines);
//! 2 usage, 3 monitored card settled, 4 read error, 124 timeout. A missing board is waited for.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const USAGE: &str = "用法: octoscode olp board watch <板路径> <子串token> [--interval 秒(默认 20)] [--timeout 秒] [--until-settled 卡号] [--session 会话] [--skip-signature <署名>]... [--harvest <repo-root>]";

/// Store only matching complete lines. A positional line count alone loses
/// the first notification if a replacement and an append happen in one poll.
fn changes(
    bytes: &[u8],
    token: &str,
    skips: &[String],
    prior: &mut HashMap<String, usize>,
) -> Vec<String> {
    let mut current = HashMap::new();
    let mut hits = Vec::new();
    for raw in bytes.split_inclusive(|b| *b == b'\n') {
        let Some(line) = raw.strip_suffix(b"\n") else {
            continue;
        };
        let line = String::from_utf8_lossy(line);
        if !line.contains(token) || skips.iter().any(|s| line.contains(s.as_str())) {
            continue;
        }
        let count = current.entry(line.to_string()).or_insert(0);
        *count += 1;
        if *count > prior.get(line.as_ref()).copied().unwrap_or_default() && hits.len() < 3 {
            hits.push(line.into_owned());
        }
    }
    *prior = current;
    hits
}

fn settled(bytes: &[u8], card: u64) -> bool {
    let mut scan = super::board::scan(&String::from_utf8_lossy(bytes));
    let Some(entry) = scan.entries.get(&card) else {
        return false;
    };
    let events = scan
        .events
        .get(&card)
        .map(Vec::as_slice)
        .unwrap_or_default();
    super::inbox::classify(
        card,
        entry,
        events,
        chrono::Local::now().date_naive(),
        &mut scan.warnings,
    )
    .partition
        == super::inbox::Partition::Settled
}

fn harvest(repo: &str, remaining: Option<Duration>) -> i32 {
    // The watcher owns the child. A stalled harvest cannot block shutdown
    // indefinitely or outlive a shorter explicit watcher timeout.
    let Ok(exe) = std::env::current_exe() else {
        return 127;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["olp", "evo", "harvest", repo]);
    let limit = super::proc::cmd_limit(Duration::from_secs(60));
    let limit = remaining.map_or(limit, |r| r.min(limit));
    if limit.is_zero() {
        return 124;
    }
    match super::proc::run_with_cap(cmd, None, limit, 1024 * 1024) {
        Ok(ran) => {
            print!("{}", ran.stdout_text());
            eprint!("{}", ran.stderr_text());
            if ran.truncated {
                eprintln!("harvest: 输出超过 1 MiB，已截断");
            }
            ran.code.unwrap_or(1)
        }
        Err(super::proc::RunError::Timeout) => 124,
        Err(super::proc::RunError::Spawn(_)) => 127,
    }
}

/// `argv` is what follows `olp board watch`.
pub fn run(argv: &[String]) -> i32 {
    let (mut board, mut token, mut interval) = (None, None, "20".to_string());
    let mut timeout = None;
    let mut until_settled = None;
    let mut session = None;
    let mut interval_given = false;
    let mut skips: Vec<String> = Vec::new();
    let mut harvest_repo: Option<String> = None;
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let mut value = |what: &str| {
            words.next().cloned().ok_or_else(|| {
                eprintln!("{word} 需要{what}");
            })
        };
        match word.as_str() {
            "-h" | "--help" => {
                println!(
                    "{USAGE}\n\n只看挂哨后新增的行,域内做子串匹配;命中时打印 BOARD-SIGNAL 与最多 3 行命中。\n--harvest:命中时先跑进化环采集,再报信号,然后推进基线继续监视。\n--timeout 限制等待秒数，--until-settled 在指定卡结案后退出。退出码 0 命中，2 参数错误，3 卡已结案，75 相同会话已在监听，124 等待超时。可用 octoloop watch list 查看实例。"
                );
                return 0;
            }
            "--timeout" | "--until-settled" => {
                let Some(n) = value("正整数")
                    .ok()
                    .and_then(|v| v.parse::<u64>().ok())
                    .filter(|&n| n > 0)
                else {
                    eprintln!("{word} 需要正整数");
                    return 2;
                };
                if word == "--timeout" {
                    timeout = Some(Duration::from_secs(n));
                } else {
                    until_settled = Some(n);
                }
            }
            "--session" if session.is_none() => match value("会话名") {
                Ok(v) if !v.trim().is_empty() => session = Some(v),
                _ => {
                    eprintln!("--session 需要非空会话名");
                    return 2;
                }
            },
            "--interval" if !interval_given => match value("秒数") {
                Ok(v) => {
                    interval = v;
                    interval_given = true;
                }
                Err(()) => return 2,
            },
            "--skip-signature" => match value("署名") {
                Ok(v) => skips.push(v),
                Err(()) => return 2,
            },
            "--harvest" => match value(" repo-root") {
                Ok(v) => harvest_repo = Some(v),
                Err(()) => return 2,
            },
            other if other.starts_with("--") => {
                eprintln!("unknown option: {other}");
                return 2;
            }
            other if board.is_none() => board = Some(other.to_string()),
            other if token.is_none() => token = Some(other.to_string()),
            other if !interval_given => {
                interval = other.to_string();
                interval_given = true;
            }
            other => {
                eprintln!("多余的参数: {other}");
                return 2;
            }
        }
    }
    let (Some(board), Some(token)) = (board, token) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let seconds = match interval.parse::<u64>() {
        Ok(n) if interval.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => {
            eprintln!("interval 必须是整数秒: {interval}");
            return 2;
        }
    };
    if token.is_empty() || skips.iter().any(String::is_empty) {
        eprintln!("token 和跳过的署名不能为空");
        return 2;
    }
    let start = Instant::now();
    let board = Path::new(&board);
    let mut prior = HashMap::new();
    // Take the baseline before publishing a running registration.
    match std::fs::read(board) {
        Ok(bytes) => {
            changes(&bytes, &token, &skips, &mut prior);
            if until_settled.is_some_and(|n| settled(&bytes, n)) {
                return 3;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return read_error(board, e),
    }
    skips.sort_unstable();
    skips.dedup();
    let lease = match super::watcher::Lease::start(
        "board",
        &super::watcher::target(board),
        session.as_deref(),
        &(&token, &skips, &harvest_repo, until_settled),
        false,
    ) {
        Ok(lease) => lease,
        Err(e) => return super::watcher::report_error(e),
    };
    let pause = Duration::from_secs(seconds).max(Duration::from_millis(25));
    loop {
        match std::fs::read(board) {
            Ok(bytes) => {
                let hits = changes(&bytes, &token, &skips, &mut prior);
                if !hits.is_empty() {
                    if let Some(repo) = &harvest_repo {
                        let remaining =
                            timeout.map(|max: Duration| max.saturating_sub(start.elapsed()));
                        let code = harvest(repo, remaining);
                        if code != 0 {
                            eprintln!("harvest: failed (exit {code})");
                        }
                    }
                    println!("BOARD-SIGNAL: {token}");
                    println!("{}", hits.join("\n"));
                    if harvest_repo.is_none() {
                        return 0;
                    }
                }
                if until_settled.is_some_and(|n| settled(&bytes, n)) {
                    return 3;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return read_error(board, e),
        }
        let wait = timeout.map_or(pause, |max| pause.min(max.saturating_sub(start.elapsed())));
        if wait.is_zero() {
            return 124;
        }
        if lease.wait(wait) {
            return 0;
        }
    }
}

fn read_error(board: &Path, e: std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::IsADirectory || board.is_dir() {
        eprintln!(
            "board watch 需要 Markdown 文件，日志目录请使用 octoloop log tail {}",
            board.display()
        );
        return 2;
    }
    eprintln!("board watch 读不了 {}: {e}", board.display());
    4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollover_preserves_seen_lines_and_reports_new_complete_matches() {
        let mut prior = HashMap::new();
        let mut read = |bytes: &[u8]| changes(bytes, "hit", &["ignore".to_owned()], &mut prior);
        assert_eq!(read(b"long\nlong\nhit old\nmore\n"), ["hit old"]);
        assert_eq!(read(b"hit old\nhit first\n"), ["hit first"]);
        assert!(read(b"hit first\nhit old\nhit partial").is_empty());
        assert_eq!(
            read(b"hit first\nhit old\nhit partial\nhit old\nhit ignore\n"),
            ["hit partial", "hit old"]
        );
        assert_eq!(read(b"hit new\n"), ["hit new"]);
    }
}
