//! The event log: the default store for OctoLoop data. One directory per
//! project holds append-only JSON Lines segments (`events-000001.jsonl`,
//! …), one event per line. Everything else — card states, inboxes, unit
//! occupancy — is computed by replaying it.
//!
//! Every write reads the log, takes the directory's lock, reads what was
//! appended in between, decides, appends and syncs, so a decision ("has this message been claimed", "is this key
//! used", "what is the next card number") is made on the log as it stands.
//! Nothing here is edited by hand; people read a rendered view.
//!
//! So that the replay does not grow for ever, the log can be compacted
//! (`Log::rebase`, `olp log compact`): the events still needed are written
//! to `base.jsonl`, the segments they were read from move to `archive/`
//! byte for byte, and the log goes on in a new segment. A read is the base
//! plus what was written since; sequence numbers are never reused, so
//! after a compaction there are gaps. The archive and the segments in use
//! are together the whole history, numbered from 1 without a gap.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
mod index;
pub use index::Generation;
pub(super) use index::Lookup;

struct StagedBase {
    file: tempfile::NamedTempFile,
    index: Option<index::Staged>,
}
use sha2::{Digest, Sha256};

/// A segment is closed (and a new one started) once it reaches this size.
pub const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
const LOCK_FILE: &str = "events.lock";
/// What the last compaction kept, and where the archive ends.
const BASE_FILE: &str = "base.jsonl";
/// Where compacted segments go, byte for byte.
const ARCHIVE_DIR: &str = "archive";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// 1-based, contiguous across segments.
    pub seq: u64,
    /// UTC, RFC 3339.
    pub ts: String,
    /// What happened: `dispatched`, `claimed`, `progress`, `ack`, …
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    /// Who wrote it, e.g. `外环(hub)` or `单元(m07)`.
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Idempotency key: a second append with the same key adds nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The event's own fields. A card's text lives here as a plain string,
    /// so nothing in it can be mistaken for a machine-read line.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
    /// A person, an agent or a tool (`who.rs`); absent when it cannot be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<super::who::Who>,
}

impl Event {
    /// A message can refer to a card without being a lifecycle event.
    pub(super) fn linked_card(&self) -> Option<u64> {
        self.card
            .or_else(|| self.data["message_card"].as_u64())
            .or_else(|| self.data["source_card"].as_u64())
    }

    /// Event time for metrics and retention. An import's log timestamp is
    /// when we observed it, not evidence of when the action happened.
    pub(super) fn occurred_at(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        // A source snapshot records capture time, not a historical action.
        let ts = if self.actor == super::render::IMPORT_ACTOR && self.kind != "source_snapshot" {
            self.data["source_ts"].as_str()?
        } else {
            &self.ts
        };
        chrono::DateTime::parse_from_rfc3339(ts)
            .ok()
            .map(|at| at.with_timezone(&chrono::Utc))
    }
}

/// An event before the log gives it a sequence number and a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub kind: String,
    pub card: Option<u64>,
    pub actor: String,
    pub unit: Option<String>,
    pub key: Option<String>,
    pub data: serde_json::Value,
}

#[derive(Debug)]
pub enum LogError {
    Io(std::io::Error),
    /// A complete line that is not a valid event. Never skipped silently.
    Corrupt {
        file: PathBuf,
        line: usize,
        why: String,
    },
    /// Another writer held the lock for the whole wait.
    Busy,
    /// `Log::append` was given a key that belongs to an archived card.
    ArchivedKey {
        key: String,
        card: u64,
    },
}

impl std::fmt::Display for LogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogError::Io(e) => write!(f, "事件日志读写失败: {e}"),
            LogError::Corrupt { file, line, why } => {
                write!(f, "事件日志损坏: {} 第 {line} 行: {why}", file.display())
            }
            LogError::Busy => write!(f, "事件日志正被另一个写入者占用,等待超时"),
            LogError::ArchivedKey { key, card } => {
                write!(f, "键 {key} 属于已归档的卡 #{card},不能再经 append 写入")
            }
        }
    }
}

impl std::error::Error for LogError {}

impl From<std::io::Error> for LogError {
    fn from(e: std::io::Error) -> Self {
        LogError::Io(e)
    }
}

/// What the closure of [`Log::append_with`] can return instead of drafts.
#[derive(Debug)]
pub enum AppendError<E> {
    Log(LogError),
    /// The caller's rule refused; nothing was written.
    Refused(E),
}

/// How far a read got: the base it stands on, the segment, the bytes of
/// whole lines taken from it, how many lines that was, and the number of
/// the last event written.
#[derive(Default)]
struct Mark {
    /// The base the events were read on top of (`None`: there is none).
    base: Option<String>,
    /// The floor loaded from that base (default when there is no base).
    floor: Floor,
    /// The first segment that is not in the archive.
    first_segment: u32,
    segment: u32,
    offset: u64,
    lines: usize,
    /// The number of the last event written, kept by the base or not.
    head: u64,
}

/// A verifiable projection of one archived task. An archived void or
/// failed receipt must never be inferred to have satisfied a dependency.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskOutcome {
    pub id: String,
    pub plan_sha256: String,
    pub attempt_seq: u64,
    pub state: String,
    pub decision_seq: Option<u64>,
    pub head: Option<String>,
    pub evidence: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_job: Option<JobDecision>,
    /// Cumulative across attempts. Unit telemetry and scheduler charges
    /// have separate provenance and must never be summed into one bill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_usage: Option<super::metrics::Usage>,
}

/// A compacted decision must still be bound to the very same external run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobDecision {
    pub job_ref: String,
    pub receipt_seq: u64,
    pub push_seq: Option<u64>,
}

/// A card whose events a compaction moved to the archive. What is left of
/// it here is what a later write has to know: its number is taken, the
/// key it was opened with stands for it, and nothing more is written
/// about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gone {
    pub card: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub title: String,
    /// The key the card was opened with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Its first and its last event.
    pub first: u64,
    pub last: u64,
    /// When its last event was written.
    pub ended: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskOutcome>,
}

/// The first line of `base.jsonl`: where the archive ends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Floor {
    /// Every event up to this number is in the archive; the base keeps
    /// the ones that are still needed.
    pub upto: u64,
    /// The segment the log goes on in.
    pub segment: u32,
    /// When the base was written.
    pub made: String,
    /// The highest card number ever given out.
    pub max_card: u64,
    /// How many events the base leaves out, over all compactions.
    pub dropped: u64,
    /// First occurrence of each archived idempotency key. None denotes a
    /// pre-index base, for which retries must consult the original segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_keys: Option<std::collections::BTreeMap<String, u64>>,
    /// Stable sequence ranges for historical lookup. Old floors are one range.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generations: Vec<Generation>,
    /// The cards that are only in the archive.
    #[serde(skip)]
    pub gone: std::collections::BTreeMap<u64, Gone>,
}

impl Floor {
    fn id(&self) -> String {
        format!("{}#{}#{}", self.made, self.upto, self.dropped)
    }

    /// The archived card `key` was opened with.
    pub fn card_of_key(&self, key: &str) -> Option<u64> {
        self.gone
            .values()
            .find(|gone| gone.key.as_deref() == Some(key))
            .map(|gone| gone.card)
    }
}

/// What a compaction keeps, decided by the closure of [`Log::rebase`].
pub struct Rebase {
    /// The events that stay readable, a subset of the ones shown, in order.
    pub keep: Vec<Event>,
    /// The cards all of whose events are left out.
    pub gone: Vec<Gone>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum BaseLine {
    Floor {
        #[serde(flatten)]
        data: Floor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        integrity_sha256: Option<String>,
    },
    Gone(Gone),
    Event(Event),
}

/// Hash the canonical floor (without the checksum itself) followed by
/// every raw payload line. Older bases have no digest but still carry counts.
fn base_digest(floor: &Floor) -> Sha256 {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, floor).expect("serialize log floor to SHA-256");
    hash.update(b"\n");
    hash
}

/// A page from the contiguous archive + live stream. The cursor is the
/// fingerprint of the last acknowledged position, scoped to the log's first event.
#[derive(Default, Serialize)]
pub(super) struct HistoryPage {
    pub log_id: Option<String>,
    pub archive_upto: u64,
    pub active_generation: u64,
    pub head_seq: u64,
    pub indexed_segments: usize,
    pub next_seq: u64,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub events: Vec<Event>,
    #[serde(skip)]
    pub anchor: Option<String>,
}

pub(super) fn fingerprint(event: &Event, origin: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(origin);
    // Event fields and serde_json::Value always have a JSON representation.
    serde_json::to_writer(&mut digest, event).expect("serialize event to SHA-256");
    format!("{:x}", digest.finalize())
}

/// Point-in-time sizes of the files consulted by the active reader.
/// The archive is intentionally excluded, even during segment retirement.
#[derive(Clone, Debug, Serialize)]
pub struct Storage {
    pub head_seq: u64,
    pub active_events: u64,
    pub active_bytes: u64,
    pub base_bytes: u64,
    pub segment_bytes: u64,
    pub archive_upto: u64,
    pub active_generation: u64,
    pub archived_cards: usize,
    pub last_compaction_at: Option<String>,
    pub local_watchers: Option<usize>,
    pub subscriptions: Option<serde_json::Value>,
    pub readers: serde_json::Value,
    pub outstanding: serde_json::Value,
    pub compactions: Option<serde_json::Value>,
}

pub struct Log {
    dir: PathBuf,
    segment_bytes: u64,
    lock_wait: Duration,
}

fn segment_name(index: u32) -> String {
    format!("events-{index:06}.jsonl")
}

