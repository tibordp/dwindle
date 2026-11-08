//! Chroots: Linux userlands, such as Alpine's, that programs run in beside dwindle's own, much as
//! WSL runs distros. Each is an image, ext3 or squashfs, named in the settings under
//! `/chroots/NAME`, with a manifest of what of dwindle's it gets mounted inside it.
//!
//! A running chroot is a mount namespace holding its image and its manifest and nothing of the
//! Kindle's, with every process in it in a cgroup of its own. The first process [`spawn`]ed
//! sets the namespace up, through a loop device that lets go of the image by itself; the rest
//! join it with `setns`, from any process in the cgroup. When the last one exits, the kernel
//! tears the namespace down and the image is free: nothing here keeps track of that. [`stop`]
//! freezes the cgroup and kills what's in it.
//!
//! This needs our kernel, with cgroups and `setns` for mount namespaces: see
//! `modules/README.md`. The setting up in the new process is [`helper`]'s.

pub mod helper;

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::settings::{self, Text, keys};
use crate::sys::{self, looped, process};
use crate::{log, store};

/// Where the cgroup hierarchy is, with a group for each chroot under `chroots/`.
const CGROUP: &str = "/var/run/cgroup";
const GROUPS: &str = "/var/run/cgroup/chroots";
/// What's made here for chroots: an empty directory for each to be mounted on in its own
/// namespace, which is empty in dwindle's, and the files bound into them.
const RUN: &str = "/var/run/chroots";
const HOSTNAME: &str = "/var/run/chroots/hostname";
const LOCALTIME: &str = "/var/run/chroots/localtime";
/// `loop0` is the user store's.
const LOOPS: [&str; 7] = ["/dev/loop1", "/dev/loop2", "/dev/loop3", "/dev/loop4", "/dev/loop5", "/dev/loop6", "/dev/loop7"];
/// What a new chroot's manifest has: everything but the store.
const DEFAULT_MOUNTS: [(&str, bool); 7] =
    [("proc", false), ("sys", true), ("dev", false), ("tmp", false), ("resolv", true), ("hostname", true), ("localtime", true)];

/// Starts and joins one at a time, so two can't each start the same chroot.
static SPAWNING: Mutex<()> = Mutex::new(());

/// A chroot, as the settings have it.
#[derive(Clone, Debug, PartialEq)]
pub struct Chroot {
    pub name: String,
    pub image: String,
    pub writable: bool,
    pub user: String,
    pub mounts: Vec<Mount>,
}

/// One entry of a chroot's manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub name: String,
    pub source: String,
    pub target: String,
    pub readonly: bool,
}

/// Whom a program runs as.
#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    /// The chroot's `user`, or root if it has none.
    Default,
    User(String),
    Root,
}

/// Mounts the cgroup hierarchy and devpts, once `/var/run` is there. Without our kernel there
/// are no chroots, and the cgroup mount says so.
pub fn boot() {
    let _ = fs::create_dir_all("/dev/pts");
    if let Err(e) = sys::mount("devpts", "/dev/pts", "devpts", libc::MS_NOSUID | libc::MS_NOEXEC, Some("mode=620,gid=5")) {
        log!("chroots: mount /dev/pts: {e}");
    }
    let _ = fs::create_dir_all(CGROUP);
    match sys::mount("cgroup", CGROUP, "cgroup", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, Some("freezer,cpuacct")) {
        Ok(()) => {
            let _ = fs::create_dir_all(GROUPS);
        }
        Err(e) => log!("chroots: none on this kernel (cgroups: {e})"),
    }
    let _ = fs::create_dir_all(RUN);
}

/// Whether there can be chroots on this kernel, and if not, why.
pub fn available() -> io::Result<()> {
    if !Path::new(GROUPS).is_dir() || !Path::new("/proc/self/ns/mnt").exists() {
        return Err(io::Error::other("chroots need dwindle's kernel, with cgroups and setns for mount namespaces"));
    }
    Ok(())
}

/// What a chroot can be called: it's a directory name in several places.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && !name.starts_with(['.', '-'])
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Every chroot there's an entry for.
pub fn all() -> Vec<Chroot> {
    settings::children("/chroots").iter().filter_map(|name| get(name)).collect()
}

