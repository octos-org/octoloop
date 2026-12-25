//! Reservations are derived from dispatches, not a second mutable queue.
//! A missing heartbeat, timeout or return never frees a resource. Only an
//! outer disposition can retire the reservation.
use super::card::is_pane;
use super::inbox::Partition;
use super::log::Event;
use super::phase::Phase;
use super::unit::{canonical_agent, is_disallowed_inner_agent, is_unit};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const LIMIT: u64 = 256 * 1024;

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("容量文件必须是至多 256 KiB 的普通文件".into());
    }
    serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("容量配置无效 ({e})"))
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Host,
    Implement,
    Review,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Strategy {
    #[default]
    FirstEligible,
    LeastLoaded,
}

/// Ranking data contains only pre-approved, interchangeable primary
/// panes. Reviewer capacity is a constraint, never a policy choice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Load {
    pub pressure_bps: u32,
    pub last_dispatch_seq: u64,
    pub choices: Vec<Slot>,
}

/// The Hub operator assigns roles. A heartbeat can only narrow this list.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Slot {
    pub pane: String,
    pub kind: String,
    pub role: Role,
}
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Allocation {
    pub generation: u64,
    pub slots: Vec<Slot>,
}
impl Allocation {
    pub(super) fn destination(&self) -> &str {
        &self.slots[0].pane
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pool {
    unit: String,
    generation: u64,
    max_active: usize,
    #[serde(default)]
    review_backlog_max: usize,
    lease_seconds: u64,
    #[serde(default)]
    tools: Vec<String>,
    panes: Vec<Slot>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    version: u64,
    #[serde(default)]
    strategy: Strategy,
    units: Vec<Pool>,
}
pub(super) fn token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && is_pane(s)
}

impl Profile {
    pub(super) fn read(dir: &Path) -> Result<Option<Self>, String> {
        let path = dir.join("capacity.json");
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
        let profile: Self = load(&path)?;
        if profile.version != 1 || profile.units.is_empty() || profile.units.len() > 512 {
            return Err("capacity.json 需要 version 1 和 1..512 个单元".into());
        }
        let mut seen = BTreeSet::new();
        for unit in &profile.units {
            let mut panes = BTreeSet::new();
            if !is_unit(&unit.unit)
                || !seen.insert(&unit.unit)
                || unit.generation == 0
                || unit.panes.len() > 64
                || unit.max_active == 0
                || unit.max_active > unit.panes.iter().filter(|p| p.role != Role::Review).count()
                || !(1..=604800).contains(&unit.lease_seconds)
                || unit.tools.iter().any(|s| !token(s))
                || unit
                    .panes
                    .iter()
                    .any(|p| !token(&p.kind) || !token(&p.pane) || !panes.insert(&p.pane))
            {
                return Err(format!(
                    "capacity.json 中单元 {} 的容量、窗格或代次无效",
                    unit.unit
                ));
            }
        }
        Ok(Some(profile))
    }
}

/// An observation, not a grant. Never infer ownership from Herdr's busy bit.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Holder {
    pub number: u64,
    pub attempt_seq: u64,
    pub pane: String,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PaneState {
    pub unit: String,
    pub generation: u64,
    pub synced_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    pub holders: Vec<Holder>,
}

impl PaneState {
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let state: Self = load(path)?;
        state.validate(&state.unit)?;
        Ok(state)
    }
    pub(super) fn validate(&self, unit: &str) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        if self.unit != unit
            || !is_unit(unit)
            || self.generation == 0
            || self.anchor.as_ref().is_some_and(|s| {
                self.synced_seq == 0 || s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit())
            })
            || self.holders.len() > 64
            || self.holders.iter().any(|h| {
                h.number == 0
                    || h.attempt_seq == 0
                    || h.attempt_seq > self.synced_seq
                    || !token(&h.pane)
                    || !seen.insert(&h.pane)
            })
        {
            return Err("pane_state 单元、资源代次、窗格或执行轮次无效".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Default, Serialize, Clone)]
