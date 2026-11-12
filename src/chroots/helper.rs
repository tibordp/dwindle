//! The chroot helper, run as `dwindle chroot-helper …` in a new process to put it in a chroot
//! and become the program asked for. Starting a chroot, it makes a mount namespace, mounts the
//! image from the loop device it's given and the manifest under it, and `pivot_root`s in,
//! leaving nothing of the Kindle's in there. It makes a UTS namespace too, where the kernel has
//! them, with the hostname and, if the chroot says one, a kernel release of its own. Joining
//! one, it `setns`es into the namespaces it's given. Then it goes in the chroot's cgroup,
//! becomes the user, and execs.
//!
//! fd 3 is the loop device or the mount namespace, and fd 5 the UTS namespace when joining one
//! that has it. fd 4 is how it tells PID 1 the error: it closes at the exec, so PID 1
//! reading nothing means it ran.

use std::ffi::{CString, OsStr};
use std::fs;
use std::io::{self, Write as _};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use crate::sys::{self, process};

const NAMESPACE_OR_LOOP: i32 = 3;
const SAY: i32 = 4;
const UTS: i32 = 5;
/// As an app: a little behind the app on screen and PID 1. They get no limit on memory, as
/// much in a distro reserves more than it uses; they go first when it runs out.
const NICE: libc::c_int = 5;
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

struct Start {
    device: String,
    filesystem: String,
    readonly: bool,
    staging: String,
    hostname: String,
    /// The release `uname -r` gives in it, if not the kernel's own.
    release: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Unpack,
    Pack,
}

#[derive(Default)]
struct Args {
    tasks: String,
    start: Option<Start>,
    /// Joining, there's a UTS namespace to join as well.
    join_uts: bool,
    mounts: Vec<[String; 4]>,
    user: Option<String>,
    groups: Vec<u32>,
    env: Vec<String>,
    /// Its standard streams are a terminal's, to be its controlling terminal.
    terminal: bool,
    /// Unpacking or packing, instead of running anything.
    job: Option<Job>,
    command: Vec<String>,
}

/// Tells PID 1 why, and ends.
fn fail(why: impl std::fmt::Display) -> ! {
    let mut say = unsafe { fs::File::from_raw_fd(SAY) };
    let _ = write!(say, "{why}");
    std::process::exit(126)
}

fn parse(args: &[String]) -> Option<Args> {
    let mut parsed = Args::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut next = || it.next().cloned();
        match arg.as_str() {
            "--name" => drop(next()?),
            "--tasks" => parsed.tasks = next()?,
            "--join" => {}
            "--join-uts" => parsed.join_uts = true,
            "--start" => {
                parsed.start = Some(Start { device: next()?, filesystem: next()?, readonly: next()? == "ro", staging: next()?, hostname: String::new(), release: None });
            }
            "--hostname" => parsed.start.as_mut()?.hostname = next()?,
            "--release" => parsed.start.as_mut()?.release = Some(next()?),
            "--mount" => parsed.mounts.push([next()?, next()?, next()?, next()?]),
            "--root" => parsed.user = None,
            "--user" => parsed.user = Some(next()?),
            "--group" => parsed.groups.push(next()?.parse().ok()?),
            "--env" => parsed.env.push(next()?),
            "--terminal" => parsed.terminal = true,
            "--unpack" => parsed.job = Some(Job::Unpack),
            "--pack" => parsed.job = Some(Job::Pack),
            "--" => {
                parsed.command = it.cloned().collect();
                break;
            }
            _ => return None,
        }
    }
    Some(parsed)
}

