//! OLP-MCP outer-loop server (OUTER_LOOP_REVIEW #31): the Rust port of the
//! campaign-night Python prototype (`scripts/olp-mcp-server.py`, now archived
//! under `scripts/reference/`). Behavior is pinned by the seven Scenarios in
//! `specs/task-req-olp-mcp.spec.md` and exercised end-to-end by
//! `tests/olp_mcp_contract.rs` (real subprocess stdio).
//!
//! Transport: newline-delimited JSON-RPC over stdio — the framing rmcp's
//! TokioChildProcess (the `octos mcp` client) speaks.
//!
//! The native writer fills in the local audit when the optional legacy
//! board_append.sh hook only forwards it (or is absent).

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "olp-mcp";
pub const SERVER_VERSION: &str = "0.2.0";
pub const SIGNATURE: &str = "MCP(ask_outer)";
/// How long `ask_outer` waits for an answer before returning the degraded
/// guidance. It must stay below the MCP client's own tool-call timeout: octos
/// aborts any MCP tool call after 60 s (`TOOL_CALL_TIMEOUT` in
/// octos-agent/src/mcp.rs), and a call it aborts reaches the inner loop as a
/// tool failure — the guidance, and the timeout audit line, never arrive in
/// time. 50 s leaves room for the poll interval and the audit hook.
pub const ASK_TIMEOUT_SECS: f64 = 50.0;
/// The longest wait a caller may configure (`OLP_MCP_TIMEOUT_SECS`); longer
/// values are clamped. See [`ASK_TIMEOUT_SECS`] for the 60 s client limit.
pub const ASK_TIMEOUT_CEILING_SECS: f64 = 55.0;
pub const ASK_POLL_INTERVAL_SECS: f64 = 0.5;
pub const ASK_QUOTA_PER_SLICE: usize = 3;
const BOARD_RELATIVE: &str = "OUTER_LOOP_MCP.md";

const DEGRADED_GUIDANCE: &str = "外环未在等待时间内应答(超时降级):按黑板既有指导继续推进;若确实无法推进,以 ACK(blocked) 收场并注明本次问询 id,外环会在线信箱补答。";
const QUOTA_REFUSAL: &str = "拒绝:本切片 ask_outer 问询已达 3 次上限(防思考外包)。请按黑板既有指导自行推进,或以 report_blocked 直通落板请求外环介入。";
const TRIED_REFUSAL: &str =
    "拒绝:tried 字段为空。防思考外包纪律要求先自行尝试——把已试过的路径写进 tried 再问。";

/// Mailbox root — overridable for tests; runtime default `~/.octos/outer`.
pub fn outer_root() -> PathBuf {
    if let Ok(override_root) = std::env::var("OLP_MCP_OUTER_ROOT") {
        return PathBuf::from(override_root);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".octos").join("outer")
}

/// Serve newline-delimited JSON-RPC over the given reader/writer. Returns the
/// number of ask_outer dispatches (for self-report).
pub fn serve(
    reader: impl BufRead,
    mut writer: impl Write,
    timeout_secs: f64,
) -> std::io::Result<usize> {
    let root = outer_root();
    let server = OlpMcpServer::new(&root, timeout_secs, ASK_POLL_INTERVAL_SECS);
    let mut asks = 0usize;
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => break,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                let _ = writeln!(
                    writer,
                    "{}",
                    json!({
                        "jsonrpc": "2.0", "id": null,
                        "error": {"code": -32700, "message": "parse error"},
                    })
                );
                let _ = writer.flush();
                continue;
            }
        };
        if request.get("method").and_then(Value::as_str) == Some("ask_counter") {
            // internal self-test hook: report the dispatch counter (never a
            // real MCP method; rmcp never sends it)
            let _ = writeln!(writer, "{}", json!({"asks": asks}));
            let _ = writer.flush();
            continue;
        }
        let response = server.handle_request(&request, &mut asks);
        if let Some(response) = response {
            let _ = writeln!(
                writer,
                "{}",
                serde_json::to_string(&response).unwrap_or_default()
            );
            let _ = writer.flush();
        }
    }
    // Reports still on their way to the hub are let through before the
    // server ends (each has its own deadline).
    let pending = REPORTS
        .lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default();
    for report in pending {
        let _ = report.join();
    }
    Ok(asks)
}

/// Reports to the hub that run after their answer was already returned.
static REPORTS: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

pub struct OlpMcpServer<'a> {
    root: &'a std::path::Path,
    questions_dir: PathBuf,
    answers_dir: PathBuf,
    consumed_dir: PathBuf,
    timeout_secs: f64,
    poll_interval: f64,
}