/// The chroot called `name`, if it has an image.
pub fn get(name: &str) -> Option<Chroot> {
    let image = settings::get_at(&keys::CHROOT_IMAGE, &[name]).0.into_owned();
    if image.is_empty() {
        return None;
    }
    let mounts = settings::children(&format!("/chroots/{name}/mounts"))
        .into_iter()
        .map(|m| Mount {
            source: settings::get_at(&keys::CHROOT_MOUNT_SOURCE, &[name, &m]).0.into_owned(),
            target: settings::get_at(&keys::CHROOT_MOUNT_TARGET, &[name, &m]).0.into_owned(),
            readonly: settings::get_at(&keys::CHROOT_MOUNT_READONLY, &[name, &m]),
            name: m,
        })
        .filter(|m| !m.source.is_empty())
        .collect();
    Some(Chroot {
        name: name.to_owned(),
        image,
        writable: settings::get_at(&keys::CHROOT_WRITABLE, &[name]),
        user: settings::get_at(&keys::CHROOT_USER, &[name]).0.into_owned(),
        mounts,
    })
}

/// What's in an image.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Filesystem {
    Ext2,
    Ext3,
    Squashfs,
}

impl Filesystem {
    fn of(file: &File) -> io::Result<Filesystem> {
        use std::os::unix::fs::FileExt;
        let mut head = [0u8; 2048];
        file.read_exact_at(&mut head, 0)?;
        if &head[..4] == b"hsqs" {
            return Ok(Filesystem::Squashfs);
        }
        if head[1024 + 56..1024 + 58] == [0x53, 0xef] {
            let compat = u32::from_le_bytes(head[1024 + 92..1024 + 96].try_into().unwrap());
            return Ok(if compat & 0x4 != 0 { Filesystem::Ext3 } else { Filesystem::Ext2 });
        }
        Err(io::Error::other("it's neither ext3 nor squashfs"))
    }

    fn kernel_name(self) -> &'static str {
        match self {
            Filesystem::Ext2 => "ext2",
            Filesystem::Ext3 => "ext3",
            Filesystem::Squashfs => "squashfs",
        }
    }
}

/// Adds an entry for the image at `image`, with the default manifest.
pub fn add(name: &str, image: &str) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::Error::other(format!("{name:?} can't be a chroot's name: letters, digits, -, _ and . only")));
    }
    if get(name).is_some() {
        return Err(io::Error::other(format!("there's a chroot called {name} already")));
    }
    if !image.starts_with('/') {
        return Err(io::Error::other("the image is given by its whole path, from /"));
    }
    let kind = Filesystem::of(&File::open(image)?).map_err(|e| io::Error::other(format!("{image}: {e}")))?;
    settings::write(|tx| {
        tx.set_at(&keys::CHROOT_IMAGE, &[name], Text(image.to_owned().into()));
        tx.set_at(&keys::CHROOT_WRITABLE, &[name], kind != Filesystem::Squashfs);
        for (source, readonly) in DEFAULT_MOUNTS {
            tx.set_at(&keys::CHROOT_MOUNT_SOURCE, &[name, source], Text(source.into()));
            tx.set_at(&keys::CHROOT_MOUNT_READONLY, &[name, source], readonly);
        }
    })
    .map_err(io::Error::other)?;
    log!("chroots: {name} added, from {image}");
    Ok(())
}

/// Removes a stopped chroot's entry, and leaves its image.
pub fn remove(name: &str) -> io::Result<()> {
    if get(name).is_none() {
        return Err(io::Error::other(format!("there's no chroot called {name}")));
    }
    if !tasks(name).is_empty() {
        return Err(io::Error::other(format!("{name} is running: chroot stop {name} first")));
    }
    settings::write(|tx| tx.reset(&format!("/chroots/{name}"))).map_err(io::Error::other)?;
    let _ = fs::remove_dir(format!("{GROUPS}/{name}"));
    log!("chroots: {name} removed");
    Ok(())
}

fn group(name: &str) -> String {
    format!("{GROUPS}/{name}")
}

