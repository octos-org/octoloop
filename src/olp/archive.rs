//! `octoscode olp board archive <board.md>` — move the text of closed
//! entries to an archive file and leave a numbered stub on the board.
//!
//! An entry is a `### <number>` heading up to the next `###`/`##` heading
//! outside code fences. Only cards the inbox calls settled are archived,
//! and never the most recent `--keep` (default 10). The stub keeps the
//! heading and every line tools read by machine — `ACK(` lines, `unit:` /
//! `impl:` / `review:` / `verify-of:`, key marks, signed verdicts, push
//! records, signed inner ACKs, unit alerts and forwarded MCP audit lines —
//! so numbering, the inbox, the local-PR status and the hub's push hook
//! read the board as before.
//!
//! The archive is written first: after a failure an entry is in both
//! places, never in neither. The board is replaced atomically, under the
//! lock `board append` takes; an in-place edit by an inner loop (which
//! takes no lock) is detected and the replace is given up.
//!
//! Exit codes: 0 (also: nothing to archive); 2 usage or no such board;
//! 4 the board changed while archiving; 6 the outer-duty lease is invalid.

use super::transaction::{Journal, boundary};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::board::{self, ARCHIVED_MARK};
use super::inbox::{Partition, classify};

const PROG: &str = "olp-board-archive";
const USAGE: &str =
    "用法: octoloop board archive <board.md> [--archive <file>] [--keep N] [--keep-hours N] [--if-over-lines N] [--if-over-bytes N] [--protect-manifest FILE] [--dry-run] [--json]

把已闭环条目的正文移到归档文件,板上留编号桩。
  --archive <file>  归档文件(默认 <板名>.archive.md,与板同目录)
  --keep N          原样保留最近 N 个编号条目(默认 10)
  --keep-hours N    保护近 N 小时和时间未知的卡，独立消息按此窗口归档\n  --if-over-lines N  活板行数达到 N 时归档
  --if-over-bytes N  活板字节数达到 N 时归档（两种阈值任一满足即可）
  --protect-manifest FILE  合并外部卡号和消息键保护清单
  --json            输出本次操作及替换前后的完整行边界、文件身份、前缀摘要
  --dry-run         只列出会归档的条目,不写任何文件
退出码:0 成功(含无可归档);2 用法错误或板不存在;4 归档期间板被改动;6 主审权已失效";

fn stat_key(path: &Path) -> Option<(u64, u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some((inode, meta.len(), meta.modified().ok()?))
}

fn with_newline(line: &str) -> String {
    if line.ends_with('\n') {
        line.to_string()
    } else {
        format!("{line}\n")
    }
}