/// Publish a complete, durable mailbox entry without replacing another
/// writer's receipt. A failed archive must never consume either original.
fn persist_json(path: &std::path::Path, value: &Value) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("缺少信箱目录"))?;
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    crate::olp::log::sync_dir(dir)?;
    if std::fs::read(path)? != bytes {
        return Err(std::io::Error::other("写入后核对失败"));
    }
    Ok(())
}

/// A verified consumed receipt is authoritative. If cleanup fails halfway,
/// restore the question without overwriting a new file. Pending readers also
/// consult the receipt, including after a crash between the two removals.
fn cleanup_pair(
    question: &std::path::Path,
    answer: &std::path::Path,
    payload: &Value,
    reply: &Value,
    remove: impl Fn(&std::path::Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for (path, expected) in [(question, payload), (answer, reply)] {
        let stored: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        if &stored != expected {
            return Err(std::io::Error::other("信箱内容已变化，保留原件"));
        }
    }
    remove(question)?;
    if let Err(err) = remove(answer) {
        if err.kind() != std::io::ErrorKind::NotFound {
            persist_json(question, payload).map_err(|restore| {
                std::io::Error::other(format!(
                    "清理回答失败 ({err})，恢复提问失败 ({restore})，请从 consumed 核对"
                ))
            })?;
            return Err(err);
        }
    }
    Ok(())
}

impl<'a> OlpMcpServer<'a> {
    pub fn new(root: &'a std::path::Path, timeout_secs: f64, poll_interval: f64) -> Self {
        let questions_dir = root.join("mcp").join("questions");
        let answers_dir = root.join("mcp").join("answers");
        let consumed_dir = root.join("mcp").join("consumed");
        for dir in [&questions_dir, &answers_dir, &consumed_dir] {
            let _ = std::fs::create_dir_all(dir);
        }
        Self {
            root,
            questions_dir,
            answers_dir,
            consumed_dir,
            timeout_secs,
            poll_interval,
        }
    }

    fn board_append(&self, text: &str) -> Result<(), String> {
        let board = self.root.join(BOARD_RELATIVE);
        let script = self.root.join("board_append.sh");
        if !script
            .try_exists()
            .map_err(|e| format!("检查审计转发钩子失败: {e}"))?
        {
            crate::olp::append::append_entry(&board, None, text.as_bytes().to_vec())
                .map_err(|(rc, why)| format!("MCP 审计写入失败 (rc={rc}): {why}"))?;
            return Ok(());
        }
        let forwarded = crate::olp::append::append_with_legacy_hook(&board, text, || {
            let mut cmd = Command::new("bash");
            cmd.arg(&script).arg(&board);
            let result = crate::olp::proc::run(cmd, Some(text.as_bytes()), Duration::from_secs(4));
            matches!(result, Ok(ref ran) if ran.code == Some(0))
        })
        .map_err(|e| format!("MCP 审计写入失败: {e}"))?;
        if !forwarded {
            return Err("MCP 审计已写入本地，转发失败或超时，请核对外环收件箱".to_string());
        }
        Ok(())
    }

    /// Where the unit's hub keeps an event log, a question and how it ended
    /// are also reported there (`olp remote question`), so the outer loop is
    /// told a question waits. A slow remote never holds up a committed reply.
    fn report(kind: &'static str, id: &str, question: &str) -> Option<std::thread::JoinHandle<()>> {
        if !crate::olp::client::log_mode() {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let mut cmd = Command::new(exe);
        cmd.args(["olp", "remote", "question", kind, id]);
        if !question.is_empty() {
            cmd.arg(question.trim_start_matches('-'));
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // In the background: the wait for the answer starts at once.
        Some(std::thread::spawn(move || {
            let _ = cmd.status();
        }))
    }

    fn audit(&self, kind: &str, detail: &str) -> Result<(), String> {
        let detail = detail.replace(['\r', '\n'], " ");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // RFC3339-ish local timestamp (UTC) without a chrono dependency.
        let days = now / 86_400;
        let secs_of_day = now % 86_400;
        let (year, month, day) = civil_from_days(days as i64);
        let entry = format!(
            "\n- {:04}-{:02}-{:02} {:02}:{:02}:{:02} {} {}: {}\n",
            year,
            month,
            day,
            secs_of_day / 3600,
            (secs_of_day % 3600) / 60,
            secs_of_day % 60,
            SIGNATURE,
            kind,
            detail
        );
        self.board_append(&entry)
    }

    pub fn ask_outer(&self, args: &Value) -> String {
        self.try_ask_outer(args, &mut Vec::new())
            .unwrap_or_else(|why| why)
    }

    fn try_ask_outer(&self, args: &Value, warnings: &mut Vec<String>) -> Result<String, String> {
        let started = Instant::now();
        let mut warn = |why: String| {
            eprintln!("olp-mcp: {why}");
            warnings.push(why);
        };
        let get = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let question = get("question");
        let context = get("context");
        let tried = get("tried");

        if tried.is_empty() {
            self.audit("refusal", "ask_outer rejected: empty tried")?;
            return Ok(TRIED_REFUSAL.into());
        }
        if ASK_STATE.with(|state| state.get()) >= ASK_QUOTA_PER_SLICE {
            self.audit(
                "refusal",
                &format!("ask_outer rejected: quota {ASK_QUOTA_PER_SLICE} exhausted"),
            )?;
            return Ok(QUOTA_REFUSAL.into());
        }
        if question.is_empty() {
            return Ok("拒绝:question 为空。".into());
        }

        let ask_id = short_uuid();
        let ts = timestamp_compact();
        let payload = json!({
            "id": ask_id, "ts": ts,
            "question": question, "context": context, "tried": tried,
        });
        let question_path = self.questions_dir.join(format!("{ts}-{ask_id}.json"));
        // Only a question that reached the mailbox counts against the quota
        // (retrospective #11): a failed delivery is reported at once instead
        // of waiting out the timeout for an answer nobody can give.
        if let Err(err) = persist_json(&question_path, &payload) {
            let mut why = format!(
                "投递失败:提问没能写进信箱({err}),本次不计入配额。请按黑板既有指导推进,或以 report_blocked 直通落板请求外环介入。"
            );
            if let Err(audit) = self.audit(
                "refusal",
                &format!(
                    "ask_outer delivery failed: {err} ({})",
                    question_path.display()
                ),
            ) {
                why.push_str(&format!(" 审计也失败了，{audit}"));
            }
            return Err(why);
        }
        ASK_STATE.with(|state| state.set(state.get() + 1));
        let detail_head: String = question.chars().take(200).collect();
        if let Err(e) = self.audit("ask", &format!("id={ask_id} question={detail_head}")) {
            warn(format!("提问 {ask_id} 已投递，{e}"));
        }
        let reported = Self::report("ask", &ask_id, &detail_head);
        // The question's end is reported after the question itself, and
        // on its own time: an answer that is already here is not held
        // back by a hub that is slow to take the report.
        let close = {
            let id = ask_id.clone();
            move |kind: &'static str| {
                let report = std::thread::spawn(move || {
                    if let Some(asked) = reported {
                        let _ = asked.join();
                    }
                    if let Some(closed) = Self::report(kind, &id, "") {
                        let _ = closed.join();
                    }
                });
                if let Ok(mut pending) = REPORTS.lock() {
                    pending.push(report);
                }
            }
        };

        let answer_path = self.answers_dir.join(format!("{ask_id}.json"));
        let deadline = (Instant::now() + Duration::from_secs_f64(self.timeout_secs))
            .min(started + Duration::from_secs_f64(ASK_TIMEOUT_CEILING_SECS));
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&answer_path) {
                if let Ok(answer) = serde_json::from_str::<Value>(&text) {
                    let Some(reply) = answer.get("answer").and_then(Value::as_str) else {
                        return Err(format!("回答 {ask_id} 格式错误，已保留问答原件"));
                    };
                    let reply = reply.to_string();
                    let archive = self.consumed_dir.join(format!("{ts}-{ask_id}.json"));
                    persist_json(&archive, &json!({"question": payload, "answer": answer}))
                        .map_err(|e| format!("问答 {ask_id} 归档失败，已保留原件: {e}"))?;
                    // Nothing after the receipt commit may turn this answer
                    // into a failed call. Report it even if a hook times out.
                    close("answer");
                    if let Err(e) =
                        cleanup_pair(&question_path, &answer_path, &payload, &answer, |path| {
                            std::fs::remove_file(path)
                        })
                    {
                        warn(format!("问答 {ask_id} 已归档，清理原件失败: {e}"));
                    }
                    if let Err(e) = self.audit(
                        "answer",
                        &format!("id={ask_id} answered ({} chars)", reply.chars().count()),
                    ) {
                        warn(format!("问答 {ask_id} 已归档，{e}"));
                    }
                    return Ok(reply);
                }
            }
            std::thread::sleep(Duration::from_secs_f64(self.poll_interval));
        }

        close("timeout");
        if let Err(e) = self.audit(
            "timeout",
            &format!("id={ask_id} no answer in {:.0}s", self.timeout_secs),
        ) {
            warn(format!("提问 {ask_id} 等待超时，{e}"));
        }
        Ok(format!(
            "{DEGRADED_GUIDANCE}\n(已等待 {:.0}s;问询 id: {ask_id})",
            self.timeout_secs
        ))
    }

    pub fn report_blocked(&self, args: &Value) -> String {
        self.try_report_blocked(args).unwrap_or_else(|why| why)
    }

    fn try_report_blocked(&self, args: &Value) -> Result<String, String> {
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let needs = args
            .get("needs")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if reason.is_empty() {
            return Ok("拒绝:reason 为空。".into());
        }
        let head: String = reason.chars().take(200).collect();
        let needs_head: String = needs.chars().take(200).collect();
        self.audit("blocked", &format!("reason={head} needs={needs_head}"))?;
        Ok("已直通落板(署名 MCP(ask_outer))，本地审计已写入 OUTER_LOOP_MCP.md。".into())
    }

    pub fn handle_request(&self, request: &Value, asks: &mut usize) -> Option<Value> {
        let method = request.get("method").and_then(Value::as_str)?;
        let id = request.get("id").cloned();

        let result = match method {
            "initialize" => json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            }),
            "initialized" | "notifications/initialized" => return None,
            "tools/list" => json!({"tools": tools_schema()}),
            "tools/call" => {
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let mut warnings = Vec::new();
                let text = match name {
                    "ask_outer" => self.try_ask_outer(&args, &mut warnings),
                    "report_blocked" => self.try_report_blocked(&args),
                    other => {
                        return Some(json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": -32602,
                                      "message": format!("unknown tool: {other:?} (surface is exactly two tools)")},
                        }));
                    }
                };
                let is_error = text.is_err();
                let text = text.unwrap_or_else(|why| why);
                ASK_STATE.with(|state| *asks = state.get());
                let mut result =
                    json!({"content": [{"type": "text", "text": text}], "isError": is_error});
                if !warnings.is_empty() {
                    result["_meta"] = json!({"octoloop/warnings": warnings});
                }
                return Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            "ping" => json!({}),
            _ if id.is_none() => return None,
            _ => {
                return Some(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("method not found: {method}")},
                }));
            }
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

