//! A private, immutable locator. It is never authority to start a program.
//! Its exact bytes must match a live binding at the hub.
pub(super) mod octos;
use super::{Provider, Stub};
use crate::olp::ops::{self, Fault, Result, fail};
use fs2::FileExt;
use rustix::fs::{Mode, OFlags, open, openat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_STUB: u64 = 32 * 1024;
const SAFE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

pub(super) fn home() -> Result<PathBuf> {
    let path = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Fault(5, "HOME 必须是绝对路径".into()))?;
    Ok(path.canonicalize()?)
}

pub(super) fn private(file: &File, dir: bool) -> Result<()> {
    let m = file.metadata()?;
    let ok = if dir {
        m.is_dir() && m.mode() & 0o7777 == 0o700
    } else {
        m.is_file() && m.nlink() == 1 && m.mode() & 0o7777 == 0o600
    };
    if !ok || m.uid() != rustix::process::geteuid().as_raw() {
        return fail(
            5,
            "恢复目录须为当前用户独占的 0700，存根须为无链接的 0600 普通文件",
        );
    }
    Ok(())
}

fn directory(create: bool) -> Result<File> {
    let path = home()?.join(".octoloop-resume");
    if create {
        ops::private_dir(&path)?;
    }
    let file = File::from(
        open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | SAFE,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?,
    );
    private(&file, true)?;
    Ok(file)
}

fn name(id: &str) -> Result<String> {
    if !crate::olp::unit::is_uuid(id) {
        return fail(2, "需要规范小写 UUID");
    }
    Ok(format!("{id}.json"))
}

pub(super) struct Loaded {
    _guard: File,
    pub stub: Stub,
    pub digest: String,
}

pub(super) fn save(stub: &Stub) -> Result<Loaded> {
    let root = directory(true)?;
    let data = serde_json::to_vec(stub)?;
    if data.len() as u64 > MAX_STUB {
        return fail(5, "恢复存根过大");
    }
    let mut file = File::from(
        openat(
            &root,
            name(&stub.id)?,
            SAFE | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(std::io::Error::from)?,
    );
    private(&file, false)?;
    file.write_all(&data)?;
    file.sync_all()?;
    root.sync_all()?;
    let bound = read(&stub.id, true)?;
    if bound.digest != ops::digest(&data) {
        return fail(4, "恢复存根回读失败");
    }
    Ok(bound)
}

/// Mark intentional exits locally even if the hub is unreachable.
pub(super) fn retire(id: &str) -> Result<()> {
    let root = directory(false)?;
    let marker = format!("{}.closed", name(id)?);
    match openat(
        &root,
        &marker,
        SAFE | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        Mode::RUSR | Mode::WUSR,
    ) {
        Ok(fd) => File::from(fd).sync_all()?,
        Err(rustix::io::Errno::EXIST) => (),
        Err(e) => return Err(std::io::Error::from(e).into()),
    }
    root.sync_all()?;
    Ok(())
}

pub(super) fn live(id: &str) -> Result<()> {
    let root = directory(false)?;
    let marker = format!("{}.closed", name(id)?);
    match rustix::fs::statat(&root, &marker, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Err(rustix::io::Errno::NOENT) => Ok(()),
        _ => fail(5, "本机已结束会话或无法核对撤销记录"),
    }
}

pub(super) fn read(id: &str, lock: bool) -> Result<Loaded> {
    let path = name(id)?;
    let root = directory(false)?;
    let file = File::from(
        openat(&root, path, OFlags::RDONLY | SAFE, Mode::empty()).map_err(std::io::Error::from)?,
    );
    private(&file, false)?;
    if lock {
        FileExt::try_lock_exclusive(&file).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                Fault(75, "该恢复会话已在运行".into())
            } else {
                e.into()
            }
        })?;
    }
    let mut data = Vec::new();
    (&file).take(MAX_STUB + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_STUB {
        return fail(5, "恢复存根过大");
    }
    let stub: Stub = serde_json::from_slice(&data)
        .map_err(|_| Fault(5, "恢复存根损坏或含有未获准的字段".into()))?;
    if stub.id != id || stub.version != 1 || data != serde_json::to_vec(&stub)? {
        return fail(5, "恢复存根标识、格式或版本不匹配");
    }
    Ok(Loaded {
        stub,
        digest: ops::digest(&data),
        _guard: file,
    })
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Directory {
    pub path: PathBuf,
    dev: u64,
    ino: u64,
}
impl Directory {
    pub fn at(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let m = path.symlink_metadata()?;
        if !m.is_dir()
            || path
                .to_str()
                .is_none_or(|p| p.chars().any(char::is_control))
        {
            return fail(5, "恢复目录无效");
        }
        Ok(Self {
            path,
            dev: m.dev(),
            ino: m.ino(),
        })
    }
    pub fn check(&self) -> Result<()> {
        if self != &Self::at(&self.path)? {
            return fail(5, "恢复目录已被替换");
        }
        Ok(())
    }
}

/// Observation only. The authoritative nonblocking acquire still runs on
/// every launch. An unused project does not need a lockfile on --check.
pub(super) fn vacant(cwd: &Path) -> Result<bool> {
    let path = crate::outer_duty::lock_path(cwd).map_err(|e| Fault(5, e.to_string()))?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        other => other?,
    };
    if !file.metadata()?.is_file() {
        return fail(5, "主审权文件类型错误");
    }
    match FileExt::try_lock_shared(&file) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Recovery is local and read-only. Do not let replacement refs, legacy
/// grafts or a partial clone's lazy fetch supply a different ancestry.
fn git(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = crate::olp::system::git();
    cmd.current_dir(cwd)
        .env("GIT_GRAFT_FILE", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "advice.graftFileDeprecated=false",
            "-c",
            "core.commitGraph=false",
        ])
        .args(args);
    let out = crate::olp::proc::run_with_cap(cmd, None, std::time::Duration::from_secs(8), 8192)
        .map_err(|_| Fault(5, "无法核对 Git 工作树或已超时".into()))?;
    if out.code != Some(0) || out.truncated {
        return fail(5, "无法核对 Git 工作树、分支或提交历史");
    }
    Ok(out.stdout)
}

