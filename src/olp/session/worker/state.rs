//! Private unit-side recovery hints. The Hub owns the job and its claim.
//! Persist the turn intent before submitting it, and make a new turn
//! impossible until the named Octos ledger proves the previous outcome.
use super::{Args, Delivery, Directory, Provider, digest, git::Source, hub::Job, local, oup};
use crate::olp::{
    ops::{self, Fault, Result, fail},
    unit,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) fn private_dir(path: &Path) -> Result<Directory> {
    ops::private_dir(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    local::private(&file, true)?;
    let d = Directory::at(path)?;
    if d.path != path {
        return fail(5, "worker 路径不可经软链接跳转");
    }
    Ok(d)
}

pub(super) fn lock(home: &Path) -> Result<File> {
    let root = home.join(".octoloop-workers");
    private_dir(&root)?;
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(root.join("worker.lock"))?;
    local::private(&f, false)?;
    FileExt::try_lock_exclusive(&f).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Fault(75, "当前账户已有 Octos worker 正在执行".into())
        } else {
            e.into()
        }
    })?;
    Ok(f)
}

pub(super) fn profile(home: &Path, p: Provider) -> PathBuf {
    home.join(".octos/olp").join(p.name())
}

pub(super) struct Site {
    pub home: PathBuf,
    pub executable: PathBuf,
    repo: Option<Directory>,
    fingerprint: String,
    binary: String,
    identity: (u64, u64, u64, i64, i64),
}