fn bare(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// `<!-- olp-dispatch: n=<N> sha256=<64 hex> pane=<-|pane> -->`: its number.
pub(super) fn dispatch_mark(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("<!-- olp-dispatch: n=")?;
    let (n, rest) = rest.split_once(" sha256=")?;
    let (sha, rest) = rest.split_once(" pane=")?;
    let pane = rest.strip_suffix(" -->")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let hex = sha.len() == 64 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (digits(n) && hex && (pane == "-" || super::card::is_pane(pane))).then_some(n)
}

/// `<!-- olp-key: <key> n=<N> -->`: its number.
pub(super) fn numbered_key(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("<!-- olp-key: ")?.strip_suffix(" -->")?;
    let (key, n) = rest.split_once(" n=")?;
    let key_ok = super::append::valid_key(key);
    (key_ok && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(n)
}

fn role_line(line: &str) -> bool {
    [
        "unit:",
        "impl:",
        "review:",
        "verify-of:",
        "avoid:",
        "resource:",
    ]
    .iter()
    .any(|key| {
        line.strip_prefix(key)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// A unit's alert, or an MCP blocked/timeout line a unit forwarded: the
/// signals the evolution harvest reads on the live board.
fn unit_signal(signed: &str) -> bool {
    let Some(rest) = signed.strip_prefix("单元(") else {
        return false;
    };
    let Some((name, rest)) = rest.split_once(")·") else {
        return false;
    };
    if name.is_empty() || name.contains(')') {
        return false;
    }
    if rest.starts_with("负哨(") {
        return true;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    rest.starts_with('-')
        && words.len() >= 5
        && words[0] == "-"
        && words[3] == "MCP(ask_outer)"
        && (words[4].starts_with("blocked:") || words[4].starts_with("timeout:"))
}

/// The lines of an entry its stub keeps, outside code fences, in order.
fn kept_lines<'a>(entry: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let numbered = entry.iter().enumerate().map(|(i, l)| (i + 1, bare(l)));
    for (no, line) in board::markdown_lines(numbered) {
        // A dispatch binding is kept only with the key line right under it.
        if let Some(n) = dispatch_mark(line) {
            if entry.get(no).map(|next| numbered_key(bare(next))) == Some(Some(n)) {
                out.push(entry[no - 1]);
            }
        }
        let signed = board::strip_quote(line);
        if line.starts_with("ACK(")
            || line.starts_with("<!-- olp-key: ")
            || role_line(line)
            || board::is_signed_form(signed)
            || unit_signal(signed)
        {
            out.push(entry[no - 1]);
        }
    }
    out
}

/// A standalone message appended after a verdict can still look like
/// part of that card. Preserve its entire block when the start is unknown.
/// A key immediately following a retained protocol line stays with it.
fn has_unbounded_message(block: &[&str]) -> bool {
    let mut fence = board::Fence::default();
    let mut retained = false;
    for raw in block {
        let line = bare(raw);
        if !fence.visible(line) {
            retained = false;
            continue;
        }
        if !retained && matches!(super::import::key_marker(line), Some((_, None))) {
            return true;
        }
        let signed = board::strip_quote(line);
        retained = line.starts_with("ACK(") || board::is_signed_form(signed) || unit_signal(signed);
    }
    false
}

/// Compare the machine-readable view, excluding line positions and the
/// archive marker itself. A verdict or progress line can concern a card
/// many blocks away from the one being shortened.
fn same_reading(mut before: board::Scan, original: &str, candidate: &str) -> bool {
    let mut after = board::scan(candidate);
    for scan in [&mut before, &mut after] {
        for entry in scan.entries.values_mut() {
            entry.line = 0;
            entry.archive_line = None;
            for (at, _) in &mut entry.acks {
                *at = 0;
            }
        }
        for event in scan.events.values_mut().flatten() {
            event.line = 0;
        }
    }
    let keys = |text: &str| {
        board::markdown_lines(board::lines(text))
            .into_iter()
            .filter_map(|(_, s)| super::import::key_marker(s))
            .map(|(k, n)| (k.to_owned(), n))
            .collect::<Vec<_>>()
    };
    let pending = |text: &str| {
        let mut questions = board::pending_questions(text);
        for q in &mut questions {
            q.line = 0;
        }
        questions
    };
    before.entries == after.entries
        && before.events == after.events
        && keys(original) == keys(candidate)
        && pending(original) == pending(candidate)
}

struct Args {
    board: PathBuf,
    archive: Option<PathBuf>,
    protect: Option<PathBuf>,
    keep: usize,
    min_lines: Option<usize>,
    hours: Option<i64>,
    min_bytes: Option<usize>,
    dry_run: bool,
    json: bool,
}

fn parse(argv: &[String]) -> Result<Option<Args>, String> {
    let (mut board, mut archive, mut keep, mut dry_run) = (None, None, 10usize, false);
    let mut protect = None;
    let mut hours = None;
    let (mut min_lines, mut min_bytes) = (None, None);
    let mut json = false;
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let (name, inline) = match word.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (word.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| words.next().cloned())
                .ok_or_else(|| format!("{name} 需要一个值"))
        };
        match name {
            "-h" | "--help" => return Ok(None),
            "--dry-run" => dry_run = true,
            "--json" => json = true,
            "--archive" => archive = Some(PathBuf::from(value()?)),
            "--protect-manifest" if protect.is_none() => protect = Some(PathBuf::from(value()?)),
            "--if-over-lines" | "--if-over-bytes" => {
                let dest = if name == "--if-over-lines" {
                    &mut min_lines
                } else {
                    &mut min_bytes
                };
                if dest.is_some() {
                    return Err(format!("{name} 不能重复指定"));
                }
                let n = value()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{name} 需要正整数"))?;
                *dest = Some(n);
            }
            "--keep-hours" if hours.is_none() => {
                hours = Some(
                    value()?
                        .parse::<i64>()
                        .ok()
                        .filter(|n| (0..=876_000).contains(n))
                        .ok_or("--keep-hours 需要 0 至 876000 的整数")?,
                );
            }
            "--keep" => {
                let text = value()?;
                keep = match text.parse::<i64>() {
                    Ok(n) if n >= 0 => n as usize,
                    Ok(_) => return Err("--keep 不能为负数".to_string()),
                    Err(_) => return Err(format!("--keep 不是整数: {text}")),
                };
            }
            other if other.starts_with("--") => return Err(format!("不认识的参数: {other}")),
            other if board.is_none() => board = Some(PathBuf::from(other)),
            other => return Err(format!("多余的参数: {other}")),
        }
    }
    let board = board.ok_or("缺少黑板文件")?;
    Ok(Some(Args {
        board,
        archive,
        protect,
        keep,
        min_lines,
        hours,
        min_bytes,
        dry_run,
        json,
    }))
}

/// `argv` is what follows `olp board archive`.
pub fn run(argv: &[String]) -> i32 {
    let args = match parse(argv) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return 0;
        }
        Err(why) => {
            eprintln!("{PROG}: {why}\n{USAGE}");
            return 2;
        }
    };
    let resolved = match super::append::write_path(&args.board) {
        Ok(path) if path.is_file() => path,
        Ok(path) => {
            eprintln!("{PROG}: 板不存在: {}", path.display());
            return 2;
        }
        Err(e) => {
            eprintln!("{PROG}: 无法确定黑板路径: {e}");
            return 2;
        }
    };
    let board_path = resolved.as_path();
    let board_dir = board_path.parent().unwrap_or(Path::new("."));
    let board_name = board_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let archive = args.archive.clone().unwrap_or_else(|| {
        let stem = board_name.strip_suffix(".md").unwrap_or(&board_name);
        board_dir.join(format!("{stem}.archive.md"))
    });
    let archive = match super::append::write_path(&archive) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("{PROG}: 无法确定归档路径: {e}");
            return 2;
        }
    };
    let same_file = |a: &Path, b: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(a), Ok(b)) = (a.metadata(), b.metadata()) {
                return a.dev() == b.dev() && a.ino() == b.ino();
            }
        }
        a == b
    };
    if same_file(&archive, board_path)
        || same_file(&archive, &super::append::lock_path(board_path))
        || same_file(board_path, &super::append::lock_path(&archive))
    {
        eprintln!("{PROG}: 黑板、归档和各自的锁文件必须使用不同路径");
        return 2;
    }
    let archive_name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if archive_name.chars().any(char::is_control) || archive_name.contains("-->") {
        eprintln!("{PROG}: 归档文件名无法安全写入归档桩");
        return 2;
    }
    let mut locks = Vec::new();
    if !args.dry_run {
        if let Err(code) = super::duty::gate(PROG) {
            return code;
        }
        // Separate boards may share an archive. Hold both locks in a
        // stable order from the first read through the final verification.
        let mut paths = [board_path, archive.as_path()];
        paths.sort_unstable();
        for path in paths {
            match super::append::lock(path) {
                Ok(file) => locks.push(file),
                Err(e) => {
                    eprintln!("{PROG}: 拿不到 {} 的锁: {e}", path.display());
                    return 2;
                }
            }
        }
    }
    let mut journal = match Journal::read(board_path) {
        Ok(j) => j,
        Err(super::ops::Fault(rc, why)) => {
            eprintln!("{PROG}: {why}");
            return rc;
        }
    };
    if !args.dry_run {
        if let Err(super::ops::Fault(rc, why)) = journal.recover(false) {
            eprintln!("{PROG}: {why}");
            return rc;
        }
    } else if journal.phase() == "PREPARED" {
        eprintln!("{PROG}: 未决事务，请先检查 board recover");
        return 5;
    }
    let protection = match super::protect::Protection::for_retention(args.protect.as_deref()) {
        Ok(policy) => policy,
        Err(why) => {
            eprintln!("{PROG}: {why}");
            return 4;
        }
    };
    let before = stat_key(board_path);
    let text = match std::fs::read_to_string(board_path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{PROG}: 读不了板: {e}");
            return 2;
        }
    };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // Blocks start at unfenced headings; each keeps its first line's number.
    let mut starts = vec![0usize];
    starts.extend(
        board::markdown_lines(board::lines(&text))
            .into_iter()
            .filter(|(no, line)| (line.starts_with("### ") || line.starts_with("## ")) && *no > 1)
            .map(|(no, _)| no - 1),
    );
    starts.push(lines.len());
    let blocks: Vec<(usize, &[&str])> = starts
        .windows(2)
        .filter(|w| w[0] < w[1])
        .map(|w| (w[0] + 1, &lines[w[0]..w[1]]))
        .collect();

    // An audit line can occur under any card, even after it settled.
    // Moving only one half of a conversation could hide or reopen it.
    let mut conversations = BTreeMap::new();
    for q in board::question_lines(&text) {
        let i = blocks.partition_point(|(first, _)| *first <= q.question.line) - 1;
        let (parts, closed) = conversations
            .entry((q.question.unit, q.question.id))
            .or_insert_with(|| (BTreeSet::new(), false));
        parts.insert(i);
        *closed |= q.closes.is_some();
    }
    let needed: BTreeSet<_> = conversations
        .into_values()
        .filter(|(parts, closed)| !closed || parts.len() > 1)
        .flat_map(|(parts, _)| parts)
        .collect();
    let mut scan = board::scan(&text);
    let by_line: BTreeMap<_, _> = scan.entries.iter().map(|(n, e)| (e.line, *n)).collect();
    let cards: Vec<(usize, u64)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, (line, _))| Some((i, *by_line.get(line)?)))
        .collect();
    let threshold_met = (args.min_lines.is_none() && args.min_bytes.is_none())
        || args.min_lines.is_some_and(|n| lines.len() >= n)
        || args.min_bytes.is_some_and(|n| text.len() >= n);
    let eligible = if threshold_met {
        &cards[..cards.len().saturating_sub(args.keep)]
    } else {
        &[]
    };
    let today = chrono::Local::now().date_naive();
    let cutoff = args
        .hours
        .map(|n| chrono::Utc::now() - chrono::Duration::hours(n));
    let mut targets = Vec::new();
    let mut retained = BTreeMap::new();
    for (i, number) in eligible {
        let entry = &scan.entries[number];
        let events = scan.events.get(number).map(Vec::as_slice).unwrap_or(&[]);
        let state = classify(*number, entry, events, today, &mut scan.warnings);
        if state.partition != Partition::Settled || entry.archive_line.is_some() {
            continue;
        }
        let block = blocks[*i].1;
        let protected_time = cutoff.and_then(|since| {
            let mut reason = None;
            for line in std::iter::once(entry.line)
                .chain(entry.acks.iter().map(|a| a.0))
                .chain(events.iter().map(|e| e.line))
            {
                let Some(time) = super::import::source_time(bare(lines[line - 1]))
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                else {
                    return Some("unknown_time");
                };
                if time > since {
                    reason = Some("within_window");
                }
            }
            reason
        });
        let uncertain_tail = cutoff.is_some()
            && events
                .iter()
                .filter(|e| {
                    matches!(
                        e.kind,
                        board::EventKind::Accepted
                            | board::EventKind::Voided
                            | board::EventKind::Returned
                    )
                })
                .filter_map(|e| e.line.checked_sub(entry.line))
                .filter(|i| *i < block.len())
                .max()
                .is_some_and(|i| {
                    let suffix = &block[i + 1..];
                    let retained = kept_lines(suffix);
                    suffix
                        .iter()
                        .any(|line| !line.trim().is_empty() && !retained.contains(line))
                });
        let reason = if needed.contains(i) {
            "conversation"
        } else if protection.cards.contains(number) {
            "manifest_card"
        } else if !protection.keys.is_empty()
            && board::markdown_lines(block.iter().enumerate().map(|(n, l)| (n, bare(l))))
                .into_iter()
                .filter_map(|(_, line)| super::import::key_marker(line))
                .any(|(key, _)| protection.keys.contains(key))
        {
            "manifest_key"
        } else if let Some(reason) = protected_time {
            reason
        } else if block.last().is_some_and(|s| !s.ends_with('\n')) {
            "incomplete_line"
        } else if uncertain_tail || has_unbounded_message(block) {
            "unbounded_message"
        } else {
            targets.push((*i, *number));
            continue;
        };
        retained.insert(*number, reason);
    }
    let mut stubs: Vec<Option<String>> = vec![None; blocks.len()];
    for (i, _) in &targets {
        let entry = blocks[*i].1;
        let mut stub = with_newline(entry[0]);
        for line in kept_lines(entry) {
            stub.push_str(&with_newline(line));
        }
        stub.push_str(&format!("{ARCHIVED_MARK}{archive_name} -->\n\n"));
        stubs[*i] = Some(stub);
    }
    let notes = match super::notes::scan(&text) {
        Ok(notes) => notes,
        Err(why) => {
            eprintln!("{PROG}: {why}");
            return 4;
        }
    };
    let mut messages = Vec::new();
    let mut retained_notes = BTreeMap::<&str, usize>::new();
    if let Some(since) = cutoff.filter(|_| threshold_met) {
        for (i, (line, block)) in blocks.iter().enumerate() {
            let Some(note) = notes.get(line).filter(|n| n.archive.is_none()) else {
                continue;
            };
            let reason = if note.written > since {
                Some("within_window")
            } else if note.card.is_some_and(|n| protection.cards.contains(&n)) {
                Some("manifest_card")
            } else if protection.keys.contains(&note.key) {
                Some("manifest_key")
            } else {
                None
            };
            if let Some(why) = reason {
                *retained_notes.entry(why).or_default() += 1;
                continue;
            }
            let len = note.end - note.start + 1;
            let Some((raw, suffix)) = block.split_at_checked(len) else {
                eprintln!("{PROG}: 消息边界跨越其他条目");
                return 4;
            };
            let mut stub = note.stub(&archive_name);
            stub.push_str(&suffix.concat());
            stubs[i] = Some(stub);
            messages.push((note, raw.concat()));
        }
    }
    let any = !targets.is_empty() || !messages.is_empty();
    let mut new_board = String::new();
    for (i, (_, block)) in blocks.iter().enumerate() {
        match &stubs[i] {
            Some(stub) => new_board.push_str(stub),
            None => block.iter().for_each(|line| new_board.push_str(line)),
        }
    }
    if any && !same_reading(scan, &text, &new_board) {
        eprintln!("{PROG}: 归档前后卡片、进度、幂等键或待答问题不一致，保留原板");
        return 4;
    }
    let start = match boundary(board_path, text.as_bytes(), journal.generation) {
        Ok(info) if before.is_some() && before == stat_key(board_path) => info,
        _ => {
            eprintln!("{PROG}: 无法确认原板的文件身份，请重试");
            return 4;
        }
    };
    let mut report = Value::Null;
    if args.json {
        report = json!({"dry_run":args.dry_run,"changed":false,"before":start,
            "threshold_met":threshold_met, "retained":retained, "lines":lines.len(),
            "messages":messages.len(),"retained_messages":retained_notes,
            "cards":targets.iter().map(|(_,n)|n).collect::<Vec<_>>(),"after":null});
        if args.dry_run || !any {
            if !args.dry_run {
                report["after"] = json!(start);
            }
            println!("{report}");
            return 0;
        }
    }
    if !threshold_met {
        println!("{PROG}: 活板未达到行数或字节数阈值");
        return 0;
    }
    if !any {
        println!("{PROG}: 没有可归档的条目");
        return 0;
    }
    let title = |i: usize| blocks[i].1[0].trim().chars().skip(4).collect::<String>();
    if args.dry_run {
        for (i, number) in &targets {
            println!("would archive #{number} {}", title(*i));
        }
        println!(
            "{PROG}: dry-run,{} 个条目可归档,未写入任何文件",
            targets.len() + messages.len()
        );
        return 0;
    }

    if let Err(code) = super::duty::gate(PROG) {
        return code;
    }
    if let Err(super::ops::Fault(rc, why)) = journal.ready_to_replace(&start) {
        eprintln!("{PROG}: {why}");
        return rc;
    }
    if let Err(super::ops::Fault(rc, why)) =
        super::subscriptions::cutover(board_path, journal.generation, &text, &new_board)
    {
        eprintln!("{PROG}: 订阅换代失败: {why}");
        return rc;
    }
    let old = match std::fs::read_to_string(&archive) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            eprintln!("{PROG}: 读不了归档文件 {}: {e}", archive.display());
            return 2;
        }
    };
    // The number alone cannot prove that a previous attempt archived this
    // version. Verify the actual bytes (also for legacy and torn records).
    let mut archived: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut fence = board::Fence::default();
    let mut offset = 0;
    let mut pending = None;
    for line in old.split_inclusive('\n') {
        if !fence.visible(bare(line)) {
            offset += line.len();
            continue;
        }
        if let Some(n) = line
            .strip_prefix("<!-- olp-archived-entry: ")
            .and_then(|rest| rest.split_once(" at "))
            .map(|(id, _)| id)
        {
            if let Some((card, start)) = pending.replace((n, offset + line.len())) {
                archived.entry(card).or_default().push(&old[start..offset]);
            }
        }
        offset += line.len();
    }
    if let Some((card, start)) = pending {
        archived.entry(card).or_default().push(&old[start..]);
    }
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let mut to_append = String::new();
    for (i, number) in &targets {
        let entry = blocks[*i].1;
        let mut body = entry.concat();
        if !body.ends_with('\n') {
            body.push('\n');
        }
        if entry.last().is_some_and(|l| !l.trim().is_empty()) {
            body.push('\n');
        }
        if !archived
            .get(number.to_string().as_str())
            .is_some_and(|copies| copies.contains(&body.as_str()))
        {
            to_append.push_str(&format!("<!-- olp-archived-entry: {number} at {now} -->\n"));
            to_append.push_str(&body);
        }
    }

    for (note, body) in &messages {
        let id = format!("note:{}", note.key);
        if let Some(copies) = archived.get(id.as_str()) {
            if copies
                .iter()
                .all(|stored| stored.trim_end() == body.trim_end())
            {
                continue;
            }
            eprintln!("{PROG}: 归档中的同键消息内容不一致，保留原板");
            return 4;
        }
        to_append.push_str(&format!(
            "<!-- olp-archived-entry: {id} at {now} -->\n{body}\n"
        ));
    }
    // Archive first: if anything fails after this, the entries exist in
    // both places, never in neither.
    let mut head = String::new();
    if !to_append.is_empty() {
        if old.is_empty() {
            head = format!(
                "# 黑板归档({board_name})\n\n> 由 octoloop board archive 追加。已闭环条目的完整原文,只供审计,不可执行。\n\n"
            );
        } else if !old.ends_with('\n') {
            head.push('\n');
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&archive)
            .and_then(|mut file| {
                file.write_all(head.as_bytes())?;
                file.write_all(to_append.as_bytes())?;
                file.sync_all()
            });
        if let Err(e) = written {
            eprintln!("{PROG}: 写不了归档文件 {}: {e}", archive.display());
            return 2;
        }
    }

    // Also sync a matching copy left by a failed previous attempt.
    let durable = std::fs::File::open(&archive)
        .and_then(|f| f.sync_all())
        .and_then(|()| super::log::sync_dir(archive.parent().unwrap_or(Path::new("."))));
    if let Err(e) = durable {
        eprintln!("{PROG}: 归档未持久化，保留活板: {e}");
        return 2;
    }

    // Test-only: an unlocked writer (an inner loop's in-place ACK) landing
    // between the read and the replace.
    if let Some(injected) =
        std::env::var_os("OLP_BOARD_ARCHIVE_TEST_CONCURRENT_EDIT").filter(|v| !v.is_empty())
    {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(board_path) {
            let _ = file.write_all(injected.to_string_lossy().as_bytes());
        }
    }
    if before.is_none()
        || stat_key(board_path) != before
        || std::fs::read(board_path).map_or(true, |current| current != text.as_bytes())
    {
        eprintln!("{PROG}: 归档期间板被改动,未替换黑板。重跑会核对已归档正文，保留变更过的版本。");
        return 4;
    }
    if let Err(code) = super::duty::gate(PROG) {
        return code;
    }
    let guard = || {
        protection
            .recheck(args.protect.as_deref())
            .map_err(|why| super::ops::Fault(4, why))?;
        let bytes = std::fs::read(&archive)?;
        if bytes.len() != old.len() + head.len() + to_append.len()
            || !bytes.starts_with(old.as_bytes())
            || !bytes[old.len()..].starts_with(head.as_bytes())
            || !bytes.ends_with(to_append.as_bytes())
        {
            return super::ops::fail(4, "归档文件内容已改变，保留活板");
        }
        Ok(())
    };
    if let Err(super::ops::Fault(rc, why)) =
        journal.publish(start, new_board.as_bytes(), &archive, guard)
    {
        eprintln!("{PROG}: {why}");
        return rc;
    }
    if args.json {
        let Ok(end) = boundary(board_path, new_board.as_bytes(), journal.generation) else {
            eprintln!("{PROG}: 已替换黑板但无法确认文件身份，请暂停读者并核对");
            return 4;
        };
        report["phase"] = json!(journal.phase());
        report["changed"] = json!(true);
        report["after"] = json!(end);
        println!("{report}");
        return 0;
    }
    for (i, number) in &targets {
        println!("archived #{number} {}", title(*i));
    }
    println!(
        "{PROG}: {} 个条目已归档到 {}",
        targets.len() + messages.len(),
        archive.display()
    );
    eprintln!("{PROG}: 板的行数已变少，请核对旧版观测哨和文件偏移。");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_replay_catches_a_lost_event_key_or_question_but_ignores_line_numbers() {
        let original = "### 1. task\nunit: u\nlong prose\n> 单元(u)·进度(#1): claimed\n<!-- olp-key: work n=1 -->\n> 单元(u)·- MCP(ask_outer) ask: id=q1 question=waiting\n";
        let short = original.replace("long prose\n", "");
        assert!(same_reading(board::scan(original), original, &short));
        for change in ["unit: u", "进度", "olp-key", "ask: id=q1"] {
            assert!(
                !same_reading(
                    board::scan(original),
                    original,
                    &short.replace(change, "removed")
                ),
                "{change}"
            );
        }
    }
}