pub struct Backlog {
    pub review: usize,
    pub rework: usize,
    pub outer: usize,
    pub oldest_review_at: Option<String>,
    pub oldest_review_seconds: Option<u64>,
}
#[derive(Debug, Serialize, Clone)]
pub(super) struct SlotView {
    #[serde(flatten)]
    spec: Slot,
    status: String,
    last_dispatch_seq: u64,
    pub reserved: Option<Holder>,
    pub reported: Option<Holder>,
    expired: bool,
    pub phase: Option<Phase>,
    pub available: bool,
}
#[derive(Debug, Serialize, Default, Clone)]
pub(super) struct UnitView {
    pub unit: String,
    pub generation: u64,
    #[serde(skip)]
    strategy: Strategy,
    last_dispatch_seq: u64,
    pub max_active: usize,
    pub open: usize,
    pub backlog: Backlog,
    review_backlog_max: usize,
    pub synced_seq: Option<u64>,
    pub telemetry_known: bool,
    #[serde(skip)]
    pub anchor: Option<String>,
    pub reasons: Vec<&'static str>,
    pub panes: Vec<SlotView>,
    tools: Vec<String>,
}
#[derive(Debug, Default, Serialize, Clone)]
pub struct Report {
    pub enabled: bool,
    pub(super) strategy: Strategy,
    pub backlog: Backlog,
    pub(super) units: BTreeMap<String, UnitView>,
    pub error: Option<String>,
}

fn age(now: DateTime<Utc>, stamp: &str) -> Option<u64> {
    let delta = now.signed_duration_since(DateTime::parse_from_rfc3339(stamp).ok()?);
    Some(delta.num_seconds().max(0) as u64)
}
impl Backlog {
    fn count(&mut self, a: &super::phase::Activity, now: DateTime<Utc>) {
        match a.phase {
            Phase::Review => {
                self.review += 1;
                let seconds = age(now, &a.phase_since);
                if seconds > self.oldest_review_seconds {
                    self.oldest_review_seconds = seconds;
                    self.oldest_review_at = Some(a.phase_since.clone());
                }
            }
            Phase::Rework | Phase::Returned => self.rework += 1,
            Phase::Inbox | Phase::Blocked => self.outer += 1,
            _ => {}
        }
    }
}
/// Observed ownership is separate from the reservation. Without a
/// matching, current heartbeat a busy indicator cannot suppress a stall.
#[derive(Serialize, Deserialize, Clone, Default)]
pub(super) struct Ownership {
    pub confirmed: bool,
    pub holders: Vec<Slot>,
    pub working: bool,
    pub expired: bool,
}

impl UnitView {
    fn ownership(&self, number: u64, seq: u64) -> Ownership {
        let mut out = Ownership::default();
        let reliable = self.telemetry_known
            && self
                .reasons
                .iter()
                .all(|s| matches!(*s, "unit_limit" | "review_limit" | "reconcile_expired"));
        for p in self.panes.iter().filter(|p| {
            p.reserved
                .as_ref()
                .is_some_and(|h| h.number == number && h.attempt_seq == seq)
        }) {
            out.expired |= p.expired;
            if reliable && p.reserved == p.reported {
                out.confirmed = true;
                out.working |= p.status == "working";
                out.holders.push(p.spec.clone());
            }
        }
        out
    }

