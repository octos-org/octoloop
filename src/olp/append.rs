//! `octoscode olp board append` and `octoscode olp id alloc` — the two
//! writes that hand out numbers, each under an exclusive lock on
//! `<file>.lock`.
//!
//! The lock is the one `flock(1)` takes, so these and the scripts they
//! replace (`olp-board-append.sh`, `olp-id-alloc.sh`, still installed as
//! single files by `olp init`) exclude each other; this side needs no
//! `flock` program.
//!
//! `board append [--key K] <board>` (entry on stdin): a first line starting
//! `### {N}` gets the next number, every `{N}` in the entry is replaced and
//! the number is printed; `--key` makes a resend a no-op that prints the
//! original number; anything else is appended as it is.
//! `id alloc <registry.tsv> <prefix> <width> <key>`: the same key gets the
//! same id again; each prefix counts on its own.
//!
//! Exit codes: 0 written (or already there); 2 usage, nothing touched;
//! 6 the outer-duty lease is no longer valid (`board append`).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

fn die(prog: &str, why: &str) -> i32 {
    eprintln!("{prog}: {why}");
    2
}

/// Resolve file aliases before choosing a sibling lock or a rename
/// destination. A hard link cannot follow an atomic replacement at its peer.
pub(super) fn write_path(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    match path.symlink_metadata() {
        Ok(_) => {
            let resolved = path.canonicalize()?;
            let meta = resolved.metadata()?;
            if !meta.is_file() {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("{} 不是普通文件", path.display()),
                ));
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) > 1 {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("{} 有多个硬链接，无法保证同一把写锁", path.display()),
                ));
            }
            Ok(resolved)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let Some(name) = path.file_name() else {
                return Err(e);
            };
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            Ok(parent.canonicalize()?.join(name))
        }
        Err(e) => Err(e),
    }
}

pub(super) fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// `<path>.lock`, held exclusively until the file is dropped.
pub(super) fn lock(path: &Path) -> std::io::Result<std::fs::File> {
    let file = open_lock(path)?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

pub(super) fn open_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(lock_path(path))?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) > 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "锁文件有多个硬链接",
        ));
    }
    Ok(file)
}

fn append_to(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    append_and_sync(path, bytes, super::log::sync_dir)
}

fn append_and_sync(
    path: &Path,
    bytes: &[u8],
    sync_parent: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let open_existing = || std::fs::OpenOptions::new().append(true).open(path);
    let (mut file, created) = match open_existing() {
        Ok(file) => (file, false),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            match std::fs::OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(path)
            {
                Ok(file) => (file, true),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => (open_existing()?, false),
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    };
    file.write_all(bytes)?;
    file.sync_all()?;
    // An append to an existing inode does not modify its parent directory.
    if created {
        sync_parent(path.parent().unwrap_or(Path::new(".")))?;
    }
    Ok(())
}

fn replace(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut rest = haystack;
    while let Some(at) = rest.windows(needle.len()).position(|w| w == needle) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(with);
        rest = &rest[at + needle.len()..];
    }
    out.extend_from_slice(rest);
    out
}

#[derive(Default)]
struct BoardState {
    // Some(None) is a key used for a message without a card number.
    hit: Option<Option<u64>>,
    max_heading: u64,
    open_fence: bool,
}

/// Include archived headings and keys, but never those in code examples.
fn inspect(board: &[u8], key: Option<&str>) -> BoardState {
    let text = String::from_utf8_lossy(board);
    let mut state = BoardState::default();
    let mut fence = super::board::Fence::default();
    for (_, line) in super::board::lines(&text) {
        if !fence.visible(line) {
            continue;
        }
        if let Some((n, _)) = super::board::heading(line) {
            state.max_heading = state.max_heading.max(n);
        }
        if key.is_some() && state.hit.is_none() {
            if let Some((found, n)) = super::import::key_marker(line) {
                if Some(found) == key {
                    state.hit = Some(n);
                }
            }
        }
    }
    state.open_fence = fence.open();
    state
}

