//! Only system-installed tools may resolve identities used for trust decisions.
use super::ops::{self, Fault, Result, fail};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn tool(name: &str) -> Command {
    let path = Path::new("/usr/bin").join(name);
    #[cfg(target_os = "linux")]
    let path = if matches!(path.try_exists(), Ok(false)) {
        Path::new("/run/current-system/sw/bin").join(name)
    } else {
        path
    };
    let mut cmd = Command::new(path);
    let system_path = if cfg!(target_os = "linux") {
        "/usr/bin:/bin:/run/current-system/sw/bin"
    } else {
        "/usr/bin:/bin"
    };
    cmd.env_clear().env("PATH", system_path).env("LC_ALL", "C");
    cmd
}

pub(super) fn git() -> Command {
    let mut cmd = tool("git");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

/// A Hub can use repository credentials and its SSH agent. Apply the same
/// Git configuration to the approval challenge, the push and its readback.
pub(super) fn hub_git() -> Command {
    let mut cmd = git();
    for key in ["HOME", "SSH_AUTH_SOCK"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

pub(super) fn ssh_keygen() -> Command {
    tool("ssh-keygen")
}

/// One URL, including Git's trailing newline for compatibility with
/// previously signed challenges. Never include a credential URL in errors.
fn address(mut cmd: Command, repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    cmd.arg("--git-dir").arg(repo).args(args);
    let out = super::proc::run_with_cap(cmd, None, Duration::from_secs(8), 8192)
        .map_err(|_| Fault(5, "无法核对系统 Git 远程地址或已超时".into()))?;
    if out.code != Some(0)
        || out.truncated
        || !out
            .stdout
            .strip_suffix(b"\n")
            .is_some_and(|url| !url.is_empty() && !url.iter().any(u8::is_ascii_control))
    {
        return fail(5, "发布必须绑定唯一有效的远程地址");
    }
    Ok(out.stdout)
}

pub(super) fn push_url(repo: &Path, remote: &str) -> Result<Vec<u8>> {
    address(
        hub_git(),
        repo,
        &["remote", "get-url", "--push", "--all", remote],
    )
}

/// ls-remote normally reads the fetch URL. If it differs, give just this
/// child a private remote pointing to the signed push URL. Check the result
/// locally first: even an already expanded URL can match another insteadOf.
pub(super) struct Readback {
    pub name: String,
    override_url: Option<OsString>,
}

impl Readback {
    pub fn checked(repo: &Path, remote: &str, signed: &[u8]) -> Result<Self> {
        let mut target = Self {
            name: remote.into(),
            override_url: None,
        };
        let resolve = |t: &Self| address(t.git(), repo, &["ls-remote", "--get-url", &t.name]);
        if resolve(&target)? != signed {
            target.name = format!("olp-check-{}", ops::uuid()?);
            let url = signed
                .strip_suffix(b"\n")
                .ok_or_else(|| Fault(5, "无效的推送地址".into()))?;
            target.override_url = Some(std::ffi::OsStr::from_bytes(url).to_owned());
            if resolve(&target)? != signed {
                return fail(5, "远程回读地址与签批推送地址不一致");
            }
        }
        // Recheck the named push destination after offline signature
        // verification and readback setup, immediately before publication.
        if push_url(repo, remote)? != signed {
            return fail(5, "核对期间推送地址已变化，请重新签批");
        }
        Ok(target)
    }

    pub fn git(&self) -> Command {
        let mut cmd = hub_git();
        if let Some(url) = &self.override_url {
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", format!("remote.{}.url", self.name))
                .env("GIT_CONFIG_VALUE_0", url);
        }
        cmd
    }
}
