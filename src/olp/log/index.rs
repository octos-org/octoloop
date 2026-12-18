//! Derived lookup postings for immutable segments. The floor binds one
//! checksum per generation. Losing the accelerator always permits replay.
use super::{Event, Floor, Log, LogError, segment_name};
use crate::olp::{ops, proc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Generation {
    pub through: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_sha256: Option<String>,
}

impl Floor {
    pub fn active_generation(&self) -> u64 {
        self.generations.len().max(usize::from(self.upto > 0)) as u64 + 1
    }

    fn generation(&self, seq: u64) -> u64 {
        if self.generations.is_empty() && self.upto > 0 && seq > self.upto {
            return 2;
        }
        self.generations.partition_point(|g| g.through < seq) as u64 + 1
    }

    pub(super) fn valid_generations(&self) -> bool {
        let mut last = 0;
        for g in &self.generations {
            if g.through <= last
                || g.index_sha256
                    .as_ref()
                    .is_some_and(|s| s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                return false;
            }
            last = g.through;
        }
        last == 0 || last == self.upto
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Segment {
    sha256: String,
    first: u64,
    // Zero-based event positions in this segment. Offsets also allow a
    // receipt anywhere in a segment to be verified in constant time.
    offsets: Vec<usize>,
    keys: BTreeMap<String, Vec<usize>>,
    cards: BTreeMap<u64, Vec<usize>>,
}

type Postings = BTreeMap<u32, Segment>;

fn filename(through: u64) -> String {
    format!("through-{through}.json")
}

pub(super) struct Staged {
    through: u64,
    bytes: Vec<u8>,
}

impl Staged {
    pub(super) fn build(
        log: &Log,
        floor: &mut Floor,
        events: &[Event],
        through: u64,
    ) -> Result<Option<Self>, LogError> {
        if floor.upto == through {
            return Ok(None);
        }
        let mut live = events.iter().filter(|e| e.seq > floor.upto);
        let mut postings = Postings::new();
        for n in log.segments()?.into_iter().filter(|n| *n >= floor.segment) {
            let path = log.dir.join(segment_name(n));
            let bytes = fs::read(&path)?;
            if bytes.is_empty() {
                continue;
            }
            let mut entry = Segment {
                sha256: ops::digest(&bytes),
                ..Default::default()
            };
            let mut offset = 0;
            for (i, line) in bytes.split_inclusive(|c| *c == b'\n').enumerate() {
                let corrupt = || LogError::Corrupt {
                    file: path.clone(),
                    line: i + 1,
                    why: "建立索引时分段发生变化".into(),
                };
                let event: Event = serde_json::from_slice(line).map_err(|_| corrupt())?;
                if !line.ends_with(b"\n") || live.next() != Some(&event) {
                    return Err(corrupt());
                }
                if i == 0 {
                    entry.first = event.seq;
                }
                if let Some(card) = event.linked_card() {
                    entry.cards.entry(card).or_default().push(i);
                }
                if let Some(key) = event.key {
                    entry.keys.entry(key).or_default().push(i);
                }
                entry.offsets.push(offset);
                offset += line.len();
            }
            postings.insert(n, entry);
        }
        if live.next().is_some() {
            return Err(LogError::Busy);
        }
        let bytes = serde_json::to_vec(&postings).map_err(std::io::Error::other)?;
        if floor.generations.is_empty() && floor.upto > 0 {
            floor.generations.push(Generation {
                through: floor.upto,
                index_sha256: None,
            });
        }
        floor.generations.push(Generation {
            through,
            index_sha256: Some(ops::digest(&bytes)),
        });
        Ok(Some(Self { through, bytes }))
    }

    pub(super) fn publish(self, dir: &Path) -> ops::Result<()> {
        let dir = dir.join("index");
        ops::private_dir(&dir)?;
        proc::write_atomic_mode(&dir.join(filename(self.through)), &self.bytes, 0o600)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(in crate::olp) struct Lookup<'a> {
    pub key: Option<&'a str>,
    pub card: Option<u64>,
    pub generation: Option<u64>,
}

impl Lookup<'_> {
    pub(super) fn matches(&self, floor: &Floor, e: &Event) -> bool {
        self.key.is_none_or(|k| e.key.as_deref() == Some(k))
            && self.card.is_none_or(|n| e.linked_card() == Some(n))
            && self.generation.is_none_or(|n| n == floor.generation(e.seq))
    }
}

#[derive(Default)]
pub(super) struct Cache {
    generation: u64,
    postings: Postings,
}

impl Cache {
    pub(super) fn get(&mut self, log: &Log, floor: &Floor, head: u64, n: u32) -> Option<&Segment> {
        if head >= floor.upto {
            return None;
        }
        let number = floor.generation(head + 1);
        if self.generation != number {
            self.generation = number;
            self.postings.clear();
            let g = floor.generations.get(number as usize - 1)?;
            let expected = g.index_sha256.as_ref()?;
            let dir = log.dir.join("index");
            let path = dir.join(filename(g.through));
            if !dir.symlink_metadata().ok()?.is_dir() || !path.symlink_metadata().ok()?.is_file() {
                return None;
            }
            let bytes = fs::read(path).ok()?;
            if ops::digest(&bytes) != *expected {
                return None;
            }
            self.postings = serde_json::from_slice(&bytes).ok()?;
        }
        self.postings
            .get(&n)
            .filter(|segment| segment.first == head + 1 && !segment.offsets.is_empty())
    }
}

impl Segment {
    /// Process first, anchor and last records even on a miss, so both
    /// identity checks and EOF pagination agree with sequential replay.
    pub(super) fn visit(
        &self,
        mut file: File,
        path: &Path,
        lookup: Lookup<'_>,
        after: u64,
        mut take: impl FnMut(Event),
    ) -> Result<u64, LogError> {
        let corrupt = || LogError::Corrupt {
            file: path.to_owned(),
            line: 0,
            why: "归档分段与压缩时的摘要或索引不符".into(),
        };
        file.seek(SeekFrom::Start(0))?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        if ops::digest(&data) != self.sha256 {
            return Err(corrupt());
        }
        let last = self.offsets.len() - 1;
        let mut visit = |pos: usize| -> Result<(), LogError> {
            let start = *self.offsets.get(pos).ok_or_else(corrupt)?;
            let end = self.offsets.get(pos + 1).copied().unwrap_or(data.len());
            let event: Event = serde_json::from_slice(data.get(start..end).ok_or_else(corrupt)?)
                .map_err(|_| corrupt())?;
            if self.first.checked_add(pos as u64) != Some(event.seq) {
                return Err(corrupt());
            }
            take(event);
            Ok(())
        };
        let anchor = after.saturating_sub(self.first).min(last as u64) as usize;
        visit(0)?;
        if anchor > 0 {
            visit(anchor)?;
        }
        if lookup.card.is_none() && lookup.key.is_none() {
            for pos in (anchor + 1)..last {
                visit(pos)?;
            }
        } else {
            let positions = match lookup.key {
                Some(k) => self.keys.get(k),
                None => lookup.card.and_then(|n| self.cards.get(&n)),
            };
            for &pos in positions.into_iter().flatten() {
                if pos > anchor && pos < last {
                    visit(pos)?;
                }
            }
        }
        if last > anchor {
            visit(last)?;
        }
        self.first.checked_add(last as u64).ok_or_else(corrupt)
    }
}
