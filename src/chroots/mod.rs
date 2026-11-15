//! Chroots: Linux userlands, such as Alpine's, that programs run in beside dwindle's own, much as
//! WSL runs distros. Each is an image, ext3 or squashfs, named in the settings under
//! `/chroots/NAME`, with a manifest of the parts of dwindle's system mounted inside it.
//!
//! A running chroot is a mount namespace holding its image and its manifest and nothing of the
//! Kindle's, with every process in it in a cgroup of its own. The first process [`spawn`]ed
//! sets the namespace up, through a loop device that lets go of the image by itself; the rest
//! join it with `setns`, from any process in the cgroup. When the last one exits, the kernel
//! tears the namespace down and the image is free: nothing here keeps track of that. [`stop`]
//! freezes the cgroup and kills its processes.
//!
//! This needs cgroups and `setns` for mount namespaces, which our kernels have and Amazon's
//! 3.0 doesn't: see `modules/README.md`. The Kindle basic 10th generation's kernel has no
//! cgroup controllers dwindle uses, so there the cgroups are a hierarchy with none, which says
//! which processes are a chroot's and no more. The setting up in the new process is
//! [`helper`]'s.

mod archive;
pub mod helper;
pub mod jobs;

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::changes::{self, Change};
use crate::settings::{self, Text, keys};
use crate::sys::{self, looped, process};
use crate::{log, store};

/// Where the cgroup hierarchy is, with a group for each chroot under `chroots/`.
const CGROUP: &str = "/var/run/cgroup";
const GROUPS: &str = "/var/run/cgroup/chroots";
/// The files made here for chroots: an empty directory for each to be mounted on in its own
/// namespace, which is empty in dwindle's, and the files bound into them.
const RUN: &str = "/var/run/chroots";
const HOSTNAME: &str = "/var/run/chroots/hostname";
const LOCALTIME: &str = "/var/run/chroots/localtime";
/// `loop0` is the user store's.
const LOOPS: [&str; 7] = ["/dev/loop1", "/dev/loop2", "/dev/loop3", "/dev/loop4", "/dev/loop5", "/dev/loop6", "/dev/loop7"];
/// A new chroot's manifest: everything but the store.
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
    /// The release `uname -r` gives in it: empty for the kernel's own.
    pub release: String,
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

/// The helper's job in the chroot, as root for all but running a program.
#[derive(Clone, Copy, Debug)]
pub enum What<'a> {
    /// Runs this, or with nothing, the user's shell.
    Run(&'a [String]),
    /// Unpacks the tar archive, gzipped or not, on its stdin into the image.
    Unpack,
    /// Writes the image as a gzipped tar archive to its stdout.
    Pack,
}

/// Whom a program runs as.
#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    /// The chroot's `user`, or root if it has none.
    Default,
    User(String),
    Root,
}

/// Mounts the cgroup hierarchy and devpts, once `/var/run` is there: with the freezer, which
/// stops a chroot with nothing forking in between, and CPU accounting, or where the kernel has
/// neither, a hierarchy with no controllers. A kernel with no cgroups has no chroots, and the
/// mount says so.
pub fn boot() {
    let _ = fs::create_dir_all("/dev/pts");
    if let Err(e) = sys::mount("devpts", "/dev/pts", "devpts", libc::MS_NOSUID | libc::MS_NOEXEC, Some("mode=620,gid=5")) {
        log!("chroots: mount /dev/pts: {e}");
    }
    let _ = fs::create_dir_all(CGROUP);
    let mount = |options| sys::mount("cgroup", CGROUP, "cgroup", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, Some(options));
    let mounted = mount("freezer,cpuacct").or_else(|e| {
        log!("chroots: no freezer or CPU accounting on this kernel ({e}); stopping a chroot kills its processes in rounds");
        mount("none,name=dwindle")
    });
    match mounted {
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
        return Err(io::Error::other("chroots need cgroups and mount namespaces, which this kernel doesn't have"));
    }
    Ok(())
}

/// Whether this kernel lets a chroot have a kernel release of its own: `osrelease` is
/// writable, in a UTS namespace of the chroot's, only where the kernel was patched for it,
/// which also makes the file 0644 rather than 0444 (`modules/wario/patches/0003-uts-release.patch`).
pub fn release_settable() -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata("/proc/sys/kernel/osrelease").is_ok_and(|m| m.permissions().mode() & 0o200 != 0)
}

