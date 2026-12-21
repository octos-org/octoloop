//! Read-only health projections plus a local, non-authoritative compaction
//! counter. Never put failed attempts in the log they failed to validate.
use super::compact::{Failed, Outcome, Retention};
use super::log::Event;
use super::{cards, inbox, ops, watcher};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Compactions {
    attempts: u64,
    compacted: u64,
    skipped: u64,
    failed: u64,
    last_attempt_at: Option<String>,
    trigger: Option<String>,
    result: Option<String>,
    last_plan_at: Option<String>,
    retained_by: Option<Retention>,
}

fn counters(path: &Path) -> PathBuf {
    let tag = ops::digest(watcher::target(path).as_bytes());
    watcher::registry()
        .join("metrics")
        .join(format!("compact-{tag}.json"))
}

pub(super) fn compactions(path: &Path) -> ops::Result<Value> {
    Ok(serde_json::to_value(
        ops::read::<Compactions>(&counters(path))?.unwrap_or_default(),
    )?)
}

pub(super) fn record(
    path: &Path,
    trigger: &str,
    result: &Result<Outcome, Failed>,
) -> ops::Result<()> {
    let file = counters(path);
    let mut mkdir = std::fs::DirBuilder::new();
    mkdir.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        mkdir.mode(0o700);
    }
    mkdir.create(watcher::registry())?;
    ops::private_dir(&watcher::registry().join("metrics"))?;
    let _guard = watcher::claim_path(&file)?;
    let mut c = ops::read::<Compactions>(&file)?.unwrap_or_default();
    c.attempts = c.attempts.saturating_add(1);
    c.last_attempt_at = Some(Utc::now().to_rfc3339());
    c.trigger = Some(trigger.into());
    c.result = Some(
        match result {
            Ok(outcome) => {
                if outcome.skipped.is_none()
                    || outcome.events_before > 0
                    || outcome.bytes_before == 0
                {
                    c.retained_by = Some(outcome.retained_by.clone());
                    c.last_plan_at.clone_from(&c.last_attempt_at);
                }
                if outcome.compacted {
                    c.compacted = c.compacted.saturating_add(1);
                    "compacted"
                } else {
                    c.skipped = c.skipped.saturating_add(1);
                    "skipped"
                }
            }
            Err(e) => {
                c.failed = c.failed.saturating_add(1);
                match e {
                    Failed::Differs(_) => "refused",
                    Failed::Log(_) => "log_error",
                }
            }
        }
        .into(),
    );
    ops::save(&file, &c)
}

/// A question is actionable at its opening event. For cards the unit's
/// original delivery or the last inbox transition is what needs attention.
/// Do not report an observation time as the date of an old imported event.
pub(super) fn outstanding(events: &[Event]) -> Value {
    let mut latest = BTreeMap::new();
    let mut units = BTreeSet::new();
    let mut without_pane = BTreeSet::new();
    let mut selected: BTreeSet<u64> = cards::pending_questions(events)
        .into_iter()
        .map(|q| q.line as u64)
        .collect();
    for e in events {
        if let Some(n) = e.card {
            latest.insert(n, e.seq);
            if e.kind == "dispatched" && e.unit.is_some() {
                units.insert(n);
                if e.data["pane"].as_str().unwrap_or_default().is_empty() {
                    without_pane.insert(n);
                }
            }
        }
    }
    for e in events {
        if let Some(n) = e.card {
            if e.kind == "voided"
                || (e.kind == "progress" && e.data["node"] == "claimed")
                || (e.kind == "ack" && without_pane.contains(&n))
            {
                units.remove(&n);
            }
        }
    }
    for item in inbox::items(
        &mut cards::scan(events),
        chrono::Local::now().date_naive(),
        |_| true,
    ) {
        if item.partition == inbox::Partition::Inbox {
            if let Some(seq) = latest.get(&item.number) {
                selected.insert(*seq);
            }
        }
    }
    let mut unknown = 0;
    let mut oldest = None;
    let mut count = 0;
    for e in events {
        let pending_delivery = e.kind == "dispatched" && e.card.is_some_and(|n| units.contains(&n));
        if !(selected.contains(&e.seq) || pending_delivery) {
            continue;
        }
        count += 1;
        if let Some(at) = e.occurred_at() {
            if oldest.is_none_or(|(prior, _)| at < prior) {
                oldest = Some((at, e.seq));
            }
        } else {
            unknown += 1;
        }
    }
    json!({"events":count,"unknown_timestamps":unknown,"oldest_at":oldest.map(|(t,_)|t.to_rfc3339()),"oldest_seq":oldest.map(|(_,n)|n)})
}
