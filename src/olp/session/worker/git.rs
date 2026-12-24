//! Export a pinned Git tree into a private directory. The model sees no
//! Git metadata, remote URL, index, caller's dirty files or other threads.
//! Only the worker runs Git, against the operator's configured repository.
use super::{Delivery, Directory, hub::Job};
use crate::olp::{
    frozen,
    ops::{self, Fault, Result, fail},
    proc, system,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet, os::unix::fs::MetadataExt, path::Path, process::Command, time::Duration,
};

pub(super) fn valid_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn execute(mut cmd: Command, args: &[&str]) -> Result<Vec<u8>> {
    cmd.args(args);
    let err = || Fault(5, format!("无头单元 Git {} 失败、超时或输出过大", args[0]));
    let out = proc::run_with_cap(cmd, None, Duration::from_secs(90), 16 * 1024 * 1024)
        .map_err(|_| err())?;
    if out.code != Some(0) || out.truncated {
        return Err(err());
    }
    Ok(out.stdout)
}

fn line(bytes: Vec<u8>) -> Result<String> {
    let value = String::from_utf8(bytes).map_err(|_| Fault(5, "Git 输出编码无效".into()))?;
    let s = value.strip_suffix('\n').unwrap_or(&value);
    if s.is_empty() || s.chars().any(char::is_control) {
        return fail(5, "Git 输出不是单行");
    }
    Ok(s.into())
}

fn oid(bytes: Vec<u8>) -> Result<String> {
    let s = line(bytes)?;
    if !valid_oid(&s) {
        return fail(5, "Git 提交号无效");
    }
    Ok(s)
}

fn reserved(path: &str) -> bool {
    path.split('/').any(|p| {
        matches!(
            p.to_ascii_lowercase().as_str(),
            ".git" | ".octos" | ".octos-workspace.toml" | ".octoloop-workers" | ".octoloop-resume"
        )
    })
}

fn manifest(files: &[String], cwd: &Path, avoid: &[String]) -> Result<BTreeSet<String>> {
    let paths: BTreeSet<_> = files.iter().cloned().collect();
    if paths.is_empty() || paths.len() != files.len() || paths.len() > 128 {
        return fail(5, "需要明确、非空且没有重复项的交付文件清单");
    }
    for name in &paths {
        if name.len() > 1024
            || reserved(name)
            || name.contains('\\')
            || name.chars().any(char::is_control)
            || name.split('/').any(|p| {
                matches!(p, "" | "." | "..")
                    || p == ".ssh"
                    || p.starts_with(".env")
                    || p.ends_with(".key")
                    || p.ends_with(".pem")
                    || p == "id_rsa"
                    || p == "id_ed25519"
            })
        {
            return fail(5, "交付文件包含无效路径、运行数据或敏感文件");
        }
        for rule in avoid {
            if frozen::path(rule)
                .map_err(|e| Fault(5, e))?
                .is_some_and(|root| Path::new(name).starts_with(root))
            {
                return fail(5, "交付文件命中冻结路径");
            }
        }
        let file = cwd.join(name);
        match file.symlink_metadata() {
            Ok(m) if m.is_file() && m.nlink() == 1 && file.canonicalize()? == file => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (), // explicit deletion
            _ => return fail(5, "交付路径必须为普通文件或明确的删除项"),
        }
    }
    Ok(paths)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    git_dir: Directory,
    pub base: String,
    remote_sha256: Option<String>,
}

fn directory(repo: &Path) -> Result<Directory> {
    let mut git = system::git();
    git.current_dir(repo);
    Directory::at(Path::new(&line(execute(
        git,
        &["rev-parse", "--absolute-git-dir"],
    )?)?))
}

pub(super) fn probe(repo: &Path, delivery: Delivery) -> Result<()> {
    let dir = directory(repo)?;
    if delivery == Delivery::Push {
        system::push_url(&dir.path, "hub")?;
    }
    Ok(())
}