/// Segment indexes in `dir`, ascending.
fn segments_in(dir: &Path) -> std::io::Result<Vec<u32>> {
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let index = name
            .strip_prefix("events-")
            .and_then(|rest| rest.strip_suffix(".jsonl"))
            .filter(|digits| digits.len() >= 6 && digits.bytes().all(|c| c.is_ascii_digit()));
        if let Some(digits) = index {
            // Width 6 is a minimum. Ignoring 1000000 and later segments
            // would let a writer allocate the same sequence number twice.
            let index = digits.parse::<u32>().map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("日志分段编号超出范围: {name}"),
                )
            })?;
            if index == 0 || (digits.len() > 6 && digits.starts_with('0')) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("日志分段名称不规范: {name}"),
                ));
            }
            found.push(index);
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// Read a segment's whole lines from `offset` on: each must carry the
/// number after `head`. Returns the bytes and lines taken. A last line
/// without its newline is a write that did not finish: left out of the
/// `active` segment, an error in a closed one.
fn read_segment(
    path: &Path,
    mut file: File,
    offset: u64,
    lines_before: usize,
    active: bool,
    head: &mut u64,
    mut take: impl FnMut(Event),
) -> Result<(u64, usize), LogError> {
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let (mut bytes, mut lines) = (0u64, 0usize);
    loop {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        let corrupt = |why: String| LogError::Corrupt {
            file: path.to_path_buf(),
            line: lines_before + lines + 1,
            why,
        };
        let Some(raw_line) = buf.strip_suffix(b"\n") else {
            if active {
                break; // the torn tail of the active segment (even if mid-UTF-8)
            }
            return Err(corrupt("封存的分段以不完整的行结尾".to_string()));
        };
        let line =
            std::str::from_utf8(raw_line).map_err(|e| corrupt(format!("不是合法的 UTF-8: {e}")))?;
        let event: Event = serde_json::from_str(line).map_err(|e| corrupt(e.to_string()))?;
        let expected = head
            .checked_add(1)
            .ok_or_else(|| corrupt("序号已用尽".to_owned()))?;
        if event.seq != expected {
            return Err(corrupt(format!("序号是 {},应为 {expected}", event.seq)));
        }
        *head = event.seq;
        take(event);
        bytes += buf.len() as u64;
        lines += 1;
    }
    Ok((bytes, lines))
}