fn git_head(cwd: &Path, allow_fast_forward: bool) -> Result<(String, Option<String>)> {
    let mut args = vec!["rev-parse", "--show-toplevel"];
    if allow_fast_forward {
        args.extend(["HEAD^{commit}", "--symbolic-full-name", "HEAD"]);
    } else {
        args.extend(["--verify", "HEAD^{commit}"]);
    }
    let raw = git(cwd, &args)?;
    let text = std::str::from_utf8(&raw).unwrap_or("");
    let mut lines = text.lines();
    let root = lines.next().unwrap_or_default();
    let sha = lines.next().unwrap_or_default();
    let branch = if allow_fast_forward {
        let name = lines.next().unwrap_or_default();
        if !name.starts_with("refs/heads/")
            || name.chars().any(char::is_control)
            || git(cwd, &["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?
                != format!("{name}\n").as_bytes()
        {
            return fail(5, "允许快进时必须处于明确的本地 Git 分支");
        }
        Some(name.into())
    } else {
        None
    };
    if lines.next().is_some()
        || Path::new(root) != cwd
        || !matches!(sha.len(), 40 | 64)
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return fail(5, "必须从原 Git 工作树根目录恢复，且需要有效的 HEAD");
    }
    Ok((sha.into(), branch))
}

/// Only fixed program names, independent of the locator. Changing the
/// executable, even during a routine upgrade, needs a fresh registration.
pub(super) fn program_file(name: &str, cwd: &Path) -> Result<(PathBuf, File)> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
        let candidate = dir.join(name);
        if !candidate.exists() {
            continue;
        }
        let binary = candidate.canonicalize()?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&binary)?;
        let m = file.metadata()?;
        if !m.is_file()
            || m.mode() & 0o111 == 0
            || m.mode() & 0o6022 != 0
            || (m.uid() != 0 && m.uid() != rustix::process::geteuid().as_raw())
            || binary.starts_with(cwd)
            || candidate.starts_with(cwd)
            || binary.to_str().is_none()
        {
            return fail(5, "Agent 安装位置、所有者或权限不可信");
        }
        return Ok((binary, file));
    }
    fail(5, "找不到受支持的 Agent 安装")
}

