//! Processes besides this one. PID 1 reaps everything, whoever it belonged to, so a child
//! started here is written down, and what became of it is passed on when it's reaped.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::process::{ChildStderr, ChildStdout, Command};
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

/// Who a process is to run as, which is nobody in particular.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub uid: u32,
    pub groups: Vec<u32>,
}

/// Where the numbers for apps start. Below this are stock's, and those of things like the
/// store's group.
const FIRST_UID: u32 = 10_000;
const UIDS: u32 = 50_000;

/// A number for what's called `name`, the same every time, as what it owns stays across
/// boots. FNV-1a: a test sees to it that the apps there are don't collide.
pub fn uid_of(name: &str) -> u32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    FIRST_UID + hash % UIDS
}

/// Has `command` run as `user`, with no other rights than that.
pub fn run_as(command: &mut Command, user: User) {
    use std::os::unix::process::CommandExt;
    // Only these are called in between fork and exec, and they're fine there.
    unsafe {
        command.pre_exec(move || {
            let groups: &[u32] = &user.groups;
            if libc::setgroups(groups.len() as _, groups.as_ptr().cast()) != 0 || libc::setgid(user.uid) != 0 || libc::setuid(user.uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A process that's been started.
pub struct Running {
    pub pid: u32,
    pub stdout: Option<ChildStdout>,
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
    Ok(Running { pid, stdout: child.stdout.take(), stderr: child.stderr.take(), ended })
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
    fn a_name_always_gets_the_same_number_and_not_a_low_one() {
        assert_eq!(uid_of("notes"), uid_of("notes"));
        assert_ne!(uid_of("notes"), uid_of("files"));
        for name in ["", "a", "notes", "a very long name indeed"] {
            assert!((FIRST_UID..FIRST_UID + UIDS).contains(&uid_of(name)));
        }
    }

    #[test]
    fn only_a_child_gets_signalled() {
        assert!(!signal(0x7fff_0002, 0));
    }
}
