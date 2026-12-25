//! `octoscode olp card open|ack|accept|return|void|snooze` — the writes of
//! a card's life, as events in the log. Each is decided and appended under
//! the log's lock: a card number is the next free one, a key is written
//! once, and an event about a card that does not exist or was voided is
//! refused there and then.
//!
//! Exit codes: 0 written (or already there, same key); 1 refused by a rule;
//! 2 usage; 4 the log could not be read or written; 6 the outer-duty lease
//! is no longer valid (the outer loop's writes only); 10 `ack` recorded
//! `blocked` with `--fail-on-blocked` / `OLP_FAIL_ON_BLOCKED=1`.

use serde_json::json;

use super::log::{AppendError, Draft, Event, Log};

struct Args {
    log: String,
    by: Option<String>,
    key: Option<String>,
    attempt: Option<u64>,
    parent_attempt: Option<u64>,
    until: Option<String>,
    fail_on_blocked: bool,
    rest: Vec<String>,
}

fn usage(action: &str) -> &'static str {
    match action {
        "ack" => {
            "用法: octoscode olp card ack --log <目录> <N> <done|wontdo|blocked> <说明…> [--by 署名] [--key K] [--attempt-seq S] [--fail-on-blocked]"
        }
        "snooze" => {
            "用法: octoscode olp card snooze --log <目录> <N> --until YYYY-MM-DD <等什么…> [--by 署名]"
        }
        "return" => {
            "用法: octoloop card return --log <目录> <N> <说明…> [--parent-attempt-seq S] [--key K] [--by 署名]"
        }
        "void" => "用法: octoscode olp card void --log <目录> <N> [说明…] [--by 署名]",
        _ => {
            "用法: octoscode olp card accept|return --log <目录> <N> <说明…> [--by 署名] [--key K]"
        }
    }
}

fn parse(argv: &[String]) -> Result<Option<Args>, String> {
    let mut args = Args {
        log: String::new(),
        by: None,
        key: None,
        attempt: None,
        parent_attempt: None,
        until: None,
        fail_on_blocked: false,
        rest: Vec::new(),
    };
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let mut value = || {
            words
                .next()
                .cloned()
                .ok_or_else(|| format!("{word} 需要一个值"))
        };
        match word.as_str() {
            "-h" | "--help" => return Ok(None),
            "--fail-on-blocked" => args.fail_on_blocked = true,
            "--log" => args.log = value()?,
            "--by" => args.by = Some(value()?),
            "--key" => args.key = Some(value()?),
            "--until" => args.until = Some(value()?),
            "--parent-attempt-seq" if args.parent_attempt.is_none() => {
                args.parent_attempt = Some(super::cards::parse_attempt(&value()?)?)
            }
            "--attempt-seq" if args.attempt.is_none() => {
                args.attempt = Some(super::cards::parse_attempt(&value()?)?)
            }
            other if other.starts_with("--") => return Err(format!("不认识的参数: {other}")),
            other => args.rest.push(other.to_string()),
        }
    }
    if args.log.is_empty() {
        return Err("缺少 --log <日志目录>".to_string());
    }
    Ok(Some(args))
}

/// A herdr pane id such as `w1:p2`.
pub fn is_pane(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
}

fn single_line(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains(['\n', '\r'])
}

/// True if `s` contains ASCII or fullwidth Chinese parentheses.
pub(super) fn has_parens(s: &str) -> bool {
    s.contains(['(', ')', '（', '）'])
}

/// True when `OLP_FAIL_ON_BLOCKED=1` is set in the environment.
pub(super) fn fail_on_blocked_env() -> bool {
    std::env::var("OLP_FAIL_ON_BLOCKED").ok().as_deref() == Some("1")
}

/// A signature goes inside `外环(…)` / `内环(…)`: one line, no brackets.
fn signature(role: &str, by: Option<&str>, default: &str) -> Result<String, String> {
    let by = by.unwrap_or(default).trim();
    if !single_line(by) || has_parens(by) {
        return Err("--by 必须是非空的单行,不含括号".to_string());
    }
    Ok(format!("{role}({by})"))
}

enum Refusal {
    /// Exit 1: a rule said no.
    Rule(String),
}

/// The card `n` as the log has it: `Err` when there is no such card or it
/// was voided — nothing more is written about either.
fn open_card(events: &[Event], n: u64) -> Result<(), Refusal> {
    if !events
        .iter()
        .any(|e| e.kind == "dispatched" && e.card == Some(n))
    {
        return Err(Refusal::Rule(format!("没有 #{n} 这张卡")));
    }
    if events
        .iter()
        .any(|e| e.kind == "voided" && e.card == Some(n))
    {
        return Err(Refusal::Rule(format!("#{n} 已被改判作废,不再接受写入")));
    }
    Ok(())
}

fn finish(prog: &str, result: Result<Vec<Event>, AppendError<Refusal>>) -> Result<Vec<Event>, i32> {
    result.map_err(|e| match e {
        AppendError::Refused(Refusal::Rule(why)) => {
            eprintln!("{prog}: {why},未写入");
            1
        }
        AppendError::Log(e) => {
            eprintln!("{prog}: {e}");
            4
        }
    })
}

