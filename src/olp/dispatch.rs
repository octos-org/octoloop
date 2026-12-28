//! `octoscode olp card dispatch <单元> --log <目录> …` — dispatch a card in
//! one step: is the unit healthy, can it run the reviewers the card names,
//! is it free, then write the card. The checks that read the log and the
//! write happen under the log's lock, so two dispatches cannot both find
//! the unit free.
//!
//! Delivery is the log itself: with `--wake <窗格>` the card names a pane
//! and sits in the unit's inbox, where the unit's watcher finds it
//! (`olp remote watch`). Nothing is typed into a pane from the hub.
//!
//! Exit codes: 0 dispatched (or already there, same key); 1 refused by a
//! rule, nothing written; 2 usage; 4 the log could not be read or written;
//! 6 the outer-duty lease is no longer valid.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::capacity;
use super::card::is_pane;
use super::inbox::{Partition, items};
use super::log::{AppendError, Draft, Event, Floor, Log};
use super::ops::{self, Fault};
use super::policy;
use super::policy_status::{Comparison, Hook, Outcome};
use super::protect::{Binding, Protection};
use super::unit;

const USAGE: &str = "用法: octoscode olp card dispatch <单元号|auto> --log <日志目录> --title <标题> [选项]  (正文从 stdin)
      octoscode olp card dispatch --replay <样本文件> [--policy 命令 | --policy-crate 目录] [--json]

  --resource ID --generation N  绑定已确认释放的资源及其代次\n  --protect-manifest FILE  在项目清单基础上增加资源限制\n  --require-tool NAME  要求 capacity.json 为该单元登记此工具，可重复
  --impl AGENT        单元里由哪种内环实现
  --review A[,B…]     单元里由哪些内环对抗复验
  --avoid 文本        冻结相对路径或目录(含空格用 path: 前缀)，可重复；含空格的普通说明仅供复验
  --verify-of M       这是 #M 的回测卡:不能派给做 #M 的那台单元
  --parent P          这张卡是上级卡 #P 拆出来的本地卡(下级 hub 上用,通常经 olp relay open)
  --parent-attempt-seq S  绑定上级卡的激活序号，交付时沿用\n  --wake 窗格         卡送到这台单元的这个窗格(进它的收件箱,由单元值守唤醒)
  --key K             幂等键;不给时由单元号、标题、正文与分工算出
  --by 署名           默认 hub
  --skip-health       不查单元健康,也不核对复验方(登记没部署时)
  --allow-busy        单元还占着别的卡也派
  --allow-backlog     等外环裁决的卡已到上限(olp tune 的 review_backlog_max)也派
  --allow-reviewers   复验方不在单元心跳里、或没登录也派(operator 点名时)
  --stale-after 秒    心跳多久算失联,默认 180
  --policy 命令       auto 选单元时改问外部策略(也可设 OLP_DISPATCH_POLICY);失败时退回内置规则
  --strict-policy     auto 策略缺失、失败或越权时拒绝派单
  --policy-crate 目录 用 Relax 从源码跑一个 Rust 策略包(需要 --features relax)
  --shadow-outbox 文件  内置 auto 判定另存脱敏事实，离线使用 policy shadow\n  --samples 文件      auto 选单元时把事实与判定记进样本(最多 2000 行;也可设 OLP_DISPATCH_SAMPLES)
  --replay 文件       不派卡,用样本里的事实重算并比较判定(全同退出码 0,有不同退出码 1)
  --json              以 JSON 输出结果

auto:只用于事件日志(--log),按候选单元的健康、复验方与占用自动挑一台(默认取字母序最前的合格单元,
或交由外部策略挑选并校验)。
Markdown 板:把 --log 换成 --board <板>(不支持 auto)。卡写进板里,--wake 经 herdr 往窗格发一句话;署名用
--signature(默认 外环(hub)),--date 指定标题里的日期;不核对复验方。退出码另有 5:已写板但
唤醒失败,原样重跑即可。
退出码:0 成功;1 被规则拒绝(或 --replay 有差异),未写入;2 用法;4 日志或样本读写失败;6 主审权已失效";

/// A samples file keeps this many lines; the older half goes when it is full.
const MAX_SAMPLES: usize = 2000;

/// Facts handed to a dispatch policy when choosing a unit for `auto`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Facts {
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    impl_by: Option<String>,
    #[serde(default)]
    review: Vec<String>,
    candidates: Vec<Candidate>,
}

/// One registered unit's state at dispatch time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Candidate {
    unit: String,
    state: String,
    dispatchable: bool,
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    permission: String,
    #[serde(default)]
    reviewers: Vec<String>,
    open_cards: usize,
    #[serde(default)]
    missing_reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capacity: Option<Offer>,
    eligible: bool,
}

/// The Hub supplies an immutable assignment and, in adaptive mode, the
/// interchangeable primary panes. Policies cannot add capacity or reviewers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Offer {
    max_active: usize,
    review_backlog: usize,
    free_panes: usize,
    allocation: Option<capacity::Allocation>,
    refusal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load: Option<capacity::Load>,
}

/// What a dispatch rule or policy decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Decision {
    unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// One line of a dispatch samples file: what was known and what was decided.
#[derive(Serialize, Deserialize)]
struct Sample {
    ts: String,
    facts: Facts,
    builtin: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_error: Option<String>,
}

impl Candidate {
    fn rank(&self) -> (u32, usize, u64, &str) {
        let offer = self.capacity.as_ref();
        match offer.and_then(|o| o.load.as_ref().map(|load| (o, load))) {
            Some((o, load)) => (
                load.pressure_bps,
                o.review_backlog,
                load.last_dispatch_seq,
                &self.unit,
            ),
            None => (0, 0, 0, &self.unit),
        }
    }

    fn default_pane(&self) -> Option<String> {
        let offer = self.capacity.as_ref()?;
        offer.load.as_ref()?;
        offer
            .allocation
            .as_ref()?
            .slots
            .first()
            .map(|s| s.pane.clone())
    }
}

/// With no load data the first three sort keys are zero, retaining the
/// historic alphabetical choice for unconfigured hubs and legacy samples.
fn builtin(facts: &Facts) -> Decision {
    let chosen = facts
        .candidates
        .iter()
        .filter(|c| c.eligible)
        .min_by_key(|c| c.rank());
    Decision {
        unit: chosen.map(|c| c.unit.clone()),
        pane: chosen.and_then(Candidate::default_pane),
        reason: None,
    }
}

/// Ask an external policy to choose a unit. It may only pick an eligible
/// candidate from `facts.candidates` (or explicitly return `{"unit": null}`
/// with an optional short single-line reason); anything else is refused and
/// the caller falls back to [`builtin`].
fn ask_policy(source: &policy::Source, facts: &Facts) -> Result<Decision, String> {
    let input = serde_json::to_vec(facts).map_err(|e| e.to_string())?;
    let line = policy::ask(source, input)?;
    validate_policy(facts, &line)
}

impl super::shadow::Rules for Facts {
    type Decision = Decision;
    const HOOK: Hook = Hook::Dispatch;
    fn builtin(&self) -> Decision {
        builtin(self)
    }
    fn check(&self, raw: &str) -> Result<Decision, String> {
        validate_policy(self, raw)
    }

    fn redact(&mut self) {
        self.title.clear();
    }
    fn summary(d: &Decision) -> serde_json::Value {
        json!({"unit":d.unit,"pane":d.pane})
    }
    fn compare(a: &Decision, b: &Decision) -> Comparison {
        if a.unit == b.unit {
            if a.pane == b.pane {
                Comparison::Same
            } else {
                Comparison::Pane
            }
        } else if b.unit.is_none() {
            Comparison::Defer
        } else {
            Comparison::Selection
        }
    }
}

fn validate_policy(facts: &Facts, line: &str) -> Result<Decision, String> {
    let raw: serde_json::Value =
        serde_json::from_str(line).map_err(|e| format!("输出不是约定的 JSON: {e}"))?;
    if !raw.as_object().is_some_and(|obj| obj.contains_key("unit")) {
        return Err("输出缺少 unit 字段".to_string());
    }
    if raw.get("allocation").is_some() {
        return Err("策略不可另行指定窗格或占用".into());
    }
    let mut decision: Decision =
        serde_json::from_value(raw).map_err(|e| format!("输出不是约定的 JSON: {e}"))?;
    if let Some(reason) = &decision.reason {
        if reason.chars().count() > 200 || reason.contains(['\n', '\r']) {
            return Err("reason 必须是不超过 200 字的单行".to_string());
        }
    }
    if let Some(unit) = &decision.unit {
        match facts.candidates.iter().find(|c| &c.unit == unit) {
            None => return Err(format!("单元 {unit} 不在候选列表里")),
            Some(c) if !c.eligible => return Err(format!("单元 {unit} 不符合派卡条件")),
            Some(c) => match decision.pane.as_deref() {
                None => decision.pane = c.default_pane(),
                Some(pane)
                    if c.capacity
                        .as_ref()
                        .and_then(|o| o.load.as_ref())
                        .is_some_and(|load| load.choices.iter().any(|s| s.pane == pane)) => {}
                Some(_) => return Err("策略选择了未获准的窗格".into()),
            },
        }
    } else if decision.pane.is_some() {
        return Err("暂缓派单不能指定窗格".into());
    }
    Ok(decision)
}

