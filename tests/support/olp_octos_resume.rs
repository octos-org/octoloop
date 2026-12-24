//! No provider login or network needed. The stub binary reports typed argv.
use super::{A, Site};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

fn fixture(s: &Site, provider: &str, family: &str) -> (PathBuf, PathBuf) {
    s.executable("bin/octos", "#!/bin/sh\nexit 11\n");
    s.executable(
        "bin/octoscode",
        r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/launched"
exit 21
"#,
    );
    let root = s.path(&format!(".octos/olp/{provider}"));
    fs::create_dir_all(root.join("profiles")).unwrap();
    fs::write(root.join("client.json"), "{}").unwrap();
    fs::write(
        root.join("config.json"),
        r#"{"appui":{"sessions_in_cwd":true}}"#,
    )
    .unwrap();
    fs::write(
        root.join("profiles").join(format!("{provider}.json")),
        json!({"id":provider,"enabled":true,
        "config":{"llm":{"primary":{"family_id":family,"model_id":"fixed"},"fallbacks":[]}}})
        .to_string(),
    )
    .unwrap();
    let path = s.path(&format!(
        "project/.octos/{provider}/users/{provider}%3Alocal%3A{A}/sessions/default.jsonl"
    ));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let meta = json!({"schema_version":2,"session_key":format!("{provider}:local:{A}"),"created_at":"2025-01-01T00:00:00Z","updated_at":"2025-01-01T00:00:00Z"});
    fs::write(&path,format!("{meta}\n{{\"role\":\"user\",\"content\":\"private text\",\"timestamp\":\"2025-01-01T00:00:00Z\"}}\n")).unwrap();
    (path, root)
}

#[test]
fn octos_accepts_one_flat_v2_ledger_and_rejects_a_second_copy_or_relocation() {
    let s = Site::new();
    let (file, _) = fixture(&s, "octos-deepseek", "deepseek");
    let flat = s.path(&format!(
        "project/.octos/octos-deepseek/sessions/octos-deepseek%3Alocal%3A{A}.jsonl"
    ));
    fs::create_dir_all(flat.parent().unwrap()).unwrap();
    fs::rename(&file, &flat).unwrap();
    let args = [
        "session",
        "register",
        "--role",
        "outer-duty",
        "--agent",
        "octos-deepseek",
        "--session-id",
        A,
        "--transcript",
        flat.to_str().unwrap(),
        "--log",
        "log",
    ];
    let id = s.json(&args)["id"].as_str().unwrap().to_owned();
    assert_eq!(s.check(&id, 0)["ready"], true);
    fs::copy(&flat, &file).unwrap();
    s.check(&id, 5);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("dangling", &file).unwrap();
    s.check(&id, 5);
    fs::remove_file(&file).unwrap();
    assert_eq!(s.check(&id, 0)["ready"], true);
    fs::rename(&flat, &file).unwrap();
    // The original path is gone. As for other providers, that is an I/O
    // failure; a link trying to redirect it is a policy failure.
    s.check(&id, 4);
    std::os::unix::fs::symlink(&file, &flat).unwrap();
    s.check(&id, 5);
    assert!(!s.path("launched").exists());
}

#[test]
fn octos_resumes_exact_scoped_ui_session_and_rejects_drift() {
    for (name, family) in [("octos-kimi", "moonshot"), ("octos-deepseek", "deepseek")] {
        let s = Site::new();
        let (file, root) = fixture(&s, name, family);
        let args = [
            "session",
            "register",
            "--role",
            "outer-duty",
            "--agent",
            name,
            "--session-id",
            A,
            "--transcript",
            file.to_str().unwrap(),
            "--log",
            "log",
        ];
        let id = s.json(&args)["id"].as_str().unwrap().to_owned();
        let stub = fs::read_to_string(s.stub(&id)).unwrap();
        for denied in [
            "private text",
            "--prompt",
            "--stdio-command",
            "--profile-id",
            "api_key",
            "fixed",
        ] {
            assert!(!stub.contains(denied));
        }
        s.run(
            &["resume", &id, "--check"],
            &[("OLP_DENY_AGENTS", "octos")],
            "",
            5,
        );
        let orig = fs::read_to_string(&file).unwrap();
        let changed = orig.replace("\"updated_at\":\"2025", "\"updated_at\":\"2026");
        fs::write(file.with_extension("tmp"), &changed).unwrap();
        fs::rename(file.with_extension("tmp"), &file).unwrap();
        assert_eq!(s.check(&id, 0)["ready"], true);
        s.run(&["resume", &id], &[], "", 21);
        let argv = fs::read_to_string(s.path("launched")).unwrap();
        assert!(argv.contains(&format!(
            "--session\n{name}:local:{A}\n--profile-id\n{name}\n--cwd\n"
        )));
        assert!(argv.contains("octos serve --stdio --solo --data-dir"));
        assert!(!argv.contains("--prompt") && !argv.contains("--goals"));
        fs::write(
            &file,
            changed.replace("\"created_at\":\"2025", "\"created_at\":\"2026"),
        )
        .unwrap();
        s.check(&id, 5);
        fs::write(&file, orig).unwrap();
        fs::write(root.join("client.json"), r#"{"stdio_command":"bad"}"#).unwrap();
        s.check(&id, 5);
        fs::write(root.join("client.json"), "{}").unwrap();
        s.executable("bin/octos", "#!/bin/sh\nexit 13\n");
        s.check(&id, 5);
    }
}

#[test]
fn octos_refuses_cross_provider_fallback_ambiguous_storage_or_wrong_role() {
    let s = Site::new();
    let (file, root) = fixture(&s, "octos-kimi", "deepseek");
    let args = [
        "session",
        "register",
        "--role",
        "outer-duty",
        "--agent",
        "octos-kimi",
        "--session-id",
        A,
        "--transcript",
        file.to_str().unwrap(),
        "--log",
        "log",
    ];
    s.run(&args, &[], "", 5);
    let profile = root.join("profiles/octos-kimi.json");
    let correct = fs::read_to_string(&profile)
        .unwrap()
        .replace("deepseek", "moonshot");
    fs::write(&profile, correct.replace("[]", "[{}]")).unwrap();
    s.run(&args, &[], "", 5);
    fs::write(profile, correct).unwrap();
    s.claim();
    s.run(
        &[
            "session",
            "register",
            "--role",
            "inner-agent",
            "--agent",
            "octos-kimi",
            "--session-id",
            A,
            "--transcript",
            file.to_str().unwrap(),
            "--card",
            "1",
            "--attempt-seq",
            "1",
        ],
        &[],
        "",
        5,
    );
    let alias = s.path(&format!(
        "project/.octos/octos-kimi/sessions/octos-kimi%3Alocal%3A{A}.jsonl"
    ));
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    fs::copy(file.clone(), alias).unwrap();
    s.run(&args, &[], "", 5);
    assert!(!s.path("launched").exists());
}
