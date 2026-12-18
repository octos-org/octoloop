//! Read-only GitHub preflight and postflight. The actual merge remains
//! with the site's operator, under their branch and approval policies.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use super::ops::{self, Fault, Result, fail};
use super::proc;

#[derive(clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    After,
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop repo verify-merge",
    about = "只读核对 GitHub PR 和目标分支。before 冻结证据，after 复核实际合并结果。"
)]
struct Args {
    phase: Phase,
    #[arg(long)]
    repository: String,
    #[arg(long)]
    pr: u64,
    #[arg(long)]
    head: String,
    #[arg(long, default_value = "main")]
    base: String,
    /// Optionally pin the pre-merge tip to a prior review.
    #[arg(long)]
    base_sha: Option<String>,
    #[arg(long)]
    receipt: PathBuf,
    /// Pin the preflight output, stored independently by the trusted caller.
    #[arg(long)]
    receipt_sha256: Option<String>,
    /// Actual full integration SHA returned by the site's merge operation.
    #[arg(long)]
    merge_sha: Option<String>,
    /// Seconds for which a preflight is valid (default 900).
    #[arg(long)]
    ttl: Option<u32>,
    #[arg(long)]
    json: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frozen {
    version: u32,
    repository: String,
    repository_id: u64,
    pr: u64,
    base: String,
    head: String,
    base_sha: String,
    observed_at: i64,
    expires_at: i64,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Repository {
    full_name: String,
    id: u64,
}
#[derive(Deserialize, PartialEq, Eq)]
struct Base {
    r#ref: String,
    sha: String,
    repo: Repository,
}
#[derive(Deserialize, PartialEq, Eq)]
struct Head {
    sha: String,
}
#[derive(Deserialize, PartialEq, Eq)]
struct Pull {
    number: u64,
    base: Base,
    head: Head,
    state: String,
    draft: bool,
    merged: bool,
    mergeable: Option<bool>,
    merged_at: Option<DateTime<Utc>>,
    merge_commit_sha: Option<String>,
}

#[derive(Deserialize)]
struct Reference {
    r#ref: String,
    object: Object,
}
#[derive(Deserialize)]
struct Object {
    r#type: String,
    sha: String,
}
#[derive(Deserialize)]
struct Comparison {
    status: String,
    behind_by: u64,
    ahead_by: u64,
    base_commit: Head,
    merge_base_commit: Head,
}

fn sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) && !s.bytes().all(|b| b == b'0')
}

fn component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['-', '.'])
        && !s.ends_with(['.'])
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

impl Args {
    fn validate(&self) -> Result<()> {
        if self.pr == 0
            || self.repository.len() > 150
            || !self
                .repository
                .split_once('/')
                .is_some_and(|(owner, name)| component(owner) && component(name))
            || !sha(&self.head)
            || self.base.len() > 240
            || !self
                .base
                .split('/')
                .all(|c| component(c) && !c.ends_with(".lock"))
            || self.base == "HEAD"
            || self.base.starts_with("refs/")
            || self.base_sha.as_ref().is_some_and(|s| !sha(s))
            || self.merge_sha.as_ref().is_some_and(|s| !sha(s))
            || self
                .receipt_sha256
                .as_ref()
                .is_some_and(|s| !super::protect::valid_hash(s))
            || self.ttl.is_some_and(|t| !(1..=86400).contains(&t))
        {
            return fail(
                2,
                "需要 OWNER/REPO、正数 PR 号、完整的 40 位提交 SHA、有效分支名及有效期限",
            );
        }
        match self.phase {
            Phase::Before if self.receipt_sha256.is_some() || self.merge_sha.is_some() => {
                fail(2, "before 不能预填实际合并结果或凭据摘要")
            }
            Phase::After
                if self.ttl.is_some()
                    || self.receipt_sha256.is_none()
                    || self.merge_sha.is_none() =>
            {
                fail(
                    2,
                    "after 需要 --receipt-sha256 和 --merge-sha，不能重置期限",
                )
            }
            _ => Ok(()),
        }
    }

    fn get<T: serde::de::DeserializeOwned>(&self, suffix: &str) -> Result<T> {
        let path = format!("repos/{}/{suffix}", self.repository);
        let mut gh = Command::new("gh");
        gh.args(["api", "--hostname", "github.com", "--method", "GET", &path])
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_PAGER", "cat")
            .env_remove("GH_DEBUG")
            .env_remove("GH_FORCE_TTY");
        let result = proc::run_with_cap(gh, None, Duration::from_secs(30), 8 * 1024 * 1024)
            .map_err(|_| Fault(4, "gh api 不可用或请求超时".into()))?;
        if result.code != Some(0) || result.truncated {
            return fail(4, "GitHub 只读查询失败或响应过大，无法核实");
        }
        serde_json::from_slice(&result.stdout)
            .map_err(|_| Fault(4, "GitHub 响应缺少核验所需字段".into()))
    }