/// Append one sample to `path`, keeping at most `MAX_SAMPLES` lines.
fn record_sample(path: &Path, sample: &Sample) -> Result<(), String> {
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().filter(|l| !l.trim().is_empty()).collect();
    let line = serde_json::to_string(sample).map_err(|e| e.to_string())?;
    if lines.len() >= MAX_SAMPLES {
        lines.drain(..lines.len() - MAX_SAMPLES / 2);
    }
    lines.push(&line);
    let body = lines.join("\n") + "\n";
    super::proc::write_atomic(path, body.as_bytes()).map_err(|e| e.to_string())
}

/// How two dispatch decisions on the same facts differ.
fn differences(ours: &Decision, theirs: &Decision, names: (&str, &str)) -> Vec<String> {
    if ours.unit == theirs.unit && ours.pane == theirs.pane {
        return Vec::new();
    }
    let show = |d: &Decision| {
        let unit = d.unit.as_ref().map(|name| match &d.pane {
            Some(p) => format!("{name}/{p}"),
            None => name.clone(),
        });
        match (&unit, d.reason.as_deref().filter(|r| !r.is_empty())) {
            (Some(unit), Some(reason)) => format!("{unit}({reason})"),
            (Some(unit), None) => unit.clone(),
            (None, Some(reason)) => format!("不派({reason})"),
            (None, None) => "不派".to_string(),
        }
    };
    vec![format!(
        "{}选 {},{}选 {}",
        names.0,
        show(ours),
        names.1,
        show(theirs)
    )]
}

/// `--replay`: decide again on recorded dispatch samples and compare.
fn replay(prog: &str, file: &str, source: Option<&policy::Source>, as_json: bool) -> i32 {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{prog}: 读不了样本文件 {file}: {e}");
            return 4;
        }
    };
    let names = match source {
        Some(_) => ("内置规则", "策略"),
        None => ("这个版本的内置规则", "当时的判定"),
    };
    let (mut total, mut same) = (0usize, 0usize);
    let mut differing = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let sample: Sample = match serde_json::from_str(line) {
            Ok(sample) => sample,
            Err(e) => {
                eprintln!("{prog}: 样本文件第 {} 行不是样本: {e}", index + 1);
                return 4;
            }
        };
        total += 1;
        let ours = builtin(&sample.facts);
        let found = match source {
            Some(source) => match ask_policy(source, &sample.facts) {
                Ok(theirs) => differences(&ours, &theirs, names),
                Err(why) => vec![format!("策略没有给出可用的判定({why})")],
            },
            None => {
                let then = sample.policy.as_ref().unwrap_or(&sample.builtin);
                differences(&ours, then, names)
            }
        };
        if found.is_empty() {
            same += 1;
        } else {
            differing.push((index + 1, sample.ts, found));
        }
    }
    if as_json {
        let list: Vec<_> = differing
            .iter()
            .map(|(line, ts, found)| json!({"line": line, "ts": ts, "differences": found}))
            .collect();
        println!(
            "{}",
            json!({"samples": total, "same": same, "differing": list})
        );
    } else {
        println!(
            "{total} 份样本:{same} 份一致,{} 份不同({} 对 {})",
            differing.len(),
            names.0,
            names.1
        );
        for (line, ts, found) in &differing {
            for difference in found {
                println!("  第 {line} 行({ts}):{difference}");
            }
        }
    }
    if differing.is_empty() { 0 } else { 1 }
}

