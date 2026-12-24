//! Evidence supplied by the site's resource owner. v1 is retention-only.
//! v2 also carries fences for dispatch. A release requires two independent
//! observations. No manifest acquires a device lock or issues an execution grant.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::ops;

#[cfg(unix)]
pub(crate) mod handoff;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    expires_at: DateTime<Utc>,
    cards: BTreeSet<u64>,
    #[serde(default)]
    keys: BTreeSet<String>,
    resources: Option<Vec<Resource>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum State {
    Held,
    Kept,
    Absent,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Mode {
    Observe,
    Write,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GrantState {
    Pending,
    Consumed,
    Unknown,
    Completed,
    Revoked,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    source: String,
    generation: u64,
    state: State,
    observed_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    evidence_sha256: String,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    id: String,
    generation: u64,
    state: State,
    mode: Mode,
    evidence_sha256: String,
    cards: BTreeSet<u64>,
    #[serde(default)]
    units: BTreeSet<String>,
    #[serde(default)]
    keys: BTreeSet<String>,
    #[serde(default)]
    observations: Vec<Observation>,
    #[serde(default)]
    grants: BTreeMap<String, GrantState>,
    #[serde(default)]
    capabilities: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed: Option<Reservation>,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    ledger: PathBuf,
    plan_sha256: String,
    task: String,
    attempt_seq: u64,
    since: DateTime<Utc>,
}

pub(super) fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

impl Resource {
    fn valid(&self) -> bool {
        ops::valid_name(&self.id)
            && self.generation != 0
            && valid_hash(&self.evidence_sha256)
            && !self.cards.contains(&0)
            && self.keys.iter().all(|key| !key.trim().is_empty())
            && self.units.iter().all(|u| super::unit::is_unit(u))
            && self.grants.keys().all(|s| ops::valid_name(s))
            && self.capabilities.iter().all(|s| ops::valid_name(s))
    }

    fn blocked(&self, now: DateTime<Utc>) -> Option<&'static str> {
        match self.state {
            State::Held => return Some("HELD"),
            State::Kept => return Some("KEPT"),
            State::Absent => {}
        }
        if self
            .grants
            .values()
            .any(|s| !matches!(s, GrantState::Completed | GrantState::Revoked))
        {
            return Some("grant_unresolved");
        }
        let mut observers = BTreeSet::new();
        for o in &self.observations {
            if o.state != State::Absent
                || o.generation != self.generation
                || !ops::valid_name(&o.source)
                || o.observed_at > now
                || o.expires_at <= now
                || !valid_hash(&o.evidence_sha256)
            {
                return Some("observation_mismatch");
            }
            observers.insert(o.source.as_str());
        }
        (observers.len() < 2).then_some("two_observations_required")
    }
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Protection {
    pub cards: BTreeSet<u64>,
    pub keys: BTreeSet<String>,
    resources: BTreeMap<String, Resource>,
    reasons: BTreeMap<String, &'static str>,
    sources: BTreeMap<PathBuf, String>,
}

/// The site vouches for the currently held lease and any remote
/// capabilities. A local preflight never guesses the device's shell.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Authorization {
    pub id: String,
    pub generation: u64,
    pub unit: String,
    pub card: u64,
    pub evidence_sha256: String,
    #[serde(default)]
    pub capabilities: BTreeSet<String>,
}

impl Protection {
    pub fn check_ledger(&self, request: Option<&Authorization>, ledger: &Path) -> ops::Result<()> {
        if let Some(lock) = request
            .and_then(|a| self.resources.get(&a.id))
            .and_then(|r| r.managed.as_ref())
        {
            if ledger != lock.ledger {
                return ops::fail(5, "托管资源的执行账本不可改绑");
            }
        }
        Ok(())
    }

    pub fn authorize(
        &self,
        request: Option<&Authorization>,
        grant: &str,
        plan_sha256: &str,
    ) -> Result<(), String> {
        let Some(a) = request else {
            return if self.sources.is_empty() {
                Ok(())
            } else {
                Err("已配置保护清单，执行需要绑定明确的资源和授权".into())
            };
        };
        let r = self
            .resources
            .get(&a.id)
            .ok_or("保护清单中找不到授权资源")?;
        if let Some(lock) = &r.managed {
            let path = lock
                .ledger
                .parent()
                .ok_or("托管账本路径无效")?
                .join("manifest.json");
            if !lock.ledger.is_absolute()
                || lock.ledger.file_name() != Some(std::ffi::OsStr::new("ledger"))
                || !self.sources.contains_key(&path)
                || r.grants.len() != 1
                || r.cards.len() != 1
                || r.units.len() != 1
                || lock.plan_sha256 != plan_sha256
            {
                return Err("托管授权与站点清单、执行计划或独占槽不符".into());
            }
        }
        if r.generation != a.generation
            || r.evidence_sha256 != a.evidence_sha256
            || r.mode != Mode::Write
            || r.state != State::Held
            || !r.cards.contains(&a.card)
            || !r.units.contains(&a.unit)
            || r.grants.get(grant) != Some(&GrantState::Pending)
            || r.grants.iter().any(|(id, state)| {
                id != grant && !matches!(state, GrantState::Revoked | GrantState::Completed)
            })
        {
            return Err(
                "执行要求 HELD 写锁、相同代次、证据、卡、单元及唯一未结的待消费授权".into(),
            );
        }
        let now = Utc::now();
        if r.observations.iter().any(|o| {
            o.generation != r.generation
                || o.state != State::Held
                || o.observed_at > now
                || o.expires_at <= now
                || !valid_hash(&o.evidence_sha256)
                || !ops::valid_name(&o.source)
        }) {
            return Err("设备观察与执行授权冲突或过期".into());
        }
        if !a.capabilities.is_subset(&r.capabilities) {
            return Err("设备能力证据不满足执行要求".into());
        }
        if self.resources.values().any(|other| {
            other.id != a.id
                && (other.grants.contains_key(grant)
                    || (self.reasons.contains_key(&other.id)
                        && (other.cards.contains(&a.card) || other.units.contains(&a.unit))))
        }) {
            return Err("其他资源存在冲突的授权、卡或单元占用".into());
        }
        Ok(())
    }

    pub fn evidence_digest(&self) -> Result<String, String> {
        serde_json::to_vec(&self.sources)
            .map(|b| ops::digest(&b))
            .map_err(|e| e.to_string())
    }

    pub fn load(extra: Option<&Path>) -> Result<Self, String> {
        let configured = std::env::var_os("OLP_PROTECT_MANIFEST").filter(|p| !p.is_empty());
        let mut result = Self::default();
        let now = Utc::now();
        for path in configured
            .as_deref()
            .map(Path::new)
            .into_iter()
            .chain(extra)
        {
            let fail = |why: &str| format!("保护清单 {} 无效，保留原记录: {why}", path.display());
            let path = path.canonicalize().map_err(|e| fail(&e.to_string()))?;
            if result.sources.contains_key(&path) {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|e| fail(&e.to_string()))?;
            let manifest: Manifest =
                serde_json::from_slice(&bytes).map_err(|e| fail(&e.to_string()))?;
            if !matches!(
                (manifest.version, &manifest.resources),
                (1, None) | (2, Some(_))
            ) || manifest.cards.contains(&0)
                || manifest.keys.iter().any(|key| key.trim().is_empty())
            {
                return Err(fail("未知版本、无效卡号、缺少资源或空键"));
            }
            if manifest.expires_at <= now {
                return Err(fail("证据过期"));
            }
            result.cards.extend(manifest.cards);
            result.keys.extend(manifest.keys);
            for resource in manifest.resources.unwrap_or_default() {
                if !resource.valid() || result.resources.contains_key(&resource.id) {
                    return Err(fail("资源重复或身份、代次、摘要、授权记录无效"));
                }
                if let Some(reason) = resource.blocked(now) {
                    result.cards.extend(&resource.cards);
                    result.keys.extend(resource.keys.iter().cloned());
                    result.reasons.insert(resource.id.clone(), reason);
                }
                result.resources.insert(resource.id.clone(), resource);
            }
            result.sources.insert(path, ops::digest(&bytes));
        }
        Ok(result)
    }

    // Dispatch and execution can check IDs, units and grants directly.
    // History cleanup needs a card or message key to identify what to keep.
    fn retention_blockers(&self) -> Vec<&str> {
        self.reasons
            .keys()
            .filter(|id| {
                let resource = &self.resources[*id];
                resource.cards.is_empty() && resource.keys.is_empty()
            })
            .map(String::as_str)
            .collect()
    }

    pub fn for_retention(extra: Option<&Path>) -> Result<Self, String> {
        let protection = Self::load(extra)?;
        let blockers = protection.retention_blockers();
        if !blockers.is_empty() {
            return Err(format!(
                "资源 {} 尚未释放且没有关联卡或消息键，停止清理",
                blockers.join(", ")
            ));
        }
        Ok(protection)
    }

    pub fn recheck(&self, extra: Option<&Path>) -> Result<(), String> {
        if *self != Self::load(extra)? {
            return Err("操作期间保护清单有变，请重新核对".to_owned());
        }
        Ok(())
    }

    /// Ordinary v1 retention never prevents dispatch. A v2 lease is
    /// authoritative for its explicitly scoped units, cards and message keys.
    pub fn dispatch(
        &self,
        binding: Option<&Binding>,
        unit: &str,
        key: &str,
        cards: &[u64],
    ) -> Result<(), String> {
        for (id, r) in &self.resources {
            let selected = binding.is_some_and(|b| &b.id == id);
            let scoped = r.units.contains(unit)
                || r.keys.contains(key)
                || cards.iter().any(|n| r.cards.contains(n));
            if (selected || scoped) && self.reasons.contains_key(id) {
                return Err(format!(
                    "资源 {id} 尚未确认释放 ({})，拒绝重派",
                    self.reasons[id]
                ));
            }
            if scoped && !selected && binding.is_none() {
                return Err(format!("需要显式绑定资源 {id} 及其代次"));
            }
            if scoped
                && !selected
                && (r.keys.contains(key) || cards.iter().any(|n| r.cards.contains(n)))
            {
                return Err(format!("卡或键绑定到其他资源 {id}"));
            }
        }
        if let Some(b) = binding {
            let r = self.resources.get(&b.id).ok_or("清单中找不到指定资源")?;
            if b.generation != r.generation || (!r.units.is_empty() && !r.units.contains(unit)) {
                return Err("资源代次或单元绑定不符".into());
            }
        }
        Ok(())
    }

    pub fn report(&self) -> serde_json::Value {
        let resources: Vec<_> = self
            .resources
            .values()
            .map(|r| {
                json!({
                    "id":r.id,"generation":r.generation,"state":r.state,"mode":r.mode,
                    "protected":self.reasons.contains_key(&r.id),"reason":self.reasons.get(&r.id),
                    "cards":r.cards,"units":r.units,"grant_count":r.grants.len()
                })
            })
            .collect();
        json!({"cards":self.cards,"keys":self.keys,"resources":resources,"sources":self.sources.len(),
            "retention_blockers":self.retention_blockers()})
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub id: String,
    pub generation: u64,
}

impl Binding {
    pub fn marker(&self) -> String {
        format!("resource: {}@{}", self.id, self.generation)
    }
    pub fn parse(text: &str) -> Option<Self> {
        let (id, n) = text.trim().split_once('@')?;
        let generation = n.parse::<u64>().ok()?;
        (ops::valid_name(id) && generation > 0).then(|| Self {
            id: id.to_owned(),
            generation,
        })
    }
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop resource status",
    about = "核对资源代次、保护原因与清单有效期"
)]
struct Status {
    #[arg(long)]
    protect_manifest: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub fn status(argv: &[String]) -> i32 {
    ops::cli(argv, |a: Status| {
        Protection::load(a.protect_manifest.as_deref())
            .map(|p| p.report())
            .map_err(|e| ops::Fault(4, e))
    })
}
