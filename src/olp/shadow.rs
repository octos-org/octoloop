//! Capture facts without executing candidate code on the Hub. A separate
//! read-only consumer can replay the outbox on another host, one or many
//! records at a time. It has no ledger handle or authority to apply results.
use super::ops::{self, Fault, Result, fail};
use super::policy::{self, Source};
use super::policy_status::{self, Comparison, Engine, Failure, Hook};
use clap::Parser;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const RECORD_LIMIT: usize = 128 * 1024;
const FILE_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_ROWS: usize = 2000;

pub(super) fn configured(hook: Hook) -> Option<PathBuf> {
    let key = match hook {
        Hook::Stall => "OLP_STALL_SHADOW_OUTBOX",
        Hook::Dispatch => "OLP_DISPATCH_SHADOW_OUTBOX",
    };
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) trait Rules: Serialize + DeserializeOwned {
    type Decision: Serialize;
    const HOOK: Hook;
    fn redact(&mut self);
    fn builtin(&self) -> Self::Decision;
    fn check(&self, raw: &str) -> std::result::Result<Self::Decision, String>;
    /// Never store arbitrary strings from a command (reason, stderr, ...).
    fn summary(d: &Self::Decision) -> Value;
    fn compare(b: &Self::Decision, p: &Self::Decision) -> Comparison;
}

/// Never wait on another writer, run a policy, or acquire the event lock.
/// The dedicated outbox is operator-owned. Rotate it outside of the Hub.
fn append(path: &Path, hook: Hook, mut row: Vec<u8>) -> std::io::Result<()> {
    row.push(b'\n');
    let err = || std::io::Error::other("private regular outbox required");
    if row.len() > RECORD_LIMIT
        || path.extension().is_none_or(|ext| ext != "jsonl")
        || path.symlink_metadata().is_ok_and(|m| !m.is_file())
    {
        return Err(err());
    }
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    fs2::FileExt::try_lock_exclusive(&file)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len().saturating_add(row.len() as u64) > FILE_LIMIT {
        return Err(err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return Err(err());
        }
    }
    if meta.len() > 0 {
        use std::io::{BufRead, BufReader, Seek, SeekFrom};
        // A path mistake must never append a policy example to a ledger,
        // another hook's outbox, or an incomplete last line.
        let mut end = [0; 1];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut end)?;
        file.rewind()?;
        let mut first = Vec::new();
        BufReader::new((&file).take(RECORD_LIMIT as u64)).read_until(b'\n', &mut first)?;
        let row: Value = serde_json::from_slice(&first)?;
        if end[0] != b'\n'
            || row["mode"] != "shadow"
            || row["hook"] != hook.key()
            || row["schema"] != 1
        {
            return Err(err());
        }
    }
    file.write_all(&row).inspect_err(|_| {
        let _ = file.set_len(meta.len());
    })
}

pub(super) fn record<F: Rules>(path: &Path, facts: &F, builtin: &F::Decision) {
    let trial = || -> std::io::Result<()> {
        let mut facts: F = serde_json::from_value(serde_json::to_value(facts)?)?;
        facts.redact();
        let row = json!({"schema":1,"hook":F::HOOK.key(),"mode":"shadow",
            "ts":chrono::Utc::now().to_rfc3339(),"facts":facts,"builtin":builtin,
            "applied":"builtin","human_label":null});
        append(path, F::HOOK, serde_json::to_vec(&row)?)
    };
    if trial().is_err() {
        eprintln!("olp: 旁路采样失败，请检查专用 .jsonl 的权限、大小或写入争用。内置判定不变");
    }
}

