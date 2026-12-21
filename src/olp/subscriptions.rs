//! A single pull service per store. A checkpoint includes both queued
//! notifications and input watermarks. Delivery is repeatable until ACK.
use super::ops::{self, Fault, Result, fail};
use super::{append, board, cards, inbox, log, reader, transaction, watcher};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_QUEUE: usize = 128;
const MAX_SUBS: usize = 256;
const BATCH: usize = 256;
type Counts = BTreeMap<String, u64>;

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Hub {
    target: PathBuf,
    log_id: Option<String>,
    updated_at: Option<DateTime<Utc>>,
    channels: BTreeMap<String, Channel>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Channel {
    registration: String,
    expires_at: DateTime<Utc>,
    session: Option<String>,
    key: Option<String>,
    card: Option<u64>,
    token: Option<String>,
    until_settled: Option<u64>,
    ended: Option<String>,
    #[serde(default)]
    settle_check: bool,
    seq: u64,
    cursor: Option<String>,
    seen: Counts,
    replacement: Option<(u64, Counts)>,
    sent: u64,
    acked: u64,
    queue: VecDeque<Notice>,
}

#[derive(Serialize, Deserialize)]
struct Notice {
    id: u64,
    hits: u64,
    generation: Option<u64>,
    first: u64,
    last: u64,
}

impl Channel {
    fn live(&self, now: DateTime<Utc>) -> bool {
        self.ended.is_none() && now < self.expires_at
    }
    fn blocked(&self) -> bool {
        self.queue.len() >= MAX_QUEUE
    }
    fn notify(&mut self, generation: Option<u64>, hits: &[u64]) -> Result<()> {
        let (Some(&first), Some(&last)) = (hits.first(), hits.last()) else {
            return Ok(());
        };
        if self.blocked() {
            return fail(75, "订阅队列已满，须先确认通知");
        }
        self.sent = self
            .sent
            .checked_add(1)
            .ok_or_else(|| Fault(4, "通知序号已用尽".into()))?;
        self.queue.push_back(Notice {
            id: self.sent,
            hits: hits.len() as u64,
            generation,
            first,
            last,
        });
        Ok(())
    }

    fn advance(&mut self, generation: u64) {
        if let Some((n, seen)) = self.replacement.take() {
            if n == generation {
                self.seen = seen;
            }
        }
    }
}

fn dir(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.join(".olp-watch")
    } else {
        let mut name = path.as_os_str().to_owned();
        name.push(".olp-watch");
        PathBuf::from(name)
    }
}

pub(super) fn location(path: &Path) -> PathBuf {
    dir(path).join("subscriptions.json")
}

fn now_settled(text: &str) -> BTreeSet<u64> {
    inbox::items(
        &mut board::scan(text),
        chrono::Local::now().date_naive(),
        |_| true,
    )
    .into_iter()
    .filter(|i| i.partition == inbox::Partition::Settled)
    .map(|i| i.number)
    .collect()
}

fn matches(lines: &[(usize, &str)], token: &str, prior: &Counts) -> (Counts, Vec<u64>) {
    let mut seen = Counts::new();
    let mut hits = Vec::new();
    for &(n, line) in lines {
        if line.contains(token) {
            let k = ops::digest(line.as_bytes());
            let count = seen.entry(k.clone()).or_default();
            *count += 1;
            if *count > prior.get(&k).copied().unwrap_or_default() {
                hits.push(n as u64);
            }
        }
    }
    (seen, hits)
}

fn complete(text: &str) -> &str {
    &text[..text.rfind('\n').map_or(0, |i| i + 1)]
}

