//! Explicit inputs for a verifiable import. Archive names found in the
//! Markdown are identifiers only. They never authorize opening a path.
use super::{ACTOR, Draft, Plan, board, key_marker};
use crate::olp::ops::digest;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Options {
    pub lossless: bool,
    pub paths: Vec<String>,
    pub body: BTreeSet<usize>,
    pub section: BTreeSet<usize>,
    pub expected: Option<String>,
}

impl Options {
    /// Preserve line numbers while quoting only the subheadings selected
    /// by the operator. Never reinterpret a numbered card or a section switch.
    pub fn headings(&self, text: &str, errors: &mut Vec<String>) -> String {
        let mut owner = None;
        let mut applied = BTreeSet::new();
        for (line, heading) in board::active_lines(text) {
            if !heading.starts_with("## ") && !heading.starts_with("### ") {
                continue;
            }
            if heading.starts_with(crate::olp::notes::PREFIX) {
                owner = None;
                continue;
            }
            if let Some((n, _)) = board::heading(heading) {
                owner = Some(n);
            } else if ["## Active", "## Historical record"]
                .iter()
                .any(|s| heading.trim().eq_ignore_ascii_case(s))
            {
                owner = None;
            } else if let Some(n) = owner {
                if self.body.contains(&line) && !self.section.contains(&line) {
                    applied.insert(line);
                } else {
                    if !self.section.contains(&line) || self.body.contains(&line) {
                        errors.push(format!("第 {line} 行可能是 #{n} 的子标题，须指定 --body-heading {line} 或 --section-heading {line}"));
                    } else {
                        applied.insert(line);
                    }
                    owner = None;
                }
            }
        }
        for n in self.body.union(&self.section) {
            if !applied.contains(n) {
                errors.push(format!("第 {n} 行不是可确认的卡内子标题"));
            }
        }
        let mut view = String::with_capacity(text.len());
        for (i, line) in text.split_inclusive('\n').enumerate() {
            if applied.contains(&(i + 1)) && self.body.contains(&(i + 1)) {
                view.push('\\');
            }
            view.push_str(line);
        }
        view
    }
}

#[derive(Default)]
pub(super) struct Sources {
    files: BTreeMap<PathBuf, String>,
    pub archives: Vec<Value>,
}

impl Sources {
    pub fn new(board_path: &str, text: &str) -> Self {
        let mut s = Self::default();
        s.files.insert(board_path.into(), digest(text.as_bytes()));
        s
    }
    pub fn changed(&self) -> Option<&Path> {
        self.files
            .iter()
            .find(|(path, expected)| {
                std::fs::read(path).map_or(true, |data| digest(&data) != **expected)
            })
            .map(|(path, _)| path.as_path())
    }

