//! `octoscode olp board import` — a Markdown board into a new event log.
//! One-time: the board is read by the same rules the inbox uses, and what
//! it holds becomes events in the order of the lines they came from, so the
//! log classifies every card the way the board did.

mod sources;
use super::ops::digest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::json;

use super::board::{self, Ack, EventKind};
use super::log::{AppendError, Draft, Event, Log};

/// What an import would write, and what it leaves behind.
pub struct Plan {
    pub drafts: Vec<Draft>,
    pub cards: usize,
    /// Lines the log has no place for (verdicts about cards the board does
    /// not have, duplicate numbers).
    pub left_out: Vec<String>,
}

const ACTOR: &str = super::render::IMPORT_ACTOR;

/// Only explicit timestamps with a timezone are event times. A date in a
/// title or a time of day alone is not enough to determine an instant.
pub(super) fn source_time(line: &str) -> Option<String> {
    let time = if let Some((_, suffix)) = line.rsplit_once(" <!-- olp-ts: ") {
        suffix.strip_suffix(" -->")?
    } else if line.starts_with("### ") {
        line.split_once('(')?.1.split_once(',')?.0
    } else {
        let signed = board::strip_quote(line);
        signed
            .split_once("·- ")
            .map_or(signed, |(_, detail)| detail)
            .split_whitespace()
            .next()?
    };
    chrono::DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|v| v.to_rfc3339())
}

pub(super) fn key_marker(line: &str) -> Option<(&str, Option<u64>)> {
    let body = line.strip_prefix("<!-- olp-key: ")?.strip_suffix(" -->")?;
    let (key, n) = if let Some((key, _)) = body.split_once(" n=") {
        (key, Some(super::archive::numbered_key(line)?.parse().ok()?))
    } else {
        (body, None)
    };
    super::append::valid_key(key).then_some((key, n))
}

#[derive(Default)]
struct Metadata {
    key: Option<String>,
    pane: Option<String>,
    verify_of: Option<u64>,
    resource: Option<super::protect::Binding>,
    avoid: Vec<String>,
}

