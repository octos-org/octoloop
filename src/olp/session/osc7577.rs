//! Optional Program Resume Protocol. Nothing runs in Drop: a hangup,
//! service replacement, unexpected exit or vanished pty must not clear.
use crate::olp::{dashboard::base64_encode, repo, unit};
use rustix::{
    process::getpgrp,
    termios::{LocalModes, tcgetattr, tcgetpgrp},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{IsTerminal, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

static TOKEN: OnceLock<String> = OnceLock::new();
const MAX_REPORT: usize = 2048;

fn valid_token(s: &str) -> bool {
    (22..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Only called at the CLI boundary before removing the environment
/// variable. Never pass the credential to any program or subprocess.
pub(crate) fn capture() {
    if let Ok(raw) = std::env::var("OSC7577_TOKEN") {
        if valid_token(&raw) {
            let _ = TOKEN.set(raw);
        }
    }
}

fn command(exe: &Path, cwd: &Path, id: &str) -> Option<String> {
    if !exe.is_absolute() || !cwd.is_absolute() || !unit::is_uuid(id) {
        return None;
    }
    let encode = |p: &Path| {
        let s = p.to_str()?;
        (!s.chars().any(char::is_control)).then(|| base64_encode(s.as_bytes()))
    };
    Some(format!(
        "argv={},{},{}:cwd={}",
        encode(exe)?,
        base64_encode(b"resume"),
        base64_encode(id.as_bytes()),
        encode(cwd)?
    ))
}

fn frame(pid: u32, seconds: u64, fields: &str, token: &str) -> Option<String> {
    let body = format!("pid={pid}:time={seconds}:{fields}");
    let mac = Sha256::new()
        .chain_update(body.as_bytes())
        .chain_update(b":")
        .chain_update(token.as_bytes())
        .finalize();
    let report = format!("\x1b]7577;{body}:mac={mac:x}\x1b\\");
    (report.len() <= MAX_REPORT).then_some(report)
}

/// Open the controlling terminal while the wrapper still owns the foreground.
/// A closed terminal does not authorize retiring a healthy saved session.
pub(super) struct Report {
    tty: File,
    fields: String,
    sent: bool,
}

impl Report {
    pub fn prepare(enabled: bool, cwd: &Path, id: &str) -> Option<Self> {
        if !enabled
            || TOKEN.get().is_none()
            || !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
        {
            return None;
        }
        let candidate = repo::self_exe();
        let path = Path::new(&candidate);
        let real = path.canonicalize().ok()?;
        if path.file_name()? != "octoloop"
            || real != std::env::current_exe().ok()?.canonicalize().ok()?
            || path.starts_with(cwd)
            || real.starts_with(cwd)
            || real.metadata().ok()?.mode() & 0o022 != 0
        {
            return None;
        }
        let fields = command(path, cwd, id)?;
        let tty = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open("/dev/tty")
            .ok()?;
        if tcgetpgrp(&tty).ok()? != getpgrp() {
            return None;
        }
        Some(Self {
            tty,
            fields,
            sent: false,
        })
    }

    fn live(&self) -> bool {
        self.tty.is_terminal() && tcgetpgrp(&self.tty).is_ok()
    }
    fn write(&mut self, clear: bool) -> Option<()> {
        let flags = tcgetattr(&self.tty).ok()?.local_modes;
        if flags.contains(LocalModes::TOSTOP) && tcgetpgrp(&self.tty).ok()? != getpgrp() {
            return None;
        }
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let fields = if clear { "clear=1" } else { &self.fields };
        let sequence = frame(std::process::id(), seconds, fields, TOKEN.get()?)?;
        // One bounded write to avoid interleaving with provider output.
        (self.tty.write(sequence.as_bytes()).ok()? == sequence.len()).then_some(())
    }
    pub fn started(report: &mut Option<Self>) {
        if let Some(r) = report {
            r.sent = r.write(false).is_some();
            if !r.sent {
                eprintln!("octoloop: 无法发送终端恢复登记，仍可手动核对会话");
            }
        }
    }
    pub fn connected(report: &Option<Self>) -> bool {
        report.as_ref().is_none_or(Self::live)
    }
    pub fn clear(report: &mut Option<Self>) {
        if let Some(r) = report {
            if r.sent && r.live() {
                let _ = r.write(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rex_vectors_match_the_published_signatures_and_control_limits() {
        let token = "dummy-token-replace-me";
        assert!(valid_token(token));
        for invalid in ["", "short", "invalid-signature token!", &"x".repeat(65)] {
            assert!(!valid_token(invalid));
        }
        let bytes = frame(74877, 1795543200, "clear=1", token).unwrap();
        assert_eq!(
            bytes,
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
        let bytes = frame(
            74877,
            1795543200,
            "argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==",
            token,
        )
        .unwrap();
        assert!(bytes.ends_with(
            "mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        ));
        assert!(frame(1, 2, &"x".repeat(MAX_REPORT), token).is_none());
        let id = "12345678-1234-4321-abcd-112233445566";
        for p in ["relative", "/bad\npath", "/bad\u{0090}"] {
            assert!(command(Path::new("/bin/octoloop"), Path::new(p), id).is_none());
        }
    }
}