pub fn main(args: &[String]) -> ! {
    process::close_others(&[NAMESPACE_OR_LOOP, SAY, UTS]);
    sys::log::to_stderr_only();
    unsafe { libc::fcntl(SAY, libc::F_SETFD, libc::FD_CLOEXEC) };
    let Some(args) = parse(args) else { fail("the chroot helper got arguments it doesn't understand") };
    // A session of its own, with the terminal it was given as its controlling terminal, so
    // that ^C reaches the foreground process group, and hanging up reaches everything.
    if args.terminal && (unsafe { libc::setsid() } < 0 || unsafe { libc::ioctl(0, libc::TIOCSCTTY, 0) } != 0) {
        fail(format!("taking the terminal: {}", io::Error::last_os_error()));
    }
    // Opened while dwindle's paths can still be reached.
    let tasks = fs::OpenOptions::new().write(true).open(&args.tasks).unwrap_or_else(|e| fail(format!("{}: {e}", args.tasks)));
    match &args.start {
        Some(start) => enter_new(start, &args.mounts).unwrap_or_else(|e| fail(e)),
        None => {
            if unsafe { libc::setns(NAMESPACE_OR_LOOP, libc::CLONE_NEWNS) } != 0 {
                fail(format!("joining the chroot's namespace: {}", io::Error::last_os_error()));
            }
            if args.join_uts && unsafe { libc::setns(UTS, libc::CLONE_NEWUTS) } != 0 {
                fail(format!("joining the chroot's UTS namespace: {}", io::Error::last_os_error()));
            }
        }
    }
    unsafe { libc::close(NAMESPACE_OR_LOOP) };
    // Only if it was given one: otherwise fd 5 may be something it's opened since.
    if args.join_uts {
        unsafe { libc::close(UTS) };
    }
    // In the cgroup only now, so that nothing joins the namespace this came from.
    if let Err(e) = (&tasks).write_all(std::process::id().to_string().as_bytes()) {
        fail(format!("joining the chroot's cgroup: {e}"));
    }
    drop(tasks);
    match args.job {
        Some(job) => work(job, &args.mounts),
        None => become_user(&args),
    }
}

/// Unpacks or packs, as root, on the image alone: in a copy of the namespace with the manifest's
/// mounts taken off, so that an archive reaches nothing of dwindle's, the store included, and
/// the files under the manifest's mounts are there. Says how it went on stderr, and ends.
fn work(job: Job, mounts: &[[String; 4]]) -> ! {
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        fail(format!("creating a mount namespace: {}", io::Error::last_os_error()));
    }
    // The deepest first, though taking one off takes the mounts under it too.
    let mut targets: Vec<&str> = mounts.iter().map(|m| m[2].as_str()).collect();
    targets.sort_by_key(|t| std::cmp::Reverse(t.matches('/').count()));
    for target in targets {
        if let Ok(c) = CString::new(target) {
            unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH) };
        }
    }
    // Under way: PID 1 stops waiting to hear otherwise.
    unsafe { libc::close(SAY) };
    let done = match job {
        Job::Unpack => super::archive::unpack(io::stdin().lock(), Path::new("/")),
        Job::Pack => super::archive::pack(io::stdout().lock(), Path::new("/")),
    };
    match done {
        Ok(said) => {
            eprintln!("{said}");
            std::process::exit(0)
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1)
        }
    }
}

/// A namespace of its own, holding the image and the manifest's mounts and nothing else.
fn enter_new(start: &Start, mounts: &[[String; 4]]) -> io::Result<()> {
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        return Err(context("creating a mount namespace", io::Error::last_os_error()));
    }
    own_uts(start)?;
    let root = Path::new(&start.staging);
    let flags = if start.readonly { libc::MS_RDONLY } else { 0 };
    // Amazon's kernel has ext3 default to data=writeback, after which a reset can leave a file
    // just written holding its blocks' old data; ordered writes the data first.
    // And with barriers off, as they are by default, nothing makes the journal's order hold:
    // through a loop device, writes are only the image's pages in the page cache, written back
    // in any order. A barrier is a flush, which the loop device makes an fsync of the image.
    let options = (start.filesystem == "ext3").then_some("data=ordered,barrier=1");
    sys::mount(&start.device, &start.staging, &start.filesystem, flags, options).map_err(|e| context(&format!("mounting {}", start.device), e))?;
    for [kind, source, target, readonly] in mounts {
        let at = root.join(target.trim_start_matches('/'));
        mount_one(kind, source, &at, readonly == "ro", !start.readonly).map_err(|e| context(&format!("mounting {kind} on {target}"), e))?;
    }
    // The old root goes on top of the new one, and comes off again, leaving the new one. On
    // 3.0, "." after the pivot is still the new root underneath, so the old one is reached
    // through a descriptor kept from before, as runc does.
    let old_root = fs::File::open("/")?;
    std::env::set_current_dir(root)?;
    let dot = CString::new(".").unwrap();
    if unsafe { libc::syscall(libc::SYS_pivot_root, dot.as_ptr(), dot.as_ptr()) } != 0 {
        return Err(context("pivot_root", io::Error::last_os_error()));
    }
    if unsafe { libc::fchdir(std::os::fd::AsRawFd::as_raw_fd(&old_root)) } != 0 || unsafe { libc::umount2(dot.as_ptr(), libc::MNT_DETACH) } != 0 {
        return Err(context("detaching the old root", io::Error::last_os_error()));
    }
    drop(old_root);
    std::env::set_current_dir("/")
}