pub fn plan(text: &str) -> Plan {
    let mut scan = board::scan(text);
    let bodies = board::entry_bodies(text);
    let raw: Vec<&str> = board::lines(text).map(|(_, line)| line).collect();
    let mut lines: Vec<(usize, Draft)> = Vec::new();
    let draft = |kind: &str, card: Option<u64>, unit: Option<String>, line: usize| {
        let original = raw.get(line.wrapping_sub(1)).copied().unwrap_or("");
        Draft {
            kind: kind.to_string(),
            card,
            actor: ACTOR.to_string(),
            unit,
            key: None,
            // Where it came from, and the line as written (a rendered view
            // repeats it when it stood outside every card).
            data: json!({ "line": line, "text": original, "source_ts": source_time(original) }),
        }
    };
    let with = |mut d: Draft, fields: serde_json::Value| {
        if let (Some(data), Some(extra)) = (d.data.as_object_mut(), fields.as_object()) {
            data.extend(extra.clone());
        }
        d
    };
    let notes = super::notes::scan(text).unwrap_or_else(|why| {
        scan.warnings.push(why);
        BTreeMap::new()
    });
    let mut note_lines = BTreeSet::new();
    for note in notes.values() {
        note_lines.extend(note.start..=note.end);
        let mut d = draft("message", None, None, note.start);
        d.key = Some(note.key.clone());
        d.data = json!({"line":note.start,"source_ts":note.written,"text":note.text,
            "message_card":note.card,"note_header":note.header,"note_archive":note.archive});
        if note.card.is_some_and(|n| !scan.entries.contains_key(&n)) {
            scan.warnings
                .push(format!("第 {} 行消息指向未知卡号", note.start));
        }
        lines.push((note.start, d));
    }
    let mut metadata = BTreeMap::<u64, Metadata>::new();
    let mut owner = None;
    let mut used_keys = BTreeSet::new();
    let mut standalone = BTreeSet::new();
    let mut unnumbered = Vec::new();
    let mut active = !raw
        .iter()
        .any(|line| line.trim().eq_ignore_ascii_case("## Active"));
    for (no, line) in board::active_lines(text) {
        if note_lines.contains(&no) {
            owner = None;
            continue;
        }
        if line.starts_with("## ") || line.starts_with("### ") {
            active |= line.trim().eq_ignore_ascii_case("## Active");
            owner = board::heading(line)
                .map(|(n, _)| n)
                .filter(|n| scan.entries.get(n).is_some_and(|e| e.line == no));
            if owner.is_some() || line.trim().eq_ignore_ascii_case("## Active") {
                continue;
            }
        }
        if let Some((key, card)) = key_marker(line) {
            if !used_keys.insert(key.to_string()) {
                scan.warnings
                    .push(format!("第 {no} 行重复的 olp-key {key}"));
                continue;
            }
            if let Some(n) = card {
                let meta = metadata.entry(n).or_default();
                if owner != Some(n) || meta.key.is_some() {
                    scan.warnings
                        .push(format!("第 {no} 行的键 {key} 不能唯一绑定 #{n}"));
                    continue;
                }
                meta.key = Some(key.to_owned());
                if let Some(previous) = no.checked_sub(2).and_then(|i| raw.get(i)) {
                    if super::archive::dispatch_mark(previous).and_then(|id| id.parse().ok())
                        == Some(n)
                    {
                        meta.pane = previous
                            .split_once(" pane=")
                            .and_then(|(_, s)| s.strip_suffix(" -->"))
                            .filter(|s| *s != "-")
                            .map(str::to_owned);
                    }
                }
            } else {
                unnumbered.push((no, key, owner));
            }
            continue;
        }
        if line.starts_with("<!-- olp-key:") {
            scan.warnings.push(format!("第 {no} 行 olp-key 格式无效"));
        }
        if let Some(n) = owner {
            let meta = metadata.entry(n).or_default();
            if let Some(value) = line.strip_prefix("verify-of:") {
                meta.verify_of = value.trim().strip_prefix('#').and_then(|n| n.parse().ok());
                if meta.verify_of.is_none() {
                    scan.warnings.push(format!("第 {no} 行 verify-of 格式无效"));
                }
            } else if let Some(value) = line.strip_prefix("resource:") {
                let binding = super::protect::Binding::parse(value);
                if binding.is_none() || meta.resource.is_some() {
                    scan.warnings
                        .push(format!("第 {no} 行 resource 格式错误或重复"));
                } else {
                    meta.resource = binding;
                }
            } else if let Some(value) = line.strip_prefix("avoid:") {
                meta.avoid.push(value.trim().to_owned());
            }
        } else if active && !line.trim().is_empty() && !line.starts_with("# ") {
            standalone.insert(no);
        }
    }
    for (number, entry) in &scan.entries {
        let meta = metadata.remove(number).unwrap_or_default();
        let mut dispatched = draft("dispatched", Some(*number), entry.unit.clone(), entry.line);
        dispatched.key = meta.key;
        if let Some(pane) = meta.pane {
            dispatched.data["pane"] = json!(pane);
        }
        if let Some(resource) = meta.resource {
            dispatched.data["resource"] = json!(resource);
        }
        if let Some(n) = meta.verify_of {
            dispatched.data["verify_of"] = json!(n);
            if !scan.entries.contains_key(&n) {
                scan.warnings
                    .push(format!("#{number} 的回测来源 #{n} 不在板上"));
            }
        }
        if !meta.avoid.is_empty() {
            dispatched.data["avoid"] = json!(meta.avoid);
        }
        lines.push((
            entry.line,
            with(
                dispatched,
                json!({
                    "title": entry.title,
                    "span": bodies.get(&entry.line).map_or(0, |b| b.split_inclusive('\n').count()),
                    "body": bodies.get(&entry.line).cloned().unwrap_or_default(),
                    "impl": entry.implementer,
                    "review": entry.review,
                }),
            ),
        ));
        for (line, kind) in &entry.acks {
            let result = match kind {
                Ack::Done => "done",
                Ack::Wontdo => "wontdo",
                Ack::Blocked => "blocked",
            };
            let ack = draft("ack", Some(*number), None, *line);
            lines.push((*line, with(ack, json!({ "result": result }))));
        }
        if let Some(line) = entry.archive_line {
            lines.push((line, draft("archived", Some(*number), None, line)));
        }
    }
    for (number, events) in &scan.events {
        if !scan.entries.contains_key(number) {
            continue; // reported through the scan's warnings below
        }
        for event in events {
            let line = event.line;
            let d = match &event.kind {
                EventKind::Accepted => draft("accepted", Some(*number), None, line),
                EventKind::Returned => draft("returned", Some(*number), None, line),
                EventKind::Voided => draft("voided", Some(*number), None, line),
                EventKind::Snooze(text) => with(
                    draft("snoozed", Some(*number), None, line),
                    json!({ "text": text }),
                ),
                EventKind::Pushed(unit) => {
                    let mut record = draft("pushed", Some(*number), Some(unit.clone()), line);
                    if let Some(sha) = super::localpr::pushed_sha(
                        *number,
                        unit,
                        scan.entries[number].unit.as_deref(),
                        raw[line - 1],
                    ) {
                        record.data["sha"] = json!(sha);
                    } else {
                        scan.warnings.push(format!(
                            "第 {line} 行复验登记无法对应 task/{number} 或其指派单元"
                        ));
                    }
                    record
                }
                EventKind::Claimed | EventKind::Progress(_) | EventKind::Undelivered => {
                    let unit = board::signature(board::strip_quote(raw[line - 1]), "单元")
                        .map(|(u, _)| u.to_owned());
                    if unit != scan.entries[number].unit {
                        scan.warnings
                            .push(format!("第 {line} 行的进度署名单元与 #{number} 不符"));
                    }
                    let node = match event.kind {
                        EventKind::Claimed => "claimed",
                        EventKind::Progress(node) => node,
                        _ => "undelivered",
                    };
                    with(
                        draft("progress", Some(*number), unit, line),
                        json!({"node":node}),
                    )
                }
                EventKind::Dangling => continue,
            };
            lines.push((line, d));
        }
    }
    for q in board::question_lines(text) {
        let kind = match q.closes {
            None => "asked",
            Some("answer") => "answered",
            Some(_) => "timed_out",
        };
        let mut d = draft(kind, None, q.question.unit.clone(), q.question.line);
        if let Some(unit) = &q.question.unit {
            let action = q.closes.unwrap_or("ask");
            let key = format!("{unit}:question:{}:{action}", q.question.id);
            if used_keys.insert(key.clone()) {
                d.key = Some(key);
            }
        }
        lines.push((
            q.question.line,
            with(
                d,
                json!({ "id": q.question.id, "question": q.question.question }),
            ),
        ));
    }
    for (no, _) in &lines {
        standalone.remove(no);
    }
    for no in standalone {
        lines.push((no, draft("message", None, None, no)));
    }
    // The writer appends an unnumbered key immediately after a message.
    // Bind to a known event or a free-standing line when unambiguous.
    // A marker buried in a card's unstructured text cannot safely delimit
    // the task itself. Keep a pointer to its owning card for retention.
    let by_line: BTreeMap<_, _> = lines
        .iter()
        .enumerate()
        .map(|(i, (no, _))| (*no, i))
        .collect();
    for (no, key, owner) in unnumbered {
        if let Some(&i) = by_line.get(&(no - 1)) {
            let event = &mut lines[i].1;
            if event.kind != "dispatched" && event.key.is_none() {
                event.key = Some(key.to_owned());
                event.data["key_marker"] = json!(raw[no - 1]);
                continue;
            }
        }
        let mut message = draft("message", None, None, no);
        message.key = Some(key.to_owned());
        if let Some(n) = owner {
            message.data["source_card"] = json!(n);
        }
        lines.push((no, message));
    }
    lines.sort_by_key(|(line, _)| *line);
    Plan {
        drafts: lines.into_iter().map(|(_, d)| d).collect(),
        cards: scan.entries.len(),
        left_out: scan.warnings,
    }
}