    fn new(pool: &Pool, beat: &Value) -> Self {
        let mut v = Self {
            unit: pool.unit.clone(),
            telemetry_known: beat["state"] == "healthy" && beat["dispatchable"] == true,
            generation: pool.generation,
            max_active: pool.max_active,
            review_backlog_max: pool.review_backlog_max,
            tools: pool.tools.clone(),
            ..Default::default()
        };
        if beat["dispatchable"] != true || beat["state"] != "healthy" {
            v.reasons.push("unhealthy");
        }
        if beat["worker"].is_string() || beat["cluster"].is_object() {
            v.reasons.push("unsupported_transport");
        }
        let local = serde_json::from_value::<PaneState>(beat["pane_state"].clone())
            .ok()
            .filter(|s| s.validate(&pool.unit).is_ok());
        v.synced_seq = local.as_ref().map(|s| s.synced_seq);
        v.anchor = local.as_ref().and_then(|s| s.anchor.clone());
        if local
            .as_ref()
            .is_none_or(|s| s.generation != pool.generation)
        {
            v.reasons.push("generation_unconfirmed");
        }
        if local.as_ref().is_some_and(|s| {
            s.holders
                .iter()
                .any(|h| !pool.panes.iter().any(|p| p.pane == h.pane))
        }) {
            v.reasons.push("unknown_holder");
        }
        for slot in &pool.panes {
            let mut matching = beat["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["pane"] == slot.pane);
            let candidate = matching.next();
            let status = match candidate {
                _ if !v.telemetry_known => "unknown",
                None => "missing",
                Some(_) if matching.next().is_some() => "ambiguous",
                Some(a)
                    if a["kind"].as_str().map(canonical_agent)
                        != Some(canonical_agent(&slot.kind)) =>
                {
                    "wrong_kind"
                }
                Some(a)
                    if a["permission"] == "disallowed" || is_disallowed_inner_agent(&slot.kind) =>
                {
                    "disallowed"
                }
                Some(a) => a["status"].as_str().unwrap_or("unknown"),
            };
            let reported = local
                .as_ref()
                .and_then(|s| s.holders.iter().find(|h| h.pane == slot.pane))
                .cloned();
            v.panes.push(SlotView {
                spec: slot.clone(),
                status: status.into(),
                last_dispatch_seq: 0,
                reserved: None,
                expired: false,
                phase: None,
                available: false,
                reported,
            });
        }
        v
    }
    fn reserve(
        &mut self,
        number: u64,
        a: &super::phase::Activity,
        dispatch: &Event,
        expired: bool,
    ) {
        self.open += 1;
        let Some(allocation) =
            serde_json::from_value::<Allocation>(dispatch.data["allocation"].clone())
                .ok()
                .filter(|a| {
                    a.generation == self.generation
                        && !a.slots.is_empty()
                        && dispatch.data["pane"] == a.destination()
                })
        else {
            self.reasons.push("reservation_unknown");
            return;
        };
        for spec in allocation.slots {
            let Some(p) = self
                .panes
                .iter_mut()
                .find(|p| p.spec == spec && p.reserved.is_none())
            else {
                self.reasons.push("reservation_conflict");
                continue;
            };
            p.reserved = Some(Holder {
                number,
                attempt_seq: a.attempt_seq,
                pane: spec.pane,
            });
            // Reading the same local state file on each beat isn't progress.
            // Only a fresh current-attempt action or disposition clears expiry.
            p.expired = expired;
            p.phase = Some(a.phase);
        }
    }
    fn finish(&mut self) {
        if self.open >= self.max_active {
            self.reasons.push("unit_limit");
        }
        if self.review_backlog_max > 0 && self.backlog.review >= self.review_backlog_max {
            self.reasons.push("review_limit");
        }
        if self
            .panes
            .iter()
            .any(|s| s.reported.is_some() && s.reserved != s.reported)
        {
            self.reasons.push("holder_mismatch");
        }
        if self.panes.iter().any(|s| {
            s.reserved.is_some()
                && matches!(
                    s.status.as_str(),
                    "missing" | "ambiguous" | "wrong_kind" | "disallowed" | "unknown"
                )
        }) {
            self.reasons.push("reserved_pane_unconfirmed");
        }
        if self.panes.iter().any(|s| s.expired) {
            self.reasons.push("reconcile_expired");
        }
        self.reasons.sort_unstable();
        self.reasons.dedup();
        for p in &mut self.panes {
            p.available = self.reasons.is_empty()
                && p.status == "idle"
                && p.reserved.is_none()
                && p.reported.is_none();
        }
    }

    fn observe_dispatch(&mut self, e: &Event) {
        self.last_dispatch_seq = e.seq;
        if e.data["allocation"]["generation"] != self.generation {
            return;
        }
        for slot in e.data["allocation"]["slots"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(p) = self.panes.iter_mut().find(|p| slot["pane"] == p.spec.pane) {
                p.last_dispatch_seq = e.seq;
            }
        }
    }

    pub(super) fn load(&self, request: &Request<'_>) -> Option<Load> {
        if self.strategy != Strategy::LeastLoaded {
            return None;
        }
        // Take the bottleneck, not a sum. A busy pane and the reservation
        // for the same card must not count twice. All pools have <= 64 panes.
        fn bps(used: usize, total: usize) -> u32 {
            (used.min(total) * 10_000)
                .checked_div(total)
                .unwrap_or(10_000) as u32
        }
        let mut pressure = bps(self.open, self.max_active);
        let mut choices = Vec::new();
        let mut role_pressure = |role, kind: Option<&str>| {
            let mut total = 0;
            let mut free = 0;
            for p in self.panes.iter().filter(|p| p.matches(role, kind)) {
                total += 1;
                if p.available {
                    free += 1;
                    if role != Role::Review && request.pane.is_none_or(|name| p.spec.pane == name) {
                        choices.push(p.spec.clone());
                    }
                }
            }
            pressure = pressure.max(bps(total - free, total));
        };
        role_pressure(request.primary(), request.implementer);
        for kind in request.review {
            role_pressure(Role::Review, Some(kind));
        }
        choices.sort_by(|a, b| a.pane.cmp(&b.pane));
        Some(Load {
            pressure_bps: pressure,
            last_dispatch_seq: self.last_dispatch_seq,
            choices,
        })
    }

    pub(super) fn allocate(&self, request: &Request<'_>) -> Result<Allocation, String> {
        if !self.reasons.is_empty() {
            return Err(self.reasons.join(","));
        }
        if request.tools.iter().any(|t| !self.tools.contains(t)) {
            return Err("missing_tools".into());
        }
        let mut slots = Vec::<Slot>::new();
        let mut add = |role, kind: Option<&str>, pane: Option<&str>| -> Result<(), String> {
            let found = self
                .panes
                .iter()
                .filter(|p| {
                    p.matches(role, kind)
                        && p.available
                        && pane.is_none_or(|wanted| wanted == p.spec.pane)
                        && !slots.iter().any(|s| s.pane == p.spec.pane)
                })
                .min_by_key(|p| {
                    (
                        if self.strategy == Strategy::LeastLoaded {
                            p.last_dispatch_seq
                        } else {
                            0
                        },
                        &p.spec.pane,
                    )
                })
                .ok_or_else(|| format!("no_{role:?}_pane").to_ascii_lowercase())?;
            slots.push(found.spec.clone());
            Ok(())
        };
        add(request.primary(), request.implementer, request.pane)?;
        for kind in request.review {
            add(Role::Review, Some(kind), None)?;
        }
        Ok(Allocation {
            generation: self.generation,
            slots,
        })
    }
}

pub(super) struct Request<'a> {
    pub implementer: Option<&'a str>,
    pub review: &'a [String],
    pub pane: Option<&'a str>,
    pub tools: &'a [String],
}

