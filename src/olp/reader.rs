//! Durable pull readers. Reading a page never acknowledges it. Receipts bind
//! the registration, previous watermark, and an actual boundary in this store.
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::log::Log;
use super::ops::{self, Fault, Result, fail};
use super::transaction::{Boundary, Journal, Reader, boundary};

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Action {
    Register,
    Status,
    Tail,
    Ack,
    Pause,
    Resume,
    Unregister,
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop reader",
    about = "注册读者，按页读取并显式确认。Markdown 换代前暂停，换代后逐个确认。"
)]
struct Args {
    action: Action,
    /// A Markdown board or an existing log directory.
    path: PathBuf,
    /// Unique local reader name. Omit only for status.
    name: Option<String>,
    /// Number of events or complete lines to return.
    #[arg(long, default_value_t = 100)]
    limit: usize,
    /// JSON receipt from tail or the resume_receipt in status. '-' reads stdin.
    #[arg(long)]
    receipt: Option<String>,
    /// Required to unregister an existing reader.
    #[arg(long)]
    registration: Option<String>,
    #[arg(long)]
    json: bool,
}

impl Args {
    fn writes(&self) -> bool {
        !matches!(self.action, Action::Status | Action::Tail)
    }
    fn id(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    fn proof<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        let raw = self
            .receipt
            .as_deref()
            .ok_or_else(|| Fault(2, "缺少 --receipt".into()))?;
        let value: Value = if raw == "-" {
            serde_json::from_reader(std::io::stdin().lock().take(16 * 1024 * 1024))?
        } else {
            serde_json::from_str(raw)?
        };
        Ok(serde_json::from_value(
            value.get("receipt").cloned().unwrap_or(value),
        )?)
    }
    fn verify_removal(&self, actual: &str) -> Result<()> {
        if self.registration.as_deref() != Some(actual) {
            return fail(5, "读者注册号不符，未注销");
        }
        Ok(())
    }
}