/// `action` is the word after `olp card`; `argv` what follows it.
pub fn run(action: &str, argv: &[String]) -> i32 {
    if action == "open" {
        return super::dispatch::open(argv);
    }
    let prog = format!("olp card {action}");
    let args = match parse(argv) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{}", usage(action));
            return 0;
        }
        Err(why) => {
            eprintln!("{prog}: {why}\n{}", usage(action));
            return 2;
        }
    };
    let fail = |why: &str| {
        eprintln!("{prog}: {why}\n{}", usage(action));
        2
    };
    let log = Log::at(&args.log);
    if args.fail_on_blocked && action != "ack" {
        return fail("--fail-on-blocked 只适用于 ack");
    }
    if args.attempt.is_some() && action != "ack" {
        return fail("--attempt-seq 只适用于 ack");
    }
    let Some(n) = args
        .rest
        .first()
        .and_then(|w| w.parse::<u64>().ok())
        .filter(|n| *n > 0)
    else {
        return fail("缺少卡号");
    };
    let outer = action != "ack";
    let actor = match signature(
        if outer { "外环" } else { "内环" },
        args.by.as_deref(),
        if outer { "hub" } else { "本机" },
    ) {
        Ok(actor) => actor,
        Err(why) => return fail(&why),
    };
    let (kind, words, mut data) = match action {
        "ack" => {
            let Some(result) = args
                .rest
                .get(1)
                .filter(|r| matches!(r.as_str(), "done" | "wontdo" | "blocked"))
            else {
                return fail("结果只能是 done、wontdo 或 blocked");
            };
            ("ack", &args.rest[2..], json!({ "result": result }))
        }
        "accept" => ("accepted", &args.rest[1..], json!({})),
        "return" => ("returned", &args.rest[1..], json!({})),
        "void" => ("voided", &args.rest[1..], json!({})),
        "snooze" => {
            let Some(until) = &args.until else {
                return fail("缺少 --until YYYY-MM-DD");
            };
            if chrono::NaiveDate::parse_from_str(until, "%Y-%m-%d").is_err() || until.len() != 10 {
                return fail("--until 不是合法日期(YYYY-MM-DD)");
            }
            ("snoozed", &args.rest[1..], json!({ "until": until }))
        }
        _ => return fail("没有这个动作"),
    };
    if let Some(a) = args.parent_attempt {
        if action != "return" {
            return fail("--parent-attempt-seq 只适用于下级返工");
        }
        data["parent_attempt_seq"] = a.into();
    }
    let said = words.join(" ");
    if kind != "voided" && said.trim().is_empty() {
        return fail("缺少说明(done 附证据,wontdo 附理由,blocked、打回、搁置附原因)");
    }
    if said.contains(['\n', '\r']) {
        return fail("说明必须是单行");
    }
    // The inbox reads a snooze's date from the start of its text.
    data["text"] = json!(match (&args.until, kind) {
        (Some(until), "snoozed") => format!(" 至 {until}:{}", said.trim()),
        _ => said.trim().to_string(),
    });
    if outer {
        if let Err(code) = super::duty::gate(&prog) {
            return code;
        }
    }
    let is_blocked_ack =
        action == "ack" && data.get("result").and_then(|v| v.as_str()) == Some("blocked");
    let fail_on_blocked = args.fail_on_blocked || fail_on_blocked_env();
    let mut draft = Draft {
        kind: kind.to_string(),
        card: Some(n),
        actor,
        unit: None,
        key: args.key.clone(),
        data,
    };
    // Preserve the idempotent-key path. A failed preflight is enforced
    // only if this request would actually append a new acceptance.
    let proof = if action == "accept" {
        super::approval::evidence::prepare(&log, std::path::Path::new(&args.log), n)
    } else {
        Ok(None)
    };
    let written = finish(
        &prog,
        log.append_with_floor(|events, floor| {
            if action == "ack" {
                super::cards::bind_attempt(events, n, args.attempt, &mut draft)
                    .map_err(Refusal::Rule)?;
            }
            if let Some(key) = &draft.key {
                if let Some(first) = log
                    .event_for_key(events, floor, key)
                    .map_err(|e| Refusal::Rule(e.to_string()))?
                {
                    // The same key is the same thing said again, or it is
                    // a mistake: it never silently stands for another.
                    if first.card == draft.card
                        && first.kind == draft.kind
                        && (first.data == draft.data || !matches!(action, "ack" | "return"))
                    {
                        return Ok(Vec::new()); // said before: nothing to add
                    }
                    return Err(Refusal::Rule(format!(
                        "键 {key} 已用于第 {} 条事件({}{}),与这次要写的不是同一件事",
                        first.seq,
                        first.kind,
                        first.card.map(|c| format!(" #{c}")).unwrap_or_default()
                    )));
                }
            }
            if floor.gone.contains_key(&n) {
                return Err(Refusal::Rule(format!(
                    "#{n} 已了结并归档,不再接受写入(全过程见 olp log history)"
                )));
            }
            open_card(events, n)?;
            if matches!(action, "return" | "void") {
                super::project::Registry::check_transition(events, n, action == "return")
                    .map_err(|e| Refusal::Rule(e.1))?;
            }
            // A return of already settled work creates a new occupied
            // slot. A correction on an active card keeps its existing one.
            if action == "return"
                && super::cards::unit_of(events, n).flatten().is_some()
                && super::cards::settled(events, chrono::Local::now().date_naive()).contains(&n)
            {
                super::task::schedule::capacity(events, super::dispatch::Mode::Manual)
                    .map_err(Refusal::Rule)?;
            }
            if action == "accept" {
                let verified = proof.as_ref().map_err(|e| Refusal::Rule(e.1.clone()))?;
                super::approval::evidence::commit(
                    &log,
                    floor,
                    events,
                    n,
                    verified.as_ref(),
                    &mut draft,
                )
                .map_err(|e| Refusal::Rule(e.1))?;
            }
            if args.parent_attempt.is_some()
                && !events.iter().any(|e| {
                    e.card == Some(n)
                        && e.kind == "dispatched"
                        && super::relay::parent_of(e).is_some()
                })
            {
                return Err(Refusal::Rule("该卡没有上级卡".into()));
            }
            Ok(vec![draft])
        }),
    );
    match written {
        Ok(events) => {
            if events.is_empty() {
                println!("#{n}:同一个键已经写过,没有重复写入");
            } else {
                println!("#{n}:已记录 {kind}");
            }
            if is_blocked_ack && fail_on_blocked {
                eprintln!("{prog}: 已记录 blocked 回执(退出码 10)");
                10
            } else {
                0
            }
        }
        Err(code) => code,
    }
}

