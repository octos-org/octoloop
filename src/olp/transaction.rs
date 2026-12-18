//! Crash recovery for Markdown replacement. The lock is always the canonical
//! board's sibling lock. PREPARED covers an atomic exchange of two inodes,
//! so even an old descriptor writing after the exchange leaves evidence.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::ops::{self, Fault, Result, fail};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Boundary {
    pub generation: u64,
    pub file_id: Option<String>,
    pub bytes: usize,
    pub end_byte: usize,
    pub end_line: usize,
    pub prefix_sha256: String,
    pub sha256: String,
}

pub(super) fn boundary(path: &Path, bytes: &[u8], generation: u64) -> Result<Boundary> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return fail(4, "文件身份或长度发生变化");
    }
    #[cfg(unix)]
    let file_id = {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let file_id = None;
    let end_byte = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let prefix = &bytes[..end_byte];
    let sha256 = ops::digest(bytes);
    Ok(Boundary {
        generation,
        file_id,
        bytes: bytes.len(),
        end_byte,
        end_line: prefix.iter().filter(|&&b| b == b'\n').count(),
        prefix_sha256: if end_byte == bytes.len() {
            sha256.clone()
        } else {
            ops::digest(prefix)
        },
        sha256,
    })
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reader {
    pub registration: String,
    pub cursor: Option<Boundary>,
    pub paused: bool,
    pub pending: Option<Boundary>,
    pub previous: Option<Boundary>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    slot: String,
    before: Boundary,
    after: Boundary,
    archive: PathBuf,
    archive_len: u64,
    archive_sha256: String,
}

fn state_dir(board: &Path) -> PathBuf {
    let mut name = board.as_os_str().to_owned();
    name.push(".olp-state");
    PathBuf::from(name)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    version: u32,
    board: PathBuf,
    pub generation: u64,
    pending: Option<Exchange>,
    committed: Option<Exchange>,
    pub readers: BTreeMap<String, Reader>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    record: Journal,
    checksum: String,
}

fn matches_file(path: &Path, mark: &Boundary) -> Result<bool> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() != mark.bytes as u64 {
        return Ok(false);
    }
    Ok(boundary(path, &fs::read(path)?, mark.generation)? == *mark)
}

impl Exchange {
    fn slot(&self, board: &Path) -> Result<PathBuf> {
        if !self.slot.starts_with("slot-") || !ops::valid_name(&self.slot) {
            return fail(5, "归档槽名不合法");
        }
        Ok(state_dir(board).join(&self.slot))
    }

    // An archive can be shared with other boards. Subsequent appends do
    // not invalidate the prefix that was durable before this transaction.
    fn verify_archive(&self) -> Result<()> {
        let mut file = fs::File::open(&self.archive)?.take(self.archive_len);
        let mut digest = Sha256::new();
        let len = std::io::copy(&mut file, &mut digest)?;
        if len != self.archive_len || format!("{:x}", digest.finalize()) != self.archive_sha256 {
            return fail(5, "归档内容发生变化，无法确认提交");
        }
        Ok(())
    }
}

