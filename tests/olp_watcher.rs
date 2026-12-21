#![cfg(unix)]

//! Only test-owned children and private watch registries are used here.
#[path = "support/olp_env.rs"]
mod olp_env;

use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn cmd(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_octoloop"));
    command
        .current_dir(root)
        .env("HOME", root)
        .env("OLP_WATCH_DIR", root.join("leases"))
        .env("OLP_ACTOR_KIND", "none")
        .stdin(Stdio::null());
    command
}

fn ctl(root: &Path, args: &[&str], code: i32) -> Value {
    let out = cmd(root)
        .arg("watch")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("private-token"));
    serde_json::from_str(&text).unwrap()
}

struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Owned {
    fn watch(root: &Path, session: &str, interval: &str) -> Self {
        Self(
            cmd(root)
                .args([
                    "board",
                    "watch",
                    "board.md",
                    "private-token",
                    "--interval",
                    interval,
                    "--timeout",
                    "30",
                    "--session",
                    session,
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    fn id(&mut self, root: &Path, session: &str) -> String {
        let start = Instant::now();
        loop {
            let list = ctl(root, &["list", "--session", session], 0);
            if list["count"] == 1 {
                let entry = &list["watchers"][0];
                assert_eq!(entry["pid"], self.0.id());
                assert_eq!(entry["session"], session);
                return entry["id"].as_str().unwrap().to_string();
            }
            assert!(
                start.elapsed() < Duration::from_secs(10) && self.0.try_wait().unwrap().is_none(),
                "{list}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn exits(&mut self, code: i32) {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert_eq!(status.code(), Some(code));
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "watcher remained alive"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn watchers_are_deduplicated_per_session_and_stop_cooperatively() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(ctl(root, &["list"], 0)["count"], 0);
    assert!(!root.join("leases").exists());
    let mut one = Owned::watch(root, "alpha", "60");
    let first = one.id(root, "alpha");
    // The polling cadence does not create a distinct subscription.
    Owned::watch(root, "alpha", "1").exits(75);
    let mut other = Owned::watch(root, "beta", "0");
    let second = other.id(root, "beta");
    assert_ne!(first, second);
    assert_eq!(ctl(root, &["list"], 0)["count"], 2);
    assert_eq!(ctl(root, &["status", &first], 0)["kind"], "board");
    assert_eq!(ctl(root, &["stop", &first], 0)["stopping"], true);
    one.exits(0);
    assert_eq!(ctl(root, &["status", &first], 1)["running"], false);
    assert!(other.0.try_wait().unwrap().is_none());
    // The board did not exist when this session was armed.
    let mut f = std::fs::File::create(root.join("board.md")).unwrap();
    writeln!(f, "private-token").unwrap();
    other.exits(0);
    let mut output = String::new();
    use std::io::Read;
    other
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(output.contains("BOARD-SIGNAL"));
    assert_eq!(ctl(root, &["list"], 0)["count"], 0);
}

#[test]
fn a_crashed_listener_does_not_block_or_stop_its_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut first = Owned::watch(root, "restart", "60");
    let old_id = first.id(root, "restart");
    first.0.kill().unwrap();
    first.0.wait().unwrap();
    assert_eq!(ctl(root, &["list"], 0)["count"], 0);
    let mut next = Owned::watch(root, "restart", "60");
    let new_id = next.id(root, "restart");
    assert_ne!(old_id, new_id);
    assert_eq!(ctl(root, &["stop", &old_id], 1)["running"], false);
    assert_eq!(ctl(root, &["status", &new_id], 0)["stopping"], false);
    ctl(root, &["stop", &new_id], 0);
    next.exits(0);
    assert_eq!(
        std::fs::read_dir(root.join("leases")).unwrap().count(),
        1,
        "only the catalog lock remains"
    );
}

#[test]
fn invalid_watcher_session_is_usage_error_before_registration() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join("board.md"), "").unwrap();
    for name in ["  ", "bad\nsession", &"a".repeat(129)] {
        let out = cmd(root)
            .args([
                "board",
                "watch",
                "board.md",
                "token",
                "--session",
                name,
                "--timeout",
                "1",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{:?}", out);
    }
    assert!(!root.join("leases").exists());
}

#[test]
fn status_counts_only_live_watchers_for_the_requested_log() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["one", "two"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let count = |log: &str| {
        let out = cmd(root)
            .args(["log", "status", log, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["local_watchers"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(count("one"), 0);
    assert!(!root.join("leases").exists());
    std::fs::create_dir(root.join("leases")).unwrap();
    assert_eq!(ctl(root, &["list"], 0)["count"], 0);
    assert!(!root.join("leases/index.lock").exists());
    let mut child = Owned(
        cmd(root)
            .args([
                "relay",
                "watch",
                "--log",
                "one",
                "--notify",
                "true",
                "--interval",
                "60",
            ])
            .env("OLP_WATCH_SESSION", "check")
            .spawn()
            .unwrap(),
    );
    let id = child.id(root, "check");
    assert_eq!(count("one"), 1);
    assert_eq!(count("two"), 0);
    ctl(root, &["stop", &id], 0);
    child.exits(0);
    assert_eq!(count("one"), 0);
    for dir in ["one", "two"] {
        assert_eq!(std::fs::read_dir(root.join(dir)).unwrap().count(), 0);
    }
}