    pub fn attach(
        &mut self,
        options: &Options,
        original: &str,
        plan: &mut Plan,
        errors: &mut Vec<String>,
    ) {
        let mut expected = BTreeMap::<String, BTreeSet<u64>>::new();
        let mut note_files = BTreeMap::<String, BTreeSet<String>>::new();
        let mut owners = BTreeMap::new();
        for d in &plan.drafts {
            if let Some(k) = &d.key {
                owners.insert(k.clone(), d.card.or_else(|| d.data["source_card"].as_u64()));
            }
            if let (Some(name), Some(key)) = (d.data["note_archive"].as_str(), d.key.as_ref()) {
                expected.entry(name.to_owned()).or_default();
                note_files
                    .entry(name.into())
                    .or_default()
                    .insert(key.clone());
            }
            if d.kind == "archived" {
                let name = d.data["text"]
                    .as_str()
                    .and_then(|line| line.strip_prefix(board::ARCHIVED_MARK))
                    .and_then(|s| s.strip_suffix(" -->"))
                    .filter(|s| {
                        !s.is_empty()
                            && Path::new(s).file_name().and_then(|n| n.to_str()) == Some(s)
                    });
                match (name, d.card) {
                    (Some(name), Some(n)) => {
                        expected.entry(name.to_string()).or_default().insert(n);
                    }
                    _ => errors.push(format!("第 {} 行归档桩格式无效", d.data["line"])),
                }
            }
        }
        let board_hash = digest(original.as_bytes());
        plan.drafts.push(Draft{kind:"source_snapshot".into(),actor:ACTOR.into(),
            data:json!({"source_sha256":board_hash,"raw":original,"body_headings":options.body,"section_headings":options.section}),
            ..Default::default()});
        for path in &options.paths {
            let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) else {
                errors.push("归档文件名无效".into());
                continue;
            };
            let Some(cards) = expected.remove(name) else {
                errors.push(format!("归档 {name} 未被引用或重复指定"));
                continue;
            };
            let raw = match std::fs::read_to_string(path) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(format!("读不了归档 {name}: {e}"));
                    continue;
                }
            };
            let hash = digest(raw.as_bytes());
            self.files.insert(path.into(), hash.clone());
            let mut revisions = BTreeMap::<u64, usize>::new();
            let mut needed = note_files.remove(name).unwrap_or_default();
            let count = needed.len();
            let markers = markers(&raw, name, errors);
            let mut replay = String::new();
            for (i, m) in markers.iter().enumerate() {
                let end = markers.get(i + 1).map_or(raw.len(), |n| n.start);
                let record = &raw[if i == 0 { 0 } else { m.start }..end];
                let body = &raw[m.body..end];
                if let Some(key) = m.id.strip_prefix("note:") {
                    let parsed = crate::olp::notes::scan(body);
                    let note = parsed
                        .as_ref()
                        .ok()
                        .filter(|v| v.len() == 1)
                        .and_then(|v| v.get(&1));
                    let live = plan
                        .drafts
                        .iter_mut()
                        .find(|d| d.kind == "message" && d.key.as_deref() == Some(key));
                    let (Some(note), Some(live)) = (note, live) else {
                        errors.push(format!("归档 {name} 第 {} 行消息不匹配", m.line));
                        continue;
                    };
                    if note.text.is_none()
                        || !needed.remove(key)
                        || note.header != live.data["note_header"]
                        || !body
                            .lines()
                            .skip(note.end)
                            .all(|line| line.trim().is_empty())
                    {
                        errors.push(format!("归档 {name} 第 {} 行消息与桩不符", m.line));
                        continue;
                    }
                    live.data["text"] = json!(note.text);
                    live.data["source_sha256"] = json!(hash);
                    replay.push_str(record);
                    plan.drafts.push(Draft{kind:"archive_snapshot".into(),actor:ACTOR.into(),
                        data:json!({"source_ts":m.time,"source_key":key,"message_card":note.card,
                            "source_line":m.line,"source_name":name,"source_sha256":hash,"raw":record}),..Default::default()});
                    continue;
                }
                let Ok(n) = m.id.parse::<u64>() else {
                    errors.push(format!("归档 {name} 第 {} 行编号无效", m.line));
                    continue;
                };
                if !cards.contains(&n) {
                    errors.push(format!(
                        "归档 {name} 第 {} 行 #{n} 缺少匹配的活板归档桩",
                        m.line
                    ));
                    continue;
                }
                let Some(open) = plan
                    .drafts
                    .iter()
                    .find(|d| d.card == Some(n) && d.kind == "dispatched")
                else {
                    errors.push(format!("归档 {name} 缺少 #{n} 的编号记录"));
                    continue;
                };
                let scan = board::scan(body);
                if !body.ends_with('\n')
                    || scan.entries.len() != 1
                    || scan.entries.get(&n).is_none_or(|entry| {
                        entry.line != 1
                            || entry.title != open.data["title"].as_str().unwrap_or_default()
                            || entry.unit != open.unit
                    })
                {
                    errors.push(format!(
                        "归档 {name} 第 {} 行的 #{n} 正文不完整或与桩不符",
                        m.line
                    ));
                    continue;
                }
                let revision = revisions.entry(n).or_default();
                *revision += 1;
                let mut keys = BTreeSet::new();
                for (offset, line) in board::markdown_lines(board::lines(body)) {
                    if !line.starts_with("<!-- olp-key:") {
                        continue;
                    }
                    let Some((key, claimed)) = key_marker(line) else {
                        errors.push(format!("归档 {name} 第 {} 行键无效", m.line + offset));
                        continue;
                    };
                    if !keys.insert(key)
                        || claimed.is_some_and(|id| id != n)
                        || owners.get(key).is_some_and(|id| *id != Some(n))
                    {
                        errors.push(format!("归档 {name} 的键 {key} 不能唯一对应 #{n}"));
                        continue;
                    }
                    if owners.insert(key.into(), Some(n)).is_none() {
                        if claimed.is_some() {
                            let Some(open) = plan
                                .drafts
                                .iter_mut()
                                .find(|d| d.kind == "dispatched" && d.card == Some(n))
                            else {
                                continue;
                            };
                            if open.key.is_some() {
                                errors.push(format!("归档 {name} 的 #{n} 有冲突的派单键"));
                            } else {
                                open.key = Some(key.to_owned());
                            }
                        } else {
                            plan.drafts.push(Draft{kind:"archive_key".into(),key:Some(key.into()),actor:ACTOR.into(),
                                data:json!({"source_card":n,"source_ts":m.time,"source_sha256":hash,"source_line":m.line+offset}),
                                ..Default::default()});
                        }
                    }
                }
                // These records have no lifecycle card, signed line, or
                // executable actor. Only historical lookup follows source_card.
                let d = Draft {
                    kind: "archive_snapshot".into(),
                    actor: ACTOR.into(),
                    data: json!({"source_card":n,"source_ts":m.time,"source_sha256":hash,"source_name":name,
                        "source_line":m.line,"revision":*revision,"raw":record,"body_sha256":digest(body.as_bytes()),"keys":keys}),
                    ..Default::default()
                };
                replay.push_str(d.data["raw"].as_str().unwrap_or_default());
                plan.drafts.push(d);
            }
            if !needed.is_empty() {
                errors.push(format!("归档 {name} 缺少 {} 条独立消息", needed.len()));
            }
            if digest(replay.as_bytes()) != hash {
                errors.push(format!("归档 {name} 不能完整回放"));
            }
            for n in &cards {
                if !revisions.contains_key(n) {
                    errors.push(format!("归档 {name} 缺少 #{n} 的正文"));
                }
            }
            self.archives
                .push(json!({"name":name,"sha256":hash,"revisions":revisions,"messages":count,"bytes":raw.len()}));
        }
        for name in expected.keys() {
            errors.push(format!("尚未显式指定归档 --archive {name}"));
        }
    }
}

struct Marker<'a> {
    line: usize,
    start: usize,
    body: usize,
    time: &'a str,
    id: &'a str,
}

fn markers<'a>(text: &'a str, name: &str, errors: &mut Vec<String>) -> Vec<Marker<'a>> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut fence = board::Fence::default();
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\n', '\r']);
        let body = start + raw.len();
        if fence.visible(line) && line.starts_with("<!-- olp-archived-entry:") {
            let parsed = line
                .strip_prefix("<!-- olp-archived-entry: ")
                .and_then(|s| s.strip_suffix(" -->"))
                .and_then(|s| s.split_once(" at "))
                .and_then(|(n, time)| {
                    chrono::DateTime::parse_from_rfc3339(time).ok()?;
                    Some((n, time))
                });
            if let Some((id, time)) = parsed {
                result.push(Marker {
                    line: i + 1,
                    start,
                    body,
                    time,
                    id,
                });
            } else {
                errors.push(format!("归档 {name} 第 {} 行标记或时间无效", i + 1));
            }
        }
        start = body;
    }
    if fence.open() {
        errors.push(format!("归档 {name} 围栏未闭合"));
    }
    result
}
