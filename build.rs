use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then_some(())?;
    Some(String::from_utf8(out.stdout).ok()?.trim().into())
}

fn short_hash(value: &str) -> Option<&str> {
    (matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| &value[..12])
}

fn revision() -> Option<String> {
    // Cargo unpacks a registry crate without .git. Never capture an unrelated
    // parent repository (including the source tree during cargo package).
    if Path::new(".cargo_vcs_info.json").is_file() {
        println!("cargo:rerun-if-changed=.cargo_vcs_info.json");
        let bytes = std::fs::read(".cargo_vcs_info.json").ok()?;
        let info: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let sha = short_hash(info.get("git")?.get("sha1")?.as_str()?)?;
        return Some(sha.to_owned());
    }
    if !Path::new(".git").exists() {
        return None;
    }
    // Resolve .git files in linked worktrees as well as ordinary checkouts.
    for name in ["HEAD", "packed-refs", "refs/heads"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            if Path::new(&path).exists() && !path.contains(['\r', '\n']) {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }
    let info = git(&["log", "-1", "--format=%H%n%cs"])?;
    let (sha, date) = info.split_once('\n')?;
    let hash = short_hash(sha)?;
    if date.len() == 10 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        Some(format!("{hash} {date}"))
    } else {
        Some(hash.to_owned())
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let suffix = revision().map(|s| format!(" ({s})")).unwrap_or_default();
    println!("cargo:rustc-env=OCTOLOOP_REVISION_SUFFIX={suffix}");
}
