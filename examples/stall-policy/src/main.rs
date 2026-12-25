//! Per-card reference policy. The OctoLoop tests run this same implementation.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Facts {
    quiet: u64,
    working_units: Vec<String>,
    cards: Vec<Card>,
}
#[derive(Deserialize)]
struct Card {
    number: u64,
    unit: String,
    partition: String,
    reason: String,
    claimed: bool,
    silent_seconds: i64,
    quiet: Option<u64>,
    phase: Option<String>,
    ownership: Option<Ownership>,
}

#[derive(Deserialize)]
struct Ownership {
    confirmed: bool,
    working: bool,
    expired: bool,
}

pub fn decide(input: Value) -> Value {
    let f: Facts = serde_json::from_value(input).expect("stall facts");
    let mut alerts = Vec::new();
    for card in &f.cards {
        let outer = card.partition == "inbox";
        let expired = !outer && card.ownership.as_ref().is_some_and(|o| o.expired);
        if !expired && card.silent_seconds < card.quiet.unwrap_or(f.quiet) as i64 {
            continue;
        }
        let peer = f
            .cards
            .iter()
            .any(|c| c.number != card.number && c.unit == card.unit && c.partition == "working");
        let busy = card.ownership.as_ref().map_or_else(
            || f.working_units.contains(&card.unit) && !peer,
            |o| o.confirmed && o.working,
        );
        if !outer && !expired && busy {
            continue;
        }
        let cause = if outer {
            format!("等外环:{}", card.reason)
        } else if expired {
            format!("{} 窗格租期已过，请核对本轮进度", card.unit)
        } else if matches!(
            card.phase.as_deref(),
            Some("review" | "active" | "rework" | "returned")
        ) {
            format!("{},{} 上该卡无进展", card.reason, card.unit)
        } else if card.claimed {
            format!("领取后没有回执,{} 上该卡无进展", card.unit)
        } else {
            format!("派出后没有领取,{} 上该卡无进展", card.unit)
        };
        alerts.push(
            json!({"number":card.number,"waits_on":if outer{"outer"}else{"unit"},"cause":cause}),
        );
    }
    json!({"stalled":!alerts.is_empty(),"alerts":alerts})
}

fn main() {
    // The normal policy request is one bare fact set. Batch replay uses
    // one numbered envelope per line and checks each returned identifier.
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("input");
    for line in input.lines() {
        let mut v: Value = serde_json::from_str(line).expect("request");
        if v.get("id").is_some() {
            let facts = v["facts"].take();
            println!("{}", json!({"id":v["id"],"decision":decide(facts)}));
        } else {
            println!("{}", decide(v));
        }
    }
}
