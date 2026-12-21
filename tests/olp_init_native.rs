#![cfg(unix)]

//! Contract tests for `octoscode olp init` and `olp skill install` in Rust
//! (SDD spec: `specs/task-olp-init-rust.spec.md`): the same scaffold and
//! the same thin card as the scripts they replace.

#[path = "support/olp_env.rs"]
mod olp_env;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_octoloop");

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn olp(home: &Path, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    Command::new(BIN)
        .arg("olp")
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("OCTOSCODE_OLP_BUNDLE", home.join("bundle"))
        .envs(envs.iter().copied())
        .output()
        .unwrap()
}

/// Scenario: Rust 版 init 铺设脚手架,重跑不改动任何已有内容
#[test]
fn native_init_lays_the_scaffold_once() {
    let dir = tempfile::tempdir().unwrap();
    let (home, project) = (dir.path().join("home"), dir.path().join("proj"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&project)
            .status()
            .unwrap()
            .success()
    );
    // A .gitignore whose last line has no newline: nothing may glue onto it.
    std::fs::write(project.join(".gitignore"), "target").unwrap();

    let out = olp(
        &home,
        dir.path(),
        &["init", "proj"],
        &[("OLP_INIT_LANG", "zh")],
    );
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(!stdout(&out).contains("npm install"));
    assert!(stdout(&out).contains("octoloop board inbox"));
    let read = |rel: &str| std::fs::read_to_string(project.join(rel)).unwrap();
    assert!(read(".octos/loop.md").contains("维护循环"));
    assert!(read(".octos/OUTER_LOOP_REVIEW.md").contains("\nACK(done): octoloop init"));
    assert_eq!(
        read("AGENTS.md"),
        std::fs::read_to_string(repo_root().join("docs/OCTOLOOP_AGENTS.zh-CN.md")).unwrap()
    );
    let ignore = read(".gitignore");
    assert!(ignore.starts_with("target\n"), "{ignore}");
    for line in [
        ".octos/OUTER_LOOP_REVIEW.md",
        ".octos/EVOLUTION.md",
        ".octos/UNIT_BOARD.md",
    ] {
        assert_eq!(
            ignore.lines().filter(|l| l.trim() == line).count(),
            1,
            "{line} once, on its own line:\n{ignore}"
        );
    }
    for (helper, subcmd) in [
        ("watch-board.sh", "board watch"),
        ("board-append.sh", "board append"),
    ] {
        let path = home.join(".octos/outer").join(helper);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains(&format!("exec octoloop {subcmd}")),
            "{helper} delegates to Rust CLI: {body}"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(path.metadata().unwrap().permissions().mode() & 0o111, 0);
    }

    // Again, after the user changed things: nothing is overwritten or added.
    std::fs::write(project.join("AGENTS.md"), "我自己的卡\n").unwrap();
    std::fs::write(project.join(".octos/loop.md"), "我自己的循环\n").unwrap();
    let before = read(".gitignore");
    let out = olp(&home, &project, &["init"], &[]);
    assert!(matches!(out.status.code(), Some(0) | Some(2)));
    assert_eq!(read("AGENTS.md"), "我自己的卡\n");
    assert_eq!(read(".octos/loop.md"), "我自己的循环\n");
    assert_eq!(read(".gitignore"), before);
    assert!(stdout(&out).contains("已存在,跳过"), "{}", stdout(&out));

    let out = olp(&home, dir.path(), &["init", "no-such-dir"], &[]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn new_projects_and_bundled_unit_hosts_preserve_the_original_delivery_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let check = |card: &str| {
        for rule in [
            "octoloop remote inbox",
            "attempt_seq",
            "pickup_only",
            "snoozed",
            "manual_review",
            "OLP_DENY_AGENTS",
            "GO_ONCE",
        ] {
            assert!(card.contains(rule), "missing {rule}");
        }
        for command in ["octoloop remote ack ", "octoloop repo push "] {
            assert!(
                card.lines()
                    .any(|line| line.contains(command) && line.contains("--attempt-seq")),
                "unscoped example for {command}"
            );
        }
    };
    for lang in ["en", "zh"] {
        let project = dir.path().join(lang);
        std::fs::create_dir(&project).unwrap();
        let out = olp(&home, &project, &["init"], &[("OLP_INIT_LANG", lang)]);
        assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
        let card = std::fs::read_to_string(project.join("AGENTS.md")).unwrap();
        assert!(card.contains("claimed --attempt-seq"));
        check(&card);
    }
    let installed = olp(&home, dir.path(), &["skill", "install", "--home-only"], &[]);
    assert!(installed.status.success(), "{}", stderr(&installed));
    let record = std::fs::read_to_string(home.join(".octos/outer/octoscode-home")).unwrap();
    let skill = Path::new(record.trim()).join("skills/octoloop/AGENTS.md");
    check(&std::fs::read_to_string(skill).unwrap());
}

/// Scenario: 安装卡只依赖 Rust 二进制和规程目录
#[test]
fn native_skill_card_uses_the_bundled_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let native = olp(&home, dir.path(), &["skill", "install", "--print"], &[]);
    assert!(native.status.success(), "{}", stderr(&native));
    assert!(!stdout(&native).contains("scripts/olp-"));
    assert!(stdout(&native).contains("octoloop skill install --home-only"));
    assert!(
        stdout(&native).contains("name: octoloop"),
        "{}",
        stdout(&native)
    );
    assert!(!home.join(".octos").exists(), "--print writes nothing");

    // Installed to a file an agent reads; a foreign file is not overwritten.
    let target = dir.path().join("agent/SKILL.md");
    let to = target.to_str().unwrap();
    let out = olp(&home, dir.path(), &["skill", "install", "--to", to], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), stdout(&native));
    let recorded = std::fs::read_to_string(home.join(".octos/outer/octoscode-home")).unwrap();
    assert!(recorded.trim().ends_with("/current"), "{recorded}");
    assert!(
        Path::new(recorded.trim())
            .join("skills/octoloop/AGENTS.md")
            .is_file()
    );

    std::fs::write(&target, "别人写的文件\n").unwrap();
    let out = olp(&home, dir.path(), &["skill", "install", "--to", to], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "别人写的文件\n");
    let out = olp(
        &home,
        dir.path(),
        &["skill", "install", "--to", to, "--force"],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(format!("{to}.bak")).unwrap(),
        "别人写的文件\n"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), stdout(&native));
}

#[test]
fn doctor_identifies_installed_script_remnants_without_running_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let skill = home.join(".claude/skills/octoloop/SKILL.md");
    let helper = home.join(".octos/outer/watch-board.sh");
    for p in [&skill, &helper] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            p,
            "touch unexpectedly-ran\nexec scripts/olp-watch-board.sh\n",
        )
        .unwrap();
    }
    let out = olp(&home, dir.path(), &["doctor", "--json"], &[]);
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let legacy: Vec<_> = result["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "legacy" && c["status"] == "warn")
        .collect();
    assert_eq!(legacy.len(), 2, "{result}");
    assert!(!dir.path().join("unexpectedly-ran").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn doctor_does_not_depend_on_global_ps_or_lsof() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    for name in ["ps", "lsof"] {
        let path = dir.path().join(name);
        std::fs::write(&path, "#!/bin/sh\ntouch process-list-ran\nexit 77\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", dir.path().display());
    let out = olp(
        dir.path(),
        dir.path(),
        &["doctor", "--json"],
        &[("PATH", &path)],
    );
    assert!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok(),
        "{out:?}"
    );
    assert!(!dir.path().join("process-list-ran").exists());
}
