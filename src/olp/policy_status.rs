//! Capability, process configuration and observed decisions are three different
//! facts. Inspection never runs a command, reads its output or reveals argv.
use super::policy::Source;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Copy, Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Engine {
    Builtin,
    Command,
    Relax,
}

impl Engine {
    pub(super) fn of(source: Option<&Source>) -> Self {
        match source {
            None => Self::Builtin,
            Some(Source::Command(_)) => Self::Command,
            #[cfg(feature = "relax")]
            Some(Source::Package(_)) => Self::Relax,
        }
    }
}

#[derive(Copy, Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Failure {
    Timeout,
    Launch,
    Exit,
    Size,
    Invalid,
}

impl Failure {
    pub(super) fn of(error: &str) -> Self {
        if error.starts_with("超过 ") {
            Self::Timeout
        } else if error.starts_with("退出码") {
            Self::Exit
        } else if error.starts_with("输出超过") {
            Self::Size
        } else if error.starts_with("起不来") || error.starts_with("命令写法") {
            Self::Launch
        } else {
            Self::Invalid
        }
    }
}

#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Notify,
    Quiet,
    Select,
    Defer,
    Unavailable,
    Refused,
}

/// Shared by live diagnostics and offline comparisons. Only a finite
/// vocabulary is persisted, never a policy's message or untrusted output.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Comparison {
    Same,
    Selection,
    Pane,
    Defer,
    Notification,
    Targets,
    Owner,
    Wording,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Observation {
    at: chrono::DateTime<chrono::Utc>,
    requested: Engine,
    policy_sha256: Option<String>,
    elapsed_ms: u64,
    applied: Option<Engine>,
    outcome: Outcome,
    failure: Option<Failure>,
    #[serde(default)]
    comparison: Option<Comparison>,
}

#[derive(Debug, Clone, Serialize)]
struct HookStatus {
    default_engine: Engine,
    shadow_outbox_configured: bool,
    last: Option<Observation>,
    recording: bool,
    unreadable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    relax_compiled: bool,
    runtime_found: bool,
    runtime_override: bool,
    stall: HookStatus,
    dispatch: HookStatus,
}

#[derive(Copy, Clone)]
pub(super) enum Hook {
    Stall,
    Dispatch,
}

impl Hook {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Stall => "stall",
            Self::Dispatch => "dispatch",
        }
    }
    fn file(self) -> Option<PathBuf> {
        let base = std::env::var_os("OLP_POLICY_STATE_DIR").filter(|p| !p.is_empty())?;
        Some(PathBuf::from(base).join(format!("{}.json", self.key())))
    }
    fn inspect(self) -> HookStatus {
        let file = self.file();
        let mut unreadable = false;
        let last = file.as_ref().and_then(|path| match read_observation(path) {
            Ok(obs) => Some(obs),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                unreadable = true;
                None
            }
        });
        let default_engine = Engine::of(super::policy::configured(self).as_ref());
        HookStatus {
            default_engine,
            shadow_outbox_configured: super::shadow::configured(self).is_some(),
            last,
            recording: file.is_some(),
            unreadable,
        }
    }

    /// Called outside the ledger lock. Decision status never asserts delivery.
    pub(super) fn record(
        self,
        source: Option<&Source>,
        start: Instant,
        outcome: Outcome,
        failure: Option<&str>,
        comparison: Option<Comparison>,
    ) {
        let Some(file) = self.file() else { return };
        let requested = Engine::of(source);
        let applied = if matches!(outcome, Outcome::Refused) {
            None
        } else if failure.is_some() {
            Some(Engine::Builtin)
        } else {
            Some(requested)
        };
        let o = Observation {
            at: chrono::Utc::now(),
            requested,
            elapsed_ms: millis(start),
            applied,
            outcome,
            failure: failure.map(Failure::of),
            comparison: if failure.is_some() {
                Some(Comparison::Failed)
            } else {
                comparison
            },
            policy_sha256: source.and_then(source_digest),
        };
        if let Err(e) = serde_json::to_vec(&o)
            .map_err(std::io::Error::other)
            .and_then(|data| super::proc::write_atomic_mode(&file, &data, 0o600))
        {
            eprintln!("记录策略状态失败 ({e})");
        }
    }
}