/// Build the candidate facts from registered units' health and current open cards.
fn gather_facts(
    args: &Args,
    events: &[Event],
    floor: &Floor,
    today: chrono::NaiveDate,
) -> Result<Facts, String> {
    let mut scan = super::cards::scan(events);
    let verify_author: Option<String> = if let Some(original) = args.verify_of {
        match scan.entries.get(&original) {
            Some(entry) => entry.unit.clone(),
            None => match floor.gone.get(&original) {
                Some(gone) => gone.unit.clone(),
                None => return Err(format!("没有 #{original},无法派它的回测卡")),
            },
        }
    } else {
        None
    };
    let open_items = items(&mut scan, today, |_| true);
    let mut candidates = Vec::new();
    let records = unit::report(args.stale_after);
    let capacity = args.capacity(events, &records)?;
    for record in records {
        let Some(name) = record.get("unit").and_then(|v| v.as_str()) else {
            continue;
        };
        let state = record
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("stale")
            .to_string();
        let is_cluster = record.get("cluster").is_some_and(|c| c.is_object());
        let cluster_role_conflict =
            is_cluster && (args.implementer.is_some() || !args.review.is_empty());
        let same_author = verify_author.as_deref() == Some(name);
        let dispatchable = (args.skip_health
            || record
                .get("dispatchable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false))
            && !same_author
            && !cluster_role_conflict
            && args
                .resource_check(name, args.key.as_deref().unwrap_or_default(), None)
                .is_ok();
        let kinds: Vec<String> = record
            .get("agents")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|a| a.get("kind").and_then(|k| k.as_str()).map(str::to_string))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let permission = record
            .get("permission")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let reviewers: Vec<String> = unit::reviewers_of(&record)
            .into_iter()
            .filter(|(kind, installed, logged_in)| {
                let agent = unit::canonical_agent(kind);
                !unit::is_disallowed_inner_agent(kind)
                    && reviewer_issue(
                        agent,
                        *installed,
                        *logged_in,
                        kinds.iter().any(|k| unit::canonical_agent(k) == agent),
                    )
                    .is_none()
            })
            .map(|(kind, _, _)| unit::canonical_agent(&kind).to_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let open_cards = open_items
            .iter()
            .filter(|i| i.partition != Partition::Settled && i.unit.as_deref() == Some(name))
            .count();
        let missing = if args.skip_health && !record["worker"].is_string() {
            Vec::new()
        } else {
            missing_roles(&record, args)
        };
        let offer = capacity.as_ref().map(|r| {
            let unit = r.units.get(name);
            let selected = r.allocation(name, &args.request());
            Offer {
                max_active: unit.map_or(0, |u| u.max_active),
                review_backlog: unit.map_or(0, |u| u.backlog.review),
                free_panes: unit.map_or(0, |u| u.panes.iter().filter(|p| p.available).count()),
                refusal: selected.as_ref().err().cloned(),
                load: if selected.is_ok() && dispatchable && missing.is_empty() {
                    unit.and_then(|v| v.load(&args.request()))
                } else {
                    None
                },
                allocation: selected.ok(),
            }
        });
        let available = offer
            .as_ref()
            .map_or(args.allow_busy || open_cards == 0, |o| {
                o.allocation.is_some()
            });
        let eligible = dispatchable && missing.is_empty() && available;
        candidates.push(Candidate {
            unit: name.to_string(),
            state,
            dispatchable,
            kinds,
            permission,
            reviewers,
            open_cards,
            missing_reviewers: missing,
            capacity: offer,
            eligible,
        });
    }
    candidates.sort_by(|a, b| a.unit.cmp(&b.unit));
    Ok(Facts {
        title: args.title.clone(),
        impl_by: args.implementer.clone(),
        review: args.review.clone(),
        candidates,
    })
}

/// Explain why no unit could be picked automatically.
fn no_eligible_summary(facts: &Facts, reason: Option<&str>) -> String {
    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
        return format!("没有可派的单元(策略拒绝:{reason})");
    }
    if facts.candidates.is_empty() {
        return "没有已登记的单元,无法自动派卡".to_string();
    }
    let details: Vec<String> = facts
        .candidates
        .iter()
        .map(|c| {
            let mut why = Vec::new();
            if !c.dispatchable {
                why.push(unit::state_zh(&c.state).to_string());
            }
            if !c.missing_reviewers.is_empty() {
                why.push(format!("缺复验方({})", c.missing_reviewers.join("、")));
            }
            if let Some(why_not) = c.capacity.as_ref().and_then(|o| o.refusal.as_ref()) {
                why.push(why_not.clone());
            } else if c.capacity.is_none() && c.open_cards > 0 {
                why.push(format!("正忙({} 张未了结)", c.open_cards));
            }
            if why.is_empty() {
                format!("{}: 不可派", c.unit)
            } else {
                format!("{}: {}", c.unit, why.join(","))
            }
        })
        .collect();
    format!("没有符合条件的单元可派:{}", details.join("; "))
}

#[derive(Default)]
struct Args {
    // Only task pull can select this route. Cannot be set by a plan or card flags.
    scheduler_unit: bool,
    resource: Option<Binding>,
    manifest: Option<PathBuf>,
    protection: Protection,
    unit: String,
    log: String,
    title: String,
    by: Option<String>,
    key: Option<String>,
    implementer: Option<String>,
    review: Vec<String>,
    avoid: Vec<String>,
    verify_of: Option<u64>,
    /// The upper cluster's card this local card is a part of (`olp relay`).
    parent: Option<u64>,
    parent_attempt: Option<u64>,
    pane: Option<String>,
    stale_after: u64,
    skip_health: bool,
    allow_busy: bool,
    tools: Vec<String>,
    allow_backlog: bool,
    allow_reviewers: bool,
    json: bool,
    /// A Markdown board instead of an event log.
    board: Option<String>,
    /// The date in a Markdown card's heading (default: today).
    date: Option<String>,
    /// External policy for `auto` unit selection or `--replay`.
    policy: Option<policy::Source>,
    strict_policy: bool,
    /// Path to record dispatch samples for `auto`.
    samples: Option<PathBuf>,
    shadow: Option<PathBuf>,
    /// Offline replay mode over a recorded samples file.
    replay: Option<String>,
}

fn parse(argv: &[String], opening: bool) -> Result<Option<Args>, String> {
    let mut args = Args {
        stale_after: unit::DEFAULT_STALE,
        policy: policy::configured(Hook::Dispatch),
        samples: std::env::var("OLP_DISPATCH_SAMPLES")
            .ok()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from),
        ..Args::default()
    };
    let (mut resource, mut generation) = (None, None);
    let mut rest = Vec::new();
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
            "--json" => args.json = true,
            "--strict-policy" => args.strict_policy = true,
            "--unit" if opening && args.unit.is_empty() => {
                args.unit = value()?;
                if !unit::is_unit(&args.unit) || args.unit == "auto" {
                    return Err("--unit 需要合法的具体单元号".into());
                }
            }
            "--skip-health" => args.skip_health = true,
            "--require-tool" => {
                let name = value()?;
                if !capacity::token(&name) {
                    return Err("--require-tool 需要一个合法工具名".into());
                }
                args.tools.push(name);
            }
            "--allow-busy" => args.allow_busy = true,
            "--allow-backlog" => args.allow_backlog = true,
            "--allow-reviewers" => args.allow_reviewers = true,
            "--log" => args.log = value()?,
            "--board" => args.board = Some(value()?),
            "--date" => args.date = Some(value()?),
            "--title" => args.title = value()?.trim().to_string(),
            "--by" | "--signature" => args.by = Some(value()?),
            "--key" => args.key = Some(value()?),
            "--impl" => args.implementer = Some(value()?.trim().to_string()),
            "--wake" | "--pane" => args.pane = Some(value()?),
            "--avoid" => args.avoid.push(value()?.trim().to_string()),
            "--review" => {
                args.review = value()?
                    .split(',')
                    .map(|r| r.trim().to_string())
                    .filter(|r| !r.is_empty())
                    .collect();
            }
            "--verify-of" => {
                args.verify_of = Some(
                    value()?
                        .trim_start_matches('#')
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--verify-of 要一个卡号")?,
                );
            }
            "--parent-attempt-seq" if args.parent_attempt.is_none() => {
                args.parent_attempt = Some(super::cards::parse_attempt(&value()?)?)
            }
            "--parent" => {
                args.parent = Some(
                    value()?
                        .trim_start_matches('#')
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--parent 要一个上级卡号")?,
                );
            }
            "--resource" if resource.is_none() => resource = Some(value()?),
            "--generation" if generation.is_none() => generation = Some(value()?),
            "--protect-manifest" if args.manifest.is_none() => {
                args.manifest = Some(PathBuf::from(value()?))
            }
            "--stale-after" => {
                args.stale_after = value()?
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("--stale-after 必须是正整数")?;
            }
            "--policy" => {
                args.policy = Some(policy::Source::Command(value()?));
            }
            "--policy-crate" => {
                let dir = value()?;
                args.policy =
                    Some(policy::package(&dir).map_err(|why| format!("--policy-crate: {why}"))?);
            }
            "--shadow-outbox" if args.shadow.is_none() => {
                args.shadow = Some(PathBuf::from(value()?));
            }
            "--samples" => {
                args.samples = Some(PathBuf::from(value()?));
            }
            "--replay" => {
                args.replay = Some(value()?);
            }
            other if other.starts_with("--") => return Err(format!("不认识的参数: {other}")),
            other => rest.push(other.to_string()),
        }
    }
    if args.parent_attempt.is_some() && args.parent.is_none() {
        return Err("--parent-attempt-seq 需要上级卡号".into());
    }
    match (resource, generation) {
        (None, None) => {}
        (Some(id), Some(n)) => {
            args.resource = Some(Binding::parse(&format!("{id}@{n}")).ok_or("资源名或代次无效")?);
        }
        _ => return Err("--resource 与 --generation 必须一起给出".into()),
    }
    if opening
        && (args.board.is_some()
            || args.replay.is_some()
            || !rest.is_empty()
            || args.date.is_some())
    {
        return Err("card open 使用 --log 和可选的 --unit 指定目标".into());
    }
    if args.shadow.is_some()
        && (args.policy.is_some()
            || rest.as_slice() != ["auto"]
            || args.replay.is_some()
            || args.samples.is_some())
    {
        return Err(
            "--shadow-outbox 只能用于内置 auto，不能与在线策略、样本记录或回放同时使用".into(),
        );
    }
    if args.policy.is_none() && args.shadow.is_none() && args.samples.is_none() {
        args.shadow = super::shadow::configured(Hook::Dispatch);
    }
    args.tools.sort();
    args.tools.dedup();
    if !args.tools.is_empty()
        && (args.board.is_some() || args.replay.is_some() || (opening && args.unit.is_empty()))
    {
        return Err("--require-tool 只用于事件日志的派单".into());
    }
    if args.strict_policy && (args.policy.is_none() || rest.as_slice() != ["auto"]) {
        return Err("--strict-policy 要求 auto 以及显式或已配置的策略".into());
    }
    if args.replay.is_some() {
        if !rest.is_empty() || !args.log.is_empty() || args.board.is_some() {
            return Err("--replay 不读日志也不派卡,不要再给单元号、--log 或 --board".to_string());
        }
        return Ok(Some(args));
    }
    match rest.as_slice() {
        [unit] => args.unit = unit.clone(),
        [] if opening => {
            if args.unit.is_empty()
                && (args.pane.is_some()
                    || args.resource.is_some()
                    || args.verify_of.is_some()
                    || args.parent.is_some()
                    || args.allow_busy
                    || args.allow_backlog
                    || args.allow_reviewers
                    || args.skip_health)
            {
                return Err("--pane、资源绑定、派送和覆盖选项必须与 --unit 一起给".into());
            }
        }
        [] => return Err("缺少单元号".to_string()),
        more => return Err(format!("多余的参数: {}", more[1..].join(" "))),
    }
    match (args.log.is_empty(), &args.board) {
        (true, None) => return Err("缺少 --log <日志目录> 或 --board <黑板文件>".to_string()),
        (false, Some(_)) => return Err("--log 与 --board 只能给一个".to_string()),
        _ => {}
    }
    if args.board.is_some() && args.unit == "auto" {
        return Err("auto 只用于事件日志(--log),Markdown 板请直接指定单元号".to_string());
    }
    if args.unit == "auto" && args.pane.is_some() {
        return Err("auto 不能与 --pane / --wake 同用:窗格属于某台指定单元的 herdr".to_string());
    }
    let single = |s: &str| !s.trim().is_empty() && !s.contains(['\n', '\r']);
    if !single(&args.title) {
        return Err("--title 必须是非空的单行".to_string());
    }
    unit::check_roles(args.implementer.as_deref(), &args.review)?;
    for name in std::iter::once(&args.unit)
        .filter(|name| !name.is_empty())
        .chain(&args.implementer)
        .chain(&args.review)
    {
        if !unit::is_unit(name) {
            return Err(format!(
                "名字不合法: {name}(小写字母开头,小写字母、数字、连字符,最长 32)"
            ));
        }
    }
    let mut unique: Vec<_> = args
        .review
        .iter()
        .map(|name| super::unit::canonical_agent(name))
        .collect();
    unique.sort();
    unique.dedup();
    if unique.len() != args.review.len() {
        return Err("--review 里有重复的内环".to_string());
    }
    if !args.unit.is_empty() && args.implementer.is_some() && args.review.is_empty() {
        return Err(
            "指定了 --impl 就要用 --review 指定至少一个复验方:单元复验通过才交回".to_string(),
        );
    }
    if let Some(bad) = args.avoid.iter().find(|a| !single(a) || a.len() > 400) {
        return Err(format!("--avoid 必须是非空的单行,最长 400 字节: {bad}"));
    }
    for item in &args.avoid {
        super::frozen::path(item)?;
    }
    if let Some(pane) = args.pane.as_deref().filter(|p| !is_pane(p)) {
        return Err(format!(
            "--wake 不是合法的窗格标识: {pane}(字母或数字开头,字母、数字、_ . : -,最长 128)"
        ));
    }
    if let Some(key) = &args.key {
        if !super::append::valid_key(key) {
            return Err("--key 只允许 [A-Za-z0-9._:/@+=-],最长 200".to_string());
        }
    }
    if args.board.is_some() && args.parent.is_some() {
        return Err("--parent 只用于事件日志(--log)".to_string());
    }
    if args.board.is_some() {
        // On a Markdown board the signature is the whole `外环(…)` text.
        let signature = args.by.as_deref().unwrap_or("外环(hub)").trim();
        if !single(signature) {
            return Err("--signature 必须是非空的单行".to_string());
        }
        args.by = Some(signature.to_string());
        return Ok(Some(args));
    }
    let by = args.by.as_deref().unwrap_or("hub").trim();
    if !single(by) || super::card::has_parens(by) {
        return Err("--by 必须是非空的单行,不含括号".to_string());
    }
    args.by = Some(by.to_string());
    Ok(Some(args))
}

/// Keep auto-selection facts and explicit dispatch checks in agreement.
/// A living pane may use an executable outside the keepalive job's PATH.
fn reviewer_issue(
    kind: &str,
    installed: bool,
    login: Option<bool>,
    in_pane: bool,
) -> Option<&'static str> {
    match (installed, login) {
        (false, None) if kind == "agy" && in_pane => None,
        (false, _) => Some("未安装"),
        (true, Some(false)) => Some("未登录"),
        (true, None) if unit::octos_lane(kind) || (kind == "agy" && !in_pane) => {
            Some("登录状态未知")
        }
        _ => None,
    }
}

