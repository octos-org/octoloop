//! Opt-in load-ranking example for both Relax and a compiled command.
//! Never infer eligibility from counts. The Hub decides eligibility.
use serde_json::{Value, json};

pub fn decide(facts: Value) -> Value {
    let candidate = facts["candidates"]
        .as_array()
        .expect("dispatch facts")
        .iter()
        .filter(|c| c["eligible"] == true)
        .min_by_key(|c| {
            let cap = &c["capacity"];
            let load = &cap["load"];
            let pressure = load["pressure_bps"]
                .as_u64()
                .or_else(|| c["open_cards"].as_u64())
                .unwrap_or(u64::MAX);
            (
                pressure,
                cap["review_backlog"].as_u64().unwrap_or(0),
                load["last_dispatch_seq"].as_u64().unwrap_or(0),
                c["unit"].as_str().unwrap_or_default(),
            )
        });
    // An omitted pane preserves the Hub's oldest eligible pane.
    json!({"unit":candidate.map(|c|&c["unit"])})
}

fn main() {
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
