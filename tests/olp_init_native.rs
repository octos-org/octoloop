#![cfg(unix)]

//! Contract tests for native project setup and skill installation.
//! Local contract: `.spec/task-olp-init-rust.spec.md`.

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
fn shared_skill_installs_pinned_guides_without_touching_other_clients() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let skill = home.join(".agents/skills/octoloop");
    let claude = home.join(".claude/skills/octoloop/SKILL.md");
    let old = home.join(".octos/outer/octoscode-home");
    for path in [&claude, &old] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "other installation\n").unwrap();
    }
    let install = || olp(&home, dir.path(), &["skill", "install", "--agents"], &[]);
    let first = install();
    assert!(first.status.success(), "{}", stderr(&first));
    let entry = skill.join("SKILL.md");
    let card = std::fs::read_to_string(&entry).unwrap();
    assert!(card.starts_with("---\nname: octoloop\n"));
    assert!(!card.contains("octoscode-home"));
    let refs = skill.join("references");
    let version = std::fs::read_dir(&refs).unwrap().next().unwrap().unwrap();
    let path = version.path();
    let prefix = format!("references/{}", version.file_name().to_str().unwrap());
    for rel in [
        "skills/octoloop/AGENTS.md",
        "docs/OLP_CLI.md",
        "docs/OLP_GOVERNANCE.md",
        "docs/OLP_SESSION.md",
        "docs/OLP_SCHEDULING.md",
    ] {
        assert!(card.contains(&format!("]({prefix}/{rel})")), "{rel}");
        assert_eq!(
            std::fs::read(path.join(rel)).unwrap(),
            std::fs::read(repo_root().join(rel)).unwrap(),
            "{rel}"
        );
    }
    let second = install();
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(std::fs::read_dir(&refs).unwrap().count(), 1);
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), card);
    // A stale completion marker must not certify a truncated reference set.
    std::fs::remove_file(path.join("docs/OLP_SESSION.md")).unwrap();
    assert!(!install().status.success());
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), card);
    assert!(!home.join("bundle").exists());
    for path in [&claude, &old] {
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "other installation\n"
        );
    }
}

#[test]
fn doctor_checks_the_shared_skill_without_installing_or_repairing_it() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let skill = home.join(".agents/skills/octoloop");
    let entry = skill.join("SKILL.md");
    let check = || {
        let out = olp(home, home, &["doctor", "--json"], &[]);
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "shared-skill")
            .map(|item| item["status"].as_str().unwrap().to_owned())
    };
    assert_eq!(check(), None);
    assert!(!skill.exists());
    let install = || olp(home, home, &["skill", "install", "--agents"], &[]);
    assert!(install().status.success());
    assert_eq!(check().as_deref(), Some("ok"));
    let original = std::fs::read_to_string(&entry).unwrap();
    let stale = format!("{original}\nold entry\n");
    std::fs::write(&entry, &stale).unwrap();
    assert_eq!(check().as_deref(), Some("warn"));
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), stale);
    assert!(install().status.success());
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), original);
    let doc = std::fs::read_dir(skill.join("references"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("docs/OLP_GOVERNANCE.md");
    std::fs::write(&doc, "damaged").unwrap();
    assert_eq!(check().as_deref(), Some("fail"));
    assert_eq!(std::fs::read_to_string(&doc).unwrap(), "damaged");
    assert!(!home.join("bundle").exists());
}

#[test]
fn shared_skill_refuses_foreign_or_redirected_targets() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let skill = home.join(".agents/skills/octoloop");
    let entry = skill.join("SKILL.md");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(&entry, "custom").unwrap();
    let install = || olp(home, home, &["skill", "install", "--agents"], &[]);
    assert_eq!(install().status.code(), Some(3));
    assert_eq!(std::fs::read_to_string(&entry).unwrap(), "custom");
    assert!(!skill.join("references").exists());
    let other = home.join("other");
    std::fs::rename(&skill, &other).unwrap();
    std::os::unix::fs::symlink(&other, &skill).unwrap();
    assert!(!install().status.success());
    assert_eq!(std::fs::read_dir(&other).unwrap().count(), 1);
    assert!(skill.is_symlink());
    assert!(!home.join("bundle").exists());
    assert!(!home.join(".octos").exists());
}

#[test]
fn skill_help_print_and_conflicting_agents_options_do_not_unpack() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for args in [
        &["skill", "install", "--help"][..],
        &["skill", "install", "--print"],
        &["skill", "install", "--agents", "--to", "SKILL.md"],
        &["skill", "install", "--to", "--agents"],
        &["skill", "install", "--agents", "--force"],
        &["skill", "install", "--home-only", "--agents"],
        &["skill", "install", "--agents", "--print"],
    ] {
        let out = olp(home, home, args, &[]);
        let code = if args.contains(&"--agents") { 2 } else { 0 };
        assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
        if args.contains(&"--help") {
            assert!(stdout(&out).contains("--agents"));
        }
        assert_eq!(std::fs::read_dir(home).unwrap().count(), 0, "{args:?}");
    }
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
