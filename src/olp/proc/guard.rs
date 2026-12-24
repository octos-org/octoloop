//! Local lifetime of a one-shot action. A separate leader owns the group
//! before the action starts. The leader holds the attempt lock and watches
//! the wrapper's private socket. Only the wrapper owns the peer across exec.
use rustix::process::{Pid, Signal, getpgrp, getpid, kill_process_group};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

pub(crate) const NAME: &str = "octoloop-exec-guard";

/// Private re-exec entry. Take no command, PID or group from the caller.
/// A socket handshake prevents an ordinary CLI invocation from arming it.
pub(crate) fn watch() -> io::Result<()> {
    let pid = getpid();
    if getpgrp() != pid {
        return Err(io::Error::other("执行守护进程未独占进程组"));
    }
    let mut socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    socket.peer_addr()?;
    // A stopped group may receive HUP + CONT when it becomes orphaned.
    // Terminal signals must not kill the leader before it can fence workers
    // that ignore those signals. Only the wrapper's socket controls its life.
    let ignored = Arc::new(AtomicBool::new(false));
    for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGQUIT] {
        signal_hook::flag::register(sig, Arc::clone(&ignored))?;
    }
    socket.write_all(b"R")?;
    // EOF includes a SIGKILL of the wrapper. A broken protocol also stops
    // the group. The call includes this leader and releases its lock copy.
    let _ = socket.read_exact(&mut [0]);
    kill_process_group(pid, Signal::KILL)?;
    Ok(())
}

pub(crate) struct Group {
    leader: Child,
    control: UnixStream,
    id: Pid,
}

impl Group {
    pub(crate) fn start(attempt: &File) -> io::Result<Self> {
        let (control, peer) = UnixStream::pair()?;
        let leader = Command::new(std::env::current_exe()?)
            .arg0(NAME)
            .env_clear()
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(peer)))
            // Keep a duplicate of the same locked open file description.
            // The guard never writes to it or inherits the action's pipes.
            .stdout(attempt.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?;
        let id = Pid::from_child(&leader);
        let mut group = Self {
            leader,
            control,
            id,
        };
        group
            .control
            .set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut ready = [0];
        group.control.read_exact(&mut ready)?;
        if ready != *b"R" {
            return Err(io::Error::other("执行守护进程握手失败"));
        }
        group.control.set_nonblocking(true)?;
        Ok(group)
    }

    pub(in crate::olp) fn attach(&mut self, cmd: &mut Command) -> io::Result<()> {
        if !self.alive() {
            return Err(io::Error::other("执行守护进程已退出"));
        }
        #[cfg(target_os = "linux")]
        {
            // A failed exec via posix_spawn can be indistinguishable from
            // a program that actually ran and exited 127. Join the guard
            // from the fork child so Rust reports exec errors to the parent.
            let group = self.id;
            // SAFETY: capture only a copied PID. setpgid is async-signal-safe,
            // and converting its errno to io::Error neither allocates nor locks.
            unsafe {
                cmd.pre_exec(move || {
                    rustix::process::setpgid(None, Some(group)).map_err(io::Error::from)
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        cmd.process_group(self.id.as_raw_pid());
        Ok(())
    }

    pub(in crate::olp) fn alive(&mut self) -> bool {
        // Keep the leader unreaped so its ID cannot be reused before teardown.
        matches!(self.control.read_exact(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Also reap on spawn failure and kill any workers left in the group
        // by an action that has already returned.
        let _ = kill_process_group(self.id, Signal::KILL);
        let _ = self.leader.wait();
    }
}