impl Journal {
    pub fn read(board: &Path) -> Result<Self> {
        let dir = state_dir(board);
        match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(m) if m.is_dir() => {
                let path = dir.join("journal.json");
                if let Some(saved) = ops::read::<Saved>(&path)? {
                    let j = saved.record;
                    if j.version != 1
                        || j.board != board
                        || saved.checksum
                            != ops::digest(&serde_json::to_vec(&serde_json::to_value(&j)?)?)
                    {
                        return fail(
                            5,
                            format!("归档事务与黑板不符或校验失败 {}", path.display()),
                        );
                    }
                    return Ok(j);
                }
                if fs::read_dir(&dir)?.next().is_some() {
                    return fail(
                        5,
                        format!("状态目录缺失 journal.json，停止写入 {}", dir.display()),
                    );
                }
            }
            Ok(_) => return fail(5, "黑板状态目录不是普通目录"),
            Err(e) => return Err(e.into()),
        }
        Ok(Self {
            version: 1,
            board: board.to_owned(),
            generation: 0,
            pending: None,
            committed: None,
            readers: BTreeMap::new(),
        })
    }

    pub fn save(&self) -> Result<()> {
        let dir = state_dir(&self.board);
        ops::private_dir(&dir)?;
        let checksum = ops::digest(&serde_json::to_vec(&serde_json::to_value(self)?)?);
        ops::save(
            &dir.join("journal.json"),
            &json!({"record":self,"checksum":checksum}),
        )
    }

    pub fn phase(&self) -> &'static str {
        if self.pending.is_some() {
            "PREPARED"
        } else if self.committed.is_some() {
            "COMMITTED"
        } else {
            "INITIAL"
        }
    }

    pub fn ready_to_replace(&self, source: &Boundary) -> Result<()> {
        if self.pending.is_some() {
            return fail(5, "归档未决，请先运行 board recover");
        }
        for (name, r) in &self.readers {
            if !r.paused
                || r.pending.is_some()
                || r.cursor.as_ref() != Some(source)
                || source.end_byte != source.bytes
            {
                return fail(
                    5,
                    format!("读者 {name} 尚未暂停并确认旧板完整 EOF，保留原板"),
                );
            }
        }
        Ok(())
    }

    pub fn writable(&self) -> Result<()> {
        if self.pending.is_some()
            || self
                .readers
                .values()
                .any(|r| r.paused || r.pending.is_some())
        {
            return fail(5, "归档未决或读者尚未确认切换，暂停写入");
        }
        Ok(())
    }

    fn verify_backup(&self) -> Result<()> {
        if let Some(last) = &self.committed {
            let prior = last.slot(&self.board)?;
            if !matches_file(&prior, &last.before)? {
                return fail(
                    5,
                    format!(
                        "旧板仍有写入或恢复副本已改变，保留两代文件，请核对 {}",
                        prior.display()
                    ),
                );
            }
        }
        Ok(())
    }

    /// After an interrupted run there are only two valid arrangements.
    /// Neither timestamps nor the mere existence of a marker select one.
    pub fn recover(&mut self, restore: bool) -> Result<()> {
        self.verify_backup()?;
        let Some(entry) = self.pending.as_ref() else {
            if restore {
                return fail(5, "没有可回退的未决归档");
            }
            return Ok(());
        };
        let slot = entry.slot(&self.board)?;
        if matches_file(&self.board, &entry.before)? && matches_file(&slot, &entry.after)? {
            // This arrangement may also be a just-restored exchange.
            // Make both directory entries durable before dropping intent.
            super::log::sync_dir(&state_dir(&self.board))?;
            super::log::sync_dir(self.board.parent().unwrap_or(Path::new(".")))?;
            self.pending = None;
            self.save()?;
            fs::remove_file(slot)?;
            super::log::sync_dir(&state_dir(&self.board))?;
            return Ok(());
        }
        if !matches_file(&self.board, &entry.after)? || !matches_file(&slot, &entry.before)? {
            return fail(
                5,
                format!(
                    "归档未决且文件内容漂移，保留活板及 {}，请核对",
                    slot.display()
                ),
            );
        }
        if restore {
            ops::gate()?;
            exchange(&self.board, &slot)?;
            return self.recover(false);
        }
        entry.verify_archive()?;
        super::log::sync_dir(&state_dir(&self.board))?;
        super::log::sync_dir(self.board.parent().unwrap_or(Path::new(".")))?;
        let prior = self.committed.take();
        self.generation = entry.after.generation;
        for r in self.readers.values_mut() {
            r.previous = r.cursor.clone();
            r.pending = Some(entry.after.clone());
        }
        self.committed = self.pending.take();
        self.save()?;
        // Keep the most recent full original. Never remove a superseded
        // inode that changed after the last successful exchange.
        if let Some(old) = prior {
            let old_path = old.slot(&self.board)?;
            if matches_file(&old_path, &old.before).unwrap_or(false) {
                let _ = fs::remove_file(old_path);
            }
        }
        Ok(())
    }

    pub fn publish(
        &mut self,
        before: Boundary,
        new: &[u8],
        archive: &Path,
        guard: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.ready_to_replace(&before)?;
        self.verify_backup()?;
        let generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| Fault(5, "黑板代次已耗尽".into()))?;
        let dir = state_dir(&self.board);
        self.save()?;
        let mut tmp = tempfile::Builder::new().prefix("slot-").tempfile_in(&dir)?;
        tmp.write_all(new)?;
        tmp.as_file()
            .set_permissions(self.board.metadata()?.permissions())?;
        tmp.as_file().sync_all()?;
        let after = boundary(tmp.path(), new, generation)?;
        let mut file = fs::File::open(archive)?;
        let mut digest = Sha256::new();
        let archive_len = std::io::copy(&mut file, &mut digest)?;
        let (_, slot) = tmp.keep().map_err(|e| e.error)?;
        super::log::sync_dir(&dir)?;
        self.pending = Some(Exchange {
            slot: slot
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            before: before.clone(),
            after,
            archive: archive.to_owned(),
            archive_len,
            archive_sha256: format!("{:x}", digest.finalize()),
        });
        self.save()?;
        fault_point("prepared")?;
        if !matches_file(&self.board, &before)? {
            return fail(5, "交换前黑板已改变，保留未决记录");
        }
        if let Err(err) = guard().and_then(|_| ops::gate()) {
            self.recover(false)?;
            return Err(err);
        }
        exchange(&self.board, &slot)?;
        fault_point("exchanged")?;
        self.recover(false)
    }
}