fn missing_roles(beat: &serde_json::Value, args: &Args) -> Vec<String> {
    if let Some(mode) = beat["worker"].as_str() {
        // Only dedicated headless units advertise a verified stdio
        // profile. This says nothing about an interactive CLI login.
        let roles = match mode {
            "scheduler" => {
                args.scheduler_unit
                    && !args.skip_health
                    && args.implementer.is_none()
                    && args.review.is_empty()
                    && args.unit != "auto"
            }
            "report" | "push" => matches!((args.implementer.as_deref(),args.review.as_slice()),
                (Some(a),[b]) if unit::octos_lane(a) && unit::octos_lane(b)
                    && unit::canonical_agent(a)!=unit::canonical_agent(b)),
            "octos-deepseek" | "octos-kimi" => {
                if let Err(why) = unit::check_roles(Some(mode), &[]) {
                    return vec![why];
                }
                args.implementer.is_none() && args.review.is_empty()
            }
            _ => false,
        };
        if !roles || args.pane.is_some() || args.resource.is_some() || args.board.is_some() {
            return vec![format!("当前卡不适用于 {mode} 无头单元")];
        }
        return Vec::new();
    }
    let mut missing = if args.allow_reviewers {
        Vec::new()
    } else {
        missing_reviewers(beat, &args.review)
    };
    if let Some(kind) = args.implementer.as_ref().filter(|k| unit::octos_lane(k)) {
        missing.extend(missing_reviewers(beat, std::slice::from_ref(kind)));
    }
    missing
}

/// Why this unit cannot run a reviewer the card names, from its last
/// heartbeat: the reviewer CLIs it reported, and the inner loops herdr had.
fn missing_reviewers(beat: &serde_json::Value, review: &[String]) -> Vec<String> {
    let reported = unit::reviewers_of(beat);
    let running: Vec<&str> = beat
        .get("agents")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| a.get("kind").and_then(|k| k.as_str()))
                .collect()
        })
        .unwrap_or_default();
    review
        .iter()
        .filter_map(|name| {
            let kind = unit::canonical_agent(name);
            let in_pane = running.iter().any(|k| unit::canonical_agent(k) == kind);
            match reported
                .iter()
                .find(|(id, _, _)| unit::canonical_agent(id) == kind)
            {
                Some((_, installed, login)) => reviewer_issue(kind, *installed, *login, in_pane)
                    .map(|why| format!("{name} {why}")),
                None if in_pane && !unit::octos_lane(kind) => None,
                None => Some(format!("{name} 不在心跳里")),
            }
        })
        .collect()
}

/// Wake the unit's pane for card `number`: one sentence that says where the
/// card is. `Err` is why herdr did not take it.
fn wake(args: &Args, pane: &str, number: u64) -> Result<(), String> {
    // The unit reads a mirror that was last synced before this card was
    // written, so the wake names the sync as the first step, as a command
    // that runs from any directory.
    let sync = "octoloop remote mirror";
    let message = if args.implementer.is_some() || !args.review.is_empty() {
        // The pane woken for a card with roles is the unit host, who
        // organises the work rather than doing it.
        format!(
            "黑板新条目 #{number} 派给本单元,指定实现方 {}、复验方 {}。你是单元主持,不要自己实现:按 OctoLoop 上岗卡（项目 AGENTS.md 或已安装的 OctoLoop 规程）的「模式 unit」组织实现与对抗复验,全部复验通过才推送并向 hub 回执。第一步同步镜像:{sync}",
            args.implementer.as_deref().unwrap_or("(由你定)"),
            if args.review.is_empty() {
                "(由你定)".to_string()
            } else {
                args.review.join("、")
            }
        )
    } else {
        format!("黑板新条目 #{number} 派给本单元。先同步本机的黑板镜像:{sync},再读 #{number} 执行")
    };
    let herdr = std::env::var("OLP_HERDR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "herdr".to_string());
    let mut cmd = std::process::Command::new(herdr);
    // A unit registered with this machine's hostname has its panes in the
    // local herdr, not on a saved herdr machine.
    let machine = (unit::is_local(&args.unit) != Some(true)).then_some(args.unit.as_str());
    if let Some(kind) = unit::denied_pane(machine, pane) {
        return Err(format!(
            "拒绝向窗格 {pane} ({kind}) 投递 — {}",
            unit::DENIED_AGENT
        ));
    }
    if let Some(host) = machine {
        cmd.args(["--machine", host]);
    }
    cmd.args(["agent", "prompt", pane, &message]);
    let limit = super::proc::cmd_limit(std::time::Duration::from_secs(15));
    match super::proc::run(cmd, None, limit) {
        Ok(ran) if ran.code == Some(0) => Ok(()),
        Ok(ran) => {
            let said = ran.stderr_text().trim().to_string();
            Err(if said.is_empty() {
                ran.stdout_text().trim().to_string()
            } else {
                said
            })
        }
        Err(super::proc::RunError::Timeout) => Err("herdr 超时".to_string()),
        Err(super::proc::RunError::Spawn(e)) => Err(e.to_string()),
    }
}

fn board_entry(args: &Args, normalized: &str, date: &str, signature: &str) -> String {
    let target = &args.unit;
    let mut entry = format!(
        "### {{N}}. {}({date},{})\nunit: {target}\n",
        args.title, signature
    );
    if let Some(original) = args.verify_of {
        entry.push_str(&format!("verify-of: #{original}\n"));
    }
    if let Some(implementer) = &args.implementer {
        entry.push_str(&format!("impl: {implementer}\n"));
    }
    if !args.review.is_empty() {
        entry.push_str(&format!("review: {}\n", args.review.join(", ")));
    }
    if let Some(resource) = &args.resource {
        entry.push_str(&resource.marker());
        entry.push('\n');
    }
    for avoid in &args.avoid {
        entry.push_str(&format!("avoid: {avoid}\n"));
    }
    entry.push('\n');
    super::board::push_body(&mut entry, normalized);
    entry
}

/// Markdown keeps the original date, signature and all later responses.
/// Reconstruct just the original request, even when retrying on another day
/// or comparing the Markdown stored in an imported event.
fn same_board_request(
    args: &Args,
    normalized: &str,
    key: &str,
    number: u64,
    title: &str,
    body: &str,
    archived: bool,
) -> bool {
    let n = number.to_string();
    let original = format!("{}(", args.title.replace("{N}", &n));
    let Some((date, signature)) = title
        .strip_prefix(&original)
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.split_once(','))
    else {
        return false;
    };
    if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() {
        return false;
    }
    let template = board_entry(args, normalized, date, signature);
    let mark = format!("<!-- olp-key: {key} n={number} -->");
    let expanded = template.replace("{N}", &n);
    let Some((_, expected)) = expanded.split_once('\n') else {
        return false;
    };
    let mut previous = "";
    let mut fence = super::board::Fence::default();
    for (index, line) in body.lines().enumerate() {
        if fence.visible(line) && line == mark {
            let bound = super::archive::dispatch_mark(previous).is_some();
            let matches_body = body
                .lines()
                .take(index - usize::from(bound))
                .eq(expected.lines());
            // Archive stubs deliberately retain only the binding and the
            // key. Never treat a modified live body as an unchanged retry.
            if !(matches_body || (bound && archived && args.pane.is_none())) {
                return false;
            }
            if bound {
                let hash = Sha256::digest(template.as_bytes());
                let Some(pane) = previous
                    .strip_prefix(&format!(
                        "<!-- olp-dispatch: n={number} sha256={hash:x} pane="
                    ))
                    .and_then(|s| s.strip_suffix(" -->"))
                else {
                    return false;
                };
                return args
                    .pane
                    .as_deref()
                    .is_none_or(|requested| requested == pane);
            }
            // Older cards without a pane have no dispatch marker.
            return args.pane.is_none() && matches_body;
        }
        previous = line;
    }
    false
}

fn same_log_request(first: &Event, args: &Args, key: &str, data: &serde_json::Value) -> bool {
    if first.actor == super::render::IMPORT_ACTOR {
        return data.get("task").is_none()
            && args.parent.is_none()
            && same_board_request(
                args,
                data["body"].as_str().unwrap_or(""),
                key,
                first.card.unwrap_or(0),
                first.data["title"].as_str().unwrap_or(""),
                first.data["body"].as_str().unwrap_or(""),
                false,
            );
    }
    [
        "title",
        "body",
        "impl",
        "review",
        "avoid",
        "verify_of",
        "tools",
        "parent",
        "resource",
        "task",
    ]
    .iter()
    .all(|&field| first.data[field] == data[field])
        && (args.pane.is_none() || first.data["pane"] == data["pane"])
}