thread_local! {
    static ASK_STATE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ID_SEQ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn tools_schema() -> Value {
    json!([
        {
            "name": "ask_outer",
            "description": "Ask the outer loop a question and wait (<=50s) for the answer via the mailbox. Quota: 3 per slice; `tried` is mandatory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "The question for the outer loop"},
                    "context": {"type": "string", "description": "Where you are stuck / relevant state"},
                    "tried": {"type": "string", "description": "What you already tried (must be non-empty)"},
                },
                "required": ["question", "context", "tried"],
            },
        },
        {
            "name": "report_blocked",
            "description": "Report a blocker straight to the outer-loop board (no mailbox round-trip).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": {"type": "string", "description": "Why you are blocked"},
                    "needs": {"type": "string", "description": "What you need to unblock"},
                },
                "required": ["reason", "needs"],
            },
        },
    ])
}

fn short_uuid() -> String {
    // 12 hex chars from OS entropy — no uuid crate.
    let bytes = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let mixed = bytes.wrapping_mul(0x9E3779B97F4A7C15) ^ pid.rotate_left(32);
    // Its own sequence: ids must not consume the ask quota.
    let counter = ID_SEQ.with(|s| {
        let v = s.get() + 1;
        s.set(v);
        v as u64
    });
    let value = mixed ^ counter.wrapping_mul(0xBF58476D1CE4E5B9);
    format!("{value:012x}")
}

fn timestamp_compact() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = now / 86_400;
    let secs = now % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        y,
        m,
        d,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Days-since-epoch → (y, m, d). Howard Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_cleanup_failure_restores_the_question_without_overwriting_files() {
        let dir = tempfile::tempdir().unwrap();
        let q = dir.path().join("question.json");
        let a = dir.path().join("answer.json");
        let payload = json!({"question":"help"});
        let reply = json!({"answer":"ok"});
        persist_json(&q, &payload).unwrap();
        persist_json(&a, &reply).unwrap();
        for replacement in [None, Some(json!({"question":"new"}))] {
            let err = cleanup_pair(&q, &a, &payload, &reply, |path| {
                if path == a {
                    if let Some(new) = &replacement {
                        persist_json(&q, new)?;
                    }
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                std::fs::remove_file(path)
            })
            .unwrap_err();
            if replacement.is_some() {
                assert!(err.to_string().contains("恢复提问失败"));
            }
            assert_eq!(
                serde_json::from_slice::<Value>(&std::fs::read(&q).unwrap()).unwrap(),
                replacement.as_ref().unwrap_or(&payload).clone()
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&std::fs::read(&a).unwrap()).unwrap(),
                reply
            );
        }
    }
}