/// A UTS namespace of its own, with the hostname, and the release if it's given one, written
/// while dwindle's `/proc` can still be reached. A kernel without them leaves it in dwindle's,
/// which is fine unless it was to have a release of its own.
fn own_uts(start: &Start) -> io::Result<()> {
    if unsafe { libc::unshare(libc::CLONE_NEWUTS) } != 0 {
        let e = io::Error::last_os_error();
        return match &start.release {
            Some(_) => Err(context("setting the chroot's kernel release needs dwindle's kernel, which has UTS namespaces", e)),
            None => Ok(()),
        };
    }
    let name = start.hostname.as_bytes();
    if unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) } != 0 {
        return Err(context("setting the hostname", io::Error::last_os_error()));
    }
    if let Some(release) = &start.release {
        fs::write("/proc/sys/kernel/osrelease", release).map_err(|e| context("setting the kernel release", e))?;
    }
    Ok(())
}

fn context(what: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{what}: {e}"))
}

/// Makes sure there's a directory, or a file to bind a file onto, at `at`. On a read-only
/// image, it has to be there already.
fn make_room(at: &Path, directory: bool, writable: bool) -> io::Result<()> {
    match fs::symlink_metadata(at) {
        // A link would be followed out of the image.
        Ok(m) if m.file_type().is_symlink() && writable => fs::remove_file(at)?,
        Ok(m) if m.file_type().is_symlink() => return Err(io::Error::other(format!("{} is a symlink, and the image is read-only", at.display()))),
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && writable => {}
        Err(e) => return Err(e),
    }
    if directory {
        fs::create_dir_all(at)
    } else {
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(at, b"")
    }
}

fn mount_one(kind: &str, source: &str, at: &Path, readonly: bool, writable: bool) -> io::Result<()> {
    let target = at.to_string_lossy();
    let ro = if readonly { libc::MS_RDONLY } else { 0 };
    let common = libc::MS_NOSUID | libc::MS_NODEV;
    match kind {
        "proc" => {
            make_room(at, true, writable)?;
            sys::mount("proc", &target, "proc", common | libc::MS_NOEXEC | ro, None)
        }
        "sysfs" => {
            make_room(at, true, writable)?;
            sys::mount("sysfs", &target, "sysfs", common | libc::MS_NOEXEC | ro, None)
        }
        "tmpfs" => {
            make_room(at, true, writable)?;
            sys::mount("tmpfs", &target, "tmpfs", common | ro, Some(source))
        }
        "dev" => {
            make_room(at, true, writable)?;
            sys::mount("tmpfs", &target, "tmpfs", libc::MS_NOSUID, Some("mode=755"))?;
            make_dev(at)
        }
        "bind" => {
            let directory = fs::metadata(source)?.is_dir();
            make_room(at, directory, writable)?;
            sys::mount(source, &target, "", libc::MS_BIND | libc::MS_REC, None)?;
            if readonly {
                sys::mount("", &target, "", libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY, None)?;
            }
            Ok(())
        }
        _ => Err(io::Error::other("unknown mount type")),
    }
}