impl Log {
    /// The log in `dir` (created on first write).
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Log {
            dir: dir.into(),
            segment_bytes: SEGMENT_BYTES,
            lock_wait: Duration::from_secs(15),
        }
    }

    pub fn with_segment_bytes(mut self, bytes: u64) -> Self {
        self.segment_bytes = bytes;
        self
    }

    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    fn missing_base(&self) -> LogError {
        LogError::Corrupt {
            file: self.dir.join(BASE_FILE),
            line: 0,
            why: "存在归档分段但缺少压缩基线，停止读写以免复用序号".to_string(),
        }
    }

    /// Segment indexes present, ascending.
    fn segments(&self) -> std::io::Result<Vec<u32>> {
        segments_in(&self.dir)
    }

    /// The base a compaction left: its floor and, when `events` is given,
    /// the events it kept. `None`: the log was never compacted.
    fn base(&self, mut events: Option<&mut Vec<Event>>) -> Result<Option<Floor>, LogError> {
        let path = self.dir.join(BASE_FILE);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut floor: Option<Floor> = None;
        let mut integrity = None;
        let mut kept = 0u64;
        let mut last = 0u64;
        let mut at = 0usize;
        loop {
            line.clear();
            let read = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(LogError::Corrupt {
                        file: path,
                        line: at + 1,
                        why: e.to_string(),
                    });
                }
                Err(e) => return Err(e.into()),
            };
            if read == 0 {
                break;
            }
            at += 1;
            let trimmed = line.trim_end_matches(['\r', '\n']);
            let corrupt = |why: String| LogError::Corrupt {
                file: path.clone(),
                line: at,
                why,
            };
            if !line.ends_with('\n') {
                return Err(corrupt("基线末行不完整".into()));
            }
            let parsed: BaseLine =
                serde_json::from_str(trimmed).map_err(|e| corrupt(e.to_string()))?;
            let Some(known) = floor.as_mut() else {
                match parsed {
                    BaseLine::Floor {
                        data,
                        integrity_sha256,
                    } => {
                        if data.upto == 0
                            || data.segment == 0
                            || !data.valid_generations()
                            || data.dropped > data.upto
                            || data.archived_keys.as_ref().is_some_and(|keys| {
                                keys.values().any(|&seq| seq == 0 || seq > data.upto)
                            })
                        {
                            return Err(corrupt("基线序号或归档索引无效".into()));
                        }
                        if events.is_some() {
                            integrity =
                                integrity_sha256.map(|expected| (base_digest(&data), expected));
                        }
                        floor = Some(data);
                    }
                    _ => return Err(corrupt("第一行应是基线的说明".to_string())),
                }
                continue;
            };
            if let Some((hash, _)) = &mut integrity {
                hash.update(line.as_bytes());
            }
            match parsed {
                BaseLine::Floor { .. } => return Err(corrupt("基线的说明只能有一行".to_string())),
                BaseLine::Gone(gone) => {
                    if kept != 0
                        || gone.card == 0
                        || gone.card > known.max_card
                        || gone.first == 0
                        || gone.last < gone.first
                        || gone.last > known.upto
                        || gone.task.as_ref().is_some_and(|t| {
                            t.attempt_seq < gone.first
                                || t.attempt_seq > gone.last
                                || t.decision_seq
                                    .is_some_and(|seq| seq <= t.attempt_seq || seq > gone.last)
                                || gone.key.as_deref() != Some(&format!("task/{}", t.id))
                                || !super::protect::valid_hash(&t.plan_sha256)
                        })
                        || known.gone.insert(gone.card, gone).is_some()
                    {
                        return Err(corrupt("归档卡记录重复或超出基线范围".into()));
                    }
                }
                BaseLine::Event(event) => {
                    // The cards that are gone come first: a caller that
                    // wants only those stops reading here.
                    let Some(events) = events.as_mut() else { break };
                    if event.seq <= last || event.seq > known.upto {
                        return Err(corrupt(format!("序号 {} 不在应有的位置", event.seq)));
                    }
                    kept += 1;
                    last = event.seq;
                    events.push(event);
                }
            }
        }
        match floor {
            Some(floor) => {
                if events.is_some() && kept != floor.upto - floor.dropped {
                    return Err(LogError::Corrupt {
                        file: path,
                        line: at,
                        why: format!(
                            "基线保留事件数不符，期望 {}，实际 {kept}",
                            floor.upto - floor.dropped
                        ),
                    });
                }
                if integrity
                    .is_some_and(|(hash, expected)| format!("{:x}", hash.finalize()) != expected)
                {
                    return Err(LogError::Corrupt {
                        file: path,
                        line: at,
                        why: "基线摘要与内容不符".into(),
                    });
                }
                Ok(Some(floor))
            }
            None => Err(LogError::Corrupt {
                file: path,
                line: 1,
                why: "基线是空的".to_string(),
            }),
        }
    }

    /// Which base is in place now, from its first line alone.
    fn base_id(&self) -> Result<Option<String>, LogError> {
        let path = self.dir.join(BASE_FILE);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(file), &mut line)?;
        // Avoid deserializing the whole key index on each identity check.
        #[derive(Deserialize)]
        struct Identity {
            made: String,
            upto: u64,
            dropped: u64,
        }
        #[derive(Deserialize)]
        struct Header {
            floor: Identity,
        }
        match serde_json::from_str::<Header>(line.trim_end()) {
            Ok(Header { floor }) => Ok(Some(format!(
                "{}#{}#{}",
                floor.made, floor.upto, floor.dropped
            ))),
            Err(e) => Err(LogError::Corrupt {
                file: path,
                line: 1,
                why: e.to_string(),
            }),
        }
    }

    /// What compaction left behind: where the archive ends, the highest
    /// card number given out and the cards that are only in the archive.
    /// All zero and empty for a log that was never compacted. Inside the
    /// closure of [`Log::append_with`] it is the floor the events shown
    /// stand on (a compaction takes the same lock).
    pub fn floor(&self) -> Result<Floor, LogError> {
        Ok(self.base(None)?.unwrap_or_default())
    }

    /// The events that are still needed, oldest first: what the last
    /// compaction kept, then everything written since. Numbers only go
    /// up; after a compaction there are gaps where archived events were.
    /// A last line without its newline is a write that did not finish and
    /// is left out; any other line that does not parse, or a sequence
    /// number out of step, is an error.
    pub fn read(&self) -> Result<Vec<Event>, LogError> {
        self.snapshot().map(|(events, _, _)| events)
    }

    /// Read the active view, the corresponding floor and the real high-water
    /// mark together. A base can retain no events or end below its own head.
    pub(super) fn snapshot(&self) -> Result<(Vec<Event>, Floor, u64), LogError> {
        let mut events = Vec::new();
        let mut mark = Mark::default();
        self.read_on(&mut events, &mut mark)?;
        Ok((events, mark.floor, mark.head))
    }

    /// Use exactly the same anchor as log tail, consulting the archive
    /// only when the first or the acknowledged event has been compacted.
    pub(super) fn cursor(&self, events: &[Event], seq: u64) -> Result<Option<String>, LogError> {
        if seq == 0 {
            return Ok(None);
        }
        if let Some(first) = events.first().filter(|e| e.seq == 1) {
            if let Ok(i) = events.binary_search_by_key(&seq, |e| e.seq) {
                return Ok(Some(fingerprint(&events[i], &fingerprint(first, ""))));
            }
        }
        Ok(self.page(seq, 1, |_| false)?.anchor)
    }

    /// Read on from `mark`: push what the log holds after it onto `events`
    /// and move the mark. Segments are append-only, so what was read
    /// before is not read again — unless the log was compacted meanwhile:
    /// then `events` is read anew from the new base.
    fn read_on(&self, events: &mut Vec<Event>, mark: &mut Mark) -> Result<(), LogError> {
        // A compaction replaces the base and then moves segments away. A
        // read that one crossed starts again; under the lock none can.
        for _ in 0..16 {
            if self.read_once(events, mark)? {
                return Ok(());
            }
            events.clear();
            *mark = Mark::default();
        }
        Err(LogError::Busy)
    }

    /// `Ok(false)`: the log was compacted while it was read.
    fn read_once(&self, events: &mut Vec<Event>, mark: &mut Mark) -> Result<bool, LogError> {
        if self.base_id()? != mark.base {
            events.clear();
            *mark = Mark::default();
            if let Some(floor) = self.base(Some(events))? {
                mark.base = Some(floor.id());
                mark.first_segment = floor.segment;
                mark.head = floor.upto;
                mark.floor = floor;
            }
        }
        // A missing base must not turn archived history into an empty log.
        // If a compaction raced this read, reload the base instead.
        if mark.base.is_none() && !segments_in(&self.dir.join(ARCHIVE_DIR))?.is_empty() {
            if self.base_id()?.is_some() {
                return Ok(false);
            }
            return Err(self.missing_base());
        }
        // Segments below the base's are in the archive, or on their way.
        let segments: Vec<u32> = self
            .segments()?
            .into_iter()
            .filter(|index| *index >= mark.first_segment)
            .collect();
        for (position, index) in segments.iter().enumerate() {
            if *index < mark.segment {
                continue;
            }
            if *index > mark.segment {
                mark.segment = *index;
                mark.offset = 0;
                mark.lines = 0;
            }
            let path = self.dir.join(segment_name(*index));
            let active = position + 1 == segments.len();
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(false); // moved to the archive just now
                }
                Err(e) => return Err(e.into()),
            };
            let result = read_segment(
                &path,
                file,
                mark.offset,
                mark.lines,
                active,
                &mut mark.head,
                |event| events.push(event),
            );
            // A new base can advance the first visible sequence between
            // listing the directory and opening a later segment.
            if result.is_err() && self.base_id()? != mark.base {
                return Ok(false);
            }
            let (bytes, lines) = result?;
            mark.offset += bytes;
            mark.lines += lines;
        }
        Ok(self.base_id()? == mark.base)
    }

    fn lock(&self) -> Result<File, LogError> {
        std::fs::create_dir_all(&self.dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(LOCK_FILE))?;
        let deadline = Instant::now() + self.lock_wait;
        loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(file),
                Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                    if Instant::now() >= deadline {
                        return Err(LogError::Busy);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Under the lock: show `decide` the log and the floor it stands on,
    /// and append what it returns. The events and floor it sees are
    /// exactly the ones its drafts follow, without re-reading `base.jsonl`.
    /// Slow work (ssh, notifications) belongs outside this call.
    pub fn append_with_floor<E>(
        &self,
        decide: impl FnOnce(&[Event], &Floor) -> Result<Vec<Draft>, E>,
    ) -> Result<Vec<Event>, AppendError<E>> {
        // The log is read before the lock is taken; under the lock only
        // what was appended meanwhile is read. However long the log, the
        // lock is held for the new lines, the decision and the write.
        // Looked up before the lock: it may ask the process table.
        super::who::here();
        let mut existing = Vec::new();
        let mut mark = Mark::default();
        self.read_on(&mut existing, &mut mark)
            .map_err(AppendError::Log)?;
        let lock = self.lock().map_err(AppendError::Log)?;
        self.read_on(&mut existing, &mut mark)
            .map_err(AppendError::Log)?;
        let drafts = decide(&existing, &mark.floor).map_err(AppendError::Refused)?;
        let written = self.write(&mark, drafts).map_err(AppendError::Log)?;
        drop(lock);
        Ok(written)
    }

    /// Under the lock: show `decide` the log and append what it returns.
    /// The events it sees are exactly the ones its drafts follow.
    /// Slow work (ssh, notifications) belongs outside this call.
    pub fn append_with<E>(
        &self,
        decide: impl FnOnce(&[Event]) -> Result<Vec<Draft>, E>,
    ) -> Result<Vec<Event>, AppendError<E>> {
        self.append_with_floor(|events, _| decide(events))
    }

    /// Resolve an archived key under the writer lock. Normal misses in a
    /// compacted log do not rescan old segments. Old bases are still readable.
    pub(super) fn archived_key(&self, floor: &Floor, key: &str) -> Result<Option<Event>, LogError> {
        if floor.upto == 0
            || floor
                .archived_keys
                .as_ref()
                .is_some_and(|index| !index.contains_key(key))
        {
            return Ok(None);
        }
        let at = floor
            .archived_keys
            .as_ref()
            .and_then(|index| index.get(key).copied());
        let found = self
            .page(at.unwrap_or(0).saturating_sub(1), 1, |event| {
                event.seq <= floor.upto
                    && at.is_none_or(|seq| seq == event.seq)
                    && event.key.as_deref() == Some(key)
            })?
            .events
            .pop();
        if floor.archived_keys.is_some() && found.is_none() {
            return Err(LogError::Corrupt {
                file: self.dir.join(BASE_FILE),
                line: 1,
                why: format!("归档缺少键 {key}"),
            });
        }
        Ok(found)
    }

    /// Run an idempotency check against the same snapshot as the write.
    pub(super) fn event_for_key<'a>(
        &self,
        events: &'a [Event],
        floor: &Floor,
        key: &str,
    ) -> Result<Option<std::borrow::Cow<'a, Event>>, LogError> {
        use std::borrow::Cow;
        if let Some(e) = events.iter().find(|e| e.key.as_deref() == Some(key)) {
            return Ok(Some(Cow::Borrowed(e)));
        }
        Ok(self.archived_key(floor, key)?.map(Cow::Owned))
    }

    /// Append one non-card event. Checks active and archived events for key
    /// idempotency: with a key already in the active log, nothing is written
    /// and the earlier event is returned (`false`). If `draft.key` matches an
    /// archived card key in [`Floor::gone`], this returns
    /// [`LogError::ArchivedKey`] rather than silently writing a duplicate.
    ///
    /// Intended for non-card events; card writes that need archived-key and
    /// card-number protection should use [`Log::append_with`] or
    /// [`Log::append_with_floor`].
    pub fn append(&self, draft: Draft) -> Result<(Event, bool), LogError> {
        let mut earlier = None;
        let result = self.append_with_floor(|events, floor| {
            if let Some(key) = draft.key.as_deref() {
                if let Some(found) = events.iter().find(|e| e.key.as_deref() == Some(key)) {
                    earlier = Some(found.clone());
                    return Ok(Vec::new());
                }
                if let Some(card) = floor.card_of_key(key) {
                    return Err(LogError::ArchivedKey {
                        key: key.to_string(),
                        card,
                    });
                }
                if let Some(found) = self.archived_key(floor, key)? {
                    earlier = Some(found);
                    return Ok(Vec::new());
                }
            }
            Ok(vec![draft])
        });
        let mut written = match result {
            Ok(written) => written,
            Err(AppendError::Log(e)) | Err(AppendError::Refused(e)) => return Err(e),
        };
        match (earlier, written.pop()) {
            (Some(event), _) => Ok((event, false)),
            (None, Some(event)) => Ok((event, true)),
            (None, None) => Err(LogError::Io(std::io::Error::other("nothing was appended"))),
        }
    }

    /// The segment to write to, with a torn tail cut off: its index and
    /// whether it is full.
    fn open_segment(&self, first: u32) -> Result<(u32, bool), LogError> {
        let index = self
            .segments()?
            .into_iter()
            .rfind(|index| *index >= first)
            .unwrap_or(first.max(1));
        let path = self.dir.join(segment_name(index));
        let mut full = false;
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(mut file) => {
                let len = file.metadata()?.len();
                let complete = whole_lines(&mut file, len)?;
                if complete != len {
                    file.set_len(complete)?;
                    file.sync_all()?;
                }
                full = complete >= self.segment_bytes;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        Ok((index, full))
    }

    fn write(&self, mark: &Mark, drafts: Vec<Draft>) -> Result<Vec<Event>, LogError> {
        if drafts.is_empty() {
            return Ok(Vec::new());
        }
        // Cut off a torn tail before writing after it.
        let (mut index, full) = self.open_segment(mark.first_segment)?;
        if full {
            index = index
                .checked_add(1)
                .ok_or_else(|| LogError::Io(std::io::Error::other("分段编号已用尽")))?;
        }
        let path = self.dir.join(segment_name(index));
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let who = super::who::here();
        let mut out = Vec::new();
        let mut buffer = Vec::new();
        let mut seq = mark.head;
        for draft in drafts {
            seq = seq
                .checked_add(1)
                .ok_or_else(|| LogError::Io(std::io::Error::other("序号已用尽")))?;
            let event = Event {
                seq,
                ts: now.clone(),
                kind: draft.kind,
                card: draft.card,
                actor: draft.actor,
                unit: draft.unit,
                key: draft.key,
                data: draft.data,
                who: who.clone(),
            };
            serde_json::to_writer(&mut buffer, &event)
                .map_err(|e| LogError::Io(std::io::Error::other(e)))?;
            buffer.push(b'\n');
            out.push(event);
        }
        if self
            .dir
            .join(ARCHIVE_DIR)
            .join(segment_name(index))
            .try_exists()?
        {
            return Err(LogError::Corrupt {
                file: path,
                line: 0,
                why: "待写入的分段已在归档中，拒绝复用序号".into(),
            });
        }
        let created = !path.try_exists()?;
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        file.seek(SeekFrom::End(0))?;
        // A partial write can leave complete records and a torn final line.
        // A retry must consult the keys of the records that made it.
        file.write_all(&buffer)?;
        file.sync_all()?;
        if created {
            sync_dir(&self.dir)?;
        }
        Ok(out)
    }

    /// Compact the log. Under the lock: show `decide` the events and the
    /// floor they stand on; what it does not keep is from then on only in
    /// the archive. Nothing is rewritten there — the segments move to
    /// `archive/` byte for byte, and the log goes on in a new segment with
    /// the next number. `Ok(None)`: everything was kept, nothing changed.
    ///
    /// The new base is written beside the old one, synced, and renamed
    /// over it; only then do the segments move. A crash in between leaves
    /// segments the base already covers: readers pass them by, and the
    /// next compaction moves them.
    pub fn rebase<E>(
        &self,
        decide: impl FnOnce(&[Event], &Floor) -> Result<Rebase, E>,
    ) -> Result<Option<Floor>, AppendError<E>> {
        self.rebase_checked(|events, floor| decide(events, floor).map(|plan| (plan, || Ok(()))))
    }

    /// The final approval runs after writing and syncing the candidate,
    /// under the same writer lock and immediately before publication.
    pub(super) fn rebase_checked<E, F: FnOnce() -> Result<(), E>>(
        &self,
        decide: impl FnOnce(&[Event], &Floor) -> Result<(Rebase, F), E>,
    ) -> Result<Option<Floor>, AppendError<E>> {
        let _lock = self.lock().map_err(AppendError::Log)?;
        let mut events = Vec::new();
        let mut mark = Mark::default();
        self.read_on(&mut events, &mut mark)
            .map_err(AppendError::Log)?;
        let mut floor = mark.floor.clone();
        let (plan, confirm) = decide(&events, &floor).map_err(AppendError::Refused)?;
        let staged = self
            .stage_base(&events, &mark, &mut floor, plan)
            .map_err(AppendError::Log)?;
        confirm().map_err(AppendError::Refused)?;
        let changed = staged.is_some();
        if let Some(StagedBase { file, index }) = staged {
            file.persist(self.dir.join(BASE_FILE))
                .map_err(|e| AppendError::Log(e.error.into()))?;
            sync_dir(&self.dir).map_err(|e| AppendError::Log(e.into()))?;
            if let Some(Err(e)) = index.map(|i| i.publish(&self.dir)) {
                eprintln!(
                    "log compact: 已持久化基线，索引写入失败，查询将回放原文: {}",
                    e.1
                );
            }
        }
        self.retire(floor.segment).map_err(AppendError::Log)?;
        Ok(changed.then_some(floor))
    }

    fn stage_base(
        &self,
        events: &[Event],
        mark: &Mark,
        floor: &mut Floor,
        plan: Rebase,
    ) -> Result<Option<StagedBase>, LogError> {
        let refuse = |why: &str| LogError::Io(std::io::Error::other(why.to_string()));
        // What is kept is some of what is there, as it is and in order.
        let mut rest = events.iter();
        if !plan.keep.iter().all(|kept| rest.any(|e| e == kept)) {
            return Err(refuse("要保留的事件不是日志里的事件"));
        }
        let dropped = events.len() - plan.keep.len();
        // Validate the boundary of each archived segment before advancing
        // the base. A retry must finish a previously committed retirement
        // even if this pass has nothing else to drop.
        if floor.upto > 0 {
            let history = self.page_once(mark.head, 1, &|_| false)?;
            if history.head_seq != mark.head {
                return Err(refuse("归档与当前日志的末尾序号不一致"));
            }
        }
        if dropped == 0 {
            return Ok(None);
        }
        // The archive holds whole lines only.
        let (last, _) = self.open_segment(mark.first_segment)?;
        // Never overwrite an unexpected file in the archive. The lock
        // allows the same check to cover the subsequent segment moves.
        let archive = self.dir.join(ARCHIVE_DIR);
        for n in self.segments()? {
            if archive.join(segment_name(n)).try_exists()? {
                return Err(refuse("归档和活跃目录有同名分段，请先核对"));
            }
        }
        // Index only keys, never large bodies. Upgrade a legacy base from
        // the original segments once, while no writer can move them.
        let kept: std::collections::BTreeSet<_> = plan.keep.iter().map(|e| e.seq).collect();
        let mut index = match floor.archived_keys.take() {
            Some(index) => index,
            None if floor.upto > 0 => {
                let mut index = std::collections::BTreeMap::new();
                for event in self
                    .page(0, usize::MAX, |e| {
                        e.seq <= floor.upto && e.key.is_some() && !kept.contains(&e.seq)
                    })?
                    .events
                {
                    if let Some(key) = event.key {
                        index.entry(key).or_insert(event.seq);
                    }
                }
                index
            }
            None => std::collections::BTreeMap::new(),
        };
        for event in events {
            if let Some(key) = &event.key {
                if !kept.contains(&event.seq) {
                    index.entry(key.clone()).or_insert(event.seq);
                }
            }
        }
        floor.archived_keys = Some(index);
        let index = index::Staged::build(self, floor, events, mark.head)?;
        if mark.head > floor.upto {
            floor.segment = last
                .checked_add(1)
                .ok_or_else(|| refuse("分段编号已用尽"))?;
        }
        floor.upto = mark.head;
        floor.made = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        floor.dropped += dropped as u64;
        floor.max_card = events
            .iter()
            .filter(|e| e.kind == "dispatched")
            .filter_map(|e| e.card)
            .chain(plan.gone.iter().map(|gone| gone.card))
            .chain([floor.max_card])
            .max()
            .unwrap_or(0);
        for gone in plan.gone {
            floor.gone.insert(gone.card, gone);
        }
        let mut buffer = Vec::new();
        let mut line = |value: &BaseLine| -> Result<(), LogError> {
            serde_json::to_writer(&mut buffer, value)
                .map_err(|e| LogError::Io(std::io::Error::other(e)))?;
            buffer.push(b'\n');
            Ok(())
        };
        for gone in floor.gone.values() {
            line(&BaseLine::Gone(gone.clone()))?;
        }
        for event in plan.keep {
            line(&BaseLine::Event(event))?;
        }
        let mut digest = base_digest(floor);
        digest.update(&buffer);
        let header = BaseLine::Floor {
            data: floor.clone(),
            integrity_sha256: Some(format!("{:x}", digest.finalize())),
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix(".olp-base-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // New files follow the process umask. On replacement keep
            // the site's existing access mode.
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let mut file = builder.tempfile_in(&self.dir)?;
        if mark.base.is_some() {
            file.as_file()
                .set_permissions(std::fs::metadata(self.dir.join(BASE_FILE))?.permissions())?;
        }
        let mut first = serde_json::to_vec(&header).map_err(std::io::Error::other)?;
        first.push(b'\n');
        file.write_all(&first)?;
        file.write_all(&buffer)?;
        file.as_file().sync_all()?;
        Ok(Some(StagedBase { file, index }))
    }

    /// Move the segments below `first` to the archive.
    fn retire(&self, first: u32) -> Result<(), LogError> {
        let archive = self.dir.join(ARCHIVE_DIR);
        let old: Vec<u32> = self
            .segments()?
            .into_iter()
            .filter(|index| *index < first)
            .collect();
        if old.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(&archive)?;
        for index in old {
            let name = segment_name(index);
            std::fs::rename(self.dir.join(&name), archive.join(&name))?;
        }
        sync_dir(&archive)?;
        sync_dir(&self.dir)?;
        Ok(())
    }

    fn sizes(&self, floor: &Floor) -> Result<(u64, u64), LogError> {
        let base = if floor.segment == 0 {
            0
        } else {
            self.dir.join(BASE_FILE).metadata()?.len()
        };
        let mut segments = 0u64;
        for index in self.segments()?.into_iter().filter(|&i| i >= floor.segment) {
            let bytes = self.dir.join(segment_name(index)).metadata()?.len();
            segments = segments
                .checked_add(bytes)
                .ok_or_else(|| std::io::Error::other("日志大小超出范围"))?;
        }
        Ok((base, segments))
    }

    /// A concurrent compaction may have moved a file. Retry a changed
    /// generation, but propagate any error in a stable one.
    fn stable_sizes(&self, floor: &Floor) -> Result<Option<(u64, u64)>, LogError> {
        let sizes = self.sizes(floor);
        if self.base_id()? != (floor.segment != 0).then(|| floor.id()) {
            return Ok(None);
        }
        sizes.map(Some)
    }

    /// The automatic size check must not replay all events or inspect
    /// other watchers on each tick.
    pub fn bytes(&self) -> Result<(u64, u64), LogError> {
        self.bytes_and_upto()
            .map(|(base, segments, _)| (base, segments))
    }

    pub(super) fn bytes_and_upto(&self) -> Result<(u64, u64, u64), LogError> {
        for _ in 0..3 {
            let floor = self.floor()?;
            if let Some((base, segments)) = self.stable_sizes(&floor)? {
                return Ok((base, segments, floor.upto));
            }
        }
        Err(LogError::Busy)
    }

    /// The dashboard needs full history, log status only the active view.
    pub(super) fn monitored(&self, history: bool) -> Result<(Vec<Event>, Storage), LogError> {
        for _ in 0..3 {
            let (events, floor, head_seq) = if history {
                let floor = self.floor()?;
                let events = self.history_readonly()?;
                let head = events.last().map_or(0, |e| e.seq);
                (events, floor, head)
            } else {
                self.snapshot()?
            };
            let Some((base_bytes, segment_bytes)) = self.stable_sizes(&floor)? else {
                continue;
            };
            let storage = Storage {
                head_seq,
                active_events: head_seq.saturating_sub(floor.dropped),
                active_bytes: base_bytes.saturating_add(segment_bytes),
                base_bytes,
                segment_bytes,
                archive_upto: floor.upto,
                active_generation: floor.active_generation(),
                archived_cards: floor.gone.len(),
                last_compaction_at: (!floor.made.is_empty()).then_some(floor.made),
                local_watchers: super::watcher::count_for(&self.dir).ok(),
                subscriptions: super::subscriptions::metrics(&self.dir).ok(),
                readers: super::reader::health(&self.dir).unwrap_or_else(
                    |_| serde_json::json!({"valid":false,"error":"reader_verification_failed"}),
                ),
                outstanding: super::health::outstanding(&events),
                compactions: super::health::compactions(&self.dir).ok(),
            };
            return Ok((events, storage));
        }
        Err(LogError::Busy)
    }

    /// Full contiguous history under the writer lock.
    pub fn history(&self) -> Result<Vec<Event>, LogError> {
        let _lock = self.lock()?;
        self.history_readonly()
    }

    /// Lockless read-only full history: archive segments then active segments.
    /// Never creates or opens the lock file, so it is safe on a strictly
    /// read-only `--log` directory. Retries briefly if a concurrent compaction
    /// retires a segment between directory listing and open.
    pub fn history_readonly(&self) -> Result<Vec<Event>, LogError> {
        Ok(self.page(0, usize::MAX, |_| true)?.events)
    }

    /// Bound output memory, skip segments already acknowledged by this
    /// consumer and check the anchor even if no new event was written.
    pub(super) fn page(
        &self,
        after: u64,
        limit: usize,
        matches: impl Fn(&Event) -> bool,
    ) -> Result<HistoryPage, LogError> {
        self.query_page(after, limit, matches, None)
    }

    pub(super) fn query_page(
        &self,
        after: u64,
        limit: usize,
        matches: impl Fn(&Event) -> bool,
        lookup: Option<Lookup<'_>>,
    ) -> Result<HistoryPage, LogError> {
        // A writer publishes the new base *before* retiring its segments.
        // A stable base id therefore does not imply stable directory listings.
        for attempt in 0..3 {
            let result = self.query_once(after, limit, &matches, lookup);
            let transient = match &result {
                Err(LogError::Io(e)) => e.kind() == std::io::ErrorKind::NotFound,
                Err(LogError::Busy | LogError::Corrupt { .. }) => true,
                _ => false,
            };
            if !transient || attempt == 2 {
                return result;
            }
            std::thread::sleep(Duration::from_millis(2 << attempt));
        }
        unreachable!()
    }

    /// Take the live listing first. A rename between scans can then only
    /// produce an overlap. Prefer the archive if the live name has gone,
    /// but never accept two actual copies of the same segment.
    fn history_paths(
        &self,
        live: Vec<u32>,
    ) -> Result<std::collections::BTreeMap<u32, PathBuf>, LogError> {
        let archive = self.dir.join(ARCHIVE_DIR);
        let mut paths: std::collections::BTreeMap<_, _> = live
            .into_iter()
            .map(|index| (index, self.dir.join(segment_name(index))))
            .collect();
        for index in segments_in(&archive)? {
            if let Some(path) = paths.insert(index, archive.join(segment_name(index))) {
                if path.try_exists()? {
                    return Err(LogError::Corrupt {
                        file: path,
                        line: 0,
                        why: "归档和活跃目录有同名分段".into(),
                    });
                }
            }
        }
        Ok(paths)
    }

    fn page_once(
        &self,
        after: u64,
        limit: usize,
        matches: &impl Fn(&Event) -> bool,
    ) -> Result<HistoryPage, LogError> {
        self.query_once(after, limit, matches, None)
    }

    fn query_once(
        &self,
        after: u64,
        limit: usize,
        matches: &impl Fn(&Event) -> bool,
        lookup: Option<Lookup<'_>>,
    ) -> Result<HistoryPage, LogError> {
        // Verify the entire floor before trusting lookup postings.
        let floor = if lookup.is_some() {
            self.base(Some(&mut Vec::new()))?.unwrap_or_default()
        } else {
            self.floor()?
        };
        let mut cache = index::Cache::default();
        let paths = self.history_paths(self.segments()?)?;
        if floor.upto == 0
            && paths
                .values()
                .any(|path| path.starts_with(self.dir.join(ARCHIVE_DIR)))
        {
            return Err(if self.base_id()?.is_some() {
                LogError::Busy
            } else {
                self.missing_base()
            });
        }
        let mut trailing = None;
        let mut page = HistoryPage {
            archive_upto: floor.upto,
            active_generation: floor.active_generation(),
            next_seq: after,
            ..HistoryPage::default()
        };
        let mut head = 0u64;
        let count = paths.len();
        for (position, (index, path)) in paths.iter().enumerate() {
            let active = *index >= floor.segment && position + 1 == count;
            // Retirement is a one-way atomic rename. Follow it at open time
            // instead of restarting the entire scan for every moving segment.
            // Pin this handle for both the edge check and the body read.
            let mut file = match File::open(path) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && path.parent() == Some(self.dir.as_path()) =>
                {
                    File::open(self.dir.join(ARCHIVE_DIR).join(segment_name(*index)))?
                }
                other => other?,
            };
            if after > 0 {
                if let Some((first, last)) = segment_edges(path, &mut file, active)? {
                    if head.checked_add(1) != Some(first.seq) || last.seq < first.seq {
                        return Err(LogError::Corrupt {
                            file: path.clone(),
                            line: 1,
                            why: format!(
                                "分段序号不连续，期望 {}，实际 {}..{}",
                                head.saturating_add(1),
                                first.seq,
                                last.seq
                            ),
                        });
                    }
                    if first.seq == 1 {
                        page.log_id = Some(fingerprint(&first, ""));
                    }
                    if last.seq <= after {
                        head = last.seq;
                        if head == after {
                            page.anchor =
                                Some(fingerprint(&last, page.log_id.as_deref().unwrap_or("")));
                        }
                        continue;
                    }
                }
            }
            let mut take = |event: Event| {
                if event.seq == 1 && limit != usize::MAX {
                    page.log_id = Some(fingerprint(&event, ""));
                }
                if event.seq == after {
                    page.anchor = Some(fingerprint(&event, page.log_id.as_deref().unwrap_or("")));
                }
                if event.seq <= after || page.has_more {
                    return;
                }
                if matches(&event) && lookup.is_none_or(|q| q.matches(&floor, &event)) {
                    trailing = None;
                    if page.events.len() < limit {
                        page.next_seq = event.seq;
                        page.events.push(event);
                    } else {
                        page.has_more = true;
                    }
                } else if limit != usize::MAX {
                    // Only the last scanned event is needed to anchor
                    // a filtered page which reaches EOF.
                    trailing = Some(event);
                }
            };
            if let Some(query) = lookup {
                if let Some(segment) = cache.get(self, &floor, head, *index) {
                    head = segment.visit(file, path, query, after, &mut take)?;
                    page.indexed_segments += 1;
                    continue;
                }
            }
            read_segment(path, file, 0, 0, active, &mut head, take)?;
        }
        if self.base_id()? != (floor.upto != 0).then(|| floor.id()) {
            return Err(LogError::Busy);
        }
        if head < floor.upto {
            return Err(LogError::Corrupt {
                file: self.dir.join(ARCHIVE_DIR),
                line: 0,
                why: format!("归档历史缺失，最后序号 {head}，基线要求至少 {}", floor.upto),
            });
        }
        if after > head {
            return Err(LogError::Corrupt {
                file: self.dir.clone(),
                line: 0,
                why: format!("游标 {after} 超过日志末尾 {head}"),
            });
        }
        page.head_seq = head;
        if limit != usize::MAX {
            let end = trailing.as_ref().or_else(|| page.events.last());
            if let Some(event) = end {
                page.next_seq = event.seq;
                page.next_cursor = Some(fingerprint(event, page.log_id.as_deref().unwrap_or("")));
            } else {
                page.next_cursor.clone_from(&page.anchor);
            }
        }
        Ok(page)
    }
}

/// A closed segment below the cursor only needs a boundary check.
fn segment_edges(
    path: &Path,
    file: &mut File,
    active: bool,
) -> Result<Option<(Event, Event)>, LogError> {
    let len = file.metadata()?.len();
    let end = whole_lines(file, len)?;
    if !active && end != len {
        return Err(LogError::Corrupt {
            file: path.to_owned(),
            line: 0,
            why: "封存的分段以不完整的行结尾".into(),
        });
    }
    if end == 0 {
        return Ok(None);
    }
    let last = whole_lines(file, end - 1)?;
    let mut at = |offset| -> Result<Event, LogError> {
        file.seek(SeekFrom::Start(offset))?;
        let mut line = Vec::new();
        BufReader::new(&*file).read_until(b'\n', &mut line)?;
        serde_json::from_slice(&line).map_err(|e| LogError::Corrupt {
            file: path.to_owned(),
            line: 0,
            why: e.to_string(),
        })
    };
    Ok(Some((at(0)?, at(last)?)))
}

/// How many of the file's `len` bytes are whole lines: the end of its last
/// newline. Read from the end, so a full segment costs one small read.
fn whole_lines(file: &mut File, len: u64) -> std::io::Result<u64> {
    const CHUNK: u64 = 64 * 1024;
    let mut end = len;
    let mut chunk = vec![0u8; CHUNK as usize];
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        let part = &mut chunk[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(part)?;
        if let Some(at) = part.iter().rposition(|b| *b == b'\n') {
            return Ok(start + at as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// A successful rename is not durable until the directory is synced.
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(kind: &str, key: Option<&str>) -> Draft {
        Draft {
            kind: kind.to_string(),
            actor: "外环(hub)".to_string(),
            key: key.map(str::to_string),
            ..Draft::default()
        }
    }

    #[test]
    fn appends_number_events_and_read_returns_them() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path().join("olp"));
        assert!(log.read().unwrap().is_empty(), "no directory yet: empty");
        let (first, new) = log
            .append(Draft {
                card: Some(1),
                unit: Some("m07".to_string()),
                data: serde_json::json!({"title": "修复启动", "body": "```\nreview:\n```\n### 9. 不是标题"}),
                ..draft("dispatched", None)
            })
            .unwrap();
        assert!(new);
        assert_eq!(first.seq, 1);
        let (second, _) = log.append(draft("claimed", None)).unwrap();
        assert_eq!(second.seq, 2);
        let events = log.read().unwrap();
        assert_eq!(events, [first, second]);
        // One line per event; the card text is one JSON string.
        let text = std::fs::read_to_string(dir.path().join("olp/events-000001.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with('\n'));
        assert!(!text.contains("\n### 9"), "the body is escaped: {text}");
    }

    #[test]
    fn the_same_key_is_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        let (first, new) = log
            .append(draft("dispatched", Some("dispatch:m07:abc")))
            .unwrap();
        assert!(new);
        let (again, new) = log
            .append(draft("dispatched", Some("dispatch:m07:abc")))
            .unwrap();
        assert!(!new);
        assert_eq!(again, first);
        assert_eq!(log.read().unwrap().len(), 1);
    }

    #[test]
    fn a_decision_sees_the_log_it_appends_to() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("delivered", Some("m1"))).unwrap();
        let claim = |who: &str| {
            let who = who.to_string();
            log.append_with(move |events| {
                if events.iter().any(|e| e.kind == "claimed") {
                    return Err("消息已由另一次请求领取");
                }
                Ok(vec![Draft {
                    data: serde_json::json!({"request": who}),
                    ..draft("claimed", None)
                }])
            })
        };
        assert_eq!(claim("r1").unwrap().len(), 1);
        match claim("r2") {
            Err(AppendError::Refused(why)) => assert_eq!(why, "消息已由另一次请求领取"),
            other => panic!("the second claim was not refused: {other:?}"),
        }
        assert_eq!(log.read().unwrap().len(), 2);
    }

    #[test]
    fn a_torn_tail_is_ignored_then_cut_off_and_a_bad_line_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("a", None)).unwrap();
        let path = dir.path().join("events-000001.jsonl");
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"seq\":2,\"ts\":\"x\",\"ki").unwrap();
        drop(file);
        assert_eq!(
            log.read().unwrap().len(),
            1,
            "the unfinished line is not an event"
        );
        let (next, _) = log.append(draft("b", None)).unwrap();
        assert_eq!(next.seq, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(!text.contains("\"ki\n"), "{text}");

        // A complete line that is not an event is never skipped.
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"not json\n").unwrap();
        drop(file);
        match log.read() {
            Err(LogError::Corrupt { line, .. }) => assert_eq!(line, 3),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            log.append(draft("c", None)),
            Err(LogError::Corrupt { .. })
        ));
    }

    #[test]
    fn the_end_of_the_last_whole_line_is_found_from_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let long = "x".repeat(200_000);
        for (text, whole) in [
            (String::new(), 0),
            ("no newline".to_string(), 0),
            ("a\nb\n".to_string(), 4),
            ("a\nb\ntorn".to_string(), 4),
            // A torn tail longer than one read.
            (format!("a\n{long}"), 2),
            (format!("{long}\n{long}\n"), 400_002),
        ] {
            std::fs::write(&path, &text).unwrap();
            let mut file = File::open(&path).unwrap();
            assert_eq!(whole_lines(&mut file, text.len() as u64).unwrap(), whole);
        }
    }

    #[test]
    fn a_full_segment_is_closed_and_numbering_continues() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path()).with_segment_bytes(200);
        for i in 0..12 {
            log.append(draft(&format!("event-{i}"), None)).unwrap();
        }
        let segments = log.segments().unwrap();
        assert!(segments.len() > 1, "{segments:?}");
        let events = log.read().unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            (1..=12).collect::<Vec<_>>()
        );
        // A gap between segments is corruption, not a shorter log.
        std::fs::remove_file(dir.path().join(segment_name(segments[0]))).unwrap();
        assert!(matches!(log.read(), Err(LogError::Corrupt { .. })));
    }

    #[test]
    fn concurrent_writers_never_share_or_skip_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let writers: Vec<_> = (0..8)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let log = Log::at(path);
                    for i in 0..25 {
                        // Half of the appends repeat a key another writer uses.
                        let key = (i % 2 == 0).then(|| format!("shared-{i}"));
                        log.append(draft(&format!("w{w}"), key.as_deref())).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let events = Log::at(&path).read().unwrap();
        // 8 writers x 12 unkeyed appends, plus 13 shared keys written once.
        assert_eq!(events.len(), 8 * 12 + 13);
        let keys: Vec<&String> = events.iter().filter_map(|e| e.key.as_ref()).collect();
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(keys.len(), unique.len());
    }

    #[test]
    fn a_read_goes_on_from_where_the_last_one_stopped() {
        let dir = tempfile::tempdir().unwrap();
        // Small segments: the log rolls over while it is being followed.
        let log = Log::at(dir.path()).with_segment_bytes(200);
        for _ in 0..3 {
            log.append(draft("a", None)).unwrap();
        }
        let mut events = Vec::new();
        let mut mark = Mark::default();
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(events.len(), 3);
        let at = (mark.segment, mark.offset);
        // Nothing new: nothing is read again and the mark stays.
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!((events.len(), (mark.segment, mark.offset)), (3, at));

        for _ in 0..4 {
            log.append(draft("b", None)).unwrap();
        }
        assert!(log.segments().unwrap().len() > 1, "the log rolled over");
        // A write that did not finish sits at the end.
        let last = *log.segments().unwrap().last().unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.path().join(segment_name(last)))
            .unwrap();
        file.write_all(b"{\"seq\":8,\"ts\"").unwrap();
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(events, log.read().unwrap());
        assert_eq!(events.len(), 7);
        assert_eq!(events.last().unwrap().seq, 7);

        // The torn tail is cut off by the next write, which the read then
        // picks up from the same mark.
        log.append(draft("c", None)).unwrap();
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(events.len(), 8);
        assert_eq!(events, log.read().unwrap());
    }

    #[test]
    fn a_decision_sees_what_was_appended_while_it_waited_for_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("a", Some("k1"))).unwrap();
        // Hold the lock, start an append that has to wait, and write an
        // event behind its back (as the lock's holder would).
        let held = log.lock().unwrap();
        let path = dir.path().to_path_buf();
        let waiting = std::thread::spawn(move || {
            Log::at(path).append_with(|events| {
                let kinds: Vec<String> = events.iter().map(|e| e.kind.clone()).collect();
                Ok::<_, String>(vec![Draft {
                    data: serde_json::json!({ "saw": kinds }),
                    ..draft("c", None)
                }])
            })
        });
        std::thread::sleep(Duration::from_millis(300));
        let mut mark = Mark::default();
        log.read_on(&mut Vec::new(), &mut mark).unwrap();
        log.write(&mark, vec![draft("b", None)]).unwrap();
        drop(held);
        let written = waiting.join().unwrap().unwrap();
        assert_eq!(written[0].seq, 3);
        assert_eq!(written[0].data["saw"], serde_json::json!(["a", "b"]));
    }

    #[test]
    fn a_held_lock_times_out_instead_of_waiting_forever() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path()).with_lock_wait(Duration::from_millis(100));
        let held = log.lock().unwrap();
        assert!(matches!(log.append(draft("a", None)), Err(LogError::Busy)));
        drop(held);
        assert!(log.append(draft("a", None)).is_ok());
    }

    fn seqs(events: &[Event]) -> Vec<u64> {
        events.iter().map(|e| e.seq).collect()
    }

    #[test]
    fn readonly_snapshot_follows_a_retirement_between_directory_scans() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::at(tmp.path()).with_segment_bytes(1);
        for _ in 0..4 {
            log.append(draft("message", None)).unwrap();
        }
        let expected = log.history().unwrap();
        let floor = rebase_keeping(&log, &[]).unwrap();
        let archive = tmp.path().join(ARCHIVE_DIR);
        // Recreate the interval after base publication, before retire().
        for n in segments_in(&archive).unwrap() {
            let name = segment_name(n);
            std::fs::rename(archive.join(&name), tmp.path().join(&name)).unwrap();
        }
        let before = log.segments().unwrap();
        assert!(before.len() > 1);
        log.retire(floor.segment).unwrap();
        let paths = log.history_paths(before.clone()).unwrap();
        assert_eq!(paths.len(), before.len());
        assert!(
            paths
                .values()
                .all(|p| p.starts_with(&archive) && p.exists())
        );
        assert_eq!(log.history_readonly().unwrap(), expected);
        // A real duplicate is never an overlap to be silently resolved.
        let first = segment_name(before[0]);
        std::fs::copy(archive.join(&first), tmp.path().join(&first)).unwrap();
        assert!(matches!(
            log.history_readonly(),
            Err(LogError::Corrupt { .. })
        ));
        std::fs::remove_file(tmp.path().join(&first)).unwrap();
        // Retire after the listings, while opening the next live segment.
        for n in before {
            let name = segment_name(n);
            std::fs::rename(archive.join(&name), tmp.path().join(&name)).unwrap();
        }
        let moved = std::cell::Cell::new(false);
        let page = log
            .page_once(1, 100, &|_| {
                if !moved.replace(true) {
                    log.retire(floor.segment).unwrap();
                }
                true
            })
            .unwrap();
        assert!(moved.get());
        assert_eq!(page.events, expected[1..]);
        assert_eq!(page.next_seq, floor.upto);
    }

    /// Compact, keeping the events with these numbers.
    fn rebase_keeping(log: &Log, keep: &[u64]) -> Option<Floor> {
        log.rebase(|events, _| {
            Ok::<_, std::convert::Infallible>(Rebase {
                keep: events
                    .iter()
                    .filter(|e| keep.contains(&e.seq))
                    .cloned()
                    .collect(),
                gone: Vec::new(),
            })
        })
        .unwrap()
    }

    #[test]
    fn a_compacted_log_keeps_its_numbers_and_its_whole_history() {
        let dir = tempfile::tempdir().unwrap();
        // Small segments: several of them move to the archive.
        let log = Log::at(dir.path()).with_segment_bytes(200);
        for _ in 0..6 {
            log.append(draft("a", None)).unwrap();
        }
        let closed = log.segments().unwrap();
        assert!(closed.len() > 1);
        let before = log.read().unwrap();

        let floor = rebase_keeping(&log, &[2, 5]).unwrap();
        assert_eq!((floor.upto, floor.dropped), (6, 4));
        // What was kept is read as it was written, numbers and all.
        let kept = log.read().unwrap();
        assert_eq!(kept, [before[1].clone(), before[4].clone()]);
        // The segments moved, byte for byte; the log goes on after them.
        assert!(log.segments().unwrap().is_empty());
        assert_eq!(segments_in(&dir.path().join(ARCHIVE_DIR)).unwrap(), closed);
        let (event, _) = log.append(draft("b", None)).unwrap();
        assert_eq!(event.seq, 7);
        assert_eq!(log.segments().unwrap(), [closed.last().unwrap() + 1]);
        assert_eq!(seqs(&log.read().unwrap()), [2, 5, 7]);
        assert_eq!(seqs(&log.history().unwrap()), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(log.history().unwrap()[..6], before[..]);

        // A compaction on top of a compaction.
        let floor = rebase_keeping(&log, &[5, 7]).unwrap();
        assert_eq!((floor.upto, floor.dropped), (7, 5));
        assert_eq!(log.append(draft("c", None)).unwrap().0.seq, 8);
        assert_eq!(seqs(&log.read().unwrap()), [5, 7, 8]);
        assert_eq!(seqs(&log.history().unwrap()), (1..=8).collect::<Vec<_>>());

        // Everything kept: nothing changes, nothing moves.
        assert!(rebase_keeping(&log, &[5, 7, 8]).is_none());
        assert_eq!(log.floor().unwrap().upto, 7);
        assert_eq!(log.segments().unwrap().len(), 1);
    }

    #[test]
    fn a_key_the_base_kept_is_still_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("a", Some("k1"))).unwrap();
        log.append(draft("a", Some("k2"))).unwrap();
        rebase_keeping(&log, &[2]).unwrap();
        let (event, fresh) = log.append(draft("a", Some("k2"))).unwrap();
        assert_eq!((event.seq, fresh), (2, false));
        // Nothing but the base is left to read, and the number goes on.
        let (event, fresh) = log.append(draft("a", Some("k3"))).unwrap();
        assert_eq!((event.seq, fresh), (3, true));
    }

    #[test]
    fn a_compaction_cut_short_after_the_new_base_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path()).with_segment_bytes(200);
        for _ in 0..6 {
            log.append(draft("a", None)).unwrap();
        }
        rebase_keeping(&log, &[3]).unwrap();
        // As after a crash between the rename and the move: the segments
        // the base covers are still where they were.
        let archive = dir.path().join(ARCHIVE_DIR);
        let moved = segments_in(&archive).unwrap();
        for index in &moved {
            let name = segment_name(*index);
            std::fs::rename(archive.join(&name), dir.path().join(&name)).unwrap();
        }
        assert_eq!(seqs(&log.read().unwrap()), [3]);
        assert_eq!(log.append(draft("b", None)).unwrap().0.seq, 7);
        assert_eq!(seqs(&log.read().unwrap()), [3, 7]);
        assert_eq!(seqs(&log.history().unwrap()), (1..=7).collect::<Vec<_>>());
        // The next compaction moves them.
        rebase_keeping(&log, &[7]).unwrap();
        assert!(log.segments().unwrap().is_empty());
        assert_eq!(segments_in(&archive).unwrap().len(), moved.len() + 1);
        assert_eq!(seqs(&log.history().unwrap()), (1..=7).collect::<Vec<_>>());
    }

    #[test]
    fn a_read_a_compaction_crossed_starts_again_on_the_new_base() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        for _ in 0..3 {
            log.append(draft("a", None)).unwrap();
        }
        let mut events = Vec::new();
        let mut mark = Mark::default();
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(events.len(), 3);
        rebase_keeping(&log, &[2]).unwrap();
        log.append(draft("b", None)).unwrap();
        // The mark is from before the compaction.
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(seqs(&events), [2, 4]);
        assert_eq!(events, log.read().unwrap());
        // And from here it reads on as before.
        log.append(draft("c", None)).unwrap();
        log.read_on(&mut events, &mut mark).unwrap();
        assert_eq!(seqs(&events), [2, 4, 5]);
    }

    #[test]
    fn what_a_compaction_keeps_must_be_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        for _ in 0..3 {
            log.append(draft("a", None)).unwrap();
        }
        for wrong in ["changed", "reordered"] {
            let result = log.rebase(|events, _| {
                let mut keep = vec![events[0].clone(), events[1].clone()];
                if wrong == "changed" {
                    keep[0].actor = "别人".to_string();
                } else {
                    keep.reverse();
                }
                Ok::<_, std::convert::Infallible>(Rebase {
                    keep,
                    gone: Vec::new(),
                })
            });
            assert!(matches!(result, Err(AppendError::Log(_))), "{wrong}");
        }
        assert!(!dir.path().join(BASE_FILE).exists());
        assert_eq!(log.read().unwrap().len(), 3);
    }

    #[test]
    fn the_floor_remembers_the_cards_that_are_only_in_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        assert_eq!(log.floor().unwrap(), Floor::default());
        for card in 1..=3 {
            log.append(Draft {
                kind: "dispatched".to_string(),
                card: Some(card),
                key: Some(format!("k{card}")),
                ..draft("", None)
            })
            .unwrap();
        }
        let gone = |card: u64| Gone {
            card,
            unit: Some("m07".to_string()),
            title: format!("卡 {card}"),
            key: Some(format!("k{card}")),
            first: card,
            last: card,
            ended: String::new(),
            task: None,
        };
        log.rebase(|events, _| {
            Ok::<_, std::convert::Infallible>(Rebase {
                keep: vec![events[1].clone()],
                gone: vec![gone(1), gone(3)],
            })
        })
        .unwrap();
        let floor = log.floor().unwrap();
        assert_eq!(floor.max_card, 3);
        assert_eq!(floor.gone.keys().copied().collect::<Vec<_>>(), [1, 3]);
        assert_eq!(floor.card_of_key("k3"), Some(3));
        assert_eq!(floor.card_of_key("k2"), None);
        // A later compaction adds to them.
        log.rebase(|_, floor| {
            assert_eq!(floor.gone.len(), 2);
            Ok::<_, std::convert::Infallible>(Rebase {
                keep: Vec::new(),
                gone: vec![gone(2)],
            })
        })
        .unwrap();
        let floor = log.floor().unwrap();
        assert_eq!((floor.max_card, floor.gone.len()), (3, 3));
        assert!(log.read().unwrap().is_empty());
        assert_eq!(log.history().unwrap().len(), 3);
    }

    #[test]
    fn writers_readers_and_a_compactor_never_lose_or_repeat_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let open = move || Log::at(path.clone()).with_segment_bytes(600);
        let writers: Vec<_> = (0..4)
            .map(|_| {
                let open = open.clone();
                std::thread::spawn(move || {
                    for _ in 0..40 {
                        open().append(draft("a", None)).unwrap();
                    }
                })
            })
            .collect();
        let compactor = {
            let open = open.clone();
            std::thread::spawn(move || {
                for _ in 0..25 {
                    // Odd numbers stay.
                    open()
                        .rebase(|events, _| {
                            Ok::<_, std::convert::Infallible>(Rebase {
                                keep: events.iter().filter(|e| e.seq % 2 == 1).cloned().collect(),
                                gone: Vec::new(),
                            })
                        })
                        .unwrap();
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
        };
        let reader = {
            let open = open.clone();
            std::thread::spawn(move || {
                for _ in 0..200 {
                    // Whatever a compaction is doing, a read is a whole
                    // one: ascending, and never an even number that a
                    // compaction it started after had already dropped
                    // followed by a gap in what was written since.
                    let events = open().read().unwrap();
                    assert!(events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
                }
            })
        };
        for thread in writers {
            thread.join().unwrap();
        }
        compactor.join().unwrap();
        reader.join().unwrap();
        let log = open();
        assert_eq!(seqs(&log.history().unwrap()), (1..=160).collect::<Vec<_>>());
        // Everything written after the last compaction is read.
        let upto = log.floor().unwrap().upto;
        let read = seqs(&log.read().unwrap());
        let since: Vec<u64> = read.iter().copied().filter(|seq| *seq > upto).collect();
        assert_eq!(since, (upto + 1..=160).collect::<Vec<_>>());
        assert!(read.iter().all(|seq| *seq > upto || seq % 2 == 1));
    }

    #[test]
    fn a_torn_utf8_tail_is_ignored_in_active_segment_and_corrupt_in_closed_segment() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("first", None)).unwrap();
        let seg1 = dir.path().join(segment_name(1));

        // Append raw truncated multi-byte UTF-8 (first 2 bytes of '中', no '\n').
        let mut file = OpenOptions::new().append(true).open(&seg1).unwrap();
        file.write_all(b"{\"seq\":2,\"title\":\"\xe4\xb8").unwrap();
        drop(file);

        // Active segment: torn UTF-8 tail is ignored cleanly.
        let events = log.read().unwrap();
        assert_eq!(seqs(&events), [1]);

        // Subsequent append cuts off the torn tail and writes seq 2 cleanly.
        let (second, fresh) = log.append(draft("second", None)).unwrap();
        assert!(fresh);
        assert_eq!(second.seq, 2);
        assert_eq!(seqs(&log.read().unwrap()), [1, 2]);
        let raw = std::fs::read(&seg1).unwrap();
        let text = std::str::from_utf8(&raw).expect("torn UTF-8 tail was truncated");
        assert_eq!(text.lines().count(), 2);

        // A complete '\n'-terminated line with invalid UTF-8 is always Corrupt.
        let mut file = OpenOptions::new().append(true).open(&seg1).unwrap();
        file.write_all(b"{\"seq\":3,\"title\":\"\xe4\xb8\"}\n")
            .unwrap();
        drop(file);
        assert!(matches!(log.read(), Err(LogError::Corrupt { line: 3, .. })));

        // Closed segment with truncated UTF-8 tail (no '\n') returns Corrupt.
        let dir2 = tempfile::tempdir().unwrap();
        let log2 = Log::at(dir2.path());
        log2.append(draft("first", None)).unwrap();
        let closed = dir2.path().join(segment_name(1));
        let mut file = OpenOptions::new().append(true).open(&closed).unwrap();
        file.write_all(b"{\"seq\":2,\"title\":\"\xe4\xb8").unwrap();
        drop(file);
        // Create segment 2 so segment 1 is treated as closed (`active == false`).
        File::create(dir2.path().join(segment_name(2))).unwrap();
        match log2.read() {
            Err(LogError::Corrupt { line, why, .. }) => {
                assert_eq!(line, 2);
                assert!(why.contains("封存的分段以不完整的行结尾"), "{why}");
            }
            other => panic!("expected Corrupt for closed torn segment: {other:?}"),
        }
    }

    #[test]
    fn append_refuses_archived_card_key_and_append_with_floor_exposes_floor() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(Draft {
            kind: "dispatched".to_string(),
            card: Some(1),
            key: Some("card:key:1".to_string()),
            ..draft("", None)
        })
        .unwrap();
        log.append(Draft {
            kind: "dispatched".to_string(),
            card: Some(2),
            key: Some("card:key:2".to_string()),
            ..draft("", None)
        })
        .unwrap();
        log.rebase(|events, _| {
            Ok::<_, std::convert::Infallible>(Rebase {
                keep: vec![events[1].clone()],
                gone: vec![Gone {
                    card: 1,
                    unit: Some("m07".to_string()),
                    title: "已归档卡".to_string(),
                    key: Some("card:key:1".to_string()),
                    first: 1,
                    last: 1,
                    ended: events[0].ts.clone(),
                    task: None,
                }],
            })
        })
        .unwrap();

        // `append` refuses a key that belongs to an archived card rather than duplicating.
        match log.append(draft("note", Some("card:key:1"))) {
            Err(LogError::ArchivedKey { key, card }) => {
                assert_eq!(key, "card:key:1");
                assert_eq!(card, 1);
            }
            other => panic!("expected ArchivedKey, got {other:?}"),
        }
        assert_eq!(seqs(&log.read().unwrap()), [2]);

        // Active key still returns the earlier event without writing.
        let (existing, fresh) = log.append(draft("note", Some("card:key:2"))).unwrap();
        assert_eq!((existing.seq, fresh), (2, false));

        // `append_with_floor` provides the loaded floor without re-reading base.jsonl.
        let written = log
            .append_with_floor(|events, floor| {
                assert_eq!(seqs(events), [2]);
                assert_eq!(floor.max_card, 2);
                assert_eq!(floor.card_of_key("card:key:1"), Some(1));
                Ok::<_, String>(vec![draft("after", Some("fresh-key"))])
            })
            .unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].seq, 3);
    }

    #[test]
    fn missing_or_short_base_never_authorizes_a_new_sequence() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::at(tmp.path());
        log.append(draft("a", Some("k1"))).unwrap();
        log.append(draft("b", Some("k2"))).unwrap();
        rebase_keeping(&log, &[2]).unwrap();
        let base = tmp.path().join(BASE_FILE);
        let original = std::fs::read_to_string(&base).unwrap();
        let first = original.lines().next().unwrap();
        // The truncated prefix still consists of perfectly valid JSON.
        for broken in [
            format!("{first}\n"),
            original.replace("k1", "k3"),
            original.trim_end().to_owned(),
        ] {
            std::fs::write(&base, &broken).unwrap();
            assert!(matches!(
                log.append(draft("blocked", None)),
                Err(LogError::Corrupt { .. })
            ));
            assert_eq!(std::fs::read_to_string(&base).unwrap(), broken);
            assert!(log.segments().unwrap().is_empty());
        }
        std::fs::remove_file(&base).unwrap();
        assert!(matches!(
            log.append(draft("blocked", None)),
            Err(LogError::Corrupt { .. })
        ));
        assert!(log.segments().unwrap().is_empty());
        assert!(matches!(
            log.history_readonly(),
            Err(LogError::Corrupt { .. })
        ));
        // Old bases lack the optional digest. Their own count still applies.
        let mut header: serde_json::Value = serde_json::from_str(first).unwrap();
        header["floor"]
            .as_object_mut()
            .unwrap()
            .remove("integrity_sha256")
            .unwrap();
        std::fs::write(&base, format!("{header}\n")).unwrap();
        assert!(matches!(log.read(), Err(LogError::Corrupt { .. })));
        std::fs::write(&base, original.replacen(first, &header.to_string(), 1)).unwrap();
        assert_eq!(log.append(draft("next", None)).unwrap().0.seq, 3);
    }

    #[test]
    fn six_digit_segment_width_is_a_minimum_and_overflow_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::at(tmp.path()).with_segment_bytes(1);
        log.append(draft("one", None)).unwrap();
        let path = |index| tmp.path().join(segment_name(index));
        std::fs::rename(path(1), path(999_999)).unwrap();
        rebase_keeping(&log, &[]).unwrap();
        for seq in [2, 3] {
            assert_eq!(log.append(draft("next", None)).unwrap().0.seq, seq);
        }
        assert_eq!(log.segments().unwrap(), [1_000_000, 1_000_001]);
        assert_eq!(seqs(&log.history_readonly().unwrap()), [1, 2, 3]);
        std::fs::rename(path(1_000_001), path(u32::MAX)).unwrap();
        assert!(log.append(draft("overflow", None)).is_err());
        assert_eq!(seqs(&log.history_readonly().unwrap()), [1, 2, 3]);
    }

    #[test]
    fn compaction_retry_finishes_retirement_without_another_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::at(tmp.path());
        log.append(draft("message", None)).unwrap();
        rebase_keeping(&log, &[]).unwrap();
        let name = segment_name(1);
        let old = tmp.path().join(ARCHIVE_DIR).join(&name);
        let active = tmp.path().join(name);
        std::fs::copy(&old, &active).unwrap();
        let retry = || {
            log.rebase(|_, _| {
                Ok::<_, ()>(Rebase {
                    keep: vec![],
                    gone: vec![],
                })
            })
        };
        assert!(matches!(
            retry(),
            Err(AppendError::Log(LogError::Corrupt { .. }))
        ));
        std::fs::remove_file(&old).unwrap();
        assert!(retry().unwrap().is_none());
        assert!(old.exists() && !active.exists());
        assert_eq!(seqs(&log.history_readonly().unwrap()), [1]);
        log.append(draft("message", None)).unwrap();
        let base = tmp.path().join(BASE_FILE);
        let before = std::fs::read(&base).unwrap();
        std::fs::remove_file(old).unwrap();
        assert!(matches!(
            retry(),
            Err(AppendError::Log(LogError::Corrupt { .. }))
        ));
        assert_eq!(std::fs::read(&base).unwrap(), before);
    }

    #[test]
    fn publication_rechecks_the_guard_after_syncing_the_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let log = Log::at(tmp.path());
        log.append(draft("message", None)).unwrap();
        let staged = || {
            std::fs::read_dir(tmp.path())
                .unwrap()
                .flatten()
                .any(|f| f.file_name().to_string_lossy().starts_with(".olp-base-"))
        };
        let result = log.rebase_checked(|_, _| {
            Ok((
                Rebase {
                    keep: vec![],
                    gone: vec![],
                },
                || {
                    assert!(staged());
                    assert!(!tmp.path().join(BASE_FILE).exists());
                    Err("lease changed")
                },
            ))
        });
        assert!(matches!(result, Err(AppendError::Refused("lease changed"))));
        assert!(!staged() && !tmp.path().join(BASE_FILE).exists());
        assert_eq!(seqs(&log.read().unwrap()), [1]);
    }

    #[test]
    fn floor_stops_reading_base_once_events_begin() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::at(dir.path());
        log.append(draft("a", None)).unwrap();
        log.append(draft("b", None)).unwrap();
        rebase_keeping(&log, &[2]).unwrap();

        // Append trailing invalid UTF-8 after the first BaseLine::Event line.
        let base_path = dir.path().join(BASE_FILE);
        let mut file = OpenOptions::new().append(true).open(&base_path).unwrap();
        file.write_all(b"\xff\xfe\xfd\n").unwrap();
        drop(file);

        // `floor()` and `bytes()` stop at the first BaseLine::Event without reading the rest.
        let floor = log.floor().unwrap();
        assert_eq!(floor.upto, 2);
        assert!(log.bytes().unwrap().0 > 0);
        // `read()` reads all events and catches the corrupted trailing line.
        assert!(matches!(log.read(), Err(LogError::Corrupt { .. })));
    }
}