fn fault_point(point: &str) -> Result<()> {
    if cfg!(debug_assertions) && std::env::var("OLP_TEST_ARCHIVE_STOP").as_deref() == Ok(point) {
        return fail(5, format!("测试中断 {point}"));
    }
    Ok(())
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn exchange(a: &Path, b: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE)
        .map_err(|e| Fault(5, format!("文件系统无法原子交换黑板，保留未决记录: {e}")))
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
fn exchange(_: &Path, _: &Path) -> Result<()> {
    fail(5, "当前平台不支持原子交换，保留两份文件")
}

/// Caller owns the board lock, including every native append and dispatch.
pub(super) fn before_write(board: &Path) -> Result<()> {
    let mut journal = Journal::read(board)?;
    if journal.pending.is_some() {
        ops::gate()?;
    }
    journal.recover(false)?;
    journal.writable()
}

#[derive(clap::Parser)]
#[command(
    bin_name = "octoloop board recover",
    about = "检查或收敛中断的黑板归档事务"
)]
struct Recover {
    board: PathBuf,
    #[arg(long, conflicts_with = "restore")]
    check: bool,
    /// Only roll back a pending exchange when both file identities and contents match.
    #[arg(long)]
    restore: bool,
    #[arg(long)]
    json: bool,
}

pub fn run(argv: &[String]) -> i32 {
    ops::cli(argv, |args: Recover| {
        let path = super::append::write_path(&args.board)?;
        if !path.is_file() {
            return fail(2, "黑板不存在");
        }
        let _lock = if args.check {
            None
        } else {
            ops::gate()?;
            Some(super::append::lock(&path)?)
        };
        let mut j = Journal::read(&path)?;
        let old = j.phase();
        if !args.check {
            j.recover(args.restore)?;
        }
        Ok(
            json!({"board":path,"previous_phase":old,"phase":j.phase(),"generation":j.generation,
          "pending":j.pending,"committed":j.committed,"readers":j.readers}),
        )
    })
}