/// A `/dev` with the devices programs expect and nothing of the Kindle's: no disks.
fn make_dev(dev: &Path) -> io::Result<()> {
    for (name, major, minor) in [("null", 1, 3), ("zero", 1, 5), ("full", 1, 7), ("random", 1, 8), ("urandom", 1, 9), ("tty", 5, 0), ("ptmx", 5, 2)] {
        let path = dev.join(name);
        let path_c = CString::new(path.as_os_str().as_bytes()).unwrap();
        if unsafe { libc::mknod(path_c.as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(major, minor)) } != 0 {
            return Err(context(name, io::Error::last_os_error()));
        }
        // Not as the umask has it.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    }
    fs::create_dir(dev.join("pts"))?;
    sys::mount("/dev/pts", &dev.join("pts").to_string_lossy(), "", libc::MS_BIND, None)?;
    fs::create_dir(dev.join("shm"))?;
    sys::mount("tmpfs", &dev.join("shm").to_string_lossy(), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=1777"))?;
    for (name, to) in [("fd", "/proc/self/fd"), ("stdin", "/proc/self/fd/0"), ("stdout", "/proc/self/fd/1"), ("stderr", "/proc/self/fd/2")] {
        symlink(to, dev.join(name))?;
    }
    Ok(())
}

/// A user as `/etc/passwd` has them.
struct User {
    name: String,
    uid: u32,
    gid: u32,
    home: String,
    shell: String,
}

fn passwd_in(text: &str, f: impl Fn(&User) -> bool) -> Option<User> {
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [name, _, uid, gid, _, home, shell] = fields.as_slice() else { return None };
        let user = User { name: name.to_string(), uid: uid.parse().ok()?, gid: gid.parse().ok()?, home: home.to_string(), shell: shell.to_string() };
        f(&user).then_some(user)
    })
}

/// The number of the group called `name`.
fn group_named(name: &str) -> Option<u32> {
    let text = fs::read_to_string("/etc/group").ok()?;
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == name).then(|| fields.nth(1)?.parse().ok())?
    })
}

/// The groups `/etc/group` puts `user` in, besides their own.
fn groups_of(user: &str) -> Vec<u32> {
    let text = fs::read_to_string("/etc/group").unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            let [_, _, gid, members] = fields.as_slice() else { return None };
            members.split(',').any(|m| m == user).then(|| gid.parse().ok())?
        })
        .collect()
}

/// Who `given` is, with the chroot's `/etc/passwd`, if it has one, as `text`: a name there, or
/// a uid, or uid:gid, which needs no entry. One with none has home `/` and the shell `/bin/sh`.
fn user_for(given: &str, text: &str) -> Option<User> {
    let (uid, gid) = match given.split_once(':') {
        Some((uid, gid)) => (uid.parse::<u32>().ok(), Some(gid.parse::<u32>().ok()?)),
        None => (given.parse::<u32>().ok(), None),
    };
    let Some(uid) = uid else { return passwd_in(text, |u| u.name == given) };
    let mut user = passwd_in(text, |u| u.uid == uid).unwrap_or(User { name: uid.to_string(), uid, gid: uid, home: "/".into(), shell: "/bin/sh".into() });
    if let Some(gid) = gid {
        user.gid = gid;
    }
    Some(user)
}