pub(super) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 200
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+=-".contains(&b))
}

/// A non-card message with its own timestamp and stable key. Its text
/// never enters a card body or the signed-line protocol.
pub fn log_note(argv: &[String]) -> i32 {
    use super::log::{AppendError, Draft, Log};
    const USAGE: &str = "用法: octoloop log note <目录> --key <消息键> [--card N] [--json] (从 stdin 读取日报或交接正文)";
    let mut card = None;
    let (mut dir, mut key, mut json) = (None, None, false);
    let mut words = argv.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--json" => json = true,
            "--key" if key.is_none() => key = words.next(),
            "--card" if card.is_none() => {
                card = words
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| *n > 0);
                if card.is_none() {
                    return die("log note", USAGE);
                }
            }
            s if !s.starts_with('-') && dir.is_none() => dir = Some(s),
            _ => return die("log note", USAGE),
        }
    }
    let (Some(dir), Some(key)) = (dir, key.filter(|key| valid_key(key))) else {
        return die("log note", USAGE);
    };
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() || input.trim().is_empty() {
        return die("log note", "需要非空的 UTF-8 正文");
    }
    let text = input.trim_end_matches(['\n', '\r']);
    if let Err(code) = super::duty::gate("log note") {
        return code;
    }
    let mut msg = Draft {
        kind: "message".to_owned(),
        actor: "外环(hub)".to_owned(),
        card: None,
        unit: None,
        key: Some(key.to_owned()),
        data: serde_json::json!({"text":text}),
    };
    if let Some(n) = card {
        msg.data["message_card"] = n.into();
    }
    let log = Log::at(dir);
    let mut prior = None;
    let result = log.append_with_floor(|events, floor| {
        if let Some(e) = log
            .event_for_key(events, floor, key)
            .map_err(|e| (4, e.to_string()))?
        {
            if e.kind != "message"
                || e.card.is_some()
                || e.linked_card() != card
                || e.data["text"] != text
            {
                return Err((1, format!("键 {key} 已绑定其他内容，未写入")));
            }
            prior = Some(e.seq);
            return Ok(Vec::new());
        }
        if let Some(n) = card {
            if !events
                .iter()
                .any(|e| e.kind == "dispatched" && e.card == Some(n))
                || events
                    .iter()
                    .any(|e| e.kind == "archived" && e.card == Some(n))
            {
                return Err((1, format!("卡 #{n} 已归档或不存在")));
            }
        }
        Ok(vec![msg])
    });
    match result {
        Ok(written) => {
            let Some(seq) = prior.or_else(|| written.first().map(|e| e.seq)) else {
                return 4;
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({"key":key,"created":prior.is_none(),"seq":seq,"message_card":card})
                );
            } else {
                println!("{seq}");
            }
            0
        }
        Err(AppendError::Refused((rc, reason))) => {
            eprintln!("log note: {reason}");
            rc
        }
        Err(AppendError::Log(e)) => {
            eprintln!("log note: {e}");
            4
        }
    }
}