pub(super) fn program_hash(file: &mut File) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn program(name: &str, cwd: &Path) -> Result<(PathBuf, String)> {
    let (path, mut file) = program_file(name, cwd)?;
    Ok((path, program_hash(&mut file)?))
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Agent {
    pub provider: Provider,
    pub session_id: String,
    transcript: PathBuf,
    transcript_dev: u64,
    transcript_ino: u64,
    metadata_sha256: String,
    git_head: String,
    // Omit the opt-in binding for strict (including existing v1) locators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fast_forward_branch: Option<String>,
    binary_sha256: String,
    installation_sha256: String,
}

impl Agent {
    pub fn allows_fast_forward(&self) -> bool {
        self.fast_forward_branch.is_some()
    }
    pub fn capture(
        provider: Provider,
        id: &str,
        path: &Path,
        cwd: &Path,
        allow_fast_forward: bool,
    ) -> Result<(Self, Vec<String>)> {
        if !crate::olp::unit::is_uuid(id) || !path.symlink_metadata()?.is_file() {
            return fail(5, "需要已保存的精确会话 UUID 与普通账本文件");
        }
        let transcript = path.canonicalize()?;
        if let Some(family) = provider.family() {
            return octos::capture(provider, family, id, path, cwd, allow_fast_forward);
        }
        let (env, base, subdir) = match provider {
            Provider::Claude => ("CLAUDE_CONFIG_DIR", ".claude", "projects"),
            Provider::Codex => ("CODEX_HOME", ".codex", "sessions"),
            _ => return fail(5, "不支持的 Agent"),
        };
        let storage = std::env::var_os(env)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home()?.join(base))
            .join(subdir);
        let filename = transcript
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or_default();
        let name_ok = match provider {
            Provider::Claude => filename == format!("{id}.jsonl"),
            Provider::Codex => {
                filename.starts_with("rollout-") && filename.ends_with(&format!("-{id}.jsonl"))
            }
            _ => false,
        };
        if !name_ok || !storage.is_absolute() || !transcript.starts_with(storage.canonicalize()?) {
            return fail(5, "会话文件不在对应 Agent 的会话目录或文件名不匹配");
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&transcript)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return fail(5, "会话账本必须归当前用户所有且不可由其他用户改写");
        }
        // Limit the scan and retain only a digest. Never put conversation
        // contents, prompts or provider credentials in the locator or hub.
        let mut reader = BufReader::new(file.take(2 * 1024 * 1024));
        let mut prefix = Vec::new();
        loop {
            let start = prefix.len();
            if reader.read_until(b'\n', &mut prefix)? == 0 || !prefix.ends_with(b"\n") {
                return fail(5, "找不到完整会话元数据，需人工接班");
            }
            let data: Value = serde_json::from_slice(&prefix[start..])
                .map_err(|_| Fault(5, "会话元数据不可解析".into()))?;
            let (actual, project) = match provider {
                Provider::Claude
                    if data.get("sessionId").is_some() && data.get("cwd").is_some() =>
                {
                    (&data["sessionId"], &data["cwd"])
                }
                Provider::Codex if data["type"] == "session_meta" => {
                    (&data["payload"]["id"], &data["payload"]["cwd"])
                }
                _ => continue,
            };
            if actual != id || project.as_str() != cwd.to_str() {
                return fail(5, "会话与工作树或会话 ID 不符");
            }
            break;
        }
        let (program, binary_sha256) = program(provider.name(), cwd)?;
        let mut args = vec![program.to_string_lossy().into_owned()];
        match provider {
            Provider::Codex => args.extend(["--no-daemon".into(), "resume".into()]),
            Provider::Claude => args.push("--resume".into()),
            _ => return fail(5, "不支持的 Agent"),
        }
        args.push(id.to_owned());
        let (git_head, fast_forward_branch) = git_head(cwd, allow_fast_forward)?;
        let installation_sha256 = ops::digest(program.as_os_str().as_encoded_bytes());
        Ok((
            Self {
                provider,
                session_id: id.into(),
                transcript,
                transcript_dev: meta.dev(),
                transcript_ino: meta.ino(),
                metadata_sha256: ops::digest(&prefix),
                git_head,
                fast_forward_branch,
                binary_sha256,
                installation_sha256,
            },
            args,
        ))
    }
    pub fn command(&self, cwd: &Path) -> Result<(Vec<String>, String)> {
        let (mut actual, args) = Self::capture(
            self.provider,
            &self.session_id,
            &self.transcript,
            cwd,
            self.allows_fast_forward(),
        )?;
        if actual.fast_forward_branch != self.fast_forward_branch {
            return fail(5, "工作树已切换 Git 分支，需人工接班");
        }
        // Compare all immutable fields, checking only the tip separately.
        let tip = std::mem::replace(&mut actual.git_head, self.git_head.clone());
        if actual != *self {
            return fail(5, "Agent 安装或会话账本已变，需人工接班");
        }
        if tip != self.git_head {
            if !self.allows_fast_forward() {
                return fail(5, "工作树 HEAD 已变，需人工接班");
            }
            git(cwd, &["merge-base", "--is-ancestor", &self.git_head, &tip])
                .map_err(|_| Fault(5, "无法证明当前 HEAD 从登记提交快进，需人工接班".into()))?;
        }
        Ok((args, tip))
    }

    /// Do not accept even a valid fast-forward *during* a reconciliation.
    /// A new checkout needs a fresh check against its own Hub snapshot.
    pub fn confirm_checkout(&self, cwd: &Path, tip: &str) -> Result<()> {
        let (current, branch) = git_head(cwd, self.allows_fast_forward())?;
        if current != tip || branch != self.fast_forward_branch {
            return fail(5, "对账期间 Git 分支或 HEAD 已变化，请重新核对");
        }
        Ok(())
    }
}