impl Hub {
    fn load(path: &Path) -> Result<Self> {
        let hub = ops::read::<Self>(&location(path))?.unwrap_or_else(|| Self {
            target: path.to_owned(),
            ..Default::default()
        });
        if hub.target != path
            || hub.channels.len() > MAX_SUBS
            || hub.channels.values().any(|s| {
                s.acked > s.sent
                    || s.sent - s.acked != s.queue.len() as u64
                    || s.queue.len() > MAX_QUEUE
                    || s.queue
                        .iter()
                        .enumerate()
                        .any(|(i, n)| n.id != s.acked + i as u64 + 1)
                    || s.token.is_some() == path.is_dir()
                    || (s.seq > 0) != s.cursor.is_some()
            })
        {
            return fail(4, "订阅登记与目标或队列进度不符");
        }
        Ok(hub)
    }

    fn save(&self) -> Result<()> {
        ops::save(&location(&self.target), self)
    }

    fn expire(&mut self, now: DateTime<Utc>) {
        for sub in self.channels.values_mut() {
            if !sub.live(now) && sub.ended.is_none() {
                sub.ended = Some("expired".into());
            }
        }
        // Bound stale metadata. Never discard an unacknowledged notification.
        self.channels.retain(|_, sub| {
            !sub.queue.is_empty()
                || now.signed_duration_since(sub.expires_at) < chrono::Duration::hours(24)
        });
    }

    fn stats(&self) -> Value {
        let now = Utc::now();
        let current = || self.channels.values().filter(|s| s.live(now));
        json!({"active":current().count(),"blocked":current().filter(|s|s.blocked()).count(),
            "pending":self.channels.values().map(|s|s.queue.len()).sum::<usize>(),
            "closed":self.channels.len()-current().count(),"last_check":self.updated_at})
    }

    fn markdown(&mut self, text: &str, generation: u64, replacement: Option<&str>) -> Result<()> {
        let now = Utc::now();
        self.expire(now);
        let text = complete(text);
        let lines: Vec<_> = board::lines(text).collect();
        let next = replacement.map(|s| board::lines(complete(s)).collect::<Vec<_>>());
        let closed = now_settled(text);
        for sub in self.channels.values_mut().filter(|s| s.live(now)) {
            sub.advance(generation);
            let token = sub.token.as_deref().unwrap_or_default();
            let (seen, hits) = matches(&lines, token, &sub.seen);
            if !hits.is_empty() && sub.blocked() && next.is_none() {
                continue;
            }
            sub.notify(Some(generation), &hits)?;
            sub.seen = seen;
            if sub.until_settled.is_some_and(|n| closed.contains(&n)) {
                sub.ended = Some("settled".into());
            }
            if let Some(lines) = &next {
                let next_generation = generation
                    .checked_add(1)
                    .ok_or_else(|| Fault(4, "换代序号已用尽".into()))?;
                let (seen, _) = matches(
                    lines,
                    sub.token.as_deref().unwrap_or_default(),
                    &Counts::new(),
                );
                sub.replacement = Some((next_generation, seen));
            }
        }
        self.updated_at = Some(now);
        Ok(())
    }

