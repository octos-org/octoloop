//! Local watcher ownership. Liveness is a kernel lock on an open file;
//! neither an old metadata file nor a recycled PID can keep a lease alive.
//! Stop requests name a single random generation and never send a signal.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

const USAGE: &str = "用法: octoloop watch list [--session 名称] [--json]
      octoloop watch status <实例号> [--json]
      octoloop watch stop <实例号> [--json]
仅查询本机的监听实例。stop 请求实例在当前操作完成后退出，不按 PID 发送信号。";

pub(super) fn registry() -> PathBuf {
    let env = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = env("OLP_WATCH_DIR") {
        return path;
    }
    if let Some(home) = env("HOME") {
        return home.join(".octos/outer/watch/running");
    }
    #[cfg(unix)]
    let name = format!("octoloop-watch-{}", rustix::process::geteuid().as_raw());
    #[cfg(not(unix))]
    let name = "octoloop-watch".to_owned();
    std::env::temp_dir().join(name)
}

fn busy(error: &io::Error) -> bool {
    error.kind() == ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

pub(super) fn report_error(e: io::Error) -> i32 {
    eprintln!("octoloop watch: {e}");
    if busy(&e) {
        75
    } else if e.kind() == ErrorKind::InvalidInput {
        2
    } else {
        4
    }
}

/// Lock the sibling, not the state file that a checkpoint will replace.
pub(super) fn claim_path(path: &Path) -> io::Result<(File, PathBuf)> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let path = super::append::write_path(path)?;
    let file = super::append::open_lock(&path)?;
    FileExt::try_lock_exclusive(&file).map_err(|e| {
        if busy(&e) {
            io::Error::new(
                ErrorKind::WouldBlock,
                format!("状态文件正被使用 {}", path.display()),
            )
        } else {
            e
        }
    })?;
    Ok((file, path))
}

/// One consumer per cursor, including overlapping --once runs and even
/// when two jobs were configured with different registry directories.
pub(super) fn claim<T: Default + DeserializeOwned>(path: &Path) -> io::Result<(File, PathBuf, T)> {
    let (file, path) = claim_path(path)?;
    let cursor = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("游标 {} 格式错误，保留原件: {e}", path.display()),
            )
        })?,
        Err(e) if e.kind() == ErrorKind::NotFound => T::default(),
        Err(e) => return Err(e),
    };
    Ok((file, path, cursor))
}

pub(super) fn checkpoint(path: &Path, value: &impl Serialize) -> io::Result<()> {
    super::proc::write_atomic(path, &serde_json::to_vec(value)?).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("保存游标 {} 失败，请核对上次通知: {e}", path.display()),
        )
    })
}

pub(super) fn target(path: &Path) -> String {
    let full = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned());
    full.to_string_lossy().into_owned()
}

#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    kind: String,
    target: String,
    session: String,
    pid: u32,
    started_at: String,
    #[serde(default)]
    stopping: bool,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    record: Record,
    // The match token and any external command stay out of the registry.
    fingerprint: String,
}

fn catalog(dir: &Path) -> io::Result<File> {
    super::append::lock(&dir.join("index"))
}

fn stop_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.stop"))
}

/// Must hold the catalog lock. A stale entry can be cleaned at the
/// next registration. A listing only observes and never removes files.
fn active(dir: &Path, prune: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        let Some(id) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("watch-"))
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        if id.len() != 20
            || !id.bytes().all(|c| c.is_ascii_alphanumeric())
            || !item.file_type()?.is_file()
        {
            continue;
        }
        let mut file = File::open(&path)?;
        // A live owner has an exclusive lock. Observers need only read
        // access and do not make one another appear to be active owners.
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {
                if prune {
                    let _ = fs::remove_file(stop_file(dir, id));
                    fs::remove_file(&path)?;
                }
                continue;
            }
            Err(e) if busy(&e) => (),
            Err(e) => return Err(e),
        }
        let mut entry: Entry = serde_json::from_reader(&mut file)?;
        if entry.record.id != id {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "监听登记与实例号不符",
            ));
        }
        entry.record.stopping = stop_file(dir, id).try_exists()?;
        entries.push(entry);
    }
    entries.sort_by(|a, b| {
        a.record
            .started_at
            .cmp(&b.record.started_at)
            .then(a.record.id.cmp(&b.record.id))
    });
    Ok(entries)
}

