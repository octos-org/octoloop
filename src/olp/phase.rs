//! Read model for the current attempt. The inbox still owns disposition
//! (including expiration of snoozes), never the dashboard or a policy.
use super::inbox::Partition;
use super::log::Event;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Waiting,
    Claimed,
    Active,
    Review,
    Rework,
    Returned,
    Inbox,
    Blocked,
    Snoozed,
    Accepted,
    Voided,
    Settled,
}

impl Phase {
    /// A checkpoint during review or a duplicate pickup does not start work again.
    pub(super) fn progress(self, node: &str) -> Self {
        use Phase::*;
        match (self, node) {
            (Waiting, "claimed") => Claimed,
            (Waiting | Claimed, "worker_checkpoint") => Active,
            (Returned, "claimed" | "worker_checkpoint") | (_, "rework") => Rework,
            (_, "review") => Review,
            _ => self,
        }
    }

    pub(super) fn working_label(self) -> Option<&'static str> {
        Some(match self {
            Self::Waiting => "已派出，尚无领取记录",
            Self::Claimed => "内环已领取",
            Self::Active => "内环执行中",
            Self::Review => "内环交叉复核中",
            Self::Rework => "内环返工中",
            Self::Returned => "已打回，等待本轮返工进度",
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Activity {
    pub phase: Phase,
    pub phase_since: String,
    pub attempt_seq: u64,
    pub claimed: bool,
    pub claimed_at: Option<String>,
    pub review_round: Option<u64>,
    /// The destination of the dispatch, not proof of a running process.
    pub dispatch_pane: Option<String>,
    pub checkpoint_seq: Option<u64>,
    pub action_seq: u64,
    pub action_ts: String,
    pub action_kind: String,
}

pub(super) fn by_card(events: &[Event]) -> BTreeMap<u64, Vec<&Event>> {
    let mut index = BTreeMap::new();
    for e in events {
        if let Some(n) = e.card {
            index.entry(n).or_insert_with(Vec::new).push(e);
        }
    }
    index
}

/// Pre-attempt logs had no stamp. Never accept a mismatched or malformed stamp.
pub(super) fn matches_attempt(event: &Event, attempt: u64) -> bool {
    event
        .data
        .get("attempt_seq")
        .is_none_or(|a| a.as_u64() == Some(attempt))
}

pub(super) fn inspect(partition: Partition, events: &[&Event]) -> Activity {
    use Phase::*;
    let start = events
        .iter()
        .rposition(|e| e.kind == "returned")
        .or_else(|| events.iter().position(|e| e.kind == "dispatched"))
        .expect("an inbox entry always has a dispatch");
    let first = events[start];
    let mut phase = if first.kind == "returned" {
        Returned
    } else {
        Waiting
    };
    let mut since = first;
    let mut disposition = first;
    let mut action = first;
    let mut accepted = None;
    let mut voided = None;
    let mut snooze = None;
    let mut claimed_at = None;
    let mut review_round = None;
    let mut checkpoint_seq = None;
    let dispatch_pane = events
        .iter()
        .find(|e| e.kind == "dispatched")
        .and_then(|e| e.data["pane"].as_str())
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    for &e in &events[start + 1..] {
        match e.kind.as_str() {
            "progress" if matches_attempt(e, first.seq) => {
                let node = e.data["node"].as_str().unwrap_or_default();
                match node {
                    "claimed" => {
                        claimed_at.get_or_insert_with(|| e.ts.clone());
                    }
                    "review" | "rework" => {
                        review_round = e.data["round"].as_u64().or(review_round);
                    }
                    "worker_checkpoint" => checkpoint_seq = Some(e.seq),
                    "undelivered" => {
                        if disposition.kind == "dispatched" {
                            disposition = e;
                        }
                        continue;
                    }
                    _ => continue,
                }
                let next = phase.progress(node);
                if next != phase {
                    phase = next;
                    since = e;
                }
                action = e;
            }
            "snoozed" => snooze = Some(e),
            "ack" | "pushed" => {
                disposition = e;
                action = e;
            }
            "accepted" => accepted = Some(e),
            "voided" => voided = Some(e),
            "archived" => disposition = e,
            _ => {}
        }
    }
    let (phase, since) = match partition {
        Partition::Working => (phase, since),
        Partition::Snoozed => (Snoozed, snooze.unwrap_or(disposition)),
        Partition::Inbox
            if disposition.kind == "ack" && disposition.data["result"] == "blocked" =>
        {
            (Blocked, disposition)
        }
        Partition::Inbox => (Inbox, disposition),
        Partition::Settled => match (voided, accepted) {
            (Some(e), _) => (Voided, e),
            (_, Some(e)) => (Accepted, e),
            _ => (Settled, disposition),
        },
    };
    Activity {
        phase,
        phase_since: since.ts.clone(),
        attempt_seq: first.seq,
        claimed: claimed_at.is_some(),
        claimed_at,
        review_round,
        dispatch_pane,
        checkpoint_seq,
        action_seq: action.seq,
        action_ts: action.ts.clone(),
        action_kind: action.kind.clone(),
    }
}