/// `argv` is what follows `olp board append`.
pub fn board_append(argv: &[String]) -> i32 {
    let prog = "olp-board-append";
    let usage = "用法: octoscode olp board append [--key <自然键>] <board.md> (正文从 stdin 喂)";
    let mut key: Option<&str> = None;
    let mut rest: &[String] = argv;
    loop {
        match rest {
            [flag, ..] if flag == "-h" || flag == "--help" => {
                println!(
                    "{usage}\n\n首行以 `### {{N}}` 起头:锁内分配编号,替换正文里所有 {{N}},stdout 输出编号。\n--key:同一个键已在板上时不再追加,输出原编号。其余原样追加。\n退出码:0 成功(含幂等命中);2 用法,未触碰板;6 主审权已失效"
                );
                return 0;
            }
            [flag, value, tail @ ..] if flag == "--key" => {
                key = Some(value);
                rest = tail;
            }
            [flag] if flag == "--key" => return die(prog, "--key 需要一个值"),
            [flag, tail @ ..] if flag == "--" => {
                rest = tail;
                break;
            }
            [flag, ..] if flag.starts_with('-') => return die(prog, &format!("未知参数: {flag}")),
            _ => break,
        }
    }
    let board = match rest {
        [board] => Path::new(board),
        [] => return die(prog, usage),
        [_, extra, ..] => return die(prog, &format!("多余的参数: {extra}")),
    };
    if let Some(key) = key {
        if key.is_empty() {
            return die(prog, "--key 不能为空");
        }
        if key.len() > 200 {
            return die(prog, "--key 超过 200 字节");
        }
        if !valid_key(key) {
            return die(prog, "--key 只允许 [A-Za-z0-9._:/@+=-]");
        }
    }
    let mut body = Vec::new();
    if std::io::stdin().read_to_end(&mut body).is_err() {
        return die(prog, "读不了 stdin");
    }
    write_entry(board, key, body)
}

/// What an append did.
pub enum Written {
    /// A numbered entry, with the number it was given.
    Numbered(u64),
    /// Appended as it was.
    Plain,
    /// The key was already on the board, with its number if it had one.
    Already(Option<u64>),
}

/// Append `body` to `board` under its lock: number it when its first line
/// starts `### {N}`, skip it when `key` is already on the board. `Err` is
/// the exit code and why.
pub fn append_entry(
    board: &Path,
    key: Option<&str>,
    body: Vec<u8>,
) -> Result<Written, (i32, String)> {
    BoardWrite::begin(board)?.append(key, body)
}

