//! Small shared building blocks for the stateful CLI commands.
use std::fs;
use std::io;
use std::path::Path;

use clap::Parser;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub(super) struct Fault(pub i32, pub String);
pub(super) type Result<T> = std::result::Result<T, Fault>;

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        Self(4, e.to_string())
    }
}
impl From<serde_json::Error> for Fault {
    fn from(e: serde_json::Error) -> Self {
        Self(4, e.to_string())
    }
}
impl From<super::log::LogError> for Fault {
    fn from(e: super::log::LogError) -> Self {
        Self(
            if matches!(e, super::log::LogError::Busy) {
                75
            } else {
                4
            },
            e.to_string(),
        )
    }
}

pub(super) fn fail<T>(code: i32, message: impl Into<String>) -> Result<T> {
    Err(Fault(code, message.into()))
}

pub(super) fn gate() -> Result<()> {
    super::duty::check().map_err(|why| Fault(6, why))
}

pub(super) fn cli<C: Parser>(args: &[String], run: impl FnOnce(C) -> Result<Value>) -> i32 {
    let parsed =
        C::try_parse_from(std::iter::once("octoloop").chain(args.iter().map(String::as_str)));
    let input = match parsed {
        Ok(v) => v,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    match run(input) {
        Ok(value) => {
            if !value.is_null() {
                println!("{value}");
            }
            0
        }
        Err(Fault(code, why)) => {
            if args
                .iter()
                .take_while(|s| s.as_str() != "--")
                .any(|s| s == "--json")
            {
                println!("{}", json!({"error":why,"code":code}));
            }
            eprintln!("octoloop: {why}");
            code
        }
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 96
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// State paths are generated locally, never taken from the contents of a
/// journal. A dangling symlink is an error, not an absent checkpoint.
pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return fail(4, format!("状态路径不是普通文件 {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let data = fs::read(path)?;
    Ok(Some(serde_json::from_slice(&data).map_err(|e| {
        Fault(4, format!("{} 记录损坏，保留原件: {e}", path.display()))
    })?))
}

pub(super) fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    super::proc::write_atomic_mode(path, &serde_json::to_vec(data)?, 0o600)?;
    Ok(())
}

pub(super) fn private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => super::log::sync_dir(dir.parent().unwrap_or(Path::new(".")))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    if !dir.symlink_metadata()?.is_dir() {
        return fail(4, format!("状态路径不是普通目录 {}", dir.display()));
    }
    Ok(())
}

/// A one-way marker. A partial file or a failed directory sync must never
/// be interpreted as permission to retry a side effect.
pub(super) fn exclusive(path: &Path, record: &impl Serialize) -> Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(record)?;
    let mut open = fs::OpenOptions::new();
    open.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = open.open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Fault(5, format!("记录已存在，拒绝覆盖 {}", path.display()))
        } else {
            e.into()
        }
    })?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    super::log::sync_dir(dir)?;
    if !path.symlink_metadata()?.is_file() || fs::read(path)? != bytes {
        return fail(4, "持久化记录回读校验失败");
    }
    Ok(())
}