#[derive(Parser)]
#[command(
    name = "octoloop policy shadow",
    bin_name = "octoloop policy shadow",
    about = "从样本离线比较策略建议，不接触事件日志或改变派单"
)]
pub(crate) struct Options {
    #[arg(value_parser=["dispatch","stall"])]
    hook: String,
    /// Dedicated outbox or existing samples. The input is never edited.
    #[arg(long)]
    replay: PathBuf,
    /// A trusted executable, passed one JSON fact set at a time by default.
    #[arg(
        long,
        conflicts_with = "policy_crate",
        required_unless_present = "policy_crate"
    )]
    policy: Option<String>,
    /// Trusted Rust source package (build with --features relax).
    #[arg(long)]
    policy_crate: Option<String>,
    /// Numbered JSONL requests per process. Retry invalid rows separately.
    #[arg(long,num_args=0..=1,default_missing_value="32",value_parser=clap::value_parser!(u16).range(1..=128))]
    batch: Option<u16>,
    /// Cap additional single-row invocations over the whole run.
    #[arg(long,default_value_t=32,value_parser=clap::value_parser!(u16).range(0..=2000))]
    retry_limit: u16,
    /// Per-process timeout, capped by the existing engine limit.
    #[arg(long,default_value_t=180000,value_parser=clap::value_parser!(u64).range(1..=180000))]
    timeout_ms: u64,
    #[arg(long)]
    json: bool,
}

pub(crate) fn run(argv: &[String]) -> i32 {
    let opts = match Options::try_parse_from(
        std::iter::once("shadow").chain(argv.iter().map(String::as_str)),
    ) {
        Ok(v) => v,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let result = if opts.hook == "stall" {
        evaluate::<super::stall::Facts>(&opts)
    } else {
        evaluate::<super::dispatch::Facts>(&opts)
    };
    match result {
        Err(Fault(code, msg)) => {
            eprintln!("olp policy shadow: {msg}");
            code
        }
        Ok(summary) => {
            if opts.json {
                println!("{summary}");
            } else {
                println!(
                    "{} 份样本，{} 份一致，{} 份失败，逐条重试 {} 次",
                    summary["samples"], summary["same"], summary["errors"], summary["retried"]
                );
                for row in summary["rows"].as_array().into_iter().flatten() {
                    println!(
                        "  #{} {}  内置 {}  建议 {}",
                        row["line"],
                        row["comparison"].as_str().unwrap_or_default(),
                        row["builtin"],
                        row["proposed"]
                    );
                }
            }
            i32::from(summary["samples"] != summary["same"])
        }
    }
}

struct Case<F> {
    id: usize,
    facts: F,
    ts: Option<String>,
    captured: bool,
    label: Option<String>,
    recorded: Value,
}

fn cases<F: Rules>(path: &Path) -> Result<Vec<Case<F>>> {
    if !path.metadata()?.is_file() {
        return fail(4, "需要普通 JSONL 文件");
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(FILE_LIMIT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > FILE_LIMIT {
        return fail(4, "请将样本拆成至多 16 MiB 的文件");
    }
    let mut list = Vec::new();
    for (i, line) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let id = i + 1;
        let invalid = || Fault(4, format!("第 {id} 行不是有效的 {} 样本", F::HOOK.key()));
        if line.len() > RECORD_LIMIT || list.len() >= MAX_ROWS {
            return fail(4, "每行至多 128 KiB，每次至多 2000 行");
        }
        let mut raw: Value = serde_json::from_str(line).map_err(|_| invalid())?;
        let captured = raw.get("mode").is_some();
        if !raw.is_object()
            || !raw["facts"].is_object()
            || !raw["builtin"].is_object()
            || captured
                && (raw["mode"] != "shadow"
                    || raw["hook"] != F::HOOK.key()
                    || raw["schema"] != 1
                    || raw["applied"] != "builtin")
        {
            return Err(invalid());
        }
        let mut facts: F = serde_json::from_value(raw["facts"].take()).map_err(|_| invalid())?;
        facts.redact();
        let ts = raw["ts"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.to_rfc3339());
        let label = match raw.get("human_label") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if matches!(s.as_str(), "accept" | "reject" | "uncertain") => {
                Some(s.clone())
            }
            _ => return Err(invalid()),
        };
        let recorded = raw["builtin"].take();
        list.push(Case {
            id,
            facts,
            ts,
            captured,
            label,
            recorded,
        });
    }
    if list.is_empty() {
        return fail(4, "没有样本");
    }
    Ok(list)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: usize,
    decision: Value,
}

/// Keep only ordered, unique matches. A missing or swapped row never
/// shifts a decision to a different input. Invalid framing spoils the whole
/// batch if it cannot be tied to a specific input.
fn align<F: Rules>(group: &[Case<F>], text: &str) -> Vec<Option<F::Decision>> {
    let replies: std::result::Result<Vec<Reply>, _> =
        text.lines().map(serde_json::from_str).collect();
    let empty = || group.iter().map(|_| None).collect();
    let Ok(rows) = replies else { return empty() };
    let mut seen = std::collections::BTreeSet::new();
    if rows.len() > group.len()
        || rows
            .iter()
            .any(|r| !seen.insert(r.id) || !group.iter().any(|g| g.id == r.id))
    {
        return empty();
    }
    group
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let row = rows.get(i).filter(|r| r.id == item.id)?;
            item.facts.check(&row.decision.to_string()).ok()
        })
        .collect()
}

