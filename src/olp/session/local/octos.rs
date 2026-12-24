//! Attach only an existing local Octos UI Protocol thread. A new
//! "octos chat" process, even with --goals, cannot restore this identity.
use super::{Agent, Provider, git_head, home, program};
use crate::olp::ops::{self, Fault, Result, fail};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

fn private_file(path: &Path) -> Result<std::fs::File> {
    if path.canonicalize()? != path {
        return fail(5, "Octos 数据路径不能经符号链接跳转");
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o022 != 0
    {
        return fail(5, "Octos 文件必须为本用户所有的独立普通文件");
    }
    Ok(f)
}

/// Configurations are supplied by the site outside the checkout. The
/// locator records digests only. No profile content is returned to the Hub.
fn config(path: &Path) -> Result<(Value, String)> {
    let mut bytes = Vec::new();
    private_file(path)?
        .take(256 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 256 * 1024 {
        return fail(5, "Octos 配置超出限制");
    }
    let value =
        serde_json::from_slice(&bytes).map_err(|_| Fault(5, "Octos 配置格式错误".into()))?;
    Ok((value, ops::digest(&bytes)))
}

pub(in crate::olp::session) fn server_settings(
    dir: &Path,
    profile: &str,
    family: &str,
) -> Result<[String; 2]> {
    let (server, server_hash) = config(&dir.join("config.json"))?;
    let (data, profile_hash) = config(&dir.join("profiles").join(format!("{profile}.json")))?;
    let llm = &data["config"]["llm"];
    if server["appui"]["sessions_in_cwd"] != true
        || data["id"] != profile
        || data["enabled"] != true
        || !data["parent_id"].is_null()
        || !data["data_dir"].is_null()
        || llm["primary"]["family_id"] != family
        || llm["primary"]["model_id"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        || llm
            .get("fallbacks")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
        || dir.join("profile-defaults.json").try_exists()?
        || std::env::var_os("OCTOS_INSTANCE_DATA_DIR").is_some_and(|v| !v.is_empty())
    {
        return fail(
            5,
            "Octos 需要独立配置、确定的模型提供方和工作树会话，禁止继承或回退",
        );
    }
    Ok([server_hash, profile_hash])
}

fn settings(dir: &Path, profile: &str, family: &str) -> Result<[String; 3]> {
    let (client, client_hash) = config(&dir.join("client.json"))?;
    if client != json!({}) {
        return fail(5, "Octos 交互客户端需要独立的空配置");
    }
    let [server_hash, profile_hash] = server_settings(dir, profile, family)?;
    Ok([client_hash, server_hash, profile_hash])
}

#[derive(Deserialize)]
struct Metadata {
    schema_version: u32,
    session_key: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(String::from)
        .ok_or_else(|| Fault(5, "Octos 需要 UTF-8 路径".into()))
}

pub(super) fn capture(
    provider: Provider,
    family: &str,
    id: &str,
    path: &Path,
    cwd: &Path,
    fast_forward: bool,
) -> Result<(Agent, Vec<String>)> {
    let name = provider.name();
    let dir = home()?.join(".octos/olp").join(name);
    if dir.starts_with(cwd) {
        return fail(5, "Octos 站点配置必须在工作树之外");
    }
    let key = format!("{name}:local:{id}");
    let encoded = key.replace(':', "%3A");
    let store = cwd.join(".octos").join(name);
    let scoped = store
        .join("users")
        .join(&encoded)
        .join("sessions/default.jsonl");
    // Octos 2.1.0-rc.1 reads both layouts and may merge them. A newly
    // created UI thread can use the flat layout even with sessions_in_cwd.
    // Never choose between two histories, or silently rebind one on resume.
    let flat = store.join("sessions").join(format!("{encoded}.jsonl"));
    let present = |candidate: &Path| match candidate.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    let transcript = match (present(&scoped)?, present(&flat)?) {
        (true, false) => scoped,
        (false, true) => flat,
        _ => return fail(5, "需要当前工作树中唯一的 Octos 本地会话账本"),
    };
    if transcript != path.canonicalize()? {
        return fail(5, "需要当前工作树中唯一的 Octos 本地会话账本");
    }
    let file = private_file(&transcript)?;
    let stat = file.metadata()?;
    let mut reader = BufReader::new(file.take(2 * 1024 * 1024));
    let mut header = Vec::new();
    reader.read_until(b'\n', &mut header)?;
    let meta: Metadata =
        serde_json::from_slice(&header).map_err(|_| Fault(5, "Octos 会话元数据无效".into()))?;
    if !header.ends_with(b"\n")
        || meta.schema_version != 2
        || meta.session_key != key
        || meta.updated_at < meta.created_at
        || stat.len() <= header.len() as u64
    {
        return fail(5, "Octos 会话为空、代次异常或身份不匹配");
    }
    // The UI silently skips malformed history. A header followed by
    // junk must never masquerade as an existing conversation.
    header.clear();
    reader.read_until(b'\n', &mut header)?;
    let row: Value =
        serde_json::from_slice(&header).map_err(|_| Fault(5, "Octos 首条历史消息无效".into()))?;
    if !header.ends_with(b"\n")
        || !matches!(
            row["role"].as_str(),
            Some("user" | "assistant" | "tool" | "system")
        )
        || !row["content"].is_string()
        || row["timestamp"]
            .as_str()
            .is_none_or(|ts| DateTime::parse_from_rfc3339(ts).is_err())
    {
        return fail(5, "Octos 缺少可回放的完整历史消息");
    }
    let hashes = settings(&dir, name, family)?;
    let (client, client_hash) = program("octoscode", cwd)?;
    let (server, server_hash) = program("octos", cwd)?;
    let (git_head, fast_forward_branch) = git_head(cwd, fast_forward)?;
    let binary_sha256 = ops::digest(&serde_json::to_vec(&(client_hash, server_hash))?);
    let installation_sha256 = ops::digest(&serde_json::to_vec(&(&client, &server, &dir, hashes))?);
    // Octos rewrites metadata (and can replace the file) on normal
    // turns. Bind to the immutable session incarnation and scoped store.
    let metadata_sha256 = ops::digest(&serde_json::to_vec(&(
        &key,
        meta.created_at,
        meta.schema_version,
    ))?);
    let parent = transcript
        .parent()
        .ok_or_else(|| Fault(5, "缺少会话目录".into()))?
        .metadata()?;
    let agent = Agent {
        provider,
        session_id: id.into(),
        transcript,
        transcript_dev: parent.dev(),
        transcript_ino: parent.ino(),
        metadata_sha256,
        git_head,
        fast_forward_branch,
        binary_sha256,
        installation_sha256,
    };
    // The stdio client accepts a single command string. Every word is
    // fixed here or an absolute rechecked path, never supplied by a stub.
    let server = text(&server)?;
    let data = text(&dir)?;
    if [&server, &data].iter().any(|s| {
        !s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.+".contains(&b))
    }) {
        return fail(5, "Octos 程序和配置路径不能包含空格或特殊字符");
    }
    let backend =
        format!("{server} serve --stdio --solo --data-dir {data} --config {data}/config.json");
    Ok((
        agent,
        vec![
            text(&client)?,
            "--config".into(),
            text(&dir.join("client.json"))?,
            "--mode".into(),
            "protocol".into(),
            "--stdio-command".into(),
            backend,
            "--session".into(),
            key,
            "--profile-id".into(),
            name.into(),
            "--cwd".into(),
            text(cwd)?,
        ],
    ))
}
