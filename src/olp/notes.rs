//! A bounded Markdown message. The heading ends the previous card; the
//! matching key ends the note. Text following that key is never consumed.
use super::ops::{self, fail};
use super::{append, board, protect};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

pub(super) const PREFIX: &str = "## olp-note ";
const STUB: &str = "<!-- olp-note-archive: ";

pub(super) struct Note {
    pub start: usize,
    pub end: usize,
    pub key: String,
    pub card: Option<u64>,
    pub written: DateTime<Utc>,
    pub digest: String,
    pub text: Option<String>,
    pub archive: Option<String>,
    pub header: String,
}

impl Note {
    pub fn stub(&self, archive: &str) -> String {
        format!(
            "{}\n{STUB}{archive} -->\n<!-- olp-key: {} -->\n",
            self.header, self.key
        )
    }
}

fn identity(key: &str, card: Option<u64>, text: &str) -> String {
    ops::digest(format!("{key}\n{}\n{text}", card.unwrap_or(0)).as_bytes())
}

fn parse(text: &str, raw: &[&str], active: &[(usize, &str)], i: usize) -> Option<Note> {
    let (start, header) = active[i];
    let words: Vec<_> = header.strip_prefix(PREFIX)?.split(' ').collect();
    let [key, time, card, hash] = words.as_slice() else {
        return None;
    };
    if !append::valid_key(key) || !protect::valid_hash(hash) {
        return None;
    }
    let written = DateTime::parse_from_rfc3339(time).ok()?.with_timezone(&Utc);
    let card = match *card {
        "-" => None,
        s => Some(s.parse::<u64>().ok().filter(|n| *n > 0)?),
    };
    let (next, line) = *active.get(i + 1)?;
    let (end, marker, body, archive) =
        if let Some(name) = line.strip_prefix(STUB).and_then(|s| s.strip_suffix(" -->")) {
            if next != start + 1
                || name.is_empty()
                || std::path::Path::new(name).file_name()?.to_str() != Some(name)
            {
                return None;
            }
            let (end, marker) = *active.get(i + 2)?;
            if end != next + 1 {
                return None;
            }
            (end, marker, None, Some(name.to_owned()))
        } else {
            if next < start + 4 {
                return None;
            }
            let body = raw.get(start + 1..next - 2)?.join("\n");
            if raw.get(start..next - 1)?.join("\n") != board::literal(&body)
                || identity(key, card, &body) != *hash
            {
                return None;
            }
            (next, line, Some(body), None)
        };
    if marker != format!("<!-- olp-key: {key} -->") || (end == raw.len() && !text.ends_with('\n')) {
        return None;
    }
    Some(Note {
        start,
        end,
        key: key.to_string(),
        card,
        written,
        digest: hash.to_string(),
        text: body,
        archive,
        header: header.to_owned(),
    })
}

pub(super) fn scan(text: &str) -> std::result::Result<BTreeMap<usize, Note>, String> {
    let mut notes = BTreeMap::new();
    if !text.contains(PREFIX) {
        return Ok(notes);
    }
    let raw: Vec<_> = text.split_terminator('\n').collect();
    let active = board::active_lines(text);
    let mut counts = BTreeMap::new();
    for (_, line) in &active {
        if let Some((key, _)) = super::import::key_marker(line) {
            *counts.entry(key).or_insert(0usize) += 1;
        }
    }
    for (i, &(no, header)) in active.iter().enumerate() {
        if !header.starts_with(PREFIX) {
            continue;
        }
        let note = parse(text, &raw, &active, i)
            .ok_or_else(|| format!("第 {no} 行消息边界、时间、键或正文摘要无效"))?;
        if counts.get(note.key.as_str()) != Some(&1) {
            return Err(format!("第 {no} 行消息键重复"));
        }
        notes.insert(no, note);
    }
    Ok(notes)
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop board note",
    about = "从 stdin 读取独立日报或交接正文，保留消息键、写入时间和可选卡号"
)]
struct Args {
    board: PathBuf,
    #[arg(long)]
    key: String,
    #[arg(long)]
    card: Option<u64>,
    #[arg(long)]
    json: bool,
}

pub fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        if !append::valid_key(&args.key) || args.card == Some(0) {
            return fail(2, "消息键或卡号无效");
        }
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        let payload = input.trim_end_matches(['\r', '\n']);
        if payload.trim().is_empty() {
            return fail(2, "消息正文不能为空");
        }
        ops::gate()?;
        let tx = append::BoardWrite::begin(&args.board).map_err(|(rc, why)| ops::Fault(rc, why))?;
        let text =
            std::str::from_utf8(&tx.bytes).map_err(|_| ops::Fault(4, "黑板不是 UTF-8".into()))?;
        let hash = identity(&args.key, args.card, payload);
        for note in scan(text).map_err(|s| ops::Fault(4, s))?.values() {
            if note.key == args.key {
                if note.digest != hash || note.card != args.card {
                    return fail(1, "消息键已绑定其他内容");
                }
                return Ok(
                    json!({"key":note.key,"created":false,"written_at":note.written,"archive":note.archive}),
                );
            }
        }
        if let Some(n) = args.card {
            if board::scan(text)
                .entries
                .get(&n)
                .is_none_or(|e| e.archive_line.is_some())
            {
                return fail(1, "消息关联的卡不存在或已归档");
            }
        }
        let when = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let card = args.card.map_or_else(|| "-".into(), |n| n.to_string());
        let entry = format!(
            "{PREFIX}{} {when} {card} {hash}\n{}\n",
            args.key,
            board::literal(payload)
        );
        let result = tx
            .append(Some(&args.key), entry.into_bytes())
            .map_err(|(rc, why)| ops::Fault(rc, why))?;
        if !matches!(result, append::Written::Plain) {
            return fail(1, "消息键与现有记录冲突");
        }
        Ok(json!({"key":args.key,"created":true,"written_at":when,"message_card":args.card}))
    })
}