    fn events(&mut self) -> Result<bool> {
        let now = Utc::now();
        self.expire(now);
        self.updated_at = Some(now);
        let Some(start) = self
            .channels
            .values()
            .filter(|s| s.live(now) && !s.blocked())
            .map(|s| s.seq)
            .min()
        else {
            return Ok(false);
        };
        let page = log::Log::at(&self.target).page(start, BATCH, |_| true)?;
        if self.log_id.is_some() && page.log_id != self.log_id {
            return fail(4, "监听日志身份发生变化，保留队列与游标");
        }
        self.log_id.clone_from(&page.log_id);
        for sub in self
            .channels
            .values_mut()
            .filter(|s| s.live(now) && !s.blocked())
        {
            if sub.seq > page.head_seq {
                return fail(4, "订阅游标超出日志末尾");
            }
            if sub.seq > page.next_seq {
                continue;
            }
            let anchor = if sub.seq == start {
                page.anchor.clone()
            } else {
                page.events
                    .iter()
                    .find(|e| e.seq == sub.seq)
                    .map(|e| log::fingerprint(e, page.log_id.as_deref().unwrap_or_default()))
            };
            if anchor != sub.cursor {
                return fail(4, "监听游标摘要不符，保留队列与游标");
            }
            let mut hits = vec![];
            for event in page.events.iter().filter(|e| e.seq > sub.seq) {
                if sub
                    .key
                    .as_ref()
                    .is_some_and(|k| event.key.as_ref() == Some(k))
                    || sub.card.is_some_and(|n| event.linked_card() == Some(n))
                {
                    hits.push(event.seq);
                }
                if sub.until_settled.is_some_and(|n| event.card == Some(n))
                    && matches!(
                        event.kind.as_str(),
                        "accepted" | "voided" | "returned" | "archived"
                    )
                {
                    sub.settle_check = true;
                }
            }
            sub.notify(None, &hits)?;
            sub.seq = page.next_seq;
            sub.cursor.clone_from(&page.next_cursor);
        }
        // A return on a unit card means rework. Reuse inbox semantics and
        // wait until we have actually consumed the deciding event.
        if !page.has_more
            && self
                .channels
                .values()
                .any(|s| s.live(now) && s.settle_check && s.seq == page.next_seq)
        {
            let (events, floor, head) = log::Log::at(&self.target).snapshot()?;
            if head == page.next_seq {
                let settled = cards::settled(&events, chrono::Local::now().date_naive());
                for s in self
                    .channels
                    .values_mut()
                    .filter(|s| s.live(now) && s.settle_check && s.seq == head)
                {
                    if s.until_settled
                        .is_some_and(|n| settled.contains(&n) || floor.gone.contains_key(&n))
                    {
                        s.ended = Some("settled".into());
                    }
                    s.settle_check = false;
                }
            }
        }
        Ok(page.has_more)
    }
}

pub(super) fn metrics(path: &Path) -> Result<Value> {
    let path = path.canonicalize()?;
    Ok(Hub::load(&path)?.stats())
}

/// Invoked while the archive writer owns the board lock. Drain the old
/// generation and stage the *new* baseline in the same queue checkpoint.
/// If publication aborts, the old generation still selects its own baseline.
pub(super) fn cutover(path: &Path, generation: u64, old: &str, new: &str) -> Result<()> {
    if !location(path).try_exists()? {
        return Ok(());
    }
    let _guard = append::lock(&location(path))?;
    let mut hub = Hub::load(path)?;
    hub.markdown(old, generation, Some(new))?;
    hub.save()
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop watch subscribe",
    about = "创建从当前末尾开始的订阅，日志按卡号或键，Markdown 按子串"
)]
struct Subscribe {
    path: PathBuf,
    name: String,
    #[arg(long)]
    key: Option<String>,
    #[arg(long)]
    card: Option<u64>,
    #[arg(long)]
    token: Option<String>,
    #[arg(long)]
    until_settled: Option<u64>,
    #[arg(long)]
    session: Option<String>,
    #[arg(long, default_value_t = 3600)]
    ttl: u32,
    #[arg(long)]
    json: bool,
}

fn canonical(path: &Path) -> Result<PathBuf> {
    let p = path.canonicalize()?;
    if p.is_dir() {
        Ok(p)
    } else {
        Ok(append::write_path(&p)?)
    }
}

fn board_generation(path: &Path) -> Result<u64> {
    let j = transaction::Journal::read(path)?;
    if j.phase() == "PREPARED" {
        return fail(75, "请先完成 board recover");
    }
    Ok(j.generation)
}