impl Source {
    pub fn capture(repo: &Path, delivery: Delivery, job: &Job) -> Result<Self> {
        let git_dir = directory(repo)?;
        let remote_sha256 = if delivery == Delivery::Push {
            Some(ops::digest(&system::push_url(&git_dir.path, "hub")?))
        } else {
            None
        };
        let mut s = Self {
            git_dir,
            base: String::new(),
            remote_sha256,
        };
        let base = job.previous_head.as_deref().unwrap_or("HEAD");
        if base != "HEAD" && !valid_oid(base) {
            return fail(5, "返工缺少完整的提交号");
        }
        s.base = oid(execute(
            s.git(),
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        )?)?;
        if delivery == Delivery::Push {
            let base_ref = if job.previous_head.is_some() {
                format!("refs/heads/task/{}", job.card)
            } else {
                "refs/heads/main".into()
            };
            if s.remote_head(&base_ref)?.as_deref() != Some(&s.base) {
                return fail(5, "工作基线未与 hub 对齐，请先同步本机仓库");
            }
        }
        Ok(s)
    }

    fn git(&self) -> Command {
        let mut cmd = system::git();
        cmd.arg("--git-dir")
            .arg(&self.git_dir.path)
            .arg("--literal-pathspecs");
        cmd
    }

    fn index(&self, cwd: &Path) -> Command {
        let mut cmd = self.git();
        cmd.current_dir(cwd)
            .arg("--work-tree")
            .arg(cwd)
            .env("GIT_INDEX_FILE", cwd.with_extension("index"))
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]);
        cmd
    }

    pub fn export(&self, head: &str, cwd: &Path) -> Result<()> {
        self.git_dir.check()?;
        if !valid_oid(head) {
            return fail(5, "不能导出无效提交");
        }
        let tree = execute(self.git(), &["ls-tree", "-rz", head])?;
        for row in tree.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let entry =
                std::str::from_utf8(row).map_err(|_| Fault(5, "只支持 UTF-8 仓库路径".into()))?;
            if !(entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "))
                || entry
                    .split_once('\t')
                    .is_none_or(|(_, path)| reserved(path))
            {
                return fail(5, "无头快照拒绝符号链接、子模块或 Octos 私有状态");
            }
        }
        // A crash after checkout-index, before saving Review, must not
        // overwrite new files on restart or wedge a complete export.
        if std::fs::read_dir(cwd)?.next().is_some() {
            return self.verify(head, cwd);
        }
        execute(self.index(cwd), &["read-tree", head])?;
        execute(self.index(cwd), &["checkout-index", "--all"])?;
        Ok(())
    }

    /// Check the actual files an independent reviewer can see. Directory
    /// identity alone does not prove that the proposal is still in place.
    pub fn verify(&self, head: &str, cwd: &Path) -> Result<()> {
        self.git_dir.check()?;
        if !valid_oid(head) || cwd.join(".git").symlink_metadata().is_ok() {
            return fail(5, "无头只读快照来源异常");
        }
        execute(self.index(cwd), &["read-tree", head])?;
        execute(
            self.index(cwd),
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--quiet",
                head,
                "--",
            ],
        )
        .map_err(|_| Fault(5, "只读快照与目标提交不一致".into()))?;
        let extra = execute(self.index(cwd), &["ls-files", "--others", "-z"])?;
        if extra.split(|b| *b == 0).any(|path| {
            !path.is_empty() && !path.starts_with(b".octos/") && path != b".octos-workspace.toml"
        }) {
            return fail(5, "只读快照包含额外文件");
        }
        Ok(())
    }

    pub fn commit(&self, cwd: &Path, job: &Job, files: &[String]) -> Result<String> {
        self.git_dir.check()?;
        let expected = manifest(files, cwd, &job.avoid)?;
        // Rebuild from the pinned base on retries, never reuse staged edits.
        execute(self.index(cwd), &["read-tree", &self.base])?;
        let mut args = vec!["add", "--"];
        args.extend(files.iter().map(String::as_str));
        execute(self.index(cwd), &args).map_err(|_| {
            Fault(
                5,
                "Git 无法暂存交付清单，请核对文件是否真的写入、是否被忽略或删除了未跟踪的路径"
                    .into(),
            )
        })?;
        let tree = oid(execute(self.index(cwd), &["write-tree"])?)?;
        let changed = execute(
            self.git(),
            &[
                "diff-tree",
                "-r",
                "--no-renames",
                "--name-only",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                &self.base,
                &tree,
                "--",
            ],
        )?;
        let paths = std::str::from_utf8(&changed)
            .map_err(|_| Fault(5, "变更路径编码无效".into()))?
            .split_terminator('\0')
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        if paths != expected {
            return fail(5, "实际提交差异与文件清单不符");
        }
        let mut cmd = self.git();
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "OctoLoop Worker")
                .env(format!("GIT_{role}_EMAIL"), "worker@octoloop.invalid");
        }
        oid(execute(
            cmd,
            &[
                "commit-tree",
                &tree,
                "-p",
                &self.base,
                "-m",
                &format!("Task #{} (attempt {})", job.card, job.attempt_seq),
            ],
        )?)
    }

    /// Include the actual before/after lines, including deletions. The
    /// isolated reviewer cannot use the original repository's Git history.
    pub fn review_diff(&self, head: &str) -> Result<String> {
        self.git_dir.check()?;
        if !valid_oid(head) {
            return fail(5, "复验提交号无效");
        }
        let raw = execute(
            self.git(),
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                &self.base,
                head,
                "--",
            ],
        )?;
        let diff =
            String::from_utf8(raw).map_err(|_| Fault(5, "复验需要 UTF-8 文本差异".into()))?;
        if diff.is_empty() || diff.lines().any(|l| l.starts_with("Binary files ")) {
            return fail(5, "空差异或二进制变更需要人工核对");
        }
        Ok(diff)
    }

    fn checked_remote(&self) -> Result<system::Readback> {
        self.git_dir.check()?;
        let target = system::push_url(&self.git_dir.path, "hub")?;
        if self.remote_sha256.as_ref() != Some(&ops::digest(&target)) {
            return fail(5, "hub 推送地址与领取时不同");
        }
        system::Readback::checked(&self.git_dir.path, "hub", &target)
    }

    fn remote_head(&self, reference: &str) -> Result<Option<String>> {
        let readback = self.checked_remote()?;
        let mut cmd = readback.git();
        cmd.arg("--git-dir").arg(&self.git_dir.path);
        let bytes = execute(
            cmd,
            &["ls-remote", "--refs", "--", &readback.name, reference],
        )?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let Some((head, r)) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|row| row.strip_suffix('\n'))
            .and_then(|row| row.split_once('\t'))
        else {
            return fail(5, "无效的 hub 引用");
        };
        if !valid_oid(head) || r != reference {
            return fail(5, "hub 引用与期望不符");
        }
        Ok(Some(head.into()))
    }

    pub fn deliver(&self, job: &Job, head: &str) -> Result<()> {
        let reference = format!("refs/heads/task/{}", job.card);
        if !valid_oid(head) {
            return fail(5, "推送提交号无效");
        }
        let seen = self.remote_head(&reference)?;
        // A lost response is retried by reading the same ref. Hub Finish
        // independently requires the matching post-receive event.
        if seen.as_deref() == Some(head) {
            return Ok(());
        }
        if seen != job.previous_head {
            return fail(5, "hub 任务分支已被其他交付更新");
        }
        self.checked_remote()?;
        let mut cmd = system::hub_git();
        // connect-local runs the receiving Hub as a child of this Git.
        // Its policy fingerprint must match the one at claim time.
        for key in ["OLP_DENY_AGENTS", "OLP_PROTECT_MANIFEST"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.arg("--git-dir").arg(&self.git_dir.path);
        let signer = job.signer()?;
        execute(
            cmd,
            &[
                "push",
                "--no-follow-tags",
                "-o",
                &format!("olp-verified={head}:{signer}"),
                "-o",
                &format!("olp-attempt={}", job.attempt_seq),
                "--",
                "hub",
                &format!("{head}:{reference}"),
            ],
        )?;
        if self.remote_head(&reference)?.as_deref() != Some(head) {
            return fail(5, "推送后的 hub 提交号不符");
        }
        Ok(())
    }
}
