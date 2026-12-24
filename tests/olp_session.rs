#[path = "support/olp_env.rs"]
mod olp_env;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "support"]
mod sessions {
    use serde_json::{Value, json};
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::time::{Duration, Instant};

    const BIN: &str = env!("CARGO_BIN_EXE_octoloop");
    const A: &str = "01234567-89ab-4321-89ab-001122334455";
    const B: &str = "01234567-89ab-4321-89ab-001122334456";

    struct Site {
        _home: tempfile::TempDir,
        root: PathBuf,
    }
    impl Site {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap();
            let s = Self { _home: home, root };
            for d in [
                "project",
                "bin",
                ".codex/sessions/2026/01/01",
                ".claude/projects/local",
            ] {
                fs::create_dir_all(s.path(d)).unwrap();
            }
            s.git(&["init", "-q"]);
            s.git(&["commit", "--allow-empty", "-qm", "initial"]);
            for name in ["codex", "claude"] {
                s.executable(&format!("bin/{name}"),r#"#!/bin/sh
set -eu
test -z "${OSC7577_TOKEN-}" && test -z "${PROGRAM_RESUME_TOKEN-}" && test -z "${HERDR_ENV-}" || exit 51
if [ -n "${OLP_DUTY_LEASE-}" ]; then
   "$OLP_DUTY_BIN" outer-duty lease --project "$PWD" >> "$HOME/leases" || exit 52
fi
printf '%s\n' "$*" >> "$HOME/launched"
if [ -f "$HOME/wait" ]; then
    trap 'printf int > "$HOME/agent-interrupt"' INT
    printf ready > "$HOME/agent-ready"
    i=0; while [ "$i" -lt 250 ]; do
        i=$((i+1))
        [ -e "$HOME/wait" ] || break
        /bin/sleep 0.05 || true
    done
fi
exit "${SIM_EXIT-0}"
"#);
            }
            s.dispatch();
            s
        }
        fn path(&self, p: &str) -> PathBuf {
            self.root.join(p)
        }
        fn executable(&self, name: &str, text: &str) {
            fs::write(self.path(name), text).unwrap();
            fs::set_permissions(self.path(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        fn cmd(&self, exe: &str) -> Command {
            let mut c = Command::new(exe);
            c.env_clear()
                .current_dir(self.path("project"))
                .env("HOME", &self.root)
                .env(
                    "PATH",
                    format!("{}/bin:/usr/bin:/bin:/usr/sbin:/sbin", self.root.display()),
                )
                .env("OLP_ACTOR_KIND", "none")
                .env("OLP_STORE", "log")
                .env("OLP_HUB", "local")
                .env("OLP_UNIT_ID", "m07")
                .env("OLP_LOG", self.path("project/log"))
                .env("OLP_EXEC_LEDGER", self.path("ledger"))
                .env("GIT_AUTHOR_NAME", "tests")
                .env("GIT_AUTHOR_EMAIL", "tests@example.invalid")
                .env("GIT_COMMITTER_NAME", "tests")
                .env("GIT_COMMITTER_EMAIL", "tests@example.invalid");
            c
        }
        fn git(&self, argv: &[&str]) {
            let out = self.cmd("/usr/bin/git").args(argv).output().unwrap();
            assert!(out.status.success(), "{argv:?} {out:?}");
        }
        fn run(&self, args: &[&str], env: &[(&str, &str)], input: &str, code: i32) -> Output {
            let mut c = self
                .cmd(BIN)
                .args(args)
                .envs(env.iter().copied())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = c.stdin.take().unwrap().write_all(input.as_bytes());
            let out = c.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
            out
        }
        fn ok(&self, args: &[&str]) -> Output {
            self.run(args, &[], "", 0)
        }
        fn json(&self, args: &[&str]) -> Value {
            serde_json::from_slice(&self.ok(args).stdout).unwrap()
        }
        fn dispatch(&self) {
            self.run(
                &[
                    "card",
                    "dispatch",
                    "m07",
                    "--log",
                    "log",
                    "--title",
                    "demo",
                    "--impl",
                    "codex",
                    "--review",
                    "claude",
                    "--pane",
                    "w1:p1",
                    "--skip-health",
                ],
                &[],
                "demo",
                0,
            );
        }
        fn remote(&self, unit: &str, original: &str, input: &str, code: i32) -> Output {
            self.run(
                &["remote", "serve-log", "--unit", unit, "--log", "log"],
                &[("SSH_ORIGINAL_COMMAND", original)],
                input,
                code,
            )
        }
        fn claim(&self) {
            self.remote("m07", "attempt=1 progress 1 claimed", "", 0);
        }
        fn transcript(&self, name: &str, id: &str) -> PathBuf {
            let cwd = self.path("project");
            let (path, data) = if name == "codex" {
                (
                    format!(".codex/sessions/2026/01/01/rollout-date-{id}.jsonl"),
                    json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"instructions":"never copy this"}}),
                )
            } else {
                (
                    format!(".claude/projects/local/{id}.jsonl"),
                    json!({"sessionId":id,"cwd":cwd,"type":"user","message":"never copy this"}),
                )
            };
            fs::write(self.path(&path), format!("{data}\n")).unwrap();
            self.path(&path)
        }
        fn register(&self, role: &str, provider: &str, thread: &str, extra: &[&str]) -> String {
            let file = self.transcript(provider, thread);
            let mut args = vec![
                "session",
                "register",
                "--role",
                role,
                "--agent",
                provider,
                "--session-id",
                thread,
                "--transcript",
                file.to_str().unwrap(),
            ];
            if role == "outer-duty" {
                args.extend(["--log", "log"]);
            } else {
                args.extend(["--card", "1", "--attempt-seq", "1"]);
            }
            args.extend(extra);
            self.json(&args)["id"].as_str().unwrap().into()
        }
        fn stub(&self, id: &str) -> PathBuf {
            self.path(&format!(".octoloop-resume/{id}.json"))
        }
        fn check(&self, id: &str, code: i32) -> Value {
            serde_json::from_slice(
                &self
                    .run(&["resume", id, "--check", "--json"], &[], "", code)
                    .stdout,
            )
            .unwrap()
        }
        fn log(&self) -> String {
            fs::read_to_string(self.path("project/log/events-000001.jsonl")).unwrap()
        }
        fn await_file(&self, path: &str) {
            let start = Instant::now();
            while !self.path(path).exists() {
                assert!(start.elapsed() < Duration::from_secs(10), "timeout {path}");
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }

    #[test]
    fn outer_resumes_only_exact_saved_threads_with_new_leases_and_no_arbitrary_argv() {
        let s = Site::new();
        let first = s.register("outer-duty", "codex", A, &[]);
        let second = s.register("outer-duty", "claude", B, &[]);
        let oldlog = s.log();
        for id in [&first, &second] {
            assert_eq!(s.check(id, 0)["ready"], true);
            let stub = s.stub(id);
            assert_eq!(stub.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(
                stub.parent().unwrap().metadata().unwrap().mode() & 0o777,
                0o700
            );
            let text = fs::read_to_string(&stub).unwrap();
            for secret in [
                "argv",
                "never copy this",
                "--resume",
                "--no-daemon",
                "OLP_DUTY_LEASE",
            ] {
                assert!(!text.contains(secret));
            }
        }
        assert!(!s.path(".octos/outer/duty").exists());
        assert_eq!(oldlog, s.log());
        assert!(!oldlog.contains(A) && !oldlog.contains("never copy this"));
        s.run(
            &["resume", &first],
            &[
                ("HERDR_ENV", "1"),
                ("OSC7577_TOKEN", "private"),
                ("PROGRAM_RESUME_TOKEN", "private"),
            ],
            "",
            0,
        );
        s.check(&first, 5);
        s.ok(&["resume", &second]);
        assert_eq!(
            fs::read_to_string(s.path("launched")).unwrap(),
            format!("--no-daemon resume {A}\n--resume {B}\n")
        );
        assert_eq!(
            fs::read_to_string(s.path("leases")).unwrap(),
            "VALID\nVALID\n"
        );
        assert!(
            s.json(&["session", "list", "--log", "log"])["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["closed"] == true)
        );
    }

    #[test]
    fn permission_link_format_and_digest_substitutions_never_launch_a_provider() {
        let s = Site::new();
        let id = s.register("outer-duty", "codex", A, &[]);
        let path = s.stub(&id);
        let bytes = fs::read(&path).unwrap();
        let mode = |p: &Path, v| fs::set_permissions(p, fs::Permissions::from_mode(v)).unwrap();
        mode(&path, 0o644);
        s.check(&id, 5);
        mode(&path, 0o600);
        mode(path.parent().unwrap(), 0o755);
        s.check(&id, 5);
        mode(path.parent().unwrap(), 0o700);
        let copy = s.path("copy");
        fs::hard_link(&path, &copy).unwrap();
        s.check(&id, 5);
        fs::remove_file(&copy).unwrap();
        fs::rename(&path, &copy).unwrap();
        symlink(&copy, &path).unwrap();
        s.check(&id, 4);
        fs::remove_file(&path).unwrap();
        fs::rename(&copy, &path).unwrap();
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        forged["argv"] = json!(["/bin/sh", "-c", "exit 0"]);
        fs::write(&path, forged.to_string()).unwrap();
        s.check(&id, 5);
        let swapped = String::from_utf8(bytes.clone()).unwrap().replace(A, B);
        fs::write(&path, swapped).unwrap();
        s.check(&id, 5);
        fs::write(&path, bytes).unwrap();
        s.check(&id, 0);
        s.run(&["resume", &id, "--", "foo"], &[], "", 2);
        s.run(&["resume", "../../foo"], &[], "", 2);
        assert!(!s.path("launched").exists());
    }

    #[test]
    fn hub_reconciliation_is_read_only_and_rework_or_ack_stops_remote_recovery() {
        let s = Site::new();
        s.claim();
        let id = s.register("inner-agent", "codex", A, &[]);
        let stub = fs::read_to_string(s.stub(&id)).unwrap();
        assert!(!stub.contains("project/log"));
        let before = s.log();
        assert_eq!(s.check(&id, 0)["attempt"]["attempt_seq"], 1);
        let probe = json!({"kind":"close","id":id,"stub_sha256":null});
        s.remote("m07", "reconcile", &probe.to_string(), 3);
        s.remote("m07", "session-close", &probe.to_string(), 3);
        let bound = before
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v["kind"] == "session_bound")
            .unwrap();
        let request = json!({"kind":"check","id":id,"stub_sha256":bound["data"]["stub_sha256"]});
        s.remote("m08", "reconcile", &request.to_string(), 3);
        s.remote("m07", "reconcile", &request.to_string(), 0);
        assert_eq!(s.log(), before);
        s.remote("m07", "attempt=1 ack 1 done m07:done", "ready", 0);
        s.check(&id, 5);
        s.ok(&["card", "return", "1", "redo", "--log", "log"]);
        s.check(&id, 5);
        assert!(!s.path("launched").exists());
    }

    #[test]
    fn exact_recovery_rejects_policy_worktree_provider_or_transcript_drift() {
        let s = Site::new();
        let file = s.transcript("codex", A);
        let id = s.register("outer-duty", "codex", A, &[]);
        s.run(&["resume", &id], &[("OLP_DENY_AGENTS", "codex")], "", 5);
        let script = fs::read_to_string(s.path("bin/codex")).unwrap();
        s.executable("bin/codex", "#!/bin/sh\ntouch \"$HOME/forged\"\n");
        s.check(&id, 5);
        s.executable("bin/codex", &script);
        let valid = fs::read_to_string(&file).unwrap();
        fs::write(&file, valid.replace(A, B)).unwrap();
        s.check(&id, 5);
        fs::write(&file, &valid).unwrap();
        s.check(&id, 0);
        s.git(&["commit", "--allow-empty", "-qm", "next"]);
        s.check(&id, 5);
        s.git(&["checkout", "-q", "HEAD^"]);
        fs::rename(&file, s.path("old-rollout")).unwrap();
        fs::write(&file, &valid).unwrap();
        s.check(&id, 5);
        assert!(!s.path("launched").exists() && !s.path("forged").exists());
    }

    #[test]
    fn fast_forward_is_opt_in_per_binding_and_keeps_the_original_attempt() {
        let s = Site::new();
        s.claim();
        s.git(&["branch", "-m", "task/1"]);
        let strict = s.register("outer-duty", "codex", A, &[]);
        let id = s.register("inner-agent", "claude", B, &["--allow-fast-forward"]);
        let original = fs::read(s.stub(&id)).unwrap();
        let log = s.log();
        assert_eq!(s.check(&id, 0)["allow_fast_forward"], true);
        assert_eq!(s.check(&strict, 0)["allow_fast_forward"], false);
        for name in ["one", "two"] {
            s.git(&["commit", "--allow-empty", "-qm", name]);
            assert_eq!(s.check(&id, 0)["attempt"]["attempt_seq"], 1);
            s.check(&strict, 5);
        }
        assert_eq!(s.log(), log);
        assert_eq!(fs::read(s.stub(&id)).unwrap(), original);
        s.run(&["resume", &id], &[("OLP_DENY_AGENTS", "claude")], "", 5);
        s.ok(&["card", "return", "1", "rework", "--log", "log"]);
        s.run(&["resume", &id], &[], "", 5);
        assert!(!s.path("launched").exists());
    }

    #[test]
    fn fast_forward_rejects_branch_switch_detach_rewind_and_rewritten_parents() {
        let s = Site::new();
        s.git(&["branch", "-m", "task/1"]);
        s.git(&["commit", "--allow-empty", "-qm", "anchor"]);
        s.git(&["tag", "anchor"]);
        let id = s.register("outer-duty", "codex", A, &["--allow-fast-forward"]);
        s.git(&["checkout", "-qb", "other"]);
        s.check(&id, 5);
        s.git(&["checkout", "-q", "--detach"]);
        s.check(&id, 5);
        let file = s.transcript("claude", B);
        s.run(
            &[
                "session",
                "register",
                "--role",
                "outer-duty",
                "--log",
                "log",
                "--agent",
                "claude",
                "--session-id",
                B,
                "--transcript",
                file.to_str().unwrap(),
                "--allow-fast-forward",
            ],
            &[],
            "",
            5,
        );
        s.run(
            &[
                "session",
                "register",
                "--role",
                "dashboard",
                "--log",
                "log",
                "--allow-fast-forward",
            ],
            &[],
            "",
            2,
        );
        s.git(&["checkout", "-q", "task/1"]);
        s.git(&["reset", "--quiet", "--hard", "HEAD^"]);
        s.check(&id, 5);
        s.git(&["commit", "--allow-empty", "-qm", "diverged"]);
        s.check(&id, 5);
        // A local replacement ref or historical graft must not make a
        // divergent branch look like it descends from the pinned commit.
        s.git(&["replace", "--graft", "HEAD", "anchor"]);
        s.check(&id, 5);
        let graft = s
            .cmd("/usr/bin/git")
            .args(["rev-parse", "HEAD", "anchor"])
            .output()
            .unwrap();
        let graft = String::from_utf8(graft.stdout).unwrap().replace('\n', " ");
        fs::write(
            s.path("project/.git/info/grafts"),
            format!("{}\n", graft.trim()),
        )
        .unwrap();
        s.check(&id, 5);
        assert!(!s.path("launched").exists());
        s.git(&["reset", "--quiet", "--hard", "anchor"]);
        s.git(&["commit", "--allow-empty", "-qm", "resumed"]);
        s.ok(&["resume", &id]);
        assert_eq!(
            fs::read_to_string(s.path("launched")).unwrap(),
            format!("--no-daemon resume {A}\n")
        );
        assert_eq!(fs::read_to_string(s.path("leases")).unwrap(), "VALID\n");
    }

    #[test]
    fn session_lock_and_r7_prevent_duplicate_holders_and_an_unexpected_exit_keeps_the_binding() {
        let s = Site::new();
        let id = s.register("outer-duty", "codex", A, &[]);
        let other = s.register("outer-duty", "claude", B, &[]);
        fs::write(s.path("wait"), "").unwrap();
        let mut child = s
            .cmd(BIN)
            .args(["resume", &id])
            .env("SIM_EXIT", "21")
            .spawn()
            .unwrap();
        s.await_file("launched");
        s.check(&id, 75);
        s.check(&other, 5);
        s.run(&["resume", &other], &[], "", 5);
        fs::remove_file(s.path("wait")).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(21));
        s.check(&id, 0);
        s.ok(&["resume", &id]);
        assert_eq!(
            fs::read_to_string(s.path("launched"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        s.ok(&["session", "revoke", &other, "--log", "log"]);
        s.check(&other, 5);
    }

    #[test]
    fn go_once_requires_durable_resolution_and_never_replays_an_unknown_result() {
        let s = Site::new();
        s.executable("bin/once", "#!/bin/sh\nprintf x >> marker\n");
        let plan = json!({"version":1,"id":"one","expires_at":"2099-01-01T00:00:00Z","cwd":s.path("project"),
        "program":s.path("bin/once"),"timeout_secs":10,"args":[]});
        fs::write(s.path("project/plan.json"), plan.to_string()).unwrap();
        s.ok(&["exec", "issue", "plan.json"]);
        let id = s.register("outer-duty", "codex", A, &["--ticket", "one"]);
        assert!(
            s.check(&id, 5)["error"]
                .as_str()
                .unwrap()
                .contains("PENDING")
        );
        s.ok(&["exec", "run", "plan.json"]);
        s.check(&id, 0);
        let result = s.path("ledger/one/result.json");
        let mut finished: Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
        for state in [
            "TIMEOUT_UNKNOWN",
            "CRASHED",
            "FAILED",
            "SPAWN_FAILED",
            "UNRECOGNIZED",
        ] {
            finished["state"] = json!(state);
            fs::write(&result, finished.to_string()).unwrap();
            s.run(&["resume", &id], &[], "", 5);
        }
        fs::remove_file(&result).unwrap();
        let lock = fs::File::open(s.path("ledger/one/attempt.lock")).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        assert!(
            s.check(&id, 5)["error"]
                .as_str()
                .unwrap()
                .contains("IN_PROGRESS")
        );
        drop(lock);
        assert!(
            s.check(&id, 5)["error"]
                .as_str()
                .unwrap()
                .contains("INTERRUPTED_UNKNOWN")
        );
        assert_eq!(fs::read_to_string(s.path("project/marker")).unwrap(), "x");
        assert!(!s.path("launched").exists());
    }

    #[test]
    fn dashboard_credentials_are_never_persisted_and_watch_requires_a_durable_subscription() {
        let s = Site::new();
        let args = ["session", "register", "--role", "dashboard", "--log", "log"];
        let out = s.run(
            &args,
            &[("OLP_DASHBOARD_AUTH", "name:secret-check-9284xyz")],
            "",
            0,
        );
        for bytes in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("secret-check-9284xyz"));
        }
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        let id = data["id"].as_str().unwrap();
        assert!(!s.log().contains("secret-check-9284xyz"));
        assert!(
            !fs::read_to_string(s.stub(id))
                .unwrap()
                .contains("secret-check-9284xyz")
        );
        s.check(id, 5);
        s.run(
            &["resume", id, "--check"],
            &[("OLP_DASHBOARD_AUTH", "name:new")],
            "",
            0,
        );
        s.run(
            &[&args[..], &["--auth", "name:secret-check-9284xyz"]].concat(),
            &[],
            "",
            2,
        );
        s.run(&[&args[..], &["--port", "22"]].concat(), &[], "", 2);
        s.run(
            &[
                "session",
                "register",
                "--role",
                "board-watch",
                "--log",
                "log",
            ],
            &[],
            "",
            2,
        );
        let watch = [
            "session",
            "register",
            "--role",
            "watch-serve",
            "--log",
            "log",
        ];
        s.run(&watch, &[], "", 4);
        s.ok(&["watch", "subscribe", "log", "inbox", "--card", "1"]);
        let service = s.json(&watch);
        s.check(service["id"].as_str().unwrap(), 0);
    }

    #[test]
    fn remote_unit_needs_no_hub_mount_and_must_reconcile_before_start_and_after_disconnect() {
        let s = Site::new();
        s.claim();
        s.git(&["branch", "-m", "task/1"]);
        let remote = s.path("hub-storage");
        fs::rename(s.path("project/log"), &remote).unwrap();
        s.executable(
            "bin/ssh-stub",
            r#"#!/bin/sh
set -eu
[ "$5" = "worker@hub" ] || exit 44
[ ! -e "$HOME/offline" ] || exit 255
if [ "$6" = reconcile ] && [ -e "$HOME/switch" ]; then
    if [ -e "$HOME/once" ]; then
        /usr/bin/git checkout -qb different
    else
        : > "$HOME/once"
    fi
fi
printf '%s\n' "$6" >> "$HOME/requests"
export SSH_ORIGINAL_COMMAND="$6"
exec "$TEST_OCTOLOOP" remote serve-log --unit m07 --log "$HOME/hub-storage"
"#,
        );
        let transport = s.path("bin/ssh-stub");
        let env = [
            ("OLP_HUB", "worker@hub"),
            ("OLP_LOG", ""),
            ("OLP_SSH", transport.to_str().unwrap()),
            ("TEST_OCTOLOOP", BIN),
        ];
        let file = s.transcript("codex", A);
        let reg = s.run(
            &[
                "session",
                "register",
                "--role",
                "unit-host",
                "--card",
                "1",
                "--attempt-seq",
                "1",
                "--agent",
                "codex",
                "--allow-fast-forward",
                "--session-id",
                A,
                "--transcript",
                file.to_str().unwrap(),
            ],
            &env,
            "",
            0,
        );
        let value: Value = serde_json::from_slice(&reg.stdout).unwrap();
        let id = value["id"].as_str().unwrap();
        let stub = fs::read_to_string(s.stub(id)).unwrap();
        for key in [
            "worker@hub",
            "hub-storage",
            "ssh-stub",
            "OLP_SSH",
            "TEST_OCTOLOOP",
        ] {
            assert!(!stub.contains(key));
        }
        fs::write(s.path("offline"), "").unwrap();
        s.run(&["resume", id], &env, "", 4);
        assert!(!s.path("launched").exists());
        fs::remove_file(s.path("offline")).unwrap();
        // A checkout while waiting for the final Hub RPC invalidates
        // the already-inspected local launch, even at the very same SHA.
        fs::write(s.path("switch"), "").unwrap();
        s.run(&["resume", id], &env, "", 5);
        assert!(!s.path("launched").exists());
        fs::remove_file(s.path("switch")).unwrap();
        s.git(&["checkout", "-q", "task/1"]);
        s.git(&["commit", "--allow-empty", "-qm", "next"]);
        s.run(&["resume", id], &env, "", 0);
        assert_eq!(
            fs::read_to_string(s.path("launched")).unwrap(),
            format!("--no-daemon resume {A}\n")
        );
        assert!(!s.path("leases").exists());
        let ops = fs::read_to_string(s.path("requests")).unwrap();
        assert_eq!(
            ops,
            "reconcile\nsession-bind\nreconcile\nreconcile\nreconcile\nreconcile\nsession-close\n"
        );
        s.run(&["resume", id], &env, "", 5);
    }

    #[test]
    fn compaction_and_revocation_preserve_the_authority_of_the_hub_over_a_local_copy() {
        let s = Site::new();
        let outer = s.register("outer-duty", "claude", B, &[]);
        s.claim();
        let id = s.register("inner-agent", "codex", A, &[]);
        let compact = ["log", "compact", "log", "--keep-days", "0", "--keep", "0"];
        s.ok(&compact);
        s.check(&id, 0);
        s.ok(&["session", "revoke", &id, "--log", "log"]);
        s.check(&id, 5);
        s.remote("m07", "attempt=1 ack 1 done m07:done", "tested", 0);
        s.ok(&["card", "accept", "1", "ok", "--log", "log"]);
        s.ok(&compact);
        s.check(&id, 5);
        s.check(&outer, 0);
        let old = s.path("old-log");
        fs::rename(s.path("project/log"), &old).unwrap();
        fs::create_dir(s.path("project/log")).unwrap();
        s.check(&outer, 5);
        fs::remove_dir(s.path("project/log")).unwrap();
        fs::rename(&old, s.path("project/log")).unwrap();
        s.ok(&["session", "revoke", &outer]);
        s.check(&outer, 5);
    }

    #[test]
    fn signed_attempt_rechecks_human_grant_and_plan_tickets_without_cli_overrides() {
        let s = Site::new();
        s.claim();
        s.remote("m07", "attempt=1 ack 1 done m07:prior", "tested", 0);
        s.ok(&["card", "accept", "1", "review", "--log", "log"]);
        s.ok(&[
            "unit",
            "register",
            "m07",
            "--hostname",
            "test-m07",
            "--mac",
            "aa:bb:cc:dd:ee:07",
        ]);
        let heartbeat = json!({"v":1,"unit":"m07","hostname":"test-m07","macs":["aa:bb:cc:dd:ee:07"],
        "sent_at":chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),"nonce":"test1",
        "agents":[{"kind":"codex","status":"idle","pane":"w1:p1"}],"reviewers":[],
        "checks":(["agent","disk","full"].map(|name|json!({"name":name,"ok":true,"detail":"ok"})))});
        s.run(&["unit", "receive"], &[], &heartbeat.to_string(), 0);
        let sign = |args: &[&str]| {
            let result = s.cmd("/usr/bin/ssh-keygen").args(args).output().unwrap();
            assert!(result.status.success(), "{result:?}");
        };
        sign(&["-qt", "ed25519", "-N", "", "-f", "key"]);
        let key = fs::read_to_string(s.path("project/key.pub")).unwrap();
        fs::write(
            s.path("project/trust"),
            format!("operator namespaces=\"octoloop-v1\" {key}"),
        )
        .unwrap();
        s.ok(&[
            "approval",
            "init",
            "--log",
            "log",
            "--allowed-signers",
            "trust",
        ]);
        let plan = json!({"id":"signed","unit":"m07","title":"signed","body":"no replay",
         "go_once":["test1"],"requires_human_approval":true});
        fs::write(s.path("project/plan"), plan.to_string()).unwrap();
        s.ok(&["task", "add", "--plan", "plan", "--log", "log"]);
        let challenge = s.ok(&[
            "approval",
            "challenge",
            "signed",
            "--log",
            "log",
            "--principal",
            "operator",
            "--expires-at",
            "2099-01-01T00:00:00Z",
        ]);
        fs::write(s.path("project/request"), challenge.stdout).unwrap();
        sign(&["-Y", "sign", "-f", "key", "-n", "octoloop-v1", "request"]);
        s.ok(&[
            "approval",
            "record",
            "--log",
            "log",
            "--request",
            "request",
            "--signature",
            "request.sig",
        ]);
        let sent = s.json(&["task", "dispatch", "signed", "--log", "log"]);
        let seq = sent["attempt_seq"].as_u64().unwrap().to_string();
        s.remote("m07", &format!("attempt={seq} progress 2 claimed"), "", 0);
        let file = s.transcript("codex", A);
        let register = [
            "session",
            "register",
            "--role",
            "unit-host",
            "--card",
            "2",
            "--attempt-seq",
            &seq,
            "--agent",
            "codex",
            "--session-id",
            A,
            "--transcript",
            file.to_str().unwrap(),
        ];
        s.run(&register, &[], "", 4);
        let ticket = json!({"version":1,"id":"test1","expires_at":"2099-01-01T00:00:00Z","cwd":s.path("project"),
        "program":"/usr/bin/true","timeout_secs":10,"args":[]});
        fs::write(s.path("project/exec-plan"), ticket.to_string()).unwrap();
        s.ok(&["exec", "issue", "exec-plan"]);
        let info = s.json(&register);
        let id = info["id"].as_str().unwrap();
        let status = s.json(&["task", "status", "signed", "--log", "log"]);
        assert_eq!(status["tasks"][0]["session_bindings"][0]["id"], id);
        assert_eq!(status["unclosed_session_bindings"], 1);
        assert!(
            s.check(id, 5)["error"]
                .as_str()
                .unwrap()
                .contains("PENDING")
        );
        s.ok(&["exec", "revoke", "test1"]);
        s.check(id, 0);
        s.ok(&[
            "approval",
            "revoke",
            "signed",
            "--log",
            "log",
            "--reason",
            "withdrawn",
        ]);
        s.check(id, 5);
        assert!(!s.path("launched").exists());
    }

    #[test]
    fn snoozing_a_returned_attempt_blocks_wakes_and_exact_resume_until_the_due_date() {
        let s = Site::new();
        s.claim();
        s.ok(&["card", "return", "1", "recheck", "--log", "log"]);
        let seq = s.json(&["remote", "inbox"])["held"][0]["attempt_seq"].to_string();
        let file = s.transcript("codex", A);
        let record = s.json(&[
            "session",
            "register",
            "--role",
            "inner-agent",
            "--agent",
            "codex",
            "--session-id",
            A,
            "--transcript",
            file.to_str().unwrap(),
            "--card",
            "1",
            "--attempt-seq",
            &seq,
        ]);
        let id = record["id"].as_str().unwrap();
        s.check(id, 0);
        s.ok(&[
            "card",
            "snooze",
            "1",
            "freeze",
            "--log",
            "log",
            "--until",
            "2099-01-01",
        ]);
        let report = s.json(&["remote", "inbox"]);
        assert_eq!(report["held"], json!([]));
        assert_eq!(report["snoozed"][0]["attempt_seq"].to_string(), seq);
        s.check(id, 5);
        s.run(&["resume", id], &[], "", 5);
        assert!(!s.path("launched").exists());
        s.ok(&[
            "card",
            "snooze",
            "1",
            "elapsed",
            "--log",
            "log",
            "--until",
            "2001-01-01",
        ]);
        let active = s.json(&["remote", "inbox"]);
        assert_eq!(active["held"][0]["attempt_seq"].to_string(), seq);
        assert_eq!(active["held"][0]["returned"]["text"], "recheck");
        s.check(id, 0);
    }

    #[path = "olp_octos_resume.rs"]
    mod octos;

    #[path = "olp_worker.rs"]
    mod worker;

    #[path = "olp_session_pty.rs"]
    mod terminal;
}