impl Site {
    pub fn check(
        args: &Args,
        implementer: Provider,
        reviewer: Option<Provider>,
        cached: Option<&Self>,
    ) -> Result<Self> {
        let home = local::home()?;
        let repo = args.repo.as_deref().map(Directory::at).transpose()?;
        let cwd = repo
            .as_ref()
            .map_or_else(|| home.join(".octoloop-workers"), |d| d.path.clone());
        let mut hashes = Vec::new();
        for p in std::iter::once(implementer).chain(reviewer) {
            let family = p
                .family()
                .ok_or_else(|| Fault(5, "只接受指定的 Octos 提供方".into()))?;
            unit::check_roles(Some(p.name()), &[]).map_err(|why| Fault(5, why))?;
            let dir = profile(&home, p);
            if dir.starts_with(&cwd) {
                return fail(5, "Octos 配置不能位于工作区内");
            }
            let hashes_for_lane =
                local::octos::server_settings(&dir, p.name(), family).map_err(|_| {
                    Fault(
                        5,
                        format!("{} 的 Octos 配置缺失、继承、回退或权限不符合要求", p.name()),
                    )
                })?;
            hashes.push(hashes_for_lane);
        }
        // Hash at least once per invocation. Between RPCs re-open and check
        // ownership, path, device, inode, size and change time on that fd.
        let (executable, mut file) = local::program_file("octos", &cwd)?;
        let identity_of =
            |m: std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
        let identity = identity_of(file.metadata()?);
        let binary = match cached {
            Some(s) if s.executable == executable && s.identity == identity => s.binary.clone(),
            _ => local::program_hash(&mut file)?,
        };
        if identity_of(file.metadata()?) != identity {
            return fail(5, "读取期间 Octos 程序已更换");
        }
        let fingerprint = digest(&(
            &home,
            &repo,
            &executable,
            &binary,
            hashes,
            super::super::authority::policy_hash()?,
        ))?;
        Ok(Self {
            binary,
            identity,
            home,
            executable,
            repo,
            fingerprint,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Run {
    version: u8,
    nonce: String,
    link: String,
    job_sha256: String,
    site_sha256: String,
    pub delivery: Delivery,
    pub workspace: Directory,
    pub review: Directory,
    pub home: Directory,
    pub source: Option<Source>,
    pub implementer_id: String,
    pub reviewer_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Phase {
    Implement,
    Prepare {
        summary: String,
        files: Vec<String>,
    },
    Review {
        summary: String,
        files: Vec<String>,
        head: Option<String>,
    },
    Deliver {
        summary: String,
        head: Option<String>,
        blocked: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub run: Run,
    pub phase: Phase,
    pub implemented: Vec<oup::Stamp>,
    pub reviewed: Vec<oup::Stamp>,
    pub pending: Option<oup::Pending>,
}

impl State {
    pub fn turns(&self) -> usize {
        self.implemented.len() + self.reviewed.len()
    }
    pub fn check(&self, job: &Job, site: &Site, link: &str, delivery: Delivery) -> Result<String> {
        let r = &self.run;
        if r.version != 1
            || r.link != link
            || r.delivery != delivery
            || r.job_sha256 != digest(job)?
            || r.site_sha256 != site.fingerprint
            || !unit::is_uuid(&r.implementer_id)
            || !unit::is_uuid(&r.reviewer_id)
            || r.implementer_id == r.reviewer_id
        {
            return fail(5, "worker 工作区、Octos 版本、配置、策略或派单已变化");
        }
        r.workspace.check()?;
        r.review.check()?;
        r.home.check()?;
        digest(r)
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Implement,
    Prepare,
    Review,
    Ready,
    Blocked,
}

/// Each durable local transition has exactly one parent. An update lost
/// between fsync and the Hub reply can be confirmed again, but an older
/// copy cannot replace a later round or a different proposal.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mark {
    pub revision: u32,
    pub parent: Option<String>,
    pub sha256: String,
    pub turns: usize,
    pub pending: bool,
    pub stage: Stage,
    pub candidate: Option<String>,
}

impl Mark {
    fn new(state: &State, revision: u32, parent: Option<String>) -> Result<Self> {
        Ok(Self {
            revision,
            sha256: digest(&(state, revision, &parent))?,
            parent,
            turns: state.turns(),
            pending: state.pending.is_some(),
            candidate: match &state.phase {
                Phase::Review { head, .. } | Phase::Deliver { head, .. } => head.clone(),
                _ => None,
            },
            stage: match state.phase {
                Phase::Implement => Stage::Implement,
                Phase::Prepare { .. } => Stage::Prepare,
                Phase::Review { .. } => Stage::Review,
                Phase::Deliver { blocked: true, .. } => Stage::Blocked,
                Phase::Deliver { .. } => Stage::Ready,
            },
        })
    }

    pub fn follows(&self, previous: Option<&Self>, delivery: Delivery) -> bool {
        use crate::olp::protect::valid_hash;
        let needs_commit =
            delivery == Delivery::Push && matches!(self.stage, Stage::Review | Stage::Ready);
        valid_hash(&self.sha256)
            && self.candidate.is_some() == needs_commit
            && self.candidate.as_deref().is_none_or(super::git::valid_oid)
            && self.turns <= super::MAX_TURNS
            && match previous {
                None => {
                    self.revision == 0
                        && self.parent.is_none()
                        && self.turns == 0
                        && !self.pending
                        && self.stage == Stage::Implement
                }
                Some(before) => {
                    use Stage::*;
                    let valid_step = match (before.stage, before.pending) {
                        (Implement | Review, false) => self.pending && self.stage == before.stage,
                        (Implement, true) => {
                            !self.pending && matches!(self.stage, Implement | Prepare | Blocked)
                        }
                        (Review, true) => {
                            !self.pending && matches!(self.stage, Review | Ready | Blocked)
                        }
                        (Prepare, false) => !self.pending && matches!(self.stage, Review | Ready),
                        _ => false,
                    };
                    valid_step
                        && (before.stage != Review
                            || self.stage == Blocked
                            || self.candidate == before.candidate)
                        && before.revision.checked_add(1) == Some(self.revision)
                        && self.parent.as_ref() == Some(&before.sha256)
                        && self.turns == before.turns + usize::from(before.pending)
                        && self.revision <= (super::MAX_TURNS * 2 + 1) as u32
                }
            }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved<T> {
    mark: Mark,
    state: T,
}

pub(super) struct Store {
    path: PathBuf,
    last: Option<Mark>,
}
impl Store {
    pub fn open(site: &Site, j: &Job, link: &str) -> Result<Self> {
        let root = site.home.join(".octoloop-workers");
        let dir = root.join(digest(&(link, &j.log_id, j.card, j.attempt_seq))?);
        private_dir(&dir)?;
        Ok(Self {
            path: dir.join("checkpoint.json"),
            last: None,
        })
    }

    pub fn mark(&self) -> Result<&Mark> {
        self.last
            .as_ref()
            .ok_or_else(|| Fault(5, "缺少执行器检查点".into()))
    }

    pub fn save(&mut self, state: &State) -> Result<()> {
        let (revision, parent) = match &self.last {
            Some(m) => (m.revision.saturating_add(1), Some(m.sha256.clone())),
            None => (0, None),
        };
        let mark = Mark::new(state, revision, parent)?;
        if !mark.follows(self.last.as_ref(), state.run.delivery) {
            return fail(5, "无效的检查点转换");
        }
        ops::save(
            &self.path,
            &Saved {
                mark: mark.clone(),
                state,
            },
        )?;
        self.last = Some(mark);
        Ok(())
    }

    pub fn load(
        &mut self,
        site: &Site,
        job: &Job,
        link: &str,
        delivery: Delivery,
        claimed: bool,
    ) -> Result<State> {
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(f) => {
                local::private(&f, false)?;
                let mut data = vec![];
                f.take(512 * 1024 + 1).read_to_end(&mut data)?;
                let saved: Saved<State> = serde_json::from_slice(&data)
                    .map_err(|_| Fault(5, "worker 检查点损坏，保留现场".into()))?;
                if data.len() > 512 * 1024 || serde_json::to_vec(&saved)? != data {
                    return fail(5, "worker 检查点不规范或过大");
                }
                let mark = saved.mark;
                if Mark::new(&saved.state, mark.revision, mark.parent.clone())? != mark {
                    return fail(5, "worker 检查点摘要不符，禁止恢复");
                }
                self.last = Some(mark);
                return Ok(saved.state);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        if claimed {
            return fail(5, "任务已有领用记录但缺少本地检查点，禁止从头运行");
        }
        let source = site
            .repo
            .as_ref()
            .map(|d| Source::capture(&d.path, delivery, job))
            .transpose()?;
        let nonce = ops::uuid()?;
        let root = self.path.with_file_name(&nonce);
        private_dir(&root)?;
        let workspace = private_dir(&root.join("work"))?;
        let review = private_dir(&root.join("review"))?;
        let home = private_dir(&root.join("home"))?;
        if let Some(s) = &source {
            s.export(&s.base, &workspace.path)?;
        }
        let run = Run {
            version: 1,
            nonce,
            link: link.into(),
            job_sha256: digest(job)?,
            site_sha256: site.fingerprint.clone(),
            delivery,
            workspace,
            review,
            home,
            source,
            implementer_id: ops::uuid()?,
            reviewer_id: ops::uuid()?,
        };
        let state = State {
            run,
            phase: Phase::Implement,
            implemented: vec![],
            reviewed: vec![],
            pending: None,
        };
        self.save(&state)?;
        Ok(state)
    }
}