fn become_user(args: &Args) -> ! {
    let text = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let user = match &args.user {
        Some(given) => user_for(given, &text).unwrap_or_else(|| fail(format!("no user {given} in the chroot's /etc/passwd"))),
        None => passwd_in(&text, |u| u.uid == 0).unwrap_or(User { name: "root".into(), uid: 0, gid: 0, home: "/root".into(), shell: "/bin/sh".into() }),
    };
    let mut groups = vec![user.gid];
    groups.extend(groups_of(&user.name));
    groups.extend(&args.groups);
    groups.sort_unstable();
    groups.dedup();
    let _ = fs::write("/proc/self/oom_score_adj", "1000");
    // The terminal is theirs, and the group tty's, as login gives it.
    if args.terminal {
        let tty = group_named("tty").unwrap_or(user.gid);
        unsafe {
            libc::fchown(0, user.uid, tty);
            libc::fchmod(0, 0o620);
        }
    }
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, NICE);
        if libc::setgroups(groups.len() as _, groups.as_ptr()) != 0 || libc::setgid(user.gid) != 0 || libc::setuid(user.uid) != 0 {
            fail(format!("switching to user {}: {}", user.name, io::Error::last_os_error()));
        }
    }
    let shell = if user.shell.is_empty() { "/bin/sh".to_owned() } else { user.shell.clone() };
    let mut env = vec![
        format!("HOME={}", user.home),
        format!("USER={}", user.name),
        format!("LOGNAME={}", user.name),
        format!("SHELL={shell}"),
        format!("PATH={PATH}"),
    ];
    env.extend(args.env.iter().cloned());
    if std::env::set_current_dir(&user.home).is_err() {
        let _ = std::env::set_current_dir("/");
    }
    // With nothing to run, the shell, as a login shell: its name with a - in front.
    let (program, argv): (String, Vec<String>) = match args.command.split_first() {
        Some((first, _)) => (first.clone(), args.command.clone()),
        None => {
            let base = Path::new(&shell).file_name().map_or("sh".into(), |b| b.to_string_lossy().into_owned());
            (shell.clone(), vec![format!("-{base}")])
        }
    };
    let path = find(&program).unwrap_or_else(|| fail(format!("{program}: not found in the chroot")));
    let c = |s: &str| CString::new(s).unwrap_or_else(|_| fail("an argument has a NUL in it"));
    let path_c = CString::new(path.as_os_str().as_bytes()).unwrap();
    let argv_c: Vec<CString> = argv.iter().map(|a| c(a)).collect();
    let env_c: Vec<CString> = env.iter().map(|e| c(e)).collect();
    let mut argv_p: Vec<*const libc::c_char> = argv_c.iter().map(|a| a.as_ptr()).collect();
    argv_p.push(std::ptr::null());
    let mut env_p: Vec<*const libc::c_char> = env_c.iter().map(|e| e.as_ptr()).collect();
    env_p.push(std::ptr::null());
    unsafe { libc::execve(path_c.as_ptr(), argv_p.as_ptr(), env_p.as_ptr()) };
    let e = io::Error::last_os_error();
    let mut say = unsafe { fs::File::from_raw_fd(SAY) };
    let _ = write!(say, "{program}: {e}");
    std::process::exit(127)
}

/// Where `program` is: as given if it has a `/`, else the first of `PATH`'s that's there.
fn find(program: &str) -> Option<std::path::PathBuf> {
    if program.contains('/') {
        return Some(program.into());
    }
    PATH.split(':').map(|dir| Path::new(dir).join(OsStr::new(program))).find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/ash\nme:x:1000:1000::/home/me:/bin/sh\n";

    #[test]
    fn a_user_is_a_name_or_a_uid_with_or_without_an_entry() {
        let me = user_for("me", PASSWD).unwrap();
        assert_eq!((me.uid, me.gid, me.home.as_str()), (1000, 1000, "/home/me"));
        let by_uid = user_for("1000", PASSWD).unwrap();
        assert_eq!((by_uid.name.as_str(), by_uid.home.as_str()), ("me", "/home/me"));
        let with_gid = user_for("1000:50", PASSWD).unwrap();
        assert_eq!((with_gid.uid, with_gid.gid), (1000, 50));
        // With no entry, or no /etc/passwd at all.
        let bare = user_for("2000", "").unwrap();
        assert_eq!((bare.name.as_str(), bare.uid, bare.gid, bare.home.as_str(), bare.shell.as_str()), ("2000", 2000, 2000, "/", "/bin/sh"));
        assert!(user_for("nobody", PASSWD).is_none());
        assert!(user_for("1000:x", PASSWD).is_none());
    }
}