/// The processes in a chroot, which are all there are if it's running.
pub fn tasks(name: &str) -> Vec<u32> {
    fs::read_to_string(format!("{}/tasks", group(name))).unwrap_or_default().lines().filter_map(|l| l.parse().ok()).collect()
}

/// The CPU time its processes have had since it was first started this boot.
pub fn cpu(name: &str) -> Option<Duration> {
    let ns = fs::read_to_string(format!("{}/cpuacct.usage", group(name))).ok()?;
    Some(Duration::from_nanos(ns.trim().parse().ok()?))
}

/// The loop device that has `image`, if one does.
pub fn loop_of(image: &str) -> Option<&'static str> {
    let image = fs::canonicalize(image).ok()?;
    LOOPS.into_iter().find(|device| {
        let name = device.trim_start_matches("/dev/");
        fs::read_to_string(format!("/sys/block/{name}/loop/backing_file")).is_ok_and(|f| Path::new(f.trim()) == image)
    })
}

/// Whether it reaches into the user store: its image is there, or its manifest has it.
fn uses_store(chroot: &Chroot) -> bool {
    let store = "/var/run/store";
    let under = |path: &str| path == store || path.starts_with("/var/run/store/");
    under(&chroot.image) || chroot.mounts.iter().any(|m| m.source == "store" || under(&m.source))
}

/// The running chroots that would keep a computer from having the store.
pub fn holding_store() -> Vec<String> {
    all().into_iter().filter(|c| uses_store(c) && !tasks(&c.name).is_empty()).map(|c| c.name).collect()
}

/// What the helper is to mount in a new namespace: (kind, source, target, read-only). Its
/// targets are inside the image; its sources are dwindle's.
fn mounts(chroot: &Chroot) -> io::Result<(Vec<[String; 4]>, Vec<u32>, Vec<String>)> {
    let (mut ops, mut groups, mut env) = (Vec::new(), Vec::new(), Vec::new());
    for m in &chroot.mounts {
        let target = |usual: &str| if m.target.is_empty() { usual.to_owned() } else { m.target.clone() };
        let ro = if m.readonly { "ro" } else { "rw" };
        let mut op = |kind: &str, source: &str, target: String| ops.push([kind.to_owned(), source.to_owned(), target, ro.to_owned()]);
        match m.source.as_str() {
            "proc" => op("proc", "proc", target("/proc")),
            "sys" => op("sysfs", "sysfs", target("/sys")),
            "dev" => op("dev", "tmpfs", target("/dev")),
            "tmp" => {
                op("tmpfs", "mode=1777", target("/tmp"));
                op("tmpfs", "mode=755", "/run".to_owned());
            }
            "resolv" => op("bind", "/var/run/resolv.conf", target("/etc/resolv.conf")),
            "hostname" => {
                fs::write(HOSTNAME, format!("{}\n", crate::net::hostname()))?;
                op("bind", HOSTNAME, target("/etc/hostname"));
            }
            "localtime" => match localtime()? {
                None => op("bind", LOCALTIME, target("/etc/localtime")),
                Some(tz) => env.push(format!("TZ={tz}")),
            },
            "store" => {
                let Some(store) = store::path() else {
                    return Err(io::Error::other("its manifest has the user store, which a computer has now"));
                };
                op("bind", &store.to_string_lossy(), target("/mnt/store"));
                groups.push(store::GROUP);
            }
            path if path.starts_with('/') => op("bind", path, target(path)),
            other => return Err(io::Error::other(format!("{}'s mount {} has an unknown source {other:?}", chroot.name, m.name))),
        }
    }
    Ok((ops, groups, env))
}

/// Writes the time zone's TZif data for `/etc/localtime`, if it's a zone with a name. One
/// given as a TZ string goes in the environment instead.
#[cfg(feature = "timezones")]
fn localtime() -> io::Result<Option<String>> {
    let zone = settings::get(&keys::TIME_ZONE).0;
    match jiff_tzdb::get(&zone) {
        Some((_, data)) => fs::write(LOCALTIME, data).map(|()| None),
        None => Ok(Some(zone.into_owned())),
    }
}