/// Compare what the two readers actually decide, without writing or
/// relying on a render (which includes the original Markdown verbatim).
fn parity(text: &str, events: &[Event]) -> Vec<String> {
    let mut differences = Vec::new();
    let today = chrono::Local::now().date_naive();
    let mut before = board::scan(text);
    let mut after = super::cards::scan(events);
    let items = |scan: &mut board::Scan| json!(super::inbox::items(scan, today, |_| true));
    if items(&mut before) != items(&mut after) {
        differences.push("收件箱、单元占用或卡片状态不同".to_owned());
    }
    for (n, entry) in &before.entries {
        let lifecycle = |scan: &board::Scan| {
            scan.events
                .get(n)
                .into_iter()
                .flatten()
                .map(|ev| ev.kind.clone())
                .collect::<Vec<_>>()
        };
        if lifecycle(&before) != lifecycle(&after)
            || after.entries.get(n).is_none_or(|other| {
                entry.archive_line.is_some() != other.archive_line.is_some()
                    || !entry
                        .acks
                        .iter()
                        .map(|(_, k)| k)
                        .eq(other.acks.iter().map(|(_, k)| k))
            })
        {
            differences.push(format!("#{n} 生命周期不同"));
        }
    }
    let questions = |qs: Vec<board::Question>| {
        qs.into_iter()
            .map(|q| (q.unit, q.id, q.question))
            .collect::<Vec<_>>()
    };
    if questions(board::pending_questions(text))
        != questions(super::cards::pending_questions(events))
    {
        differences.push("待答问题不同".to_string());
    }
    if !super::localpr::import_matches(text, events) {
        differences.push("发布判词或复验提交不同".to_string());
    }
    differences
}