/// Whether `release` can be a chroot's kernel release: it must fit in `uname`'s field, as one
/// word, since scripts use it as one, in paths and comparisons. Empty is the kernel's own.
pub fn valid_release(release: &str) -> bool {
    release.len() <= 64 && !release.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Whether `name` can be a chroot's name: it's a directory name in several places.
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
        release: settings::get_at(&keys::CHROOT_RELEASE, &[name]).0.into_owned(),
        mounts,
    })
}

/// An image's filesystem.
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
        Err(io::Error::other("not an ext3 or squashfs image"))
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
        return Err(io::Error::other(format!("{name:?} isn't a valid name: use letters, digits, -, _ and .")));
    }
    if get(name).is_some() {
        return Err(io::Error::other(format!("{name} already exists")));
    }
    if !image.starts_with('/') {
        return Err(io::Error::other("the image path must start with /"));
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
    changes::notify(Change::Chroots);
    Ok(())
}

/// Removes a stopped chroot's entry, and leaves its image.
pub fn remove(name: &str) -> io::Result<()> {
    if get(name).is_none() {
        return Err(io::Error::other(format!("no chroot named {name}")));
    }
    if !tasks(name).is_empty() {
        return Err(io::Error::other(format!("{name} is running: chroot stop {name} first")));
    }
    settings::write(|tx| tx.reset(&format!("/chroots/{name}"))).map_err(io::Error::other)?;
    let _ = fs::remove_dir(format!("{GROUPS}/{name}"));
    log!("chroots: {name} removed");
    changes::notify(Change::Chroots);
    Ok(())
}

/// Stops `name` and removes it, with its image if `image`. A chroot being made or exported
/// can't be.
pub fn remove_stopping(name: &str, image: bool) -> io::Result<()> {
    if jobs::busy(name) {
        return Err(io::Error::other(format!("{name} is being created or exported")));
    }
    let chroot = get(name).ok_or_else(|| io::Error::other(format!("no chroot named {name}")))?;
    stop(name)?;
    remove(name)?;
    if image {
        fs::remove_file(&chroot.image).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", chroot.image)))?;
        log!("chroots: {} removed", chroot.image);
    }
    Ok(())
}

/// Changes one of `name`'s settings; its mounts change the next time it starts.
pub fn configure(name: &str, setting: &dwindle_api::chroot::Setting) -> io::Result<()> {
    use dwindle_api::chroot::Setting;
    if let Setting::Release(release) = setting
        && !valid_release(release)
    {
        return Err(io::Error::other("a kernel release can be at most 64 characters, with no spaces"));
    }
    let chroot = get(name).ok_or_else(|| io::Error::other(format!("no chroot named {name}")))?;
    settings::write(|tx| match setting {
        Setting::Writable(on) => tx.set_at(&keys::CHROOT_WRITABLE, &[name], *on),
        Setting::User(user) => tx.set_at(&keys::CHROOT_USER, &[name], Text(user.clone().into())),
        Setting::Release(release) => tx.set_at(&keys::CHROOT_RELEASE, &[name], Text(release.clone().into())),
        Setting::Mount(source, on) => {
            let had: Vec<&Mount> = chroot.mounts.iter().filter(|m| m.source == *source).collect();
            if *on && had.is_empty() {
                let readonly = DEFAULT_MOUNTS.iter().find(|(s, _)| s == source).is_some_and(|(_, ro)| *ro);
                tx.set_at(&keys::CHROOT_MOUNT_SOURCE, &[name, source], Text(source.clone().into()));
                tx.set_at(&keys::CHROOT_MOUNT_READONLY, &[name, source], readonly);
            }
            if !on {
                for m in had {
                    tx.reset(&format!("/chroots/{name}/mounts/{}", m.name));
                }
            }
        }
    })
    .map_err(io::Error::other)?;
    changes::notify(Change::Chroots);
    Ok(())
}

