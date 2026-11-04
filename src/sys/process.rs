//! Processes besides this one. PID 1 reaps everything, whoever it belonged to, so a child
//! started here is written down, and what became of it is passed on when it's reaped.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::process::{ChildStderr, Command};
use std::sync::{LazyLock, Mutex};

use tokio::sync::oneshot;

use crate::log;

/// What a process ended with, as `waitpid` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status(pub i32);

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (libc::WIFSIGNALED(self.0), libc::WEXITSTATUS(self.0)) {
            (true, _) => write!(f, "killed by signal {}", libc::WTERMSIG(self.0)),
            (false, code) => write!(f, "exit status {code}"),
        }
    }
}

static CHILDREN: LazyLock<Mutex<HashMap<u32, oneshot::Sender<Status>>>> = LazyLock::new(Default::default);

fn children() -> std::sync::MutexGuard<'static, HashMap<u32, oneshot::Sender<Status>>> {
    CHILDREN.lock().unwrap_or_else(|e| e.into_inner())
}

/// A process that's been started.
pub struct Running {
    pub pid: u32,
    pub stderr: Option<ChildStderr>,
    /// Told when it's been reaped.
    pub ended: oneshot::Receiver<Status>,
}

/// Starts `command`, and sees to it that what becomes of it isn't lost.
pub fn spawn(command: &mut Command) -> io::Result<Running> {
    // Held throughout, so the reaper can't get to it before it's written down.
    let mut children = children();
    let mut child = command.spawn()?;
    let (told, ended) = oneshot::channel();
    let pid = child.id();
    children.insert(pid, told);
    Ok(Running { pid, stderr: child.stderr.take(), ended })
}

/// A process has been reaped.
pub fn reaped(pid: u32, status: Status) {
    match children().remove(&pid) {
        Some(told) => {
            let _ = told.send(status);
        }
        None => log!("reaped pid {pid} ({status})"),
    }
}

/// Sends `signal` to a child that hasn't been reaped, whose number can't have gone to
/// anything else. Says whether it was one.
pub fn signal(pid: u32, signal: i32) -> bool {
    let children = children();
    children.contains_key(&pid) && unsafe { libc::kill(pid as i32, signal) } == 0
}

/// Kills all of them, as the system goes down.
pub fn kill_all() {
    for pid in children().keys() {
        unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
    }
}

/// For a process starting up: closes everything but `keep`, and whatever it was handed
/// from before this binary ran along with it. The standard streams stay.
pub fn close_others(keep: &[i32]) {
    let highest = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }.clamp(3, 4096) as i32;
    for fd in 3..highest {
        if !keep.contains(&fd) {
            unsafe { libc::close(fd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_says_how_it_ended() {
        assert_eq!(Status(0).to_string(), "exit status 0");
        assert_eq!(Status(3 << 8).to_string(), "exit status 3");
        assert_eq!(Status(11).to_string(), "killed by signal 11");
    }

    #[test]
    fn what_became_of_a_child_reaches_who_started_it() {
        let (told, mut ended) = oneshot::channel();
        children().insert(0x7fff_0001, told);
        assert!(ended.try_recv().is_err());
        reaped(0x7fff_0001, Status(6));
        assert_eq!(ended.try_recv(), Ok(Status(6)));
        assert!(!children().contains_key(&0x7fff_0001));
    }

    #[test]
    fn only_a_child_gets_signalled() {
        assert!(!signal(0x7fff_0002, 0));
    }
}