/// Without the database, it's UTC, as for dwindle.
#[cfg(not(feature = "timezones"))]
fn localtime() -> io::Result<Option<String>> {
    Ok(Some("UTC0".into()))
}

/// Starts `command` in the chroot, as `who`, with the given standard streams: with none, the
/// user's shell, as a login shell. With a `terminal` type, the streams are a terminal's, which
/// becomes the controlling terminal of a session of its own, and `TERM`. Starts the chroot first
/// if nothing's running in it. Returns once it's running, or with what kept it from running.
pub fn spawn(name: &str, who: &Who, command: &[String], terminal: Option<&str>, stdin: Stdio, stdout: Stdio, stderr: Stdio) -> io::Result<process::Running> {
    available()?;
    let chroot = get(name).ok_or_else(|| io::Error::other(format!("there's no chroot called {name}")))?;
    let _one_at_a_time = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(group(name))?;

    let mut args: Vec<String> = vec!["chroot-helper".into(), "--name".into(), name.into(), "--tasks".into(), format!("{}/tasks", group(name))];
    // What the helper gets as fd 3: the namespace to join, or the loop device to mount.
    let (fd3, starting) = match joinable(name) {
        Some(namespace) => {
            args.push("--join".into());
            (namespace, false)
        }
        None => {
            let (device, kind, readonly, looped) = attach(&chroot)?;
            let staging = format!("{RUN}/{name}");
            let _ = fs::create_dir_all(&staging);
            args.extend(["--start".into(), device.into(), kind.kernel_name().into(), (if readonly { "ro" } else { "rw" }).into(), staging]);
            (looped, true)
        }
    };
    let (ops, groups, env) = mounts(&chroot)?;
    for op in ops {
        args.push("--mount".into());
        args.extend(op);
    }
    for gid in groups {
        args.extend(["--group".into(), gid.to_string()]);
    }
    for e in env {
        args.extend(["--env".into(), e]);
    }
    if let Some(term) = terminal {
        args.push("--terminal".into());
        // A client with no TERM of its own sends none.
        if !term.is_empty() {
            args.extend(["--env".into(), format!("TERM={term}")]);
        }
    }
    match who {
        Who::Root => args.push("--root".into()),
        Who::User(user) => args.extend(["--user".into(), user.clone()]),
        Who::Default if chroot.user.is_empty() => args.push("--root".into()),
        Who::Default => args.extend(["--user".into(), chroot.user.clone()]),
    }
    args.push("--".into());
    args.extend(command.iter().cloned());

    // The helper closes its end when it execs, or says why it couldn't first.
    let (mut ready, said) = io::pipe()?;
    let mut helper = Command::new("/proc/self/exe");
    helper.args(&args).env_clear().stdin(stdin).stdout(stdout).stderr(stderr);
    let (namespace_or_loop, said_fd) = (fd3.as_raw_fd(), said.as_raw_fd());
    unsafe {
        helper.pre_exec(move || {
            pass(&[(namespace_or_loop, 3), (said_fd, 4)])?;
            Ok(())
        });
    }
    let running = process::spawn(&mut helper)?;
    drop(helper);
    drop(said);
    drop(fd3);
    let mut why = String::new();
    ready.read_to_string(&mut why)?;
    if !why.is_empty() {
        return Err(io::Error::other(why.trim_end().to_owned()));
    }
    if starting {
        log!("chroots: {name} started");
    }
    Ok(running)
}

/// Puts each `(fd, at)` at `at`, without its close-on-exec flag, whatever numbers they were.
/// In between fork and exec.
fn pass(fds: &[(RawFd, RawFd)]) -> io::Result<()> {
    let mut moved = Vec::new();
    // Out of the way first, as one could be where another goes.
    for (fd, _) in fds {
        let high = unsafe { libc::fcntl(*fd, libc::F_DUPFD, 64) };
        if high < 0 {
            return Err(io::Error::last_os_error());
        }
        moved.push(high);
    }
    for ((_, at), high) in fds.iter().zip(moved) {
        if unsafe { libc::dup2(high, *at) } < 0 {
            return Err(io::Error::last_os_error());
        }
        unsafe { libc::close(high) };
    }
    Ok(())
}

