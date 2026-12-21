// A real, private controlling terminal. Only fixture programs are started.
use super::{A, B, BIN, Site};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

const TOKEN: &str = "synthetic_rex_key_for_testing_v1";
const PREFIX: &str = "\x1b]7577;";
const ST: &str = "\x1b\\";

struct Terminal {
    master: Option<File>,
    child: Child,
    bytes: Vec<u8>,
}
impl Drop for Terminal {
    fn drop(&mut self) {
        // A session leader can be draining the slave on exit. Never
        // wait on it with an unread master open, even during unwinding.
        drop(self.master.take());
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.child.try_wait().is_ok_and(|s| s.is_none()) {
                if Instant::now() >= deadline {
                    eprintln!("tty fixture did not exit after hangup: {}", self.child.id());
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

impl Terminal {
    fn open(site: &Site, args: &[&str], token: &str) -> Self {
        Self::with_tostop(site, args, token, false)
    }
    fn with_tostop(site: &Site, args: &[&str], token: &str, tostop: bool) -> Self {
        let master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap());
        rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC).unwrap();
        rustix::fs::fcntl_setfl(&master, rustix::fs::OFlags::NONBLOCK).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let slave = || {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(name.to_str().unwrap())
                .unwrap()
        };
        let input = slave();
        if tostop {
            let mut settings = tcgetattr(&input).unwrap();
            settings.local_modes.insert(LocalModes::TOSTOP);
            tcsetattr(&input, OptionalActions::Now, &settings).unwrap();
        }
        let mut c = site.cmd(BIN);
        c.args(args)
            .env("OSC7577_TOKEN", token)
            .env("HERDR_ENV", "fake")
            .env("PROGRAM_RESUME_TOKEN", "legacy-token")
            .stdin(input)
            .stdout(slave())
            .stderr(slave());
        // SAFETY: the child owns fd 0, opened on our private tty. Only
        // async-signal-safe system calls run between fork and exec.
        unsafe {
            c.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = c.spawn().unwrap();
        Self {
            master: Some(master),
            child,
            bytes: vec![],
        }
    }
    fn signal(&self, sig: Signal) {
        kill_process(Pid::from_child(&self.child), sig).unwrap();
    }
    fn read(&mut self) {
        if let Some(fd) = self.master.as_mut() {
            let mut buf = [0u8; 4096];
            loop {
                match fd.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => self.bytes.extend_from_slice(&buf[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.raw_os_error() == Some(libc::EIO) =>
                    {
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => panic!("tty read: {e}"),
                }
            }
        }
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn wait(&mut self, needle: &str) {
        let start = Instant::now();
        loop {
            self.read();
            if self.text().contains(needle) {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none()
                    && start.elapsed() < Duration::from_secs(15),
                "missing {needle:?} in {:?}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(12));
        }
    }
    fn await_marker(&mut self, s: &Site, file: &str) {
        let start = Instant::now();
        while !s.path(file).exists() {
            self.read();
            assert!(
                self.child.try_wait().unwrap().is_none()
                    && start.elapsed() < Duration::from_secs(12),
                "missing marker {file} in {:?}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn exit(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            self.read();
            if let Some(code) = self.child.try_wait().unwrap() {
                self.read();
                return code;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "tty timeout {:?}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(12));
        }
    }
    fn verify(&self, s: &Site, id: &str, clear: bool) {
        let all = self.text();
        assert!(!all.contains(TOKEN) && !all.contains("legacy-token"));
        let frames = all
            .split(PREFIX)
            .skip(1)
            .map(|r| r.split_once(ST).unwrap().0)
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), if clear { 2 } else { 1 }, "{all:?}");
        for (i, report) in frames.into_iter().enumerate() {
            let (body, mac) = report.rsplit_once(":mac=").unwrap();
            assert_eq!(
                mac,
                format!("{:x}", Sha256::digest(format!("{body}:{TOKEN}")))
            );
            assert!(body.starts_with(&format!("pid={}:time=", self.child.id())));
            let (_, args) = body.split_once(":time=").unwrap();
            let (secs, fields) = args.split_once(':').unwrap();
            assert!(secs.parse::<u64>().unwrap() > 0);
            if i == 1 {
                assert_eq!(fields, "clear=1");
                continue;
            }
            let (args, cwd) = fields
                .strip_prefix("argv=")
                .unwrap()
                .split_once(":cwd=")
                .unwrap();
            let decode = |v: &str| {
                String::from_utf8(octoloop::olp::dashboard::base64_decode(v).unwrap()).unwrap()
            };
            let args: Vec<_> = args.split(',').map(decode).collect();
            assert_eq!(args.len(), 3);
            assert_eq!(
                fs::canonicalize(&args[0]).unwrap(),
                fs::canonicalize(BIN).unwrap()
            );
            assert_eq!(args[1], "resume");
            assert_eq!(args[2], id);
            assert_eq!(std::path::Path::new(&decode(cwd)), s.path("project"));
        }
    }
}

#[test]
fn agent_ctrl_c_does_not_clear_until_the_foreground_child_intentionally_exits() {
    let s = Site::new();
    let id = s.register("outer-duty", "codex", A, &["--rex"]);
    fs::write(s.path("wait"), "").unwrap();
    let mut p = Terminal::open(&s, &["resume", &id], TOKEN);
    p.wait(ST);
    p.await_marker(&s, "agent-ready");
    p.signal(Signal::INT);
    p.master.as_mut().unwrap().write_all(b"\x03").unwrap();
    p.await_marker(&s, "agent-interrupt");
    assert!(p.child.try_wait().unwrap().is_none());
    p.read();
    p.verify(&s, &id, false);
    fs::remove_file(s.path("wait")).unwrap();
    assert!(p.exit().success(), "{:?}", p.text());
    p.verify(&s, &id, true);
    s.check(&id, 5);
}

#[test]
fn dashboard_term_preserves_the_record_but_ctrl_c_revokes_it() {
    let s = Site::new();
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let info = s.json(&[
        "session",
        "register",
        "--role",
        "dashboard",
        "--log",
        "log",
        "--rex",
        "--port",
        &port.to_string(),
    ]);
    let id = info["id"].as_str().unwrap();
    for signal in [Signal::TERM, Signal::INT] {
        let mut p = Terminal::open(&s, &["resume", id], TOKEN);
        p.wait(ST);
        p.signal(signal);
        assert!(p.exit().success(), "{:?}", p.text());
        p.verify(&s, id, signal == Signal::INT);
        s.check(id, if signal == Signal::TERM { 0 } else { 5 });
    }
}

#[test]
fn no_program_report_without_opt_in_valid_token_and_an_attached_terminal() {
    let s = Site::new();
    let plain = s.register("outer-duty", "codex", A, &[]);
    let rex = s.register("outer-duty", "claude", B, &["--rex"]);
    for (args, key) in [
        (vec!["resume", &plain[..]], TOKEN),
        (vec!["resume", &rex[..], "--check", "--json"], TOKEN),
        (vec!["resume", &rex[..]], "too-short"),
    ] {
        let mut p = Terminal::open(&s, &args, key);
        assert!(p.exit().success(), "{:?}", p.text());
        assert!(!p.text().contains(PREFIX));
    }
    let id = s.register("outer-duty", "codex", A, &["--rex"]);
    let out = s.run(&["resume", &id], &[("OSC7577_TOKEN", TOKEN)], "", 0);
    for buf in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(buf).contains(PREFIX));
    }
}

#[test]
fn watch_serve_survives_hangup_then_clears_on_user_interrupt() {
    let s = Site::new();
    s.ok(&["watch", "subscribe", "log", "feed", "--card", "1"]);
    let info = s.json(&[
        "session",
        "register",
        "--role",
        "watch-serve",
        "--log",
        "log",
        "--rex",
    ]);
    let id = info["id"].as_str().unwrap();
    let mut p = Terminal::open(&s, &["resume", id], TOKEN);
    p.wait(ST);
    p.signal(Signal::HUP);
    assert!(!p.exit().success());
    p.verify(&s, id, false);
    s.check(id, 0);
    let mut p = Terminal::open(&s, &["resume", id], TOKEN);
    p.wait(ST);
    drop(p.master.take());
    assert!(!p.exit().success());
    s.check(id, 0);
    let mut p = Terminal::open(&s, &["resume", id], TOKEN);
    p.wait(ST);
    p.master.as_mut().unwrap().write_all(b"\x03").unwrap();
    assert!(p.exit().success());
    p.verify(&s, id, true);
    s.check(id, 5);
}

#[test]
fn interrupted_wrapper_does_not_clear_or_reacquire_a_live_r7_holder() {
    let s = Site::new();
    let id = s.register("outer-duty", "codex", A, &["--rex"]);
    fs::write(s.path("wait"), "").unwrap();
    let mut p = Terminal::open(&s, &["resume", &id], TOKEN);
    p.wait(ST);
    p.await_marker(&s, "agent-ready");
    p.signal(Signal::TERM);
    assert!(!p.exit().success());
    p.verify(&s, &id, false);
    fs::remove_file(s.path("wait")).unwrap();
    // The macOS guardian can still hold both locks until the previous
    // group is gone. Never treat the absence of the wrapper as authority.
    let start = Instant::now();
    while !s
        .cmd(BIN)
        .args(["resume", &id, "--check"])
        .output()
        .unwrap()
        .status
        .success()
    {
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "R7 did not drain"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    let mut next = Terminal::open(&s, &["resume", &id], TOKEN);
    assert!(next.exit().success(), "{:?}", next.text());
    next.verify(&s, &id, true);
    assert_eq!(
        fs::read_to_string(s.path("leases")).unwrap(),
        "VALID\nVALID\n"
    );
}

#[test]
fn agent_registration_precedes_tui_output_even_with_tostop() {
    let s = Site::new();
    s.executable("bin/codex", "#!/bin/sh\nprintf first-frame\n");
    let id = s.register("outer-duty", "codex", A, &["--rex"]);
    let mut p = Terminal::with_tostop(&s, &["resume", &id], TOKEN, true);
    assert!(p.exit().success(), "{:?}", p.text());
    p.verify(&s, &id, true);
    let text = p.text();
    assert!(text.starts_with(PREFIX), "{text:?}");
    assert!(text.split_once(ST).unwrap().1.starts_with("first-frame"));
    s.check(&id, 5);
}

#[test]
fn failed_exec_clears_only_the_terminal_and_real_exit_127_keeps_recovery() {
    let s = Site::new();
    // An executable file can pass the installation checks even if the OS
    // cannot find its interpreter. A real program may also exit with 127.
    s.executable("bin/codex", "#!/nonexistent/octoloop-test/interpreter\n");
    s.executable("bin/claude", "#!/bin/sh\nprintf running\nexit 127\n");
    for (provider, thread, code, clear) in [("codex", A, 4, true), ("claude", B, 127, false)] {
        let id = s.register("outer-duty", provider, thread, &["--rex"]);
        let mut p = Terminal::with_tostop(&s, &["resume", &id], TOKEN, true);
        assert_eq!(p.exit().code(), Some(code), "{:?}", p.text());
        p.verify(&s, &id, clear);
        assert_eq!(p.text().contains("running"), !clear);
        s.check(&id, 0);
    }
}