fn read_observation(path: &Path) -> std::io::Result<Observation> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let obs: Observation =
        serde_json::from_slice(&std::fs::read(path)?).map_err(std::io::Error::other)?;
    if obs
        .policy_sha256
        .as_ref()
        .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(obs)
}

pub(super) fn millis(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// This is the command specification, or a digest of package inputs. It is
/// not a claim that an executable or its transitive dependencies are pinned.
pub(super) fn source_digest(source: &Source) -> Option<String> {
    let mut h = Sha256::new();
    match source {
        Source::Command(cmd) => h.update(cmd.as_bytes()),
        #[cfg(feature = "relax")]
        Source::Package(dir) => {
            let mut paths = vec![PathBuf::from("Cargo.toml")];
            if dir.join("Cargo.lock").exists() {
                paths.push(PathBuf::from("Cargo.lock"))
            }
            let mut dirs = vec![PathBuf::from("src")];
            let mut seen = 0;
            while let Some(d) = dirs.pop() {
                if dir
                    .join(&d)
                    .symlink_metadata()
                    .ok()?
                    .file_type()
                    .is_symlink()
                {
                    return None;
                }
                for e in std::fs::read_dir(dir.join(&d)).ok()? {
                    seen += 1;
                    if seen > 512 {
                        return None;
                    }
                    let e = e.ok()?;
                    let rel = d.join(e.file_name());
                    let ty = e.file_type().ok()?;
                    if ty.is_dir() {
                        dirs.push(rel)
                    } else if ty.is_file() {
                        paths.push(rel)
                    } else {
                        return None;
                    }
                }
            }
            paths.sort();
            let mut bytes = 0_u64;
            for rel in paths {
                let p = dir.join(&rel);
                let m = p.symlink_metadata().ok()?;
                bytes = bytes.saturating_add(m.len());
                if !m.is_file() || bytes > 4 * 1024 * 1024 {
                    return None;
                }
                h.update(rel.to_str()?.as_bytes());
                h.update([0]);
                h.update(Sha256::digest(std::fs::read(&p).ok()?));
            }
        }
    }
    Some(format!("{:x}", h.finalize()))
}

fn executable(path: &Path) -> bool {
    let Ok(m) = path.metadata() else { return false };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

impl Status {
    pub(super) fn description(&self) -> String {
        let yn = |ok: bool| if ok { "是" } else { "否" };
        let one = |h: &HookStatus| {
            let last = match &h.last {
                Some(o) => format!(
                    "{} {:?} → {}, {:?}, {} ms{}{}",
                    o.at,
                    o.requested,
                    o.applied
                        .map_or_else(|| "拒绝".into(), |e| format!("{e:?}")),
                    o.outcome,
                    o.elapsed_ms,
                    o.comparison
                        .map(|c| format!("，对照 {c:?}"))
                        .unwrap_or_default(),
                    o.failure
                        .map(|c| format!("，故障 {c:?}"))
                        .unwrap_or_default()
                ),
                None if h.unreadable => "记录不可读".to_string(),
                None if h.recording => "尚无记录".to_string(),
                None => "未配置记录目录".to_string(),
            };
            format!("默认 {:?}，最近判定 {last}", h.default_engine)
        };
        format!(
            "Relax 编译支持 {}，可执行文件可见 {}\n停滞策略 {}\n派单策略 {}",
            yn(self.relax_compiled),
            yn(self.runtime_found),
            one(&self.stall),
            one(&self.dispatch)
        )
    }
}

pub(super) fn inspect() -> Status {
    let override_name = super::policy::runtime_override();
    let name = PathBuf::from(override_name.as_deref().unwrap_or("relax"));
    let runtime_found = if name.components().count() > 1 {
        executable(&name)
    } else {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| executable(&dir.join(&name)))
        })
    };
    Status {
        relax_compiled: cfg!(feature = "relax"),
        runtime_found,
        runtime_override: override_name.is_some(),
        stall: Hook::Stall.inspect(),
        dispatch: Hook::Dispatch.inspect(),
    }
}