/// Dispatch on a Markdown board: the same checks, the card appended under
/// the board's lock, and the unit's pane woken through herdr.
///
/// Exit codes here: 0; 1 refused, nothing written; 2 usage; 4 the board
/// could not be written; 5 written but the wake failed (run it again: the
/// key is on the board, so only the wake is repeated); 6 lease invalid.
fn on_board(args: &Args, raw_body: &str) -> i32 {
    let prog = "olp-dispatch";
    let fail = |code: i32, why: String| {
        eprintln!("{prog}: {why}");
        code
    };
    let target = &args.unit;
    let board = std::path::Path::new(args.board.as_deref().unwrap_or_default());
    if !board.is_file() {
        return fail(2, format!("黑板不存在: {}", board.display()));
    }
    let date = match &args.date {
        Some(text) => match chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            Ok(date) => date,
            Err(_) => return fail(2, format!("--date 不是合法日期: {text}")),
        },
        None => chrono::Local::now().date_naive(),
    };
    // Use the same canonical input on both sides of a board import.
    let normalized = format!("{}\n", raw_body.trim_end_matches(['\n', '\r']));
    let mut key = args
        .key
        .clone()
        .unwrap_or_else(|| default_dispatch_key(target, args, &normalized));
    let tx = match super::append::BoardWrite::begin(board) {
        Ok(tx) => tx,
        Err((_, why)) => return fail(4, why),
    };
    // Pre-migration boards hashed raw stdin and omitted avoid. A retry
    // of an existing card must keep that key, even without a final newline.
    if args.key.is_none()
        && tx.number_for_key(&key).is_none()
        && (raw_body != normalized || !args.avoid.is_empty())
    {
        let previous = dispatch_key(target, args, raw_body, &[]);
        if tx.number_for_key(&previous).is_some() {
            key = previous;
        }
    }
    let existing = tx.number_for_key(&key);
    let text = match std::str::from_utf8(&tx.bytes) {
        Ok(text) => text,
        Err(e) => return fail(2, format!("黑板不是 UTF-8: {e}")),
    };
    if let Err(why) = args.resource_check(target, &key, existing.or_else(|| tx.next_card())) {
        return fail(1, why);
    }
    if let Some(resource) = args.resource.as_ref().filter(|_| existing.is_none()) {
        if super::board::markdown_lines(super::board::lines(text))
            .iter()
            .filter_map(|(_, line)| line.strip_prefix("resource:").and_then(Binding::parse))
            .any(|prior| prior.id == resource.id && prior.generation >= resource.generation)
        {
            return fail(1, "同一资源代次已有派单，拒绝重复分配".into());
        }
    }
    let mut scan = super::board::scan(text);
    let number = match existing {
        Some(number) => {
            if scan.events.get(&number).is_some_and(|events| {
                events
                    .iter()
                    .any(|e| e.kind == super::board::EventKind::Voided)
            }) {
                return fail(1, format!("#{number} 已作废，不能重新派发"));
            }
            let Some(entry) = scan
                .entries
                .get(&number)
                .filter(|e| e.unit.as_ref() == Some(target))
            else {
                return fail(1, format!("键 {key} 不属于单元 {target}"));
            };
            let body = text
                .splitn(entry.line + 1, '\n')
                .nth(entry.line)
                .unwrap_or("");
            if !same_board_request(
                args,
                &normalized,
                &key,
                number,
                &entry.title,
                body,
                entry.archive_line.is_some(),
            ) {
                return fail(
                    1,
                    format!("键 {key} 已绑定 #{number}，与本次派卡内容或窗格不符"),
                );
            }
            if args.pane.is_some() {
                let events = scan.events.get(&number).map_or(&[][..], Vec::as_slice);
                let state = super::inbox::classify(number, entry, events, date, &mut scan.warnings);
                if entry.archive_line.is_some() || state.partition != Partition::Working {
                    return fail(1, format!("#{number} 已不在进行中，不能重新唤醒"));
                }
            }
            drop(tx);
            number
        }
        None => {
            if unit::registered_worker(target).is_some() {
                return fail(1, "无头单元只能使用事件日志".into());
            }
            if !args.skip_health {
                let why = match unit::health(target, args.stale_after) {
                    None => Some(format!("olp-unit: 单元未登记: {target}")),
                    Some(h) if h.state != "healthy" => Some(format!(
                        "{target} {},不要派卡:{}",
                        unit::state_zh(h.state),
                        h.reasons.join(";")
                    )),
                    Some(h) if h.beat.as_ref().is_some_and(|b| b["worker"].is_string()) => {
                        Some("无头单元只能使用事件日志".into())
                    }
                    Some(h)
                        if args.implementer.as_deref().is_some_and(unit::octos_lane)
                            || args.review.iter().any(|v| unit::octos_lane(v)) =>
                    {
                        let missing = missing_roles(
                            h.beat.as_ref().unwrap_or(&serde_json::Value::Null),
                            args,
                        );
                        (!missing.is_empty()).then(|| missing.join("、"))
                    }
                    Some(_) => None,
                };
                if let Some(why) = why {
                    return fail(1, format!("单元 {target} 现在不能接卡:{why}"));
                }
            }
            if let Some(original) = args.verify_of {
                match scan.entries.get(&original) {
                    None => {
                        return fail(1, format!("板上没有 #{original},无法派它的回测卡"));
                    }
                    Some(entry) if entry.unit.as_deref() == Some(target) => {
                        return fail(
                            1,
                            format!("#{original} 就是 {target} 做的,回测卡要派给另一台单元"),
                        );
                    }
                    Some(_) => {}
                }
            }
            if !args.allow_busy {
                let held: Vec<String> =
                    items(&mut scan, date, |e| e.unit.as_deref() == Some(target))
                        .into_iter()
                        .filter(|i| i.partition != Partition::Settled)
                        .map(|i| format!("#{}", i.number))
                        .collect();
                if !held.is_empty() {
                    return fail(
                        1,
                        format!(
                            "单元 {target} 正忙:还占着 {}。等它了结,或加 --allow-busy",
                            held.join("、")
                        ),
                    );
                }
            }
            let mut entry = board_entry(
                args,
                &normalized,
                &date.to_string(),
                args.by.as_deref().unwrap_or("外环(hub)"),
            );
            // Hash the template before expanding {N}. Keep the binding on
            // cards without a pane too, so it survives a later archive.
            let hash = Sha256::digest(entry.as_bytes());
            let pane = args.pane.as_deref().unwrap_or("-");
            entry.push_str(&format!(
                "<!-- olp-dispatch: n={{N}} sha256={hash:x} pane={pane} -->\n"
            ));
            if let Err(why) = args.protection.recheck(args.manifest.as_deref()) {
                return fail(1, why);
            }
            match tx.append(Some(&key), entry.into_bytes()) {
                Ok(super::append::Written::Numbered(n))
                | Ok(super::append::Written::Already(Some(n))) => n,
                Ok(_) => return fail(4, "写板失败: 没有得到编号".to_string()),
                Err((6, _)) => return 6,
                Err((_, why)) => return fail(4, format!("写板失败: {why}")),
            }
        }
    };
    let created = existing.is_none();
    if args.pane.is_some() {
        if let Err(code) = super::duty::gate(prog) {
            return code;
        }
    }
    let woken = args.pane.as_deref().map(|pane| {
        args.protection.recheck(args.manifest.as_deref())?;
        args.resource_check(target, &key, Some(number))?;
        wake(args, pane, number)
    });
    if args.json {
        println!(
            "{}",
            json!({
                "number": number,
                "unit": target,
                "created": created,
                "key": key,
                "woken": woken.as_ref().map(Result::is_ok),
                "watch_token": format!("本地复验通过(#{number})"),
            })
        );
    } else {
        if created {
            println!("已派出 #{number} → {target}");
        } else {
            println!("#{number} 已在板上(同一个键),没有重复派卡");
        }
        if let (Some(Ok(())), Some(pane)) = (&woken, &args.pane) {
            println!("已唤醒 {target} 的窗格 {pane}");
        }
        println!("挂哨标记:本地复验通过(#{number})");
        println!("{number}");
    }
    if let Some(Err(why)) = woken {
        eprintln!(
            "{prog}: #{number} 已写板,但唤醒 {target} 失败:{why}。原样重跑本命令即可补做唤醒"
        );
        return 5;
    }
    0
}

fn default_dispatch_key(scope: &str, args: &Args, body: &str) -> String {
    dispatch_key(scope, args, body, &args.avoid)
}

fn dispatch_key(scope: &str, args: &Args, body: &str, avoid: &[String]) -> String {
    // What is dispatched: the unit (or "auto"), the card, and who does what.
    // The same card with other reviewers is a different dispatch.
    let mut said = format!("{scope}\n{}\n{body}", args.title);
    if args.implementer.is_some() || !args.review.is_empty() {
        said.push_str(&format!(
            "\nimpl={}\nreview={}",
            args.implementer.as_deref().unwrap_or(""),
            args.review.join(",")
        ));
    }
    for tool in &args.tools {
        said.push_str(&format!("\ntool={tool}"));
    }
    for avoid in avoid {
        said.push_str(&format!("\navoid={avoid}"));
    }
    // The same text under another upper card is another card.
    if let Some(parent) = args.parent {
        said.push_str(&format!("\nparent={parent}"));
        if let Some(a) = args.parent_attempt {
            said.push_str(&format!("\nparent_attempt={a}"));
        }
    }
    if let Some(b) = &args.resource {
        said.push_str(&format!("\n{}", b.marker()));
    }
    let digest = Sha256::digest(said.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("dispatch:{scope}:{hex}")
}

impl Args {
    fn request(&self) -> capacity::Request<'_> {
        capacity::Request {
            implementer: self.implementer.as_deref(),
            review: &self.review,
            pane: self.pane.as_deref(),
            tools: &self.tools,
        }
    }

    fn capacity(
        &self,
        events: &[Event],
        records: &[serde_json::Value],
    ) -> Result<Option<capacity::Report>, String> {
        let dir = Path::new(&self.log);
        if dir
            .join("capacity.json")
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && !events
                .iter()
                .any(|e| e.kind == "dispatched" && e.data.get("allocation").is_some())
            && self.tools.is_empty()
        {
            return Ok(None);
        }
        let report = capacity::Report::build(dir, events, records)?;
        if !report.enabled {
            if !self.tools.is_empty() {
                return Err("--require-tool 需要日志目录下的 capacity.json".into());
            }
            return Ok(None);
        }
        if self.skip_health || self.allow_reviewers {
            return Err("启用窗格容量后不能跳过心跳或复验资格检查".into());
        }
        Ok(Some(report))
    }

    fn resource_check(&self, target: &str, key: &str, number: Option<u64>) -> Result<(), String> {
        let cards: Vec<_> = number.into_iter().chain(self.verify_of).collect();
        self.protection
            .dispatch(self.resource.as_ref(), target, key, &cards)
    }
}