/// Unassigned cards never enter a unit's inbox. All delivery is in dispatch.
pub(super) fn open_unassigned(
    log: &Log,
    actor: String,
    data: serde_json::Value,
    key: Option<String>,
    json: bool,
) -> i32 {
    let prog = "olp card open";
    if key.as_deref().is_some_and(|k| k.starts_with("task/")) {
        eprintln!("{prog}: task/ 键保留给 task dispatch");
        return 2;
    }
    let mut reused: Option<u64> = None;
    let result = log.append_with_floor(|events, floor| {
        if let Some(key) = &key {
            if let Some(first) = log
                .event_for_key(events, floor, key)
                .map_err(|e| Refusal::Rule(e.to_string()))?
            {
                // The same key is the same card, or it is a mistake.
                if first.kind != "dispatched" || first.unit.is_some() || first.data != data {
                    return Err(Refusal::Rule(format!(
                        "键 {key} 已绑定 #{},与本次立卡的内容不符",
                        first.card.unwrap_or(0)
                    )));
                }
                let voided = |e: &super::log::Event| e.card == first.card && e.kind == "voided";
                let archived = first.card.is_some_and(|n| floor.gone.contains_key(&n));
                if events.iter().any(voided)
                    || (archived
                        && !log
                            .page(first.seq, 1, voided)
                            .map_err(|e| Refusal::Rule(e.to_string()))?
                            .events
                            .is_empty())
                {
                    return Err(Refusal::Rule(format!(
                        "键 {key} 对应的卡已作废，不能重新立卡"
                    )));
                }
                reused = first.card;
                return Ok(Vec::new());
            }
        }
        let next = events
            .iter()
            .filter(|e| e.kind == "dispatched")
            .filter_map(|e| e.card)
            .max()
            .unwrap_or(0)
            .max(floor.max_card)
            .checked_add(1)
            .ok_or_else(|| Refusal::Rule("卡号已用尽".into()))?;
        Ok(vec![Draft {
            kind: "dispatched".to_string(),
            card: Some(next),
            actor,
            unit: None,
            key: key.clone(),
            data: data.clone(),
        }])
    });
    let written = match finish(prog, result) {
        Ok(written) => written,
        Err(code) => return code,
    };
    let created = !written.is_empty();
    let Some(number) = written.first().and_then(|e| e.card).or(reused) else {
        eprintln!("{prog}: 没有得到卡号");
        return 4;
    };
    if json {
        println!(
            "{}",
            json!({ "number": number, "created": created, "unit": null, "key": key })
        );
    } else {
        if created {
            println!("已立卡 #{number}");
        } else {
            println!("#{number} 已在日志里(同一个键),没有重复立卡");
        }
        println!("{number}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_rejects_ascii_and_fullwidth_parentheses() {
        assert_eq!(
            signature("外环", Some("hub-1"), "hub").unwrap(),
            "外环(hub-1)"
        );
        for bad in ["a(b)", "a)b", "a（b", "a）b", "hub（测试）"] {
            assert!(
                signature("外环", Some(bad), "hub").is_err(),
                "should reject {bad:?}"
            );
        }
    }
}