/// The mount namespace of a process in the chroot, if there's one. A pid that's still in the
/// cgroup after its namespace was opened was that process all along: one that ended and came
/// back as something else wouldn't be in there.
fn joinable(name: &str) -> Option<File> {
    for pid in tasks(name) {
        if let Ok(namespace) = File::open(format!("/proc/{pid}/ns/mnt"))
            && tasks(name).contains(&pid)
        {
            return Some(namespace);
        }
    }
    None
}

/// Points a free loop device at the chroot's image, to let go of it by itself once nothing
/// has it, and says what's on it.
fn attach(chroot: &Chroot) -> io::Result<(&'static str, Filesystem, bool, File)> {
    if chroot.image.starts_with("/var/run/store/") && store::path().is_none() {
        return Err(io::Error::other("its image is on the user store, which a computer has now"));
    }
    let probe = File::open(&chroot.image).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", chroot.image)))?;
    let kind = Filesystem::of(&probe).map_err(|e| io::Error::other(format!("{}: {e}", chroot.image)))?;
    let readonly = !chroot.writable || kind == Filesystem::Squashfs;
    let backing = File::options().read(true).write(!readonly).open(&chroot.image)?;
    let device = LOOPS
        .into_iter()
        .find(|d| looped::in_use(d).is_ok_and(|used| !used))
        .ok_or_else(|| io::Error::other("every loop device is taken: seven chroots are running"))?;
    let looped = looped::attach(device, &backing, 0, 0, looped::AUTOCLEAR, &chroot.image)?;
    Ok((device, kind, readonly, looped))
}

/// Stops everything in the chroot: freezes it, so nothing forks in between, kills it all, and
/// waits for it to be gone and the image let go of. Says how many there were.
pub fn stop(name: &str) -> io::Result<usize> {
    let group = group(name);
    let pids = tasks(name);
    if pids.is_empty() {
        return Ok(0);
    }
    let state = format!("{group}/freezer.state");
    fs::write(&state, "FROZEN")?;
    let frozen = until(Duration::from_secs(2), || fs::read_to_string(&state).is_ok_and(|s| s.trim() == "FROZEN"));
    if !frozen {
        log!("chroots: {name} didn't all freeze; killing it anyway");
    }
    let pids = tasks(name);
    for pid in &pids {
        unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
    }
    fs::write(&state, "THAWED")?;
    if !until(Duration::from_secs(5), || tasks(name).is_empty()) {
        return Err(io::Error::other(format!("{name} still has processes after being killed")));
    }
    let image = get(name).map(|c| c.image).unwrap_or_default();
    if !until(Duration::from_secs(2), || loop_of(&image).is_none()) {
        log!("chroots: {name} has stopped, but something still has its image");
    }
    log!("chroots: {name} stopped ({} processes)", pids.len());
    Ok(pids.len())
}

/// Stops them all, before the system goes down.
pub fn stop_all() {
    if available().is_err() {
        return;
    }
    for chroot in all() {
        if let Err(e) = stop(&chroot.name) {
            log!("chroots: {e}");
        }
    }
}

fn until(within: Duration, f: impl Fn() -> bool) -> bool {
    let end = Instant::now() + within;
    loop {
        if f() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_what_can_be_a_directory_anywhere() {
        for good in ["alpine", "alpine-3.22", "my_box", "a"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", ".hidden", "-x", "a/b", "a b", "ünï", &"x".repeat(33)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn what_reaches_into_the_store_is_told_apart() {
        let chroot = |image: &str, sources: &[&str]| Chroot {
            name: "c".into(),
            image: image.into(),
            writable: true,
            user: String::new(),
            mounts: sources.iter().map(|s| Mount { name: s.to_string(), source: s.to_string(), target: String::new(), readonly: false }).collect(),
        };
        assert!(uses_store(&chroot("/var/run/store/Chroots/a.ext3", &["proc"])));
        assert!(uses_store(&chroot("/var/local/a.ext3", &["proc", "store"])));
        assert!(uses_store(&chroot("/var/local/a.ext3", &["/var/run/store/Books"])));
        assert!(!uses_store(&chroot("/var/local/a.ext3", &["proc", "/var/run/storehouse"])));
    }
}