/// `argv` is what follows `olp card dispatch`.
pub fn run(argv: &[String]) -> i32 {
    run_mode(argv, false, None)
}

pub(super) fn open(argv: &[String]) -> i32 {
    run_mode(argv, true, None)
}

pub(super) fn validate_task(argv: &[String]) -> Result<(), String> {
    parse(argv, false)?.ok_or("无效的任务参数")?;
    Ok(())
}

pub(super) fn task(argv: &[String], task: &super::task::Task) -> i32 {
    run_mode(argv, false, Some(task))
}

fn run_mode(argv: &[String], opening: bool, task: Option<&super::task::Task>) -> i32 {
    let (prog, usage) = if opening {
        (
            "olp card open",
            "用法: octoloop card open --log <目录> --title <标题> [--unit U [--pane P]] [--impl A] [--review A,B] [--key K] [--by 署名] [--json]   指定单元时应用 card dispatch 的派单门禁与选项",
        )
    } else {
        ("olp card dispatch", USAGE)
    };
    let mut args = match parse(argv, opening) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{usage}");
            return 0;
        }
        Err(why) => {
            eprintln!("{prog}: {why}\n{usage}");
            return 2;
        }
    };
    if let Some(file) = &args.replay {
        return replay(prog, file, args.policy.as_ref(), args.json);
    }
    args.protection = match Protection::load(args.manifest.as_deref()) {
        Ok(p) => p,
        Err(why) => {
            eprintln!("{prog}: {why}");
            return 4;
        }
    };
    let mut body = task.map(|t| t.plan.body.clone()).unwrap_or_default();
    if (task.is_none() && std::io::stdin().read_to_string(&mut body).is_err())
        || body.trim().is_empty()
    {
        eprintln!("{prog}: 正文为空(从 stdin 喂)");
        return 2;
    }
    if args.board.is_some() {
        return on_board(&args, &body);
    }
    let body = format!("{}\n", body.trim_end_matches(['\n', '\r']));
    if let Err(code) = super::duty::gate(prog) {
        return code;
    }
    let log = Log::at(&args.log);
    if args.unit.is_empty() {
        let mut data = json!({"title":args.title,"body":body,"impl":args.implementer,"review":args.review,"pane":null});
        if !args.avoid.is_empty() {
            data["avoid"] = json!(args.avoid);
        }
        return super::card::open_unassigned(
            &log,
            format!("外环({})", args.by.as_deref().unwrap_or("hub")),
            data,
            args.key,
            args.json,
        );
    }
    let (events, floor, _) = if task.is_some() || args.unit == "auto" {
        match log.snapshot() {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{prog}: {e}");
                return 4;
            }
        }
    } else {
        (vec![], Floor::default(), 0)
    };
    let sent = match submit(&args, &body, &log, task, (&events, &floor), Mode::Manual) {
        Ok(delivery) => delivery,
        Err(Fault(code, why)) => {
            eprintln!("{prog}: {why}");
            return code;
        }
    };
    if args.json {
        println!("{}", json!(sent));
        return 0;
    }
    let number = sent.number;
    let target = &sent.unit;
    if sent.created {
        println!("已派出 #{number} → {target}");
        if let Some(reason) = &sent.reason {
            println!("策略理由:{reason}");
        }
        if let Some(pane) = &sent.pane {
            println!("已进 {target} 的收件箱(窗格 {pane}),由单元值守唤醒");
        }
    } else {
        println!("#{number} 已在日志里(同一个键),没有重复派卡");
    }
    println!("{number}");
    0
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Manual,
    Preview,
    Automatic(u64),
}

#[derive(Serialize)]
pub(super) struct Delivery {
    pub number: u64,
    pub unit: String,
    pub created: bool,
    key: String,
    pane: Option<String>,
    attempt_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip)]
    pub event: Option<Event>,
}

pub(super) fn scheduled(
    argv: &[String],
    task: &super::task::Task,
    log: &Log,
    view: (&[Event], &Floor),
    mode: Mode,
    scheduler_unit: bool,
) -> ops::Result<Delivery> {
    let mut args = parse(argv, false)
        .map_err(|s| Fault(2, s))?
        .ok_or_else(|| Fault(2, "无效的自动派单计划".into()))?;
    args.protection = Protection::load(None).map_err(|s| Fault(4, s))?;
    args.scheduler_unit = scheduler_unit;
    // A preview must never execute external policy code or write samples.
    if mode == Mode::Preview {
        args.policy = None;
        args.samples = None;
    }
    let body = format!("{}\n", task.plan.body.trim_end_matches(['\n', '\r']));
    submit(&args, &body, log, Some(task), view, mode)
}