pub(super) fn new_registration(id: &str) -> String {
    ops::digest(
        format!(
            "{id}:{}:{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        )
        .as_bytes(),
    )
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Offset {
    registration: String,
    log_id: Option<String>,
    seq: u64,
    cursor: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Registry {
    readers: BTreeMap<String, Offset>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogReceipt {
    registration: String,
    from: u64,
    seq: u64,
    cursor: Option<String>,
    log_id: Option<String>,
}

fn registry(dir: &Path) -> PathBuf {
    dir.join("readers.json")
}

fn check(offset: &Offset, page: &super::log::HistoryPage) -> Result<()> {
    if offset.cursor != page.anchor
        || (offset.log_id.is_some() && offset.log_id != page.log_id)
        || offset.cursor.is_some() != (offset.seq > 0)
        || (offset.seq > 0 && offset.log_id.is_none())
    {
        return fail(4, "日志已更换或读者游标摘要失配，保留进度");
    }
    Ok(())
}

fn events(a: &Args, dir: &Path) -> Result<Value> {
    if matches!(a.action, Action::Pause | Action::Resume) {
        return fail(2, "JSONL 读者按序号续读，无需暂停换代");
    }
    let file = registry(dir);
    let _lock = a.writes().then(|| super::append::lock(&file)).transpose()?;
    let mut all = ops::read::<Registry>(&file)?.unwrap_or_default();
    let log = Log::at(dir);
    let id = a.id();
    if a.action == Action::Status {
        let (_, _, head) = log.snapshot()?;
        let mut states = BTreeMap::new();
        for (name, o) in &all.readers {
            if id.is_empty() || name == id {
                let page = log.page(o.seq, 1, |_| false)?;
                check(o, &page)?;
                states.insert(name,json!({"registration":o.registration,"seq":o.seq,"lag":page.head_seq-o.seq,"head_seq":page.head_seq,"log_id":page.log_id}));
            }
        }
        if !id.is_empty() && states.is_empty() {
            return fail(1, "没有注册该读者");
        }
        return Ok(json!({"readers":states,"head_seq":head}));
    }
    if a.action == Action::Register {
        if all.readers.contains_key(id) {
            return fail(5, "读者已经注册，不重置进度");
        }
        let registration = new_registration(id);
        let page = log.page(0, 1, |_| false)?;
        let offset = Offset {
            registration: registration.clone(),
            log_id: page.log_id,
            seq: 0,
            cursor: None,
        };
        all.readers.insert(id.to_owned(), offset);
        ops::save(&file, &all)?;
        return Ok(json!({"registration":registration,"seq":0,"name":id}));
    }
    let o = all
        .readers
        .get_mut(id)
        .ok_or_else(|| Fault(1, "没有注册该读者".into()))?;
    if a.action == Action::Unregister {
        a.verify_removal(&o.registration)?;
        all.readers.remove(id);
        ops::save(&file, &all)?;
        return Ok(json!({"removed":id}));
    }
    if a.action == Action::Tail {
        let page = log.page(o.seq, a.limit, |_| true)?;
        check(o, &page)?;
        let receipt = LogReceipt {
            registration: o.registration.clone(),
            from: o.seq,
            seq: page.next_seq,
            cursor: page.next_cursor.clone(),
            log_id: page.log_id.clone(),
        };
        let mut value = serde_json::to_value(page)?;
        value["receipt"] = json!(receipt);
        return Ok(value);
    }
    let r = a.proof::<LogReceipt>()?;
    if r.registration != o.registration
        || r.from != o.seq
        || r.seq < o.seq
        || r.seq - o.seq > 10_000
    {
        return fail(5, "过期或不连续的确认，未推进读者");
    }
    // Validate both ends on one stable snapshot, including already retired segments.
    let page = log.page(o.seq, (r.seq - o.seq).max(1) as usize, |e| e.seq <= r.seq)?;
    check(o, &page)?;
    if r.seq > page.head_seq
        || r.log_id != page.log_id
        || r.cursor != log.cursor(&page.events, r.seq)?
    {
        return fail(4, "确认与日志不符，未推进读者");
    }
    o.seq = r.seq;
    o.cursor = r.cursor;
    o.log_id = r.log_id;
    ops::save(&file, &all)?;
    Ok(json!({"name":id,"seq":r.seq,"lag":page.head_seq-r.seq}))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BoardReceipt {
    registration: String,
    from: usize,
    boundary: Boundary,
}

fn prefix(full: &Boundary, data: &[u8], end: usize) -> Result<Boundary> {
    if end > full.end_byte || (end != 0 && data[end - 1] != b'\n') {
        return fail(4, "不是完整行边界");
    }
    let mut out = full.clone();
    out.bytes = end;
    out.end_byte = end;
    out.end_line = data[..end].iter().filter(|b| **b == b'\n').count();
    out.prefix_sha256 = ops::digest(&data[..end]);
    out.sha256.clone_from(&out.prefix_sha256);
    Ok(out)
}

fn resume_receipt(r: &Reader) -> Option<BoardReceipt> {
    if !r.paused {
        return None;
    }
    let cursor = r.cursor.as_ref()?;
    Some(BoardReceipt {
        registration: r.registration.clone(),
        from: cursor.end_byte,
        boundary: r.pending.as_ref().unwrap_or(cursor).clone(),
    })
}

fn board(a: &Args, path: &Path) -> Result<Value> {
    let _lock = a.writes().then(|| super::append::lock(path)).transpose()?;
    let mut j = Journal::read(path)?;
    if j.phase() == "PREPARED" {
        return fail(5, "归档未决，请先运行 board recover");
    }
    let data = std::fs::read(path)?;
    let full = boundary(path, &data, j.generation)?;
    let id = a.id();
    let check_prefix = |r: &Reader| -> Result<usize> {
        // A direct Markdown writer can append while the last reader is paused.
        // Only the committed prefix can be acknowledged by this receipt.
        if let Some(c) = r.pending.as_ref().or(r.cursor.as_ref()) {
            if prefix(&full, &data, c.end_byte)? != *c {
                return fail(4, "已确认内容或文件身份改变，停止推进读者");
            }
            Ok(c.end_byte)
        } else {
            Ok(0)
        }
    };
    if a.action == Action::Status {
        let mut states = BTreeMap::new();
        for (name, r) in &j.readers {
            if id.is_empty() || name == id {
                let at = check_prefix(r)?;
                let mut state = json!(r);
                state["lag_bytes"] = json!(full.end_byte - at);
                state["resume_receipt"] = json!(resume_receipt(r));
                states.insert(name, state);
            }
        }
        if !id.is_empty() && states.is_empty() {
            return fail(1, "没有注册该读者");
        }
        return Ok(json!({"boundary":full,"readers":states}));
    }
    if a.action == Action::Register {
        j.writable()?;
        if j.readers.contains_key(id) {
            return fail(5, "读者已经注册，不重置进度");
        }
        let registration = new_registration(id);
        j.readers.insert(
            id.to_owned(),
            Reader {
                registration: registration.clone(),
                cursor: Some(prefix(&full, &data, 0)?),
                ..Reader::default()
            },
        );
        j.save()?;
        return Ok(json!({"name":id,"registration":registration,"generation":j.generation}));
    }
    let r = j
        .readers
        .get_mut(id)
        .ok_or_else(|| Fault(1, "没有注册该读者".into()))?;
    if a.action == Action::Unregister {
        a.verify_removal(&r.registration)?;
        if r.paused {
            return fail(5, "请确认换代后再注销");
        }
        j.readers.remove(id);
        j.save()?;
        return Ok(json!({"removed":id}));
    }
    let start = check_prefix(r)?;
    if a.action == Action::Resume {
        let receipt = a.proof::<BoardReceipt>()?;
        if resume_receipt(r).as_ref() != Some(&receipt) {
            return fail(5, "换代回执与待确认边界不符");
        }
        r.cursor = Some(receipt.boundary);
        r.paused = false;
        r.pending = None;
    } else if r.paused {
        return fail(5, "读者已暂停，请先确认边界再恢复");
    } else if a.action == Action::Tail {
        let chunk = &data[start..full.end_byte];
        let end = chunk
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .nth(a.limit - 1)
            .map_or(full.end_byte, |(i, _)| start + i + 1);
        let receipt = BoardReceipt {
            registration: r.registration.clone(),
            from: start,
            boundary: prefix(&full, &data, end)?,
        };
        let text = std::str::from_utf8(&data[start..end]).map_err(|e| Fault(4, e.to_string()))?;
        return Ok(json!({"text":text,"has_more":end<full.end_byte,"receipt":receipt}));
    } else {
        let receipt = a.proof::<BoardReceipt>()?;
        let mark = receipt.boundary;
        if receipt.registration != r.registration
            || receipt.from != start
            || mark.end_byte < start
            || mark != prefix(&full, &data, mark.end_byte)?
        {
            return fail(5, "回执过期或未绑定当前文件，保留原游标");
        }
        if a.action == Action::Pause {
            if mark != full {
                return fail(5, "暂停前需要消费到完整 EOF");
            }
            r.paused = true;
        }
        r.cursor = Some(mark);
    }
    let output =
        json!({"name":id,"cursor":r.cursor,"paused":r.paused,"resume_receipt":resume_receipt(r)});
    j.save()?;
    Ok(output)
}

pub fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Args| {
        if args.id().is_empty() && args.action != Action::Status
            || args.name.as_ref().is_some_and(|n| !ops::valid_name(n))
            || !(1..=10_000).contains(&args.limit)
            || args.receipt.is_some()
                != matches!(args.action, Action::Ack | Action::Pause | Action::Resume)
            || args.registration.is_some() != (args.action == Action::Unregister)
        {
            return fail(2, "请检查读者名、--limit、--receipt 或 --registration");
        }
        let path = args.path.canonicalize()?;
        if path.is_dir() {
            events(&args, &path)
        } else {
            board(&args, &super::append::write_path(&path)?)
        }
    })
}

/// Verify every registered watermark in one anchored pass. Expose lag,
/// never bearer receipts or registration handles, on the dashboard.
pub(super) fn health(dir: &Path) -> Result<Value> {
    use std::collections::BTreeSet;
    let all = ops::read::<Registry>(&registry(dir))?.unwrap_or_default();
    let positions: BTreeSet<_> = all.readers.values().map(|r| r.seq).collect();
    let mut by_reader = BTreeMap::new();
    let mut head_seq = None;
    if let Some(&start) = positions.first() {
        // A reader can acknowledge an append after the storage snapshot.
        // Verify and measure against the same page that supplied the marks.
        let page = Log::at(dir).page(start, positions.len(), |e| positions.contains(&e.seq))?;
        head_seq = Some(page.head_seq);
        let origin = page.log_id.as_deref().unwrap_or_default();
        let mut marks: BTreeMap<_, _> = page
            .events
            .iter()
            .map(|e| (e.seq, Some(super::log::fingerprint(e, origin))))
            .collect();
        marks.insert(start, page.anchor);
        for (name, o) in all.readers {
            if !ops::valid_name(&name)
                || o.seq > page.head_seq
                || (o.seq > 0 && o.log_id.is_none())
                || (o.log_id.is_some() && o.log_id != page.log_id)
                || marks.get(&o.seq) != Some(&o.cursor)
                || (o.seq > 0) != o.cursor.is_some()
            {
                return fail(4, "读者进度无法核对");
            }
            by_reader.insert(name, page.head_seq - o.seq);
        }
    }
    Ok(
        json!({"valid":true,"head_seq":head_seq,"count":by_reader.len(),"max_lag":by_reader.values().max().copied().unwrap_or(0),"lag":by_reader}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::olp::log::Draft;
    use clap::Parser;

    #[test]
    fn reader_health_uses_the_history_page_even_if_ack_passes_the_storage_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let log = Log::at(dir);
        let append = || {
            log.append(Draft {
                kind: "note".into(),
                ..Draft::default()
            })
            .unwrap()
        };
        let run = |args: &[&str]| events(&Args::parse_from(args), dir).unwrap();
        append();
        for id in ["slow", "fast"] {
            run(&["reader", "register", "log", id]);
        }
        // Deterministically interleave append and ack between the two monitoring reads.
        let (_, _, old_head) = log.snapshot().unwrap();
        append();
        let page = run(&["reader", "tail", "log", "fast"]);
        let ack = run(&[
            "reader",
            "ack",
            "log",
            "fast",
            "--receipt",
            &page.to_string(),
        ]);
        assert_eq!(ack["seq"], old_head + 1);
        let report = health(dir).unwrap();
        assert_eq!(report["valid"], true);
        assert_eq!(report["head_seq"], old_head + 1);
        assert_eq!(report["lag"], json!({"slow":2, "fast":0}));
        assert_eq!(report["max_lag"], 2);
        let mut data = ops::read::<Registry>(&registry(dir)).unwrap().unwrap();
        data.readers.get_mut("fast").unwrap().seq += 1;
        ops::save(&registry(dir), &data).unwrap();
        assert_eq!(health(dir).unwrap_err().0, 4);
    }
}