pub fn subscribe(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Subscribe| {
        let path = canonical(&args.path)?;
        if !ops::valid_name(&args.name)
            || !(1..=604800).contains(&args.ttl)
            || args.card == Some(0)
            || args.until_settled == Some(0)
            || [&args.token, &args.key, &args.session]
                .iter()
                .filter_map(|v| v.as_ref())
                .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
            || args.token.is_some() == path.is_dir()
            || usize::from(args.card.is_some())
                + usize::from(args.key.is_some())
                + usize::from(args.token.is_some())
                != 1
        {
            return fail(
                2,
                "指定唯一选择器，日志用 --card 或 --key，Markdown 用 --token，ttl 须为 1 至 604800 秒",
            );
        }
        let _board = (!path.is_dir()).then(|| append::lock(&path)).transpose()?;
        ops::private_dir(&dir(&path))?;
        let _guard = append::lock(&location(&path))?;
        let mut hub = Hub::load(&path)?;
        let now = Utc::now();
        hub.expire(now);
        if hub.channels.contains_key(&args.name) || hub.channels.len() >= MAX_SUBS {
            return fail(5, "订阅已存在或数量到达上限");
        }
        let mut sub = Channel {
            registration: reader::new_registration(&args.name),
            expires_at: now + chrono::Duration::seconds(args.ttl.into()),
            session: args.session,
            key: args.key,
            card: args.card,
            token: args.token,
            until_settled: args.until_settled.or(args.card),
            ..Default::default()
        };
        let settled = if path.is_dir() {
            let log = log::Log::at(&path);
            let (events, floor, head) = log.snapshot()?;
            let page = log.page(head, 1, |_| false)?;
            if hub.channels.values().any(|s| s.live(now))
                && hub.log_id.is_some()
                && hub.log_id != page.log_id
            {
                return fail(4, "日志身份与现有订阅不符");
            }
            hub.log_id = page.log_id;
            sub.seq = head;
            sub.cursor = page.anchor;
            sub.until_settled.is_some_and(|n| {
                floor.gone.contains_key(&n)
                    || cards::settled(&events, chrono::Local::now().date_naive()).contains(&n)
            })
        } else {
            board_generation(&path)?;
            let raw = std::fs::read_to_string(&path)?;
            let text = complete(&raw);
            let lines: Vec<_> = board::lines(text).collect();
            sub.seen = matches(
                &lines,
                sub.token.as_deref().unwrap_or_default(),
                &Counts::new(),
            )
            .0;
            sub.until_settled
                .is_some_and(|n| now_settled(text).contains(&n))
        };
        if settled {
            sub.ended = Some("settled".into());
        }
        let report = json!({"name":args.name,"registration":sub.registration,"expires_at":sub.expires_at,"seq":sub.seq,"ended":sub.ended});
        hub.channels.insert(args.name, sub);
        hub.save()?;
        Ok(report)
    })
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop watch",
    about = "读取、确认或注销订阅。确认和注销须提供注册号"
)]
struct Change {
    path: PathBuf,
    name: String,
    #[arg(long)]
    registration: Option<String>,
    #[arg(long)]
    through: Option<u64>,
    #[arg(long)]
    json: bool,
}

#[derive(PartialEq, Eq)]
enum Action {
    Poll,
    Ack,
    Remove,
}

fn control(argv: &[String], action: Action) -> i32 {
    ops::cli(argv, |args: Change| {
        if !ops::valid_name(&args.name)
            || args.registration.is_some() != (action != Action::Poll)
            || args.through.is_some() != (action == Action::Ack)
        {
            return fail(
                2,
                "确认需要 --registration 和 --through，注销只需 --registration",
            );
        }
        let path = canonical(&args.path)?;
        let _guard = (action != Action::Poll)
            .then(|| append::lock(&location(&path)))
            .transpose()?;
        let mut hub = Hub::load(&path)?;
        hub.expire(Utc::now());
        let Some(sub) = hub.channels.get_mut(&args.name) else {
            return fail(1, "订阅不存在");
        };
        if args.registration.is_some_and(|r| r != sub.registration) {
            return fail(5, "订阅注册号不符");
        }
        match action {
            Action::Poll => Ok(
                json!({"name":args.name,"registration":sub.registration,"ended":sub.ended,
                "expires_at":sub.expires_at,"session":sub.session,"seq":sub.seq,"blocked":sub.blocked(),
                "acked":sub.acked,"through":sub.sent,"notices":sub.queue}),
            ),
            Action::Ack => {
                let through = args.through.unwrap_or_default();
                if through < sub.acked || through > sub.sent {
                    return fail(5, "确认序号不在已送达的范围");
                }
                sub.queue.retain(|n| n.id > through);
                sub.acked = through;
                hub.save()?;
                Ok(json!({"name":args.name,"acked":through}))
            }
            Action::Remove => {
                if !sub.queue.is_empty() {
                    return fail(5, "请先确认所有待取通知");
                }
                hub.channels.remove(&args.name);
                hub.save()?;
                Ok(json!({"removed":args.name}))
            }
        }
    })
}