    fn pull(&self) -> Result<Pull> {
        let p: Pull = self.get(&format!("pulls/{}", self.pr))?;
        if p.number != self.pr
            || !p.base.repo.full_name.eq_ignore_ascii_case(&self.repository)
            || p.base.repo.id == 0
            || p.base.r#ref != self.base
            || !p.head.sha.eq_ignore_ascii_case(&self.head)
            || !sha(&p.base.sha)
            || p.draft
        {
            return fail(5, "PR、仓库、完整 head、预期 base 不符或仍为草稿");
        }
        Ok(p)
    }
    fn tip(&self) -> Result<String> {
        let branch: Reference = self.get(&format!("git/ref/heads/{}", self.base))?;
        if branch.r#ref != format!("refs/heads/{}", self.base)
            || branch.object.r#type != "commit"
            || !sha(&branch.object.sha)
        {
            return fail(5, "实际目标分支或提交对象不符");
        }
        Ok(branch.object.sha)
    }

    fn descendant(&self, base: &str, head: &str) -> Result<()> {
        if base == head {
            return Ok(());
        }
        let comparison: Comparison = self.get(&format!("compare/{base}...{head}?per_page=1"))?;
        if comparison.status != "ahead"
            || comparison.behind_by != 0
            || comparison.ahead_by == 0
            || comparison.base_commit.sha != base
            || comparison.merge_base_commit.sha != base
        {
            return fail(5, "提交历史不包含预期祖先，目标分支未核实");
        }
        Ok(())
    }

    fn before(&self) -> Result<Value> {
        let pull = self.pull()?;
        if pull.merged
            || pull.merged_at.is_some()
            || pull.state != "open"
            || pull.mergeable != Some(true)
        {
            return fail(5, "PR 尚未确认可合并，不能签发预检凭据");
        }
        let base_sha = self.tip()?;
        if pull.base.sha != base_sha
            || self
                .base_sha
                .as_ref()
                .is_some_and(|s| !s.eq_ignore_ascii_case(&base_sha))
        {
            return fail(5, "预签目标提交与 GitHub 分支头不符");
        }
        if self.pull()? != pull {
            return fail(75, "核验期间 PR 发生变化，请重新预检");
        }
        let observed_at = Utc::now().timestamp();
        let frozen = Frozen {
            version: 1,
            repository: pull.base.repo.full_name,
            repository_id: pull.base.repo.id,
            pr: self.pr,
            base: self.base.clone(),
            head: pull.head.sha,
            base_sha,
            observed_at,
            expires_at: observed_at + i64::from(self.ttl.unwrap_or(900)),
        };
        ops::gate()?;
        ops::exclusive(&self.receipt, &frozen)?;
        Ok(
            json!({"phase":"before","checked":true,"frozen":frozen,"receipt_sha256":ops::digest(&serde_json::to_vec(&frozen)?)}),
        )
    }
    fn after(&self) -> Result<Value> {
        if !self.receipt.symlink_metadata()?.is_file() {
            return fail(4, "预检凭据不是普通文件");
        }
        let raw = std::fs::read(&self.receipt)?;
        if self.receipt_sha256.as_deref() != Some(ops::digest(&raw).as_str()) {
            return fail(5, "凭据与预检返回的摘要不同");
        }
        let f: Frozen = serde_json::from_slice(&raw)?;
        let now = Utc::now().timestamp();
        if f.version != 1
            || f.pr != self.pr
            || !f.repository.eq_ignore_ascii_case(&self.repository)
            || f.base != self.base
            || !f.head.eq_ignore_ascii_case(&self.head)
            || !sha(&f.base_sha)
            || self
                .base_sha
                .as_ref()
                .is_some_and(|s| !s.eq_ignore_ascii_case(&f.base_sha))
            || f.observed_at > now
            || f.expires_at <= now
            || f.expires_at.saturating_sub(f.observed_at) > 86400
        {
            return fail(5, "凭据过期或与冻结的合并目标不一致");
        }
        let p = self.pull()?;
        let Some(merged_at) = p.merged_at else {
            return fail(5, "GitHub 未确认合并时间");
        };
        let result = self
            .merge_sha
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if p.base.repo.id != f.repository_id
            || !p.merged
            || p.state != "closed"
            || p.merge_commit_sha.as_ref() != Some(&result)
            || merged_at.timestamp() < f.observed_at
            || merged_at.timestamp() >= f.expires_at
            || merged_at > Utc::now()
            || result == f.base_sha
        {
            return fail(5, "GitHub 合并结果、时间或仓库身份不符");
        }
        let tip = self.tip()?;
        self.descendant(&f.base_sha, &result)?;
        self.descendant(&result, &tip)?;
        if self.pull()? != p || self.tip()? != tip || Utc::now().timestamp() >= f.expires_at {
            return fail(75, "复核期间 PR、目标分支或凭据发生变化，不能确认已合入");
        }
        Ok(
            json!({"phase":"after","checked":true,"merged":true,"repository":f.repository,
            "pr":f.pr,"head":f.head,"base":f.base,"before_sha":f.base_sha,"merge_sha":result,
            "target_sha":tip,"merged_at":merged_at,"receipt_sha256":self.receipt_sha256}),
        )
    }
}

pub fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Args| {
        a.validate()?;
        match a.phase {
            Phase::Before => a.before(),
            Phase::After => a.after(),
        }
    })
}
