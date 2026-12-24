//! Recompute a three-pair gate from a bounded, signed report. This is
//! arithmetic and provenance binding, not authority to run benchmarks.
use crate::olp::{
    ops::{self, Result, fail},
    protect::valid_hash,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::olp) struct Gate {
    pub name: String,
    host: String,
    environment: String,
    baseline_head: String,
    workload_sha256: String,
}

impl Gate {
    pub fn valid(&self, required: &[String]) -> bool {
        required.contains(&self.name)
            && ops::valid_name(&self.host)
            && ops::valid_name(&self.environment)
            && matches!(self.baseline_head.len(), 40 | 64)
            && self
                .baseline_head
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && valid_hash(&self.workload_sha256)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    version: u8,
    host: String,
    environment: String,
    workload_sha256: String,
    baseline_head: String,
    head: String,
    card: u64,
    attempt_seq: u64,
    pairs: [Pair; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    order: String,
    baseline: Sample,
    candidate: Sample,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    run_id: String,
    milli_tps: u64,
    p95_us: u64,
}

/// Keep the exact, narrowly typed UTF-8 input so a detached signed request
/// cannot replace the artifact's numbers when submitted via approval record.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Score {
    pub report: String,
    pub passed: bool,
}

pub(super) fn score(
    gate: &Gate,
    bytes: &[u8],
    environment: &str,
    card: u64,
    attempt: u64,
    head: Option<&str>,
) -> Result<Score> {
    if bytes.len() > 4096 {
        return fail(5, "配对报告超过 4096 字节");
    }
    let report: Report = serde_json::from_slice(bytes)
        .map_err(|_| ops::Fault(5, "配对报告缺失或格式不合法".into()))?;
    if report.version != 1
        || report.host != gate.host
        || report.environment != gate.environment
        || environment != gate.environment
        || report.workload_sha256 != gate.workload_sha256
        || report.baseline_head != gate.baseline_head
        || Some(report.head.as_str()) != head
        || report.baseline_head == report.head
        || report.card != card
        || report.attempt_seq != attempt
    {
        return fail(5, "配对报告的机器、环境、负载、基线、提交或执行轮次不符");
    }
    let mut seen = BTreeSet::new();
    let mut prev = None;
    let mut positive = true;
    let mut wins = 0;
    let mut latency_ok = true;
    for pair in &report.pairs {
        if !matches!(pair.order.as_str(), "AB" | "BA") || prev == Some(&pair.order) {
            return fail(5, "三对评测必须按 AB/BA 交替执行");
        }
        prev = Some(&pair.order);
        let (a, b) = (&pair.baseline, &pair.candidate);
        for s in [a, b] {
            if s.milli_tps == 0
                || s.p95_us == 0
                || !ops::valid_name(&s.run_id)
                || !seen.insert(&s.run_id)
            {
                return fail(5, "配对样本须有唯一运行编号和正数吞吐、延迟");
            }
        }
        // For exactly three ratios the median meets 103% iff two do.
        positive &= b.milli_tps > a.milli_tps;
        if u128::from(b.milli_tps) * 100 >= u128::from(a.milli_tps) * 103 {
            wins += 1;
        }
        latency_ok &= u128::from(b.p95_us) * 100 <= u128::from(a.p95_us) * 105;
    }
    Ok(Score {
        report: std::str::from_utf8(bytes)
            .map_err(|_| ops::Fault(5, "报告不是 UTF-8".into()))?
            .into(),
        passed: positive && wins >= 2 && latency_ok,
    })
}