fn evaluate<F: Rules>(opts: &Options) -> Result<Value> {
    let inputs = cases::<F>(&opts.replay)?;
    let source = if let Some(cmd) = &opts.policy {
        Source::Command(cmd.clone())
    } else {
        policy::package(opts.policy_crate.as_deref().unwrap_or_default())
            .map_err(|s| Fault(2, s))?
    };
    let sha = policy_status::source_digest(&source);
    let start = Instant::now();
    let timeout = Duration::from_millis(opts.timeout_ms);
    let (mut same, mut errors, mut retries, mut processes) = (0, 0, 0u16, 0);
    let mut rows = Vec::new();
    for group in inputs.chunks(usize::from(opts.batch.unwrap_or(1))) {
        let mut batch_error = None;
        let mut results = Vec::new();
        let batch_start = Instant::now();
        if opts.batch.is_some() {
            let mut input = vec![];
            for case in group {
                serde_json::to_writer(&mut input, &json!({"id":case.id,"facts":case.facts}))?;
                input.push(b'\n');
            }
            processes += 1;
            match policy::shadow(&source, input, timeout, true) {
                Ok(text) => results = align::<F>(group, &text),
                Err(s) => batch_error = Some(Failure::of(&s)),
            }
        }
        let batch_ms = opts.batch.map(|_| policy_status::millis(batch_start));
        let mut results = results.into_iter();
        for case in group {
            let input = serde_json::to_vec(&case.facts)?;
            let digest = ops::digest(&input);
            let builtin = case.facts.builtin();
            let proposed = results.next().flatten();
            let needs_retry = opts.batch.is_some() && proposed.is_none();
            let retry = needs_retry && retries < opts.retry_limit;
            let fail_batch = needs_retry.then(|| batch_error.unwrap_or(Failure::Invalid));
            let single_start = Instant::now();
            let decision = if let Some(decision) = proposed {
                Ok(decision)
            } else if needs_retry && !retry {
                Err(json!("retry_limit"))
            } else {
                retries += u16::from(retry);
                processes += 1;
                policy::shadow(&source, input, timeout, false)
                    .and_then(|t| case.facts.check(&t))
                    .map_err(|s| json!(Failure::of(&s)))
            };
            let single_ms =
                (opts.batch.is_none() || retry).then(|| policy_status::millis(single_start));
            let comparison = match &decision {
                Ok(d) => F::compare(&builtin, d),
                Err(_) => {
                    errors += 1;
                    Comparison::Failed
                }
            };
            if comparison == Comparison::Same {
                same += 1;
            }
            rows.push(json!({"line":case.id,"ts":case.ts,"human_label":case.label,
                "facts_sha256":digest,"builtin":F::summary(&builtin),
                "builtin_changed":case.recorded!=serde_json::to_value(&builtin)?,
                "proposed":decision.as_ref().ok().map(F::summary),"failure":decision.err(),
                "recorded_applied":case.captured.then_some("builtin"),
                "comparison":comparison,"batch_ms":batch_ms,"single_ms":single_ms,
                "batch_failure":fail_batch,"retried":retry}));
        }
    }
    let total = rows.len();
    Ok(
        json!({"schema":1,"mode":"shadow","hook":F::HOOK.key(),"engine":Engine::of(Some(&source)),
        "policy_sha256":sha,"elapsed_ms":policy_status::millis(start),"samples":total,
        "batch_size":opts.batch,"processes":processes,"retried":retries,"same":same,
        "changed":total-same-errors,"errors":errors,"rows":rows}),
    )
}