impl SlotView {
    fn matches(&self, role: Role, kind: Option<&str>) -> bool {
        self.spec.role == role
            && kind.is_none_or(|k| canonical_agent(k) == canonical_agent(&self.spec.kind))
    }
}
impl Request<'_> {
    fn primary(&self) -> Role {
        if self.implementer.is_some() {
            Role::Implement
        } else {
            Role::Host
        }
    }
}

impl Report {
    pub(super) fn ownership(&self, unit: &str, number: u64, seq: u64) -> Option<Ownership> {
        self.enabled.then(|| {
            self.units
                .get(unit)
                .map(|v| v.ownership(number, seq))
                .unwrap_or_default()
        })
    }
    pub(super) fn build(dir: &Path, events: &[Event], records: &[Value]) -> Result<Self, String> {
        let profile = Profile::read(dir)?;
        let mut report = Self {
            enabled: profile.is_some(),
            strategy: profile.as_ref().map(|p| p.strategy).unwrap_or_default(),
            ..Default::default()
        };
        let pools = profile.as_ref().map_or(&[][..], |p| p.units.as_slice());
        for pool in pools {
            let record = records
                .iter()
                .find(|r| r["unit"] == pool.unit)
                .unwrap_or(&Value::Null);
            let mut unit = UnitView::new(pool, record);
            unit.strategy = report.strategy;
            report.units.insert(pool.unit.clone(), unit);
        }
        if report.enabled {
            for e in events.iter().filter(|e| e.kind == "dispatched") {
                if let Some(v) = e.unit.as_ref().and_then(|name| report.units.get_mut(name)) {
                    v.observe_dispatch(e);
                }
            }
        }
        let now = Utc::now();
        let index = super::phase::by_card(events);
        let mut scan = super::cards::scan(events);
        for item in super::inbox::items(&mut scan, chrono::Local::now().date_naive(), |_| true) {
            if item.partition == Partition::Settled {
                continue;
            }
            let history = &index[&item.number];
            let a = super::phase::inspect(item.partition, history);
            report.backlog.count(&a, now);
            let Some(unit) = item.unit else { continue };
            let Some(first) = history.iter().find(|e| e.kind == "dispatched") else {
                continue;
            };
            if !report.enabled && first.data.get("allocation").is_some() {
                return Err("存在未结窗格占用，恢复 capacity.json 后再派单".into());
            }
            if let Some(v) = report.units.get_mut(&unit) {
                v.backlog.count(&a, now);
                let pool = pools
                    .iter()
                    .find(|p| p.unit == unit)
                    .expect("configured unit");
                let expired = item.partition == Partition::Working
                    && age(now, &a.action_ts).is_none_or(|s| s >= pool.lease_seconds);
                v.reserve(item.number, &a, first, expired);
            }
        }
        let log = super::log::Log::at(dir);
        for v in report.units.values_mut() {
            if let Some(seq) = v.synced_seq.filter(|s| *s > 0) {
                // A restored log may reuse an event number. Match the same
                // anchor as log tail, including across archive compaction.
                match log.cursor(events, seq) {
                    Ok(Some(id)) if v.anchor.as_ref().is_none_or(|a| a == &id) => {}
                    _ => v.reasons.push("cursor_mismatch"),
                }
            }
            v.finish();
        }
        Ok(report)
    }
    pub(super) fn allocation(
        &self,
        unit: &str,
        request: &Request<'_>,
    ) -> Result<Allocation, String> {
        self.units
            .get(unit)
            .ok_or("not_in_capacity_profile")?
            .allocate(request)
    }
}