/// One decision function for every JSONL dispatch. The only simulated
/// events are held in a dry-run caller's local vector.
fn submit(
    args: &Args,
    body: &str,
    log: &Log,
    task: Option<&super::task::Task>,
    view: (&[Event], &Floor),
    mode: Mode,
) -> ops::Result<Delivery> {
    let prog = "olp card dispatch";
    let today = chrono::Local::now().date_naive();
    let (events, floor) = view;
    let proof = if let Some(t) = task {
        super::approval::preflight(events, t, Path::new(&args.log))?
    } else {
        None
    };
    let mut policy_reason: Option<String> = None;
    let mut offered = None;
    let mut adaptive = false;
    let mut destination = args.pane.clone();
    let (target, key) = if args.unit == "auto" {
        // Compute the effective key WITHOUT the chosen unit so retrying the
        // same `auto` command reuses the original card instead of picking
        // another unit and creating a duplicate.
        let key = args
            .key
            .clone()
            .unwrap_or_else(|| default_dispatch_key("auto", args, body));
        let existing_unit = events
            .iter()
            .find(|e| e.key.as_deref() == Some(key.as_str()) && e.kind == "dispatched")
            .and_then(|e| e.unit.clone())
            .or_else(|| {
                floor
                    .card_of_key(&key)
                    .and_then(|n| floor.gone.get(&n))
                    .and_then(|g| g.unit.clone())
            });
        let unit = if let Some(unit) = existing_unit {
            unit
        } else {
            let facts = gather_facts(args, events, floor, today)
                .map_err(|why| Fault(1, format!("{why},未写入")))?;
            let ours = builtin(&facts);
            let started = std::time::Instant::now();
            let asked = args
                .policy
                .as_ref()
                .map(|source| ask_policy(source, &facts));
            if mode != Mode::Preview {
                if let Some(file) = &args.shadow {
                    super::shadow::record(file, &facts, &ours);
                }
                let failure = asked
                    .as_ref()
                    .and_then(|result| result.as_ref().err())
                    .map(String::as_str);
                let outcome = if args.strict_policy && failure.is_some() {
                    Outcome::Refused
                } else if let Some(Ok(dec)) = &asked {
                    if dec.unit.is_some() {
                        Outcome::Select
                    } else {
                        Outcome::Defer
                    }
                } else if ours.unit.is_some() {
                    Outcome::Select
                } else {
                    Outcome::Unavailable
                };
                Hook::Dispatch.record(
                    args.policy.as_ref(),
                    started,
                    outcome,
                    failure,
                    asked
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .map(|d| <Facts as super::shadow::Rules>::compare(&ours, d)),
                );
            }
            if let Some(Err(why)) = &asked {
                if args.strict_policy {
                    return ops::fail(1, format!("策略失败({why})，--strict-policy 拒绝派单"));
                }
                eprintln!("{prog}: 策略没有给出可用的判定({why}),改用内置规则");
            }
            if let Some(path) = &args.samples {
                let (theirs, failed) = match &asked {
                    Some(Ok(decision)) => (Some(decision.clone()), None),
                    Some(Err(why)) => (None, Some(why.clone())),
                    None => (None, None),
                };
                let sample = Sample {
                    ts: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    facts: facts.clone(),
                    builtin: ours.clone(),
                    policy: theirs,
                    policy_error: failed,
                };
                if let Err(e) = record_sample(path, &sample) {
                    eprintln!("{prog}: 记不下样本 {}: {e}", path.display());
                }
            }
            let decision = match asked {
                Some(Ok(decision)) => decision,
                _ => ours,
            };
            let Some(chosen) = decision.unit else {
                return ops::fail(
                    1,
                    format!(
                        "{},未写入",
                        no_eligible_summary(&facts, decision.reason.as_deref())
                    ),
                );
            };
            if let Some(offer) = facts
                .candidates
                .iter()
                .find(|c| c.unit == chosen)
                .and_then(|c| c.capacity.as_ref())
            {
                offered = offer.allocation.clone();
                adaptive = offer.load.is_some();
                if let (Some(alloc), Some(pane)) = (&mut offered, decision.pane.as_deref()) {
                    let Some(slot) = offer
                        .load
                        .as_ref()
                        .and_then(|l| l.choices.iter().find(|p| p.pane == pane))
                    else {
                        return ops::fail(1, "指定窗格不在合格候选中，未写入");
                    };
                    alloc.slots[0] = slot.clone();
                }
            }
            policy_reason = decision.reason.filter(|r| !r.is_empty());
            chosen
        };
        (unit, key)
    } else {
        let target = args.unit.clone();
        let key = args
            .key
            .clone()
            .unwrap_or_else(|| default_dispatch_key(&target, args, body));
        (target, key)
    };
    let target = &target;
    let mut data = json!({
        "title": args.title,
        "body": body,
        "impl": args.implementer,
        "review": args.review,
        "pane": args.pane,
    });
    if !args.tools.is_empty() {
        data["tools"] = json!(args.tools);
    }
    if let Some(b) = &args.resource {
        data["resource"] = json!(b);
    }
    if !args.avoid.is_empty() {
        data["avoid"] = json!(args.avoid);
    }
    if let Some(original) = args.verify_of {
        data["verify_of"] = json!(original);
    }
    if let Some(parent) = args.parent {
        data["parent"] = json!({ "card": parent });
        if let Some(a) = args.parent_attempt {
            data["parent"]["attempt_seq"] = a.into();
        }
    }
    let mut reused: Option<u64> = None;
    if let Mode::Automatic(seq) = mode {
        data["schedule_seq"] = seq.into();
    }
    if let Some(t) = task {
        data["task"] = t.binding();
    }
    let mut original_seq = None;
    let mut decide = |events: &[Event], floor: &Floor| -> Result<Vec<Draft>, String> {
        args.protection.recheck(args.manifest.as_deref())?;
        args.resource_check(target, &key, None)?;
        if let Some(first) = log
            .event_for_key(events, floor, &key)
            .map_err(|e| e.to_string())?
        {
            let Some(number) = first
                .card
                .filter(|_| first.kind == "dispatched" && first.unit.as_ref() == Some(target))
            else {
                return Err(format!("键 {key} 已用于其他卡或事件，与本次派卡不符"));
            };
            let voided = |e: &Event| e.kind == "voided" && e.card == Some(number);
            if events.iter().any(voided)
                || (floor.gone.contains_key(&number)
                    && !log
                        .page(first.seq, 1, voided)
                        .map_err(|e| e.to_string())?
                        .events
                        .is_empty())
            {
                return Err(format!(
                    "键 {key} 的 #{number} 已作废,不会重新生效;要重派请改标题或正文,或给一个新的 --key"
                ));
            }
            if !same_log_request(&first, args, &key, &data) {
                return Err(format!(
                    "键 {key} 已绑定 #{number}，与本次派卡内容或窗格不符"
                ));
            }
            args.resource_check(target, &key, Some(number))?;
            destination = first.data["pane"].as_str().map(str::to_owned);
            original_seq = Some(first.seq);
            reused = Some(number);
            return Ok(Vec::new());
        }
        if task.is_none() && key.starts_with("task/") {
            return Err("task/ 键保留给 task dispatch".into());
        }
        super::task::schedule::capacity(events, mode)?;
        if args.skip_health {
            if let Some(mode) = unit::registered_worker(target) {
                let missing = missing_roles(&json!({"worker":mode}), args);
                if !missing.is_empty() {
                    return Err(missing.join("、"));
                }
                data["worker"] = json!(mode);
            }
        } else {
            let Some(health) = unit::health(target, args.stale_after) else {
                return Err(format!("单元 {target} 现在不能接卡:单元未登记"));
            };
            if health.state != "healthy" {
                return Err(format!(
                    "单元 {target} 现在不能接卡:{},{}",
                    unit::state_zh(health.state),
                    health.reasons.join(";")
                ));
            }
            // A unit that is a whole cluster decides its own division of
            // work: the upper card constrains the result only.
            let is_cluster = health
                .beat
                .as_ref()
                .is_some_and(|beat| beat.get("cluster").is_some_and(|c| c.is_object()));
            if is_cluster && (args.implementer.is_some() || !args.review.is_empty()) {
                return Err(format!(
                    "单元 {target} 是一个下级集群:实现方和复验方由它的主持在拆卡时定,去掉 --impl 和 --review"
                ));
            }
            let missing = missing_roles(
                health.beat.as_ref().unwrap_or(&serde_json::Value::Null),
                args,
            );
            if let Some(worker) = health.beat.as_ref().and_then(|b| b["worker"].as_str()) {
                if !missing.is_empty() {
                    return Err(missing.join("、"));
                }
                data["worker"] = json!(worker);
            }
            if !missing.is_empty() {
                if args.implementer.as_deref().is_some_and(unit::octos_lane) {
                    return Err(format!(
                        "单元 {target} 实现或复验能力不足，请核对提供方登录状态。{}",
                        missing.join("、")
                    ));
                }
                return Err(format!(
                    "单元 {target} 跑不了这张卡的复验方:{}。换复验方,或加 --allow-reviewers",
                    missing.join("、")
                ));
            }
        }
        if args.scheduler_unit != (data["worker"] == "scheduler") {
            return Err("调度器单元与派发入口不匹配".into());
        }
        if data["worker"].is_string() && task.is_some_and(|t| !t.plan.go_once.is_empty()) {
            return Err("无头单元不领取 GO_ONCE 任务".into());
        }
        let mut scan = super::cards::scan(events);
        if let Some(original) = args.verify_of {
            let done_by = match scan.entries.get(&original) {
                Some(entry) => entry.unit.as_deref(),
                None => match floor.gone.get(&original) {
                    Some(gone) => gone.unit.as_deref(),
                    None => return Err(format!("没有 #{original},无法派它的回测卡")),
                },
            };
            if done_by == Some(target) {
                return Err(format!(
                    "#{original} 就是 {target} 做的,回测卡要派给另一台单元"
                ));
            }
        }
        // Rebuild under the same lock as approval and graph checks. A
        // stale policy result cannot select a different pane on retry.
        let report = if offered.is_some() || Path::new(&args.log).join("capacity.json").exists() {
            unit::report(args.stale_after)
        } else {
            Vec::new()
        };
        if let Some(capacity) = args.capacity(events, &report)? {
            if args.unit == "auto"
                && adaptive != (capacity.strategy == capacity::Strategy::LeastLoaded)
            {
                return Err("容量策略已变化，请核对后重试".into());
            }
            let mut request = args.request();
            if adaptive {
                request.pane = offered.as_ref().map(capacity::Allocation::destination);
            }
            let reserved = capacity
                .allocation(target, &request)
                .map_err(|why| format!("{target} 窗格不可用 ({why})"))?;
            if args.unit == "auto" && offered.as_ref() != Some(&reserved) {
                return Err("窗格占用或代次已变化，请用原键重试".into());
            }
            destination = Some(reserved.destination().to_owned());
            data["pane"] = json!(destination);
            data["allocation"] = json!(reserved);
            data["capacity_strategy"] = json!(capacity.strategy);
        } else if offered.is_some() {
            return Err("容量配置已变化，请核对后用原键重试".into());
        } else if !args.allow_busy && !args.scheduler_unit {
            let held: Vec<String> = items(&mut scan, today, |e| e.unit.as_deref() == Some(target))
                .into_iter()
                .filter(|i| i.partition != Partition::Settled)
                .map(|i| format!("#{}", i.number))
                .collect();
            if !held.is_empty() {
                return Err(format!(
                    "单元 {target} 正忙:还占着 {}。等它了结,或加 --allow-busy",
                    held.join("、")
                ));
            }
        }
        // The outer loop is the narrow place: past its backlog limit a
        // new card would only wait behind the ones already answered.
        let cap = super::tune::value(events, "review_backlog_max");
        if cap > 0 && !args.allow_backlog {
            let waiting = items(&mut scan, today, |_| true)
                .into_iter()
                .filter(|i| i.partition == Partition::Inbox)
                .count() as u64;
            if waiting >= cap {
                return Err(format!(
                    "等外环裁决的卡已有 {waiting} 张(上限 review_backlog_max = {cap}):先处理收件箱,或加 --allow-backlog"
                ));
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
            .ok_or_else(|| "卡号已用尽".to_string())?;
        args.resource_check(target, &key, Some(next))?;
        if let Some(binding) = &args.resource {
            let used = log
                .page(0, 1, |e| {
                    let prior = &e.data["resource"];
                    e.kind == "dispatched"
                        && prior["id"] == binding.id
                        && prior["generation"]
                            .as_u64()
                            .is_none_or(|n| n >= binding.generation)
                })
                .map_err(|e| e.to_string())?;
            if !used.events.is_empty()
                || events.iter().any(|e| {
                    e.kind == "dispatched"
                        && e.data["resource"]["id"] == binding.id
                        && e.data["resource"]["generation"]
                            .as_u64()
                            .is_none_or(|n| n >= binding.generation)
                })
            {
                return Err("同一资源代次已有派单，拒绝重复分配或倒退".into());
            }
        }
        args.protection.recheck(args.manifest.as_deref())?;
        if let Some(t) = task {
            let graph = super::task::graph::Graph::read(log, events, floor).map_err(|e| e.1)?;
            graph.admit(t).map_err(|e| e.1)?;
            if args.scheduler_unit && !graph.project.needs_resources(t).map_err(|e| e.1)? {
                return Err("调度器只接绑定外部资源申请的任务".into());
            }
        }
        super::approval::admit(events, task, args.resource.is_some(), proof.as_ref())
            .map_err(|e| e.1)?;
        Ok(vec![Draft {
            kind: "dispatched".to_string(),
            card: Some(next),
            actor: format!("外环({})", args.by.as_deref().unwrap_or("hub")),
            unit: Some(target.clone()),
            key: Some(key.clone()),
            data: data.clone(),
        }])
    };
    let event = if mode == Mode::Preview {
        let proposed = decide(events, floor).map_err(|why| Fault(1, why))?;
        let seq = events
            .last()
            .map_or(floor.upto, |e| e.seq.max(floor.upto))
            .checked_add(1)
            .ok_or_else(|| Fault(4, "事件序号已用尽".into()))?;
        proposed.into_iter().next().map(|d| Event {
            seq,
            ts: chrono::Utc::now().to_rfc3339(),
            kind: d.kind,
            card: d.card,
            actor: d.actor,
            unit: d.unit,
            key: d.key,
            data: d.data,
            who: None,
        })
    } else {
        super::ops::gate()?;
        log.append_with_floor(decide)
            .map_err(|e| match e {
                AppendError::Refused(why) => Fault(1, format!("{why},未写入")),
                AppendError::Log(e) => e.into(),
            })?
            .into_iter()
            .next()
    };
    let number = event
        .as_ref()
        .and_then(|e| e.card)
        .or(reused)
        .ok_or_else(|| Fault(4, "没有得到卡号".into()))?;
    let attempt_seq = event
        .as_ref()
        .map(|e| e.seq)
        .or(original_seq)
        .ok_or_else(|| Fault(4, "找不到派发代次".into()))?;
    Ok(Delivery {
        number,
        attempt_seq,
        key,
        created: event.is_some(),
        unit: target.clone(),
        pane: destination,
        reason: policy_reason,
        event,
    })
}

#[cfg(test)]
#[path = "../../examples/dispatch-policy/src/main.rs"]
#[allow(dead_code)]
mod reference;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_agy_login_needs_a_live_pane_and_logout_wins() {
        let mut beat = serde_json::json!({"reviewers":[{"kind":"agy","installed":true,"logged_in":null}], "agents":[]});
        let review = vec!["antigravity-cli".to_string()];
        assert_eq!(
            missing_reviewers(&beat, &review),
            ["antigravity-cli 登录状态未知"]
        );
        beat["agents"] = serde_json::json!([{"kind":"antigravity"}]);
        assert!(missing_reviewers(&beat, &review).is_empty());
        beat["reviewers"][0]["installed"] = serde_json::json!(false);
        assert!(missing_reviewers(&beat, &review).is_empty());
        beat["reviewers"][0]["installed"] = serde_json::json!(true);
        beat["reviewers"][0]["logged_in"] = serde_json::json!(false);
        assert_eq!(
            missing_reviewers(&beat, &review),
            ["antigravity-cli 未登录"]
        );
    }

    fn candidate(unit: &str, eligible: bool) -> Candidate {
        Candidate {
            unit: unit.to_string(),
            state: if eligible { "healthy" } else { "degraded" }.to_string(),
            dispatchable: eligible,
            kinds: vec!["octoscode".to_string()],
            permission: "full".to_string(),
            reviewers: vec!["codex".to_string()],
            open_cards: 0,
            missing_reviewers: Vec::new(),
            capacity: None,
            eligible,
        }
    }

    #[test]
    fn dispatch_rejects_fullwidth_parentheses_in_by() {
        for bad in ["hub（测试）", "a（b", "a）b", "a(b)"] {
            let argv =
                ["m07", "--log", "/tmp/log", "--title", "t", "--by", bad].map(str::to_string);
            let err = parse(&argv, false)
                .err()
                .expect("should reject parens in --by");
            assert!(err.contains("不含括号"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn auto_is_rejected_for_markdown_board_and_accepted_for_log() {
        let board_argv = ["auto", "--board", "/tmp/board.md", "--title", "t"].map(str::to_string);
        let err = parse(&board_argv, false)
            .err()
            .expect("auto must fail on --board");
        assert!(err.contains("--log"), "{err}");

        let log_argv = ["auto", "--log", "/tmp/log", "--title", "t"].map(str::to_string);
        let parsed = parse(&log_argv, false)
            .unwrap()
            .expect("auto accepted on --log");
        assert_eq!(parsed.unit, "auto");

        for flag in ["--pane", "--wake"] {
            let pane_argv =
                ["auto", "--log", "/tmp/log", "--title", "t", flag, "w1:p1"].map(str::to_string);
            let err = parse(&pane_argv, false)
                .err()
                .expect("auto with --pane/--wake must fail");
            assert!(err.contains("--pane") || err.contains("--wake"), "{err}");
        }

        for agent in ["agy", "antigravity", "antigravity-cli"] {
            let cli = [
                "m07", "--log", "/tmp/log", "--title", "t", "--impl", agent, "--review", "codex",
            ]
            .map(str::to_string);
            assert!(parse(&cli, false).unwrap().is_some());
        }
    }

    #[test]
    fn shipped_dispatch_crate_obeys_eligibility_and_adaptive_ranking() {
        for i in 0..4 {
            for j in 0..4 {
                for mask in 0..4 {
                    let mut candidates = Vec::new();
                    for (idx, busy) in [(1, i), (2, j)] {
                        let mut c = candidate(&format!("m0{idx}"), mask & idx != 0);
                        let slot = capacity::Slot {
                            role: capacity::Role::Host,
                            pane: "w1:p2".to_owned(),
                            kind: "codex".to_owned(),
                        };
                        c.capacity = Some(Offer {
                            max_active: 4,
                            free_panes: 4 - busy,
                            review_backlog: usize::from(idx == 1),
                            load: Some(capacity::Load {
                                pressure_bps: busy as u32 * 2500,
                                last_dispatch_seq: idx,
                                choices: vec![slot.clone()],
                            }),
                            refusal: None,
                            allocation: Some(capacity::Allocation {
                                generation: 1,
                                slots: vec![slot],
                            }),
                        });
                        candidates.push(c);
                    }
                    let facts = Facts {
                        title: String::new(),
                        impl_by: None,
                        review: vec![],
                        candidates,
                    };
                    let output = reference::decide(json!(facts));
                    let decision = validate_policy(&facts, &output.to_string()).unwrap();
                    assert_eq!(decision, builtin(&facts));
                }
            }
        }
    }

    #[test]
    fn builtin_picks_first_eligible_candidate_by_unit_name() {
        let facts = Facts {
            title: "t".to_string(),
            impl_by: Some("octoscode".to_string()),
            review: vec!["codex".to_string()],
            candidates: vec![
                candidate("m09", true),
                candidate("m07", false),
                candidate("m08", true),
            ],
        };
        assert_eq!(builtin(&facts).unit.as_deref(), Some("m08"));

        let none_facts = Facts {
            candidates: vec![candidate("m07", false), candidate("m08", false)],
            ..facts
        };
        assert_eq!(builtin(&none_facts).unit, None);
    }

    #[cfg(unix)]
    #[test]
    fn ask_policy_accepts_eligible_and_rejects_invalid_or_ineligible_choices() {
        let dir = tempfile::tempdir().unwrap();
        let facts = Facts {
            title: "t".to_string(),
            impl_by: None,
            review: Vec::new(),
            candidates: vec![
                candidate("m07", true),
                candidate("m08", true),
                candidate("m09", false),
            ],
        };
        let make_policy = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\n{body}\n")).unwrap();
            policy::Source::Command(format!("sh {}", path.display()))
        };

        // Valid eligible override with reason.
        let ok = make_policy("ok.sh", r#"echo '{"unit":"m08","reason":"prefer m08"}'"#);
        let d = ask_policy(&ok, &facts).unwrap();
        assert_eq!(d.unit.as_deref(), Some("m08"));
        assert_eq!(d.reason.as_deref(), Some("prefer m08"));

        // Explicit null decline is accepted.
        let decline = make_policy("decline.sh", r#"echo '{"unit":null,"reason":"hold"}'"#);
        let d = ask_policy(&decline, &facts).unwrap();
        assert_eq!(d.unit, None);
        assert_eq!(d.reason.as_deref(), Some("hold"));

        // Missing `unit` key, unknown unit, ineligible unit, and bad reason are refused.
        for (name, out, expected) in [
            ("missing.sh", r#"echo '{}'"#, "缺少 unit"),
            ("unknown.sh", r#"echo '{"unit":"m99"}'"#, "不在候选列表"),
            (
                "ineligible.sh",
                r#"echo '{"unit":"m09"}'"#,
                "不符合派卡条件",
            ),
            (
                "long_reason.sh",
                &format!(r#"echo '{{"unit":"m08","reason":"{}"}}'"#, "x".repeat(201)),
                "200 字",
            ),
        ] {
            let src = make_policy(name, out);
            let err = ask_policy(&src, &facts).unwrap_err();
            assert!(err.contains(expected), "{name}: {err}");
        }
    }

    #[cfg(not(feature = "relax"))]
    #[test]
    fn policy_crate_is_refused_without_relax_feature() {
        let argv = [
            "auto",
            "--log",
            "/tmp/log",
            "--title",
            "t",
            "--policy-crate",
            "/tmp/pkg",
        ]
        .map(str::to_string);
        let err = parse(&argv, false)
            .err()
            .expect("should refuse --policy-crate");
        assert!(err.contains("Relax"), "{err}");
    }

    #[test]
    fn record_sample_bounds_file_at_max_samples_and_differences_compares_units() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.jsonl");
        let facts = Facts {
            title: "t".to_string(),
            impl_by: None,
            review: Vec::new(),
            candidates: vec![candidate("m07", true), candidate("m08", true)],
        };
        let d1 = Decision {
            pane: None,
            unit: Some("m07".to_string()),
            reason: None,
        };
        let d2 = Decision {
            pane: None,
            unit: Some("m07".to_string()),
            reason: Some("same unit".to_string()),
        };
        let d3 = Decision {
            pane: None,
            unit: Some("m08".to_string()),
            reason: Some("prefer m08".to_string()),
        };
        assert!(differences(&d1, &d2, ("内置规则", "策略")).is_empty());
        let diff = differences(&d1, &d3, ("内置规则", "策略"));
        assert_eq!(diff.len(), 1);
        assert!(
            diff[0].contains("m07") && diff[0].contains("m08"),
            "{diff:?}"
        );

        let sample = Sample {
            ts: "2026-12-07T00:00:00Z".to_string(),
            facts,
            builtin: d1,
            policy: Some(d3),
            policy_error: None,
        };
        record_sample(&path, &sample).unwrap();
        let lines: Vec<_> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 1);
    }
}