/// The chroots as the API lists them: how big, how full while running, and the system each
/// holds, which is read from a running one's `/etc/os-release` and kept for when it isn't.
pub fn listing() -> dwindle_api::chroot::Listing {
    let chroots = all()
        .into_iter()
        .map(|c| {
            let pids = tasks(&c.name);
            let size = fs::metadata(&c.image).map_or(0, |m| m.len());
            let mut system = settings::get_at(&keys::CHROOT_SYSTEM, &[&c.name]).0.into_owned();
            let mut used = None;
            if let Some(pid) = pids.first() {
                let root = format!("/proc/{pid}/root");
                used = used_bytes(Path::new(&root));
                if let Some(now) = os_release(Path::new(&root))
                    && now != system
                {
                    let _ = settings::write(|tx| tx.set_at(&keys::CHROOT_SYSTEM, &[&c.name], Text(now.clone().into())));
                    system = now;
                }
            }
            dwindle_api::chroot::Chroot {
                processes: pids.len() as u32,
                system,
                size,
                used,
                writable: c.writable,
                user: c.user,
                release: c.release,
                release_settable: release_settable(),
                mounts: c.mounts.into_iter().map(|m| m.source).collect(),
                name: c.name,
                image: c.image,
            }
        })
        .collect();
    dwindle_api::chroot::Listing { chroots, jobs: jobs::all() }
}

/// How much of the filesystem at `root` is in use.
fn used_bytes(root: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(root.as_os_str().as_encoded_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    Some((stats.f_blocks - stats.f_bfree) as u64 * stats.f_frsize as u64)
}

/// The system's name in the `/etc/os-release` under `root`.
fn os_release(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join("etc/os-release")).or_else(|_| fs::read_to_string(root.join("usr/lib/os-release"))).ok()?;
    system_name(&text)
}

/// The system's name in an `os-release`: its PRETTY_NAME, or NAME and VERSION_ID.
fn system_name(text: &str) -> Option<String> {
    let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().trim_matches('"').to_owned());
    field("PRETTY_NAME").or_else(|| Some(format!("{} {}", field("NAME")?, field("VERSION_ID").unwrap_or_default()).trim().to_owned()))
}

/// The free space on the store, and the archives there a chroot can be made from.
pub fn room() -> dwindle_api::chroot::Room {
    let store = store::path();
    let free = store.as_ref().and_then(|s| free_bytes(s).ok());
    let mut archives = Vec::new();
    if let Some(store) = &store {
        find_archives(store, 3, &mut archives);
    }
    archives.sort();
    dwindle_api::chroot::Room { free, most: FAT_MOST, archives }
}

fn find_archives(dir: &Path, depth: u32, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() && depth > 0 => find_archives(&path, depth - 1, out),
            Ok(t) if t.is_file() && [".tar", ".tar.gz", ".tgz"].iter().any(|e| name.to_ascii_lowercase().ends_with(e)) => out.push(path.to_string_lossy().into_owned()),
            _ => {}
        }
    }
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

/// The mounts the helper is to make in a new namespace: (kind, source, target, read-only). Its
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
                    return Err(io::Error::other(format!("{} mounts the user store, which a computer is using as a drive", chroot.name)));
                };
                op("bind", &store.to_string_lossy(), target("/mnt/store"));
                groups.push(store::GROUP);
            }
            path if path.starts_with('/') => op("bind", path, target(path)),
            other => return Err(io::Error::other(format!("{}: mount {} has an unknown source {other:?}", chroot.name, m.name))),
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