fn preview(drafts: &[Draft]) -> Vec<Event> {
    drafts
        .iter()
        .enumerate()
        .map(|(i, d)| Event {
            seq: i as u64 + 1,
            ts: String::new(),
            kind: d.kind.clone(),
            actor: d.actor.clone(),
            card: d.card,
            unit: d.unit.clone(),
            key: d.key.clone(),
            data: d.data.clone(),
            who: None,
        })
        .collect()
}

const USAGE: &str = "用法: octoloop board import <黑板.md> --to <日志目录> [--dry-run] [--verify-parity] [--lossless] [--archive FILE]... [--body-heading N | --section-heading N]... [--source-sha256 SHA256] [--json]";

/// `argv` is everything after `olp board import`. Exit codes: 0 imported
/// (or would be); 1 the target log already holds events, or cannot be
/// written; 2 usage; 5 verification failed; 6 the outer-duty lease is no longer valid.
pub fn run(argv: &[String]) -> i32 {
    // Events of a board written long ago: nobody here wrote them.
    super::who::speak_for(None);
    let mut options = sources::Options::default();
    let (mut verify, mut as_json) = (false, false);
    let (mut board_path, mut to, mut dry_run) = (None, None, false);
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-h" | "--help" => {
                println!(
                    "{USAGE}\n\n把一块 Markdown 黑板一次性导入成新的事件日志(JSON Lines)。\n日志里已有事件时拒绝;黑板文件不会被改动。"
                );
                return 0;
            }
            "--lossless" => options.lossless = true,
            "--archive" => {
                let Some(path) = words.next().filter(|s| !s.starts_with('-')) else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                options.paths.push(path.clone());
                options.lossless = true;
            }
            "--body-heading" | "--section-heading" => {
                let Some(n) = words
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                if word == "--body-heading" {
                    options.body.insert(n);
                } else {
                    options.section.insert(n);
                }
                options.lossless = true;
            }
            "--source-sha256" if options.expected.is_none() => {
                let Some(hash) = words
                    .next()
                    .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                options.expected = Some(hash.to_ascii_lowercase());
                verify = true;
            }
            "--dry-run" => dry_run = true,
            "--verify-parity" => verify = true,
            "--json" => as_json = true,
            "--to" => to = words.next().cloned(),
            other if other.starts_with('-') => {
                eprintln!("olp board import: 不认识的参数: {other}\n{USAGE}");
                return 2;
            }
            other if board_path.is_none() => board_path = Some(other.to_string()),
            other => {
                eprintln!("olp board import: 多余的参数: {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let (Some(board_path), Some(to)) = (board_path, to) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let bytes = match std::fs::read(&board_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("olp board import: 读不了黑板 {board_path}: {e}");
            return 2;
        }
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        eprintln!("olp board import: 原板不是 UTF-8，未写入");
        return 2;
    };
    let mut sources = sources::Sources::new(&board_path, text);
    let mut differences = Vec::new();
    verify |= options.lossless;
    let original_hash = digest(&bytes);
    if options
        .expected
        .as_ref()
        .is_some_and(|h| h != &original_hash)
    {
        differences.push("原板摘要与确认的版本不一致".into());
    }
    let normalized = options
        .lossless
        .then(|| options.headings(text, &mut differences));
    let mut plan = plan(normalized.as_deref().unwrap_or(text));
    if options.lossless {
        sources.attach(&options, text, &mut plan, &mut differences);
    }
    if verify || as_json {
        differences.extend(parity(text, &preview(&plan.drafts)));
    }
    differences.extend(plan.left_out.iter().cloned());
    let mut report = if as_json {
        json!({
            "source_sha256":original_hash,"lossless":options.lossless,
            "archives":sources.archives,"body_headings":options.body,"section_headings":options.section,
            "lifecycle_events":plan.drafts.iter().filter(|d|d.card.is_some()).count(),
            "archive_snapshots":plan.drafts.iter().filter(|d|d.kind=="archive_snapshot").count(),
            "cards":plan.cards, "events":plan.drafts.len(), "dry_run":dry_run,
            "keys":plan.drafts.iter().filter(|d| d.key.is_some()).count(),
            "unknown_timestamps":plan.drafts.iter().filter(|d|d.data["source_ts"].is_null()).count(),
            "parity":differences.is_empty(), "differences":differences,
            "written":false,
        })
    } else {
        serde_json::Value::Null
    };
    if verify && !differences.is_empty() {
        if as_json {
            println!("{report}");
        }
        eprintln!(
            "olp board import: 对账失败，未写入: {}",
            differences.join("、")
        );
        return 5;
    }
    for line in &plan.left_out {
        eprintln!("warning: 未导入:{line}");
    }
    let summary = format!("{} 张卡、{} 条事件", plan.cards, plan.drafts.len());
    if dry_run {
        if as_json {
            println!("{report}");
        } else {
            println!("dry-run:会导入 {summary} 到 {to},未写入任何文件");
        }
        return 0;
    }
    if let Err(code) = super::duty::gate("olp board import") {
        return code;
    }
    let log = Log::at(Path::new(&to));
    let drafts = plan.drafts;
    match log.append_with_floor(|existing, floor| {
        if !existing.is_empty() || floor.upto != 0 {
            return Err((1, format!("{to} 里已有事件,不重复导入")));
        }
        if let Some(path) = sources.changed() {
            return Err((5, format!("导入期间源文件发生变化: {}", path.display())));
        }
        Ok(drafts)
    }) {
        Ok(written) => {
            if verify {
                match log.read() {
                    Ok(actual) if actual == written => {}
                    _ => {
                        eprintln!("olp board import: 已写入但回读不一致，保留原板和日志供排查");
                        return 5;
                    }
                }
            }
            if as_json {
                report["written"] = json!(true);
                println!("{report}");
            } else {
                println!("已导入 {summary} 到 {to}");
            }
            0
        }
        Err(AppendError::Refused((rc, reason))) => {
            eprintln!("olp board import: {reason}");
            if as_json {
                report["error"] = json!(reason);
                println!("{report}");
            }
            rc
        }
        Err(AppendError::Log(e)) => {
            eprintln!("olp board import: {e}");
            1
        }
    }
}