/// A dashboard refresh never creates a registry, lock or status file and
/// never waits for a registering process. A busy catalog is unknown.
pub(super) fn count_for(path: &Path) -> io::Result<usize> {
    let dir = registry();
    let catalog = match File::open(dir.join("index.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    FileExt::try_lock_shared(&catalog)?;
    let target = target(path);
    Ok(active(&dir, false)?
        .into_iter()
        .filter(|e| e.record.target == target)
        .count())
}

pub(super) struct Lease {
    file: Option<NamedTempFile>,
    stop: PathBuf,
}

impl Lease {
    pub(super) fn start(
        kind: &str,
        target: &str,
        session: Option<&str>,
        selector: &impl Serialize,
        once: bool,
    ) -> io::Result<Self> {
        if once {
            return Ok(Self {
                file: None,
                stop: PathBuf::new(),
            });
        }
        let session = session
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("OLP_WATCH_SESSION")
                    .ok()
                    .filter(|v| !v.is_empty())
            })
            .unwrap_or_else(|| "default".to_owned());
        if session.trim().is_empty() || session.len() > 128 || session.chars().any(char::is_control)
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "监听会话须为 1 至 128 字节的非空单行名称",
            ));
        }
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(kind, target, &session, selector))?)
        );
        let dir = registry();
        let mut mkdir = fs::DirBuilder::new();
        mkdir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            mkdir.mode(0o700);
        }
        mkdir.create(&dir)?;
        let _catalog = catalog(&dir)?;
        if let Some(entry) = active(&dir, true)?
            .into_iter()
            .find(|e| e.fingerprint == fingerprint)
        {
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                format!("相同会话已有监听实例 {}", entry.record.id),
            ));
        }
        let mut file = tempfile::Builder::new()
            .prefix("watch-")
            .rand_bytes(20)
            .suffix(".json")
            .tempfile_in(&dir)?;
        FileExt::try_lock_exclusive(file.as_file())?;
        let id = file
            .path()
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("watch-"))
            .ok_or_else(|| io::Error::other("无法分配监听实例号"))?
            .to_owned();
        let stop = stop_file(&dir, &id);
        let record = Record {
            id,
            kind: kind.to_owned(),
            target: target.to_owned(),
            session,
            pid: std::process::id(),
            started_at: chrono::Utc::now().to_rfc3339(),
            stopping: false,
        };
        serde_json::to_writer(
            &mut file,
            &Entry {
                record,
                fingerprint,
            },
        )?;
        file.flush()?;
        Ok(Self {
            file: Some(file),
            stop,
        })
    }

    /// Return true when a stop was requested. Never interrupt a notification
    /// between delivery and its cursor write.
    pub(super) fn stopped(&self) -> bool {
        self.file
            .as_ref()
            .is_some_and(|file| self.stop.exists() || !file.path().exists())
    }

    pub(super) fn wait(&self, period: Duration) -> bool {
        self.wait_until(period, || false)
    }
    pub(super) fn wait_until(&self, period: Duration, requested: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        loop {
            if requested() || self.stopped() {
                return true;
            }
            let left = period.saturating_sub(start.elapsed());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_millis(250)));
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _catalog = file.path().parent().and_then(|dir| catalog(dir).ok());
            let _ = fs::remove_file(&self.stop);
            drop(file);
        }
    }
}

fn control(action: &str, args: &[String]) -> io::Result<i32> {
    let mut json = false;
    let mut id = None;
    let mut session = None;
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            "--json" => json = true,
            "--session" if action == "list" && session.is_none() => {
                session = words.next().filter(|v| !v.is_empty());
                if session.is_none() {
                    eprintln!("{USAGE}");
                    return Ok(2);
                }
            }
            s if !s.starts_with('-') && action != "list" && id.is_none() => id = Some(s),
            _ => {
                eprintln!("{USAGE}");
                return Ok(2);
            }
        }
    }
    if action != "list" && id.is_none() {
        eprintln!("{USAGE}");
        return Ok(2);
    }
    let dir = registry();
    // Observation must work with a read-only registry. A stop request
    // takes the exclusive catalog lock to synchronize with graceful exit.
    let guard = match File::open(dir.join("index.lock")) {
        Ok(_) if action == "stop" => Some(catalog(&dir)?),
        Ok(file) => {
            FileExt::lock_shared(&file)?;
            Some(file)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let entries = if guard.is_some() {
        active(&dir, false)?
    } else {
        vec![]
    };
    let mut records = entries
        .into_iter()
        .map(|e| e.record)
        .filter(|e| session.is_none_or(|s| s == e.session));
    if let Some(id) = id {
        let Some(mut record) = records.find(|e| e.id == id) else {
            if json {
                println!("{}", serde_json::json!({"id":id,"running":false}));
            }
            eprintln!("没有运行中的监听实例 {id}");
            return Ok(1);
        };
        if action == "stop" && !record.stopping {
            File::create_new(stop_file(&dir, &record.id))?;
            record.stopping = true;
        }
        if json {
            println!("{}", serde_json::to_string(&record)?);
        } else {
            show(&record);
        }
    } else {
        let watchers: Vec<_> = records.collect();
        if json {
            println!(
                "{}",
                serde_json::json!({"watchers":watchers,"count":watchers.len()})
            );
        } else {
            for record in watchers {
                show(&record);
            }
        }
    }
    Ok(0)
}

fn show(r: &Record) {
    println!(
        "{}  {}  {}  pid={}  {}  {}",
        r.id,
        r.kind,
        r.session,
        r.pid,
        if r.stopping {
            "正在停止"
        } else {
            "运行中"
        },
        r.target
    );
}

pub(crate) fn list(args: &[String]) -> i32 {
    control("list", args).unwrap_or_else(report_error)
}
pub(crate) fn status(args: &[String]) -> i32 {
    control("status", args).unwrap_or_else(report_error)
}
pub(crate) fn stop(args: &[String]) -> i32 {
    control("stop", args).unwrap_or_else(report_error)
}
