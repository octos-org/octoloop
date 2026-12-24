//! Octos UI Protocol over a private stdio socket. A terminal notification
//! is a hint to reopen and verify the persisted history, never a receipt.
use super::{Provider, digest};
use crate::olp::{
    ops::{self, Fault, Result, fail},
    proc::guard::Group,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufRead, BufReader, ErrorKind, Write},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const MAX_FRAME: usize = 16 * 1024 * 1024;
const FEATURES: [&str; 4] = [
    "session.workspace_cwd.v1",
    "state.session_hydrate.v1",
    "permission.profile.v1",
    "user_question.v1",
];

fn uncertain() -> Fault {
    Fault(
        5,
        "Octos 回合或会话历史无法核对，需人工检查，禁止自动重放".into(),
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub id: String,
    prompt_sha256: String,
}

impl Pending {
    pub fn new(prompt: &str) -> Result<Self> {
        Ok(Self {
            id: ops::uuid()?,
            prompt_sha256: ops::digest(prompt.as_bytes()),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    id: String,
    history_sha256: String,
}

pub(super) struct Server {
    group: Option<Group>,
    child: Child,
    io: BufReader<UnixStream>,
    deadline: Instant,
    session_id: String,
}

pub(super) struct Launch<'a> {
    pub executable: &'a Path,
    pub data: &'a Path,
    pub home: &'a Path,
    pub cwd: &'a Path,
    pub profile: Provider,
    pub session: &'a str,
    pub write: bool,
    pub timeout: Duration,
    pub lock: &'a File,
}

impl Launch<'_> {
    pub fn open(&self) -> Result<Server> {
        let profile = self.profile.name();
        let (ours, peer) = UnixStream::pair()?;
        // Darwin rejects setsockopt after the peer exits, even with an
        // unread terminal or approval frame queued. Arm reads before spawn
        // and use the absolute deadline while draining buffered frames.
        ours.set_read_timeout(Some(Duration::from_millis(250)))?;
        let mut group = Group::start(self.lock)?;
        let mut cmd = Command::new(self.executable);
        cmd.current_dir(self.cwd)
            .env_clear()
            .env("HOME", self.home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/run/current-system/sw/bin")
            .env("LANG", "C.UTF-8")
            .env("OCTOS_NO_MODEL_DOWNLOAD", "1")
            .args(["serve", "--stdio", "--solo", "--no-network", "--data-dir"])
            .arg(self.data)
            .arg("--config")
            .arg(self.data.join("config.json"))
            .arg("--cwd")
            .arg(self.cwd)
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .stderr(Stdio::null());
        // Existing rc.1 EdgePod profiles use a non-secret local sentinel.
        // Never forward the operator's environment or arbitrary key names.
        if std::env::var("EDGEPOD_LOCAL_INFERENCE").as_deref() == Ok("local-endpoint-no-auth") {
            cmd.env("EDGEPOD_LOCAL_INFERENCE", "local-endpoint-no-auth");
        }
        group.attach(&mut cmd)?;
        let mut server = Server {
            group: Some(group),
            child: cmd.spawn()?,
            io: BufReader::new(ours),
            deadline: Instant::now() + self.timeout,
            session_id: format!("{profile}:local:{}", self.session),
        };
        drop(cmd);
        let hello = server.call("client_hello", json!({"supported_features":FEATURES}))?;
        let features = hello["capabilities"]["supported_features"].as_array();
        if hello["type"] != "server_hello"
            || hello["transport"] != "stdio"
            || FEATURES
                .iter()
                .any(|f| features.is_none_or(|a| !a.iter().any(|v| v == *f)))
        {
            return fail(5, "Octos 未提供需要的 stdio、会话或权限能力");
        }
        let sid = server.session_id.clone();
        let opened = server.call(
            "session/open",
            json!({"session_id":sid,"profile_id":profile,"cwd":self.cwd}),
        )?;
        let binding = &opened["opened"];
        if binding["session_id"] != sid
            || binding["active_profile_id"] != profile
            || binding["workspace_root"] != json!(self.cwd)
        {
            return fail(5, "Octos 的会话、模型配置或工作目录不匹配");
        }
        let mode = if self.write {
            "workspace_write"
        } else {
            "read_only"
        };
        let update = json!({"mode":mode,"network":"deny"});
        let response = server.call(
            "permission/profile/set",
            json!({"session_id":sid,"update":update}),
        )?;
        if response["session_id"] != sid
            || response["current"]["mode"] != mode
            || response["current"]["network"] != "deny"
        {
            return fail(5, "Octos 未确认受限工作区权限");
        }
        Ok(server)
    }
}

impl Server {
    fn remaining(&mut self) -> Result<Duration> {
        if self.group.as_mut().is_none_or(|g| !g.alive()) {
            return fail(5, "Octos 进程组守护已中断");
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Fault(4, "Octos 等待超时".into()))
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = Vec::new();
        loop {
            self.remaining()?;
            let chunk = match self.io.fill_buf() {
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok([]) => return fail(4, "Octos stdio 已关闭，请检查服务版本、独占数据目录和配置"),
                Ok(bytes) => bytes,
            };
            let end = chunk.iter().position(|b| *b == b'\n');
            let count = end.unwrap_or(chunk.len());
            if line.len() + count > MAX_FRAME {
                return fail(5, "Octos 响应超出单帧限制");
            }
            line.extend_from_slice(&chunk[..count]);
            self.io.consume(count + usize::from(end.is_some()));
            if end.is_some() {
                self.remaining()?;
                break;
            }
        }
        let msg: Value = serde_json::from_slice(&line).map_err(|_| uncertain())?;
        if msg["jsonrpc"] != "2.0" {
            return Err(uncertain());
        }
        let method = msg["method"].as_str();
        if matches!(
            method,
            Some("approval/requested" | "user_question/requested")
        ) {
            return fail(5, "Octos 请求人工批准或回答，已暂停");
        }
        if method.is_some() && msg.get("id").is_some() {
            return Err(uncertain());
        }
        Ok(msg)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let mut bytes = serde_json::to_vec(
            &json!({"jsonrpc":"2.0","id":method,"method":method,"params":params}),
        )?;
        bytes.push(b'\n');
        let mut tail = bytes.as_slice();
        while !tail.is_empty() {
            let left = self.remaining()?;
            let tx = self.io.get_mut();
            tx.set_write_timeout(Some(left.min(Duration::from_secs(5))))?;
            let n = tx.write(tail)?;
            if n == 0 {
                return Err(uncertain());
            }
            tail = &tail[n..];
        }
        loop {
            let mut message = self.read()?;
            if message.get("id").is_none() {
                continue;
            }
            if message["id"] != method
                || message.get("error").is_some()
                || !message["result"].is_object()
            {
                // Error text can contain provider credentials or tool input.
                return fail(5, format!("Octos {method} 失败，请核对本地配置或会话状态"));
            }
            return Ok(message["result"].take());
        }
    }

    pub fn hydrate(
        &mut self,
        prior: &[Stamp],
        pending: Option<&Pending>,
    ) -> Result<Option<(Stamp, String)>> {
        let h = self.call(
            "session/hydrate",
            json!({"session_id":self.session_id,
            "include":["messages","turns","pending_approvals"]}),
        )?;
        if h["session_id"] != self.session_id
            || h["pending_approvals"] != json!([])
            || h["pending_questions"] != json!([])
            || !h["message_cursor"].is_null()
            || h["router_failovers"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            return Err(uncertain());
        }
        verify(&h, prior, pending)
    }

    pub fn start(&mut self, pending: &Pending, prompt: &str) -> Result<()> {
        if ops::digest(prompt.as_bytes()) != pending.prompt_sha256 {
            return Err(uncertain());
        }
        let result = self.call(
            "turn/start",
            json!({"session_id":self.session_id,"turn_id":pending.id,
            "input":[{"kind":"text","text":prompt}]}),
        )?;
        if result["accepted"] != true {
            return Err(uncertain());
        }
        loop {
            let event = self.read()?;
            let p = &event["params"];
            let outcome = match event["method"].as_str() {
                Some("projection/envelope") if p["payload"]["type"] == "turn_terminal" => {
                    p["payload"]["data"]["outcome"] == "completed"
                }
                Some("turn/completed") => true,
                Some("turn/error" | "turn/interrupted" | "turn/cancelled") => false,
                _ => continue,
            };
            if !outcome || p["session_id"] != self.session_id || p["turn_id"] != pending.id {
                return Err(uncertain());
            }
            return Ok(());
        }
    }
}

/// A fresh Octos process can authoritatively replay the durable messages.
/// On 2.1 the original connection may return the pre-turn projection even
/// after turn_terminal. Never infer success from exit status or deltas.
fn verify(
    h: &Value,
    prior: &[Stamp],
    pending: Option<&Pending>,
) -> Result<Option<(Stamp, String)>> {
    let turns = h["turns"].as_array().ok_or_else(uncertain)?;
    let messages = h["messages"].as_array().ok_or_else(uncertain)?;
    if turns.len() != prior.len() + usize::from(pending.is_some()) {
        return Err(uncertain());
    }
    let mut offset = 0;
    let mut result = None;
    for (i, turn) in turns.iter().enumerate() {
        let id = prior
            .get(i)
            .map(|s| &s.id)
            .or_else(|| pending.map(|p| &p.id))
            .ok_or_else(uncertain)?;
        if turn["turn_id"] != *id
            || turn["state"] != "completed"
            || turn["completed_at_durable"] != true
        {
            return Err(uncertain());
        }
        let start = offset;
        while let Some(m) = messages.get(offset) {
            if m.get("turn_id").unwrap_or(&m["thread_id"]) != id {
                break;
            }
            offset += 1;
        }
        let slice = &messages[start..offset];
        let first = slice.first().ok_or_else(uncertain)?;
        let last = slice.last().ok_or_else(uncertain)?;
        if first["role"] != "user"
            || last["role"] != "assistant"
            || !last["tool_calls"].is_null()
            || slice.iter().skip(1).any(|m| m["role"] == "user")
        {
            return Err(uncertain());
        }
        let history_sha256 = digest(&slice)?;
        if let Some(stamp) = prior.get(i) {
            if stamp.history_sha256 != history_sha256 {
                return Err(uncertain());
            }
        } else {
            let input = first["content"].as_str().ok_or_else(uncertain)?;
            if pending.is_none_or(|p| p.prompt_sha256 != ops::digest(input.as_bytes())) {
                return Err(uncertain());
            }
            let reply = last["content"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 32 * 1024)
                .ok_or_else(uncertain)?;
            result = Some((
                Stamp {
                    id: id.clone(),
                    history_sha256,
                },
                reply.into(),
            ));
        }
    }
    if offset != messages.len() {
        return Err(uncertain());
    }
    Ok(result)
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.io.get_ref().shutdown(Shutdown::Write);
        // Allow Octos to flush the ledger and unlock its data directory.
        let end = Instant::now() + Duration::from_secs(2);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(self.group.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
