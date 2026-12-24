//! Enforce literal paths from an assignment at the two Git boundaries.
//! No pathspec/glob interpretation. Never run a project diff driver.
use std::path::Path;
use std::time::Duration;

use super::{proc, system};

pub(super) fn path(item: &str) -> Result<Option<&str>, String> {
    let literal = item.strip_prefix("path:");
    // Keep existing free-form review instructions. A literal path with
    // whitespace can always be specified explicitly using path:.
    if literal.is_none() && item.contains(char::is_whitespace) {
        return Ok(None);
    }
    let raw = literal.unwrap_or(item);
    let raw = raw.strip_prefix("./").unwrap_or(raw);
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    if raw.chars().any(char::is_control)
        || raw.contains(['*', '?', '[', ']', '\\'])
        || raw
            .split('/')
            .any(|p| matches!(p, "" | "." | ".." | ".git"))
    {
        return Err(format!(
            "--avoid 只支持仓库相对路径，不支持通配符或上级目录: {item:?}"
        ));
    }
    Ok(Some(raw))
}

fn within(path: &[u8], root: &[u8]) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with(b"/"))
}

/// At receive time Git places new objects in a quarantine directory.
/// In a publication check trust only the Hub's named bare repository.
pub(super) fn check(repo: Option<&Path>, head: &str, avoid: &[String]) -> Result<(), String> {
    let protected = avoid
        .iter()
        .map(|item| path(item))
        .collect::<Result<Vec<_>, _>>()?;
    let protected: Vec<_> = protected.into_iter().flatten().collect();
    if protected.is_empty() {
        return Ok(());
    }
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("无法核对冻结路径的提交号".into());
    }
    let run = |args: &[&str]| -> Result<Vec<u8>, String> {
        let mut cmd = system::git();
        cmd.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_GRAFT_FILE", "/dev/null");
        if let Some(dir) = repo {
            cmd.arg("--git-dir").arg(dir);
        } else {
            for key in [
                "GIT_DIR",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            ] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        cmd.args(args);
        let result = proc::run_with_cap(cmd, None, Duration::from_secs(15), 8 * 1024 * 1024)
            .map_err(|_| "读取冻结路径差异失败或超时")?;
        if result.code != Some(0) || result.truncated {
            return Err("冻结路径校验失败，检查 Hub main、共同祖先与差异大小".into());
        }
        Ok(result.stdout)
    };
    let base = run(&["rev-parse", "--verify", "refs/heads/main^{commit}"])?;
    let base = std::str::from_utf8(&base).map_err(|_| "无效 main")?.trim();
    run(&["merge-base", base, head])?;
    // A branch based on an older main must not rewind a later freeze.
    let final_paths = run(&[
        "diff-tree",
        "-r",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
        "--name-only",
        "-z",
        base,
        head,
        "--",
    ])?;
    // Inspect all introduced commits, including intermediate edits later
    // reverted and changes made only during merge conflict resolution.
    let range = format!("{base}..{head}");
    let names = run(&[
        "log",
        "--full-history",
        "--root",
        "-m",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
        "--name-only",
        "-z",
        "--format=",
        &range,
        "--",
    ])?;
    for name in [&names, &final_paths]
        .into_iter()
        .flat_map(|data| data.split(|c| *c == 0))
        .filter(|p| !p.is_empty())
    {
        // A file/symlink replacing an ancestor of a protected path also
        // changes what clients see at that path.
        if let Some(root) = protected
            .iter()
            .find(|p| within(name, p.as_bytes()) || within(p.as_bytes(), name))
        {
            return Err(format!("触碰 --avoid 冻结路径 {root:?}，拒绝交付"));
        }
    }
    Ok(())
}