/// A legacy MCP hook may append to its board argument, forward the entry
/// elsewhere, or do both. Serialize hook invocations separately: a hook can
/// acquire the actual board lock itself. Check only *new* complete lines so
/// two identical, independent requests both get an audit record.
pub(crate) fn append_with_legacy_hook(
    board: &Path,
    text: &str,
    hook: impl FnOnce() -> bool,
) -> Result<bool, String> {
    super::duty::gate("olp-board-append").map_err(|rc| format!("租约无效 (rc={rc})"))?;
    let _guard = lock(&board.with_extension("md.hook")).map_err(|e| e.to_string())?;
    let before = match std::fs::metadata(board) {
        Ok(m) if m.is_file() => Some(m.len()),
        Ok(_) => return Err(format!("{} 不是普通文件", board.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let forwarded = hook();
    let tx = BoardWrite::begin(board).map_err(|(_, why)| why)?;
    let start = usize::try_from(before.unwrap_or(0)).map_err(|e| e.to_string())?;
    let additions = tx
        .bytes
        .get(start..)
        .ok_or("审计钩子运行期间黑板缩短，请核对原记录")?;
    let signed = text.trim_matches('\n').as_bytes();
    if additions
        .split_inclusive(|&b| b == b'\n')
        .any(|line| line.strip_suffix(b"\n") == Some(signed))
    {
        // A legacy shell append may not have flushed the file itself.
        std::fs::OpenOptions::new()
            .write(true)
            .open(board)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())?;
        if before.is_none() {
            super::log::sync_dir(board.parent().unwrap_or(Path::new(".")))
                .map_err(|e| e.to_string())?;
        }
    } else {
        tx.append(None, text.as_bytes().to_vec())
            .map_err(|(_, why)| why)?;
    }
    Ok(forwarded)
}

/// Look up a numbered key in a read-only snapshot. Scheduling uses
/// `BoardWrite` to keep the check and its dependent write under one lock.
pub fn number_for_key(board: &Path, key: &str) -> Option<u64> {
    inspect(&std::fs::read(board).ok()?, Some(key))
        .hit
        .flatten()
}

/// Keep the lock from the snapshot used for scheduling through the append.
/// Dropping the transaction before waking a pane avoids holding the lock
/// across external commands.
pub(super) struct BoardWrite {
    board: PathBuf,
    _lock: std::fs::File,
    pub bytes: Vec<u8>,
}

impl BoardWrite {
    pub fn begin(board: &Path) -> Result<Self, (i32, String)> {
        let board = write_path(board).map_err(|e| (2, format!("无法确定黑板路径: {e}")))?;
        let guard = lock(&board).map_err(|e| (2, format!("拿不到板的锁: {e}")))?;
        super::transaction::before_write(&board).map_err(|super::ops::Fault(rc, why)| (rc, why))?;
        let bytes = match std::fs::read(&board) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err((2, format!("读不了板 {}: {e}", board.display()))),
        };
        Ok(Self {
            board,
            _lock: guard,
            bytes,
        })
    }

    pub fn next_card(&self) -> Option<u64> {
        inspect(&self.bytes, None).max_heading.checked_add(1)
    }

    pub fn number_for_key(&self, key: &str) -> Option<u64> {
        inspect(&self.bytes, Some(key)).hit.flatten()
    }

    pub fn append(self, key: Option<&str>, body: Vec<u8>) -> Result<Written, (i32, String)> {
        let board = &self.board;
        let existing = self.bytes;
        let numbered = body.starts_with(b"### {N}");
        super::duty::gate("olp-board-append").map_err(|code| (code, String::new()))?;
        let state = if numbered || key.is_some() {
            inspect(&existing, key)
        } else {
            BoardState::default()
        };
        if let Some(hit) = state.hit {
            return Ok(Written::Already(hit));
        }
        let number = if numbered {
            Some(
                state
                    .max_heading
                    .checked_add(1)
                    .ok_or_else(|| (2, "卡号已用尽".to_string()))?,
            )
        } else {
            None
        };
        let mut entry = match number {
            Some(n) => replace(&body, b"{N}", n.to_string().as_bytes()),
            None => body,
        };
        if state.open_fence || ((numbered || key.is_some()) && inspect(&entry, None).open_fence) {
            return Err((2, "代码围栏未闭合，无法安全写入卡号或幂等键".into()));
        }
        // The entry ends with a newline, so a key mark has its own line and the
        // next heading does not run on.
        if entry.last() != Some(&b'\n') {
            entry.push(b'\n');
        }
        if let Some(key) = key {
            let mark = match number {
                Some(n) => format!("<!-- olp-key: {key} n={n} -->\n"),
                None => format!("<!-- olp-key: {key} -->\n"),
            };
            entry.extend_from_slice(mark.as_bytes());
        }
        let mut lead = Vec::new();
        if !existing.is_empty() {
            // Start at the beginning of a line; a numbered entry opens with a
            // heading, which also wants a blank line above it.
            let ends_line = existing.last() == Some(&b'\n');
            if !ends_line {
                lead.push(b'\n');
            }
            let body_end = existing.len() - usize::from(ends_line);
            let last_line_blank = body_end == 0 || existing[body_end - 1] == b'\n';
            if number.is_some() && !last_line_blank {
                lead.push(b'\n');
            }
        }
        lead.extend_from_slice(&entry);
        append_to(board, &lead).map_err(|e| (2, format!("写不了板 {}: {e}", board.display())))?;
        Ok(match number {
            Some(n) => Written::Numbered(n),
            None => Written::Plain,
        })
    }
}

/// [`append_entry`] as the command reports it: the number (when there is
/// one) on stdout, the exit code returned.
pub fn write_entry(board: &Path, key: Option<&str>, body: Vec<u8>) -> i32 {
    let prog = "olp-board-append";
    if body.is_empty() {
        return if key.is_some() {
            die(prog, "正文为空")
        } else {
            0
        };
    }
    match append_entry(board, key, body) {
        Ok(Written::Numbered(n)) => {
            println!("{n}");
            0
        }
        Ok(Written::Plain) => 0,
        Ok(Written::Already(hit)) => {
            let key = key.unwrap_or_default();
            match hit {
                None => eprintln!("{prog}: 键 {key} 已在板上,未重复追加"),
                Some(n) => {
                    eprintln!("{prog}: 键 {key} 已在板上(#{n}),未重复追加");
                    println!("{n}");
                }
            }
            0
        }
        Err((code, why)) => {
            if !why.is_empty() {
                eprintln!("{prog}: {why}");
            }
            code
        }
    }
}

/// `argv` is what follows `olp id alloc`.
pub fn id_alloc(argv: &[String]) -> i32 {
    let prog = "olp-id-alloc";
    let usage = "用法: octoscode olp id alloc <登记文件.tsv> <前缀> <位数> <自然键>";
    if argv.iter().any(|w| w == "-h" || w == "--help") {
        println!(
            "{usage}\n\n在锁内按自然键分配顺序编号:同一个键再次请求返回原编号;各前缀独立计数。\nstdout 只输出编号。退出码:0 成功(含已存在);2 用法,未触碰登记文件"
        );
        return 0;
    }
    let [registry, prefix, width, key] = argv else {
        return die(prog, usage);
    };
    let registry = Path::new(registry);
    let prefix_ok = prefix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !prefix_ok {
        return die(prog, "前缀须以字母开头,只含 [A-Za-z0-9-]");
    }
    if prefix.len() > 32 {
        return die(prog, "前缀超过 32 字节");
    }
    let width = match width.parse::<usize>() {
        Ok(w)
            if (1..=12).contains(&w)
                && width.len() <= 2
                && width.bytes().all(|b| b.is_ascii_digit()) =>
        {
            w
        }
        _ => return die(prog, "位数须为 1-12 的整数"),
    };
    if key.is_empty() {
        return die(prog, "自然键不能为空");
    }
    if key.len() > 500 {
        return die(prog, "自然键超过 500 字节");
    }
    if key.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return die(prog, "自然键不能含制表符、换行等控制字符");
    }
    let registry = match write_path(registry) {
        Ok(path) => path,
        Err(e) => return die(prog, &format!("无法确定登记文件路径: {e}")),
    };
    let registry = registry.as_path();
    let _lock = match lock(registry) {
        Ok(lock) => lock,
        Err(e) => return die(prog, &format!("拿不到登记文件的锁: {e}")),
    };
    let existing = match std::fs::read(registry) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return die(prog, &format!("读不了登记文件: {e}")),
    };
    let mut max = 0u64;
    for line in existing.split(|b| *b == b'\n') {
        let fields: Vec<&[u8]> = line.split(|b| *b == b'\t').collect();
        if fields.len() < 3 || fields[1] != prefix.as_bytes() {
            continue;
        }
        if fields[2] == key.as_bytes() {
            println!("{}", String::from_utf8_lossy(fields[0]));
            return 0;
        }
        if let Some(n) = fields[0]
            .strip_prefix(prefix.as_bytes())
            .filter(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
            .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u64>().ok())
        {
            max = max.max(n);
        }
    }
    let Some(next) = max.checked_add(1) else {
        return die(prog, "登记编号已用尽");
    };
    let id = format!("{prefix}{next:0width$}");
    let mut line = Vec::new();
    if !existing.is_empty() && existing.last() != Some(&b'\n') {
        line.push(b'\n');
    }
    line.extend_from_slice(
        format!(
            "{id}\t{prefix}\t{key}\t{}\n",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        )
        .as_bytes(),
    );
    if let Err(e) = append_to(registry, &line) {
        return die(prog, &format!("写不了登记文件 {}: {e}", registry.display()));
    }
    println!("{id}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_existing_append_does_not_depend_on_directory_sync() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.md");
        let synced = std::cell::Cell::new(false);
        append_and_sync(&board, b"first\n", |parent| {
            assert_eq!(parent, dir.path());
            synced.set(true);
            Ok(())
        })
        .unwrap();
        assert!(synced.get());
        append_and_sync(&board, b"second\n", |_| {
            Err(std::io::ErrorKind::PermissionDenied.into())
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(board).unwrap(), "first\nsecond\n");
    }
}