pub fn poll(argv: &[String]) -> i32 {
    control(argv, Action::Poll)
}
pub fn ack(argv: &[String]) -> i32 {
    control(argv, Action::Ack)
}
pub fn unsubscribe(argv: &[String]) -> i32 {
    control(argv, Action::Remove)
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop watch serve",
    about = "在前台运行单实例订阅服务，订阅全部终止后退出"
)]
struct Serve {
    path: PathBuf,
    #[arg(long)]
    once: bool,
    #[arg(long)]
    timeout: Option<u32>,
    #[arg(long, default_value_t = 2)]
    interval: u32,
    #[arg(long)]
    session: Option<String>,
    #[arg(long)]
    json: bool,
}

fn tick(path: &Path) -> Result<(Value, bool, Option<Duration>)> {
    let _board = (!path.is_dir()).then(|| append::lock(path)).transpose()?;
    let _guard = append::lock(&location(path))?;
    if !location(path).try_exists()? {
        return fail(4, "订阅登记已丢失，停止监听");
    }
    let mut hub = Hub::load(path)?;
    let more = if path.is_dir() {
        hub.events()?
    } else {
        let generation = board_generation(path)?;
        let text = std::fs::read_to_string(path)?;
        hub.markdown(&text, generation, None)?;
        false
    };
    hub.save()?;
    let now = Utc::now();
    let wake = hub
        .channels
        .values()
        .filter(|s| s.ended.is_none())
        .map(|s| {
            s.expires_at
                .signed_duration_since(now)
                .to_std()
                .unwrap_or_default()
        })
        .min();
    Ok((hub.stats(), more, wake))
}

pub fn serve(argv: &[String]) -> i32 {
    serve_registered(argv, || {}, || false)
}

pub(super) fn serve_registered(
    argv: &[String],
    ready: impl FnOnce(),
    requested: impl Fn() -> bool,
) -> i32 {
    ops::cli(argv, |args: Serve| {
        if !(1..=3600).contains(&args.interval) || args.timeout == Some(0) {
            return fail(2, "轮询间隔须为 1 至 3600 秒，超时须为正数");
        }
        let path = canonical(&args.path)?;
        if !location(&path).try_exists()? {
            return fail(1, "尚未创建订阅");
        }
        // Independent of OLP_WATCH_DIR, caller identity and session names.
        let _running = watcher::claim_path(&dir(&path).join("service")).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                Fault(5, "该项目的监听服务已在运行".into())
            } else {
                e.into()
            }
        })?;
        let lease = watcher::Lease::start(
            "subscriptions",
            &watcher::target(&path),
            args.session.as_deref(),
            &(),
            args.once,
        )?;
        let mut ready = Some(ready);
        let start = Instant::now();
        let deadline = args.timeout.map(|n| Duration::from_secs(n.into()));
        loop {
            let (mut stats, more, wake) = tick(&path)?;
            stats["has_more"] = json!(more);
            if args.once || stats["active"] == 0 || lease.stopped() || requested() {
                return Ok(stats);
            }
            if let Some(started) = ready.take() {
                started();
            }
            let period = if more {
                Duration::ZERO
            } else {
                Duration::from_secs(args.interval.into())
            };
            let period = wake.map_or(period, |t| t.min(period));
            let wait = deadline.map_or(period, |t| period.min(t.saturating_sub(start.elapsed())));
            if lease.wait_until(wait, &requested) || deadline.is_some_and(|t| start.elapsed() >= t)
            {
                return Ok(stats);
            }
        }
    })
}