/// Starts `what` in the chroot, with the given standard streams. A program runs as `who`,
/// with no command the user's shell, as a login shell; with a `terminal` type, the streams are
/// a terminal's, which becomes the controlling terminal of a session of its own, and `TERM`.
/// Unpacking and packing are root's, on the image alone: see [`helper`]. Starts the chroot
/// first if nothing's running in it. Returns once it's under way, or with the error that kept
/// it from starting.
pub fn spawn(name: &str, who: &Who, what: What, terminal: Option<&str>, stdin: Stdio, stdout: Stdio, stderr: Stdio) -> io::Result<process::Running> {
    available()?;
    let chroot = get(name).ok_or_else(|| io::Error::other(format!("no chroot named {name}")))?;
    let _one_at_a_time = SPAWNING.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(group(name))?;

    let mut args: Vec<String> = vec!["chroot-helper".into(), "--name".into(), name.into(), "--tasks".into(), format!("{}/tasks", group(name))];
    // The helper's fd 3: the namespace to join, or the loop device to mount; and as
    // fd 5, the UTS namespace to join, if there's one.
    let (fd3, uts, starting) = match joinable(name) {
        Some((namespace, uts)) => {
            args.push("--join".into());
            if uts.is_some() {
                args.push("--join-uts".into());
            }
            (namespace, uts, false)
        }
        None => {
            let (device, kind, readonly, looped) = attach(&chroot)?;
            let staging = format!("{RUN}/{name}");
            let _ = fs::create_dir_all(&staging);
            args.extend(["--start".into(), device.into(), kind.kernel_name().into(), (if readonly { "ro" } else { "rw" }).into(), staging]);
            args.extend(["--hostname".into(), crate::net::hostname()]);
            if !chroot.release.is_empty() {
                args.extend(["--release".into(), chroot.release.clone()]);
            }
            (looped, None, true)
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
    let command = match what {
        What::Run(command) => command,
        What::Unpack | What::Pack => {
            args.push((if matches!(what, What::Unpack) { JOB_UNPACK } else { JOB_PACK }).into());
            &[]
        }
    };
    match who {
        _ if !matches!(what, What::Run(_)) => args.push("--root".into()),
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
    let uts_fd = uts.as_ref().map(|f| f.as_raw_fd());
    unsafe {
        helper.pre_exec(move || {
            let mut fds = vec![(namespace_or_loop, 3), (said_fd, 4)];
            fds.extend(uts_fd.map(|fd| (fd, 5)));
            pass(&fds)?;
            Ok(())
        });
    }
    let running = process::spawn(&mut helper)?;
    drop(helper);
    drop(said);
    drop(fd3);
    drop(uts);
    let mut why = String::new();
    ready.read_to_string(&mut why)?;
    if !why.is_empty() {
        return Err(io::Error::other(why.trim_end().to_owned()));
    }
    if starting {
        log!("chroots: {name} started");
        changes::notify(Change::Chroots);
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

/// How a helper unpacking or packing says so, on its command line, which is still its own: it
/// doesn't exec. Its namespace is a copy without the manifest, not the chroot's to join.
const JOB_UNPACK: &str = "--unpack";
const JOB_PACK: &str = "--pack";

fn is_job(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|line| line.split(|b| *b == 0).any(|arg| arg == JOB_UNPACK.as_bytes() || arg == JOB_PACK.as_bytes()))
}

/// The mount namespace of a process in the chroot, if there's one. A pid that's still in the
/// cgroup after its namespace was opened was that process all along: one that ended and came
/// back as something else wouldn't be in there.
fn joinable(name: &str) -> Option<(File, Option<File>)> {
    for pid in tasks(name) {
        if !is_job(pid)
            && let Ok(namespace) = File::open(format!("/proc/{pid}/ns/mnt"))
        {
            // On a kernel without UTS namespaces, there's no such file, and nothing to join.
            let uts = File::open(format!("/proc/{pid}/ns/uts")).ok();
            if tasks(name).contains(&pid) {
                return Some((namespace, uts));
            }
        }
    }
    None
}

/// Points a free loop device at the chroot's image, to let go of it by itself once nothing
/// has it, and says which filesystem is on it. If one has it already, mounted by something that
/// isn't the chroot's namespace (an unpacking, or a file still open in there), it's that one: two
/// devices on the one image would be two filesystems writing the same blocks. Holding it open
/// keeps it from letting go before the helper's mounted it.
fn attach(chroot: &Chroot) -> io::Result<(&'static str, Filesystem, bool, File)> {
    if chroot.image.starts_with("/var/run/store/") && store::path().is_none() {
        return Err(io::Error::other(format!("the image of {} is on the user store, which a computer is using as a drive", chroot.name)));
    }
    let probe = File::open(&chroot.image).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", chroot.image)))?;
    let kind = Filesystem::of(&probe).map_err(|e| io::Error::other(format!("{}: {e}", chroot.image)))?;
    let readonly = !chroot.writable || kind == Filesystem::Squashfs;
    if let Some(device) = loop_of(&chroot.image) {
        let looped = File::options().read(true).write(!readonly).open(device)?;
        if loop_of(&chroot.image) == Some(device) {
            return Ok((device, kind, readonly, looped));
        }
    }
    let backing = File::options().read(true).write(!readonly).open(&chroot.image)?;
    let device = LOOPS
        .into_iter()
        .find(|d| looped::in_use(d).is_ok_and(|used| !used))
        .ok_or_else(|| io::Error::other("no free loop device: at most seven chroots can run at once"))?;
    let looped = looped::attach(device, &backing, 0, 0, looped::AUTOCLEAR, &chroot.image)?;
    Ok((device, kind, readonly, looped))
}

/// The biggest image FAT can hold, a byte under 4 GiB, in whole blocks.
const FAT_MOST: u64 = (4 << 30) - dwindle_ext3::BLOCK as u64;

/// Where `chroot create` puts an image it isn't told where to put.
fn usual_image(name: &str) -> io::Result<std::path::PathBuf> {
    let store = store::path().ok_or_else(|| io::Error::other("the user store is in use as a drive: eject the drive on the computer, or give the image a path"))?;
    Ok(store.join("Chroots").join(format!("{name}.ext3")))
}

/// Makes an empty ext3 image of `bytes` at `image`, or in `Chroots/` on the store, telling
/// `progress` how many bytes of how many are written as it goes, and adds a chroot for it. A
/// half-made image is removed.
///
/// FAT has no holes in files. With `quick`, our kernel gives the image its clusters as they
/// are, and only the blocks ext3 reads are written, a hundredth of the image or so: the rest
/// holds the clusters' old data, deleted files included, until ext3 writes over it. Without
/// `quick`, or on another kernel, every block is written. Elsewhere the image has holes,
/// which read as zeros, and only the blocks that aren't zeros are written either way.
pub fn create(name: &str, bytes: u64, image: Option<&str>, quick: bool, mut progress: impl FnMut(u64, u64)) -> io::Result<String> {
    if !valid_name(name) {
        return Err(io::Error::other(format!("{name:?} isn't a valid name: use letters, digits, -, _ and .")));
    }
    if get(name).is_some() {
        return Err(io::Error::other(format!("{name} already exists")));
    }
    let path = match image {
        Some(path) if path.starts_with('/') => std::path::PathBuf::from(path),
        Some(_) => return Err(io::Error::other("the image path must start with /")),
        None => usual_image(name)?,
    };
    if path.starts_with("/var/run/store") && bytes > FAT_MOST {
        return Err(io::Error::other("the user store is FAT, so the image must be under 4 GiB"));
    }
    let mut label = name.to_owned();
    label.truncate(16);
    let (mut uuid, mut hash_seed) = ([0u8; 16], [0u8; 16]);
    sys::rng::read_urandom(&mut uuid)?;
    sys::rng::read_urandom(&mut hash_seed)?;
    // A version 4 UUID, as mke2fs makes.
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
    let mut journal_sequence = [0u8; 4];
    sys::rng::read_urandom(&mut journal_sequence)?;
    let journal_sequence = u32::from_le_bytes(journal_sequence);
    let options = dwindle_ext3::Options { label, uuid, hash_seed, time, journal_sequence };
    let layout = dwindle_ext3::Layout::new(bytes, &options).map_err(io::Error::other)?;
    let parent = path.parent().ok_or_else(|| io::Error::other("not a file path"))?;
    fs::create_dir_all(parent)?;
    let free = free_bytes(parent)?;
    if layout.bytes() > free {
        return Err(io::Error::other(format!("{} has {} MiB free; the image needs {} MiB", parent.display(), free >> 20, layout.bytes() >> 20)));
    }
    let shown = path.to_string_lossy().into_owned();
    let mut file = File::create_new(&path).map_err(|e| io::Error::new(e.kind(), format!("{shown}: {e}")))?;
    let total = layout.bytes();
    let written = write_image(&layout, &mut file, quick, &mut progress);
    if let Err(e) = written.and_then(|how| {
        log!("chroots: {name}'s image {how}");
        add(name, &shown)
    }) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    log!("chroots: {name} created, {} MiB at {shown}", total >> 20);
    Ok(shown)
}

/// `FALLOC_FL_NO_HIDE_STALE`, which our kernel's FAT takes from root to give an empty file
/// its clusters without zeroing them (`modules/wario/patches` and `modules/rex/patches`). Every other kernel refuses the flag.
const NO_HIDE_STALE: libc::c_int = 0x04;
/// `MSDOS_SUPER_MAGIC`, which `statfs` says of FAT.
const FAT_MAGIC: libc::c_long = 0x4d44;

/// Writes `layout` into the new, empty `file`, quickly if asked and FAT allows, and says how.
fn write_image(layout: &dwindle_ext3::Layout, file: &mut File, quick: bool, progress: &mut impl FnMut(u64, u64)) -> io::Result<&'static str> {
    let total = layout.bytes();
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stats.f_type as libc::c_long != FAT_MAGIC {
        layout.write_sparse(file)?;
        progress(total, total);
        return Ok("has holes for its zero blocks");
    }
    if quick {
        if unsafe { libc::fallocate(file.as_raw_fd(), NO_HIDE_STALE, 0, total as libc::off_t) } == 0 {
            layout.write_over(file, progress)?;
            return Ok("is quick-formatted: the blocks ext3 reads are written, and the rest holds the old data");
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EOPNOTSUPP) {
            return Err(e);
        }
        log!("chroots: this kernel can't quick-format on FAT, so every block is written");
    }
    layout.write(file, |done| progress(done, total))?;
    file.sync_all()?;
    Ok("has every block written")
}

/// The bytes free for an unprivileged user on the filesystem `path` is on.
fn free_bytes(path: &Path) -> io::Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(io::Error::other)?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stats.f_bavail as u64 * stats.f_frsize as u64)
}

/// Stops everything in the chroot: freezes it, so nothing forks in between, kills it all, and
/// waits for it to be gone and the image let go of. Without the freezer, whatever a process
/// forked as the rest were killed is killed in the next round. Says how many there were.
pub fn stop(name: &str) -> io::Result<usize> {
    let group = group(name);
    let pids = tasks(name);
    if pids.is_empty() {
        return Ok(0);
    }
    let state = format!("{group}/freezer.state");
    let freezer = Path::new(&state).exists();
    if freezer {
        fs::write(&state, "FROZEN")?;
        let frozen = until(Duration::from_secs(2), || fs::read_to_string(&state).is_ok_and(|s| s.trim() == "FROZEN"));
        if !frozen {
            log!("chroots: not everything in {name} froze; killing the processes in {name} anyway");
        }
    }
    let kill = |pids: &[u32]| {
        for pid in pids {
            unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
        }
    };
    let pids = tasks(name);
    kill(&pids);
    if freezer {
        fs::write(&state, "THAWED")?;
    }
    let gone = until(Duration::from_secs(5), || {
        let left = tasks(name);
        kill(&left);
        left.is_empty()
    });
    if !gone {
        return Err(io::Error::other(format!("{name} still has processes running after being killed")));
    }
    let image = get(name).map(|c| c.image).unwrap_or_default();
    if !until(Duration::from_secs(2), || loop_of(&image).is_none()) {
        log!("chroots: {name} has stopped, but something still has its image");
    }
    log!("chroots: {name} stopped ({} processes)", pids.len());
    changes::notify(Change::Chroots);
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
    fn a_release_is_one_word_that_fits_unames_field() {
        assert!(valid_release(""));
        assert!(valid_release("3.2.0-compatible-actually-3.0.35-lab126"));
        assert!(!valid_release("3.2 (compatible)"));
        assert!(!valid_release(&"3".repeat(65)));
    }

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
            release: String::new(),
            mounts: sources.iter().map(|s| Mount { name: s.to_string(), source: s.to_string(), target: String::new(), readonly: false }).collect(),
        };
        assert!(uses_store(&chroot("/var/run/store/Chroots/a.ext3", &["proc"])));
        assert!(uses_store(&chroot("/var/local/a.ext3", &["proc", "store"])));
        assert!(uses_store(&chroot("/var/local/a.ext3", &["/var/run/store/Books"])));
        assert!(!uses_store(&chroot("/var/local/a.ext3", &["proc", "/var/run/storehouse"])));
    }
}
