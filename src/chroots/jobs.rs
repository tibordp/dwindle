//! What takes a while to do to a chroot, done here as a job, whoever asked: making one, with
//! what goes in it, and exporting one. Each says how far it's got, and a [`Change::Chroots`]
//! notice tells whoever's watching when that's moved on, a second apart at most. One that
//! fails is kept, saying why, until it's dismissed.

use std::fs::{self, File};
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dwindle_api::chroot::{Doing, Job, New, Source};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;

use super::{What, Who};
use crate::changes::{self, Change};
use crate::sys::{self, process};
use crate::{log, store};

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
/// When progress was last told, so it isn't more than once a second.
static TOLD: Mutex<Option<Instant>> = Mutex::new(None);
const TELL_EVERY: Duration = Duration::from_secs(1);

/// Where Alpine's releases are said, for armv7, and the flavour that's a root filesystem.
const ALPINE: &str = "https://dl-cdn.alpinelinux.org/alpine";
const ALPINE_FLAVOUR: &str = "alpine-minirootfs";

/// What's being done, and what's failed.
pub fn all() -> Vec<Job> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether something's being done to `name` now.
pub fn busy(name: &str) -> bool {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|j| j.chroot == name && j.failed.is_none())
}

pub fn dismiss(name: &str) {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).retain(|j| j.chroot != name || j.failed.is_none());
    changes::notify(Change::Chroots);
}

/// `name` is at `done` of `total` doing `doing`. A new step is told at once, progress within
/// one a second apart at most.
fn progress(name: &str, doing: Doing, done: u64, total: Option<u64>) {
    let new_step = {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|j| j.chroot != name || j.failed.is_none());
        match jobs.iter_mut().find(|j| j.chroot == name) {
            Some(job) => {
                let new = job.doing != doing;
                *job = Job { chroot: name.to_owned(), doing, done, total, failed: None };
                new
            }
            None => {
                jobs.push(Job { chroot: name.to_owned(), doing, done, total, failed: None });
                true
            }
        }
    };
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if new_step || told.is_none_or(|at| at.elapsed() >= TELL_EVERY) {
        *told = Some(Instant::now());
        changes::notify(Change::Chroots);
    }
}

/// `name`'s job is over: gone if it went well, kept saying why if not.
fn finish(name: &str, result: Result<(), String>) {
    {
        let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        match &result {
            Ok(()) => jobs.retain(|j| j.chroot != name),
            Err(why) => {
                if let Some(job) = jobs.iter_mut().find(|j| j.chroot == name) {
                    job.failed = Some(why.clone());
                }
            }
        }
    }
    changes::notify(Change::Chroots);
}

/// What a user in a chroot can be called, as `adduser` has it.
fn valid_user(user: &str) -> bool {
    let mut bytes = user.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && user.len() <= 32
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Makes `new`: its image, then what goes in it, then its user. What's wrong with it that can
/// be told at once is; the rest goes on as a job, and if it fails, what was made is removed.
pub fn create(new: New) -> io::Result<()> {
    super::available()?;
    if !super::valid_name(&new.name) {
        return Err(io::Error::other(format!("{:?} isn't a valid name: use letters, digits, -, _ and .", new.name)));
    }
    if super::get(&new.name).is_some() || busy(&new.name) {
        return Err(io::Error::other(format!("{} already exists", new.name)));
    }
    if !new.user.is_empty() && !valid_user(&new.user) {
        return Err(io::Error::other(format!("{:?} isn't a valid user name: use lower-case letters, digits, - and _, starting with a letter", new.user)));
    }
    if let Source::Archive(path) = &new.from
        && !Path::new(path).is_file()
    {
        return Err(io::Error::other(format!("no archive at {path}")));
    }
    let free = store::path().map(|p| super::free_bytes(&p)).transpose()?.ok_or_else(|| io::Error::other("the user store is in use as a drive: eject the drive on the computer first"))?;
    if new.size > super::FAT_MOST {
        return Err(io::Error::other("the user store is FAT, so the image must be under 4 GiB"));
    }
    if new.size > free {
        return Err(io::Error::other(format!("the user store has only {} MiB free", free >> 20)));
    }
    progress(&new.name, Doing::Writing, 0, Some(new.size));
    tokio::spawn(async move {
        let _awake = crate::power::hold("chroot create").awake();
        let name = new.name.clone();
        let made = make(&new).await;
        if let Err(e) = &made {
            log!("chroots: making {name}: {e}");
            undo(&name);
        }
        finish(&name, made.map_err(|e| e.to_string()));
    });
    Ok(())
}

/// Takes away what a failed [`create`] made: the chroot, and its image.
fn undo(name: &str) {
    let Some(chroot) = super::get(name) else { return };
    let _ = super::stop(name);
    if super::remove(name).is_ok() {
        let _ = fs::remove_file(&chroot.image);
    }
}

async fn make(new: &New) -> io::Result<()> {
    let name = new.name.clone();
    let (size, quick) = (new.size, new.quick);
    let tell = name.clone();
    tokio::task::spawn_blocking(move || super::create(&name, size, None, quick, |done, total| progress(&tell, Doing::Writing, done, Some(total))))
        .await
        .map_err(io::Error::other)??;
    let name = &new.name;
    match &new.from {
        Source::Alpine { edge } => {
            let archive = alpine(name, *edge).await?;
            let total = archive.len() as u64;
            unpack(name, total, Feed::Bytes(archive)).await?;
        }
        Source::Archive(path) => {
            let file = tokio::fs::File::open(path).await?;
            let total = file.metadata().await?.len();
            unpack(name, total, Feed::File(file)).await?;
        }
    }
    learn_system(name).await;
    if !new.user.is_empty() {
        progress(name, Doing::AddingUser, 0, None);
        add_user(name, &new.user).await?;
        super::configure(name, &dwindle_api::chroot::Setting::User(new.user.clone()))?;
    }
    log!("chroots: {name} made");
    Ok(())
}

/// The latest of Alpine's minimal root filesystems for armv7, or edge's, checked against the
/// SHA-256 its release says.
async fn alpine(name: &str, edge: bool) -> io::Result<Vec<u8>> {
    let branch = if edge { "edge" } else { "latest-stable" };
    let base = format!("{ALPINE}/{branch}/releases/armv7");
    let said = dwindle_api::http::get(&format!("{base}/latest-releases.yaml")).await.map_err(|e| io::Error::other(format!("fetching Alpine's release list: {e}")))?;
    let release = String::from_utf8_lossy(&said.body);
    let found = latest(&release).ok_or_else(|| io::Error::other("Alpine's release list has no armv7 root filesystem"))?;
    log!("chroots: {name} from Alpine {} ({})", found.version, found.file);
    let mut body = Counted { name: name.to_owned(), bytes: Vec::with_capacity(found.size as usize), total: found.size };
    progress(name, Doing::Downloading, 0, Some(found.size));
    dwindle_api::http::download(&format!("{base}/{}", found.file), &mut body).await.map_err(|e| io::Error::other(format!("downloading Alpine: {e}")))?;
    let sum: String = Sha256::digest(&body.bytes).iter().map(|b| format!("{b:02x}")).collect();
    if sum != found.sha256 {
        return Err(io::Error::other(format!("the Alpine download is corrupt: SHA-256 {sum}, expected {}", found.sha256)));
    }
    Ok(body.bytes)
}

/// A release's root filesystem, as Alpine's `latest-releases.yaml` lists it.
#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

/// The root filesystem in Alpine's list of releases: a YAML list of flat maps, read as
/// that and nothing more.
fn latest(yaml: &str) -> Option<Release> {
    let mut entries: Vec<Vec<(&str, &str)>> = Vec::new();
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed == "-" || trimmed.starts_with("- ") {
            entries.push(Vec::new());
        }
        let field = trimmed.trim_start_matches("- ");
        if let (Some(entry), Some((key, value))) = (entries.last_mut(), field.split_once(':')) {
            entry.push((key.trim(), value.trim().trim_matches('"')));
        }
    }
    let entry = entries.iter().find(|e| e.iter().any(|(k, v)| *k == "flavor" && *v == ALPINE_FLAVOUR))?;
    let get = |key: &str| entry.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string());
    Some(Release { version: get("version")?, file: get("file")?, size: get("size")?.parse().ok()?, sha256: get("sha256")?.to_ascii_lowercase() })
}

/// What's downloaded, kept, telling how much there is as it comes.
struct Counted {
    name: String,
    bytes: Vec<u8>,
    total: u64,
}

impl tokio::io::AsyncWrite for Counted {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<io::Result<usize>> {
        self.bytes.extend_from_slice(buf);
        progress(&self.name, Doing::Downloading, self.bytes.len() as u64, Some(self.total));
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// What an archive to unpack is.
enum Feed {
    Bytes(Vec<u8>),
    File(tokio::fs::File),
}

/// What the helper's to do, as [`What`] but its own, to take to another thread.
enum Task {
    Run(Vec<String>),
    Unpack,
    Pack,
}

/// A program the helper runs in a chroot, as root, with its stdin and stdout given and its
/// stderr kept to say why if it fails.
struct Helper {
    running: process::Running,
    errors: pipe::Receiver,
}

impl Helper {
    async fn start(name: &str, task: Task, stdin: Stdio, stdout: Stdio) -> io::Result<Helper> {
        let (errors, error_out) = io::pipe()?;
        let name = name.to_owned();
        let running = tokio::task::spawn_blocking(move || {
            let what = match &task {
                Task::Run(command) => What::Run(command),
                Task::Unpack => What::Unpack,
                Task::Pack => What::Pack,
            };
            super::spawn(&name, &Who::Root, what, None, stdin, stdout, error_out.into())
        })
            .await
            .map_err(io::Error::other)??;
        Ok(Helper { running, errors: pipe::Receiver::from_owned_fd(OwnedFd::from(errors))? })
    }

    /// Once it's ended: what it said on its way, if it failed.
    async fn ended(mut self, doing: &str) -> io::Result<()> {
        let mut said = Vec::new();
        let _ = self.errors.read_to_end(&mut said).await;
        let status = self.running.ended.await.map_err(|_| io::Error::other(format!("{doing}: ended without saying why")))?;
        if libc::WIFEXITED(status.0) && libc::WEXITSTATUS(status.0) == 0 {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("failed");
        Err(io::Error::other(format!("{doing}: {last}")))
    }
}

/// Unpacks the archive into `name`'s image, telling how much of its `total` bytes have gone.
async fn unpack(name: &str, total: u64, feed: Feed) -> io::Result<()> {
    progress(name, Doing::Unpacking, 0, Some(total));
    let (input, feeding) = io::pipe()?;
    let helper = Helper::start(name, Task::Unpack, input.into(), Stdio::null()).await?;
    let mut feeding = pipe::Sender::from_owned_fd(OwnedFd::from(feeding))?;
    let mut done = 0u64;
    // One that stops reading has failed, and says why when it's ended.
    let fed: io::Result<()> = async {
        match feed {
            Feed::Bytes(bytes) => {
                for chunk in bytes.chunks(64 << 10) {
                    feeding.write_all(chunk).await?;
                    done += chunk.len() as u64;
                    progress(name, Doing::Unpacking, done, Some(total));
                }
            }
            Feed::File(mut file) => {
                let mut buf = vec![0u8; 64 << 10];
                loop {
                    let n = file.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    feeding.write_all(&buf[..n]).await?;
                    done += n as u64;
                    progress(name, Doing::Unpacking, done, Some(total));
                }
            }
        }
        Ok(())
    }
    .await;
    drop(feeding);
    helper.ended("unpacking").await?;
    fed
}

/// What `name` is, from its `os-release`, kept for its card before it's ever run. It's only
/// for showing, so not finding out is no failure.
async fn learn_system(name: &str) {
    let found: io::Result<Option<String>> = async {
        let (output, written) = io::pipe()?;
        let command = vec!["/bin/sh".to_owned(), "-c".to_owned(), "cat /etc/os-release || cat /usr/lib/os-release".to_owned()];
        let helper = Helper::start(name, Task::Run(command), Stdio::null(), written.into()).await?;
        let mut output = pipe::Receiver::from_owned_fd(OwnedFd::from(output))?;
        let mut text = String::new();
        output.read_to_string(&mut text).await?;
        helper.ended("reading os-release").await?;
        Ok(super::system_name(&text))
    }
    .await;
    if let Ok(Some(system)) = found {
        let _ = crate::settings::write(|tx| tx.set_at(&crate::settings::keys::CHROOT_SYSTEM, &[name], crate::settings::Text(system.into())));
    }
}

/// Makes `user` in `name`, with a home and no password: with `useradd` if it has it, as Debian
/// does, else BusyBox's `adduser`, as Alpine has.
async fn add_user(name: &str, user: &str) -> io::Result<()> {
    let script = r#"if command -v useradd >/dev/null 2>&1; then useradd -m -s /bin/sh "$1"; else adduser -D "$1"; fi"#;
    let command = vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned(), "sh".to_owned(), user.to_owned()];
    let helper = Helper::start(name, Task::Run(command), Stdio::null(), Stdio::null()).await?;
    helper.ended(&format!("creating user {user}")).await
}

/// Where an export of `name` goes: `Chroots/` on the store, by name and when.
fn export_path(name: &str) -> io::Result<PathBuf> {
    let store = store::path().ok_or_else(|| io::Error::other("the user store is in use as a drive: eject the drive on the computer first"))?;
    let c = sys::clock::local(sys::clock::now()).civil;
    let stem = format!("{name}-{:04}{:02}{:02}-{:02}{:02}", c.year, c.month, c.day, c.hour, c.minute);
    let dir = store.join("Chroots");
    fs::create_dir_all(&dir)?;
    let mut path = dir.join(format!("{stem}.tar.gz"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}.tar.gz"));
        n += 1;
    }
    Ok(path)
}

/// Writes `name` as a gzipped tar archive to `Chroots/` on the store, and says where; it goes
/// on as a job. A half-written archive is removed.
pub fn export(name: &str) -> io::Result<String> {
    super::available()?;
    if super::get(name).is_none() {
        return Err(io::Error::other(format!("no chroot named {name}")));
    }
    if busy(name) {
        return Err(io::Error::other(format!("{name} is being created or exported")));
    }
    let path = export_path(name)?;
    let file = File::create_new(&path)?;
    let shown = path.to_string_lossy().into_owned();
    progress(name, Doing::Exporting, 0, None);
    let name = name.to_owned();
    tokio::spawn(async move {
        let _awake = crate::power::hold("chroot export").awake();
        let written = pack(&name, file).await;
        if let Err(e) = &written {
            log!("chroots: exporting {name}: {e}");
            let _ = fs::remove_file(&path);
        } else {
            log!("chroots: {name} exported to {}", path.display());
        }
        finish(&name, written.map_err(|e| e.to_string()));
    });
    Ok(shown)
}

async fn pack(name: &str, file: File) -> io::Result<()> {
    let (output, packed) = io::pipe()?;
    let helper = Helper::start(name, Task::Pack, Stdio::null(), packed.into()).await?;
    let mut output = pipe::Receiver::from_owned_fd(OwnedFd::from(output))?;
    let mut file = tokio::fs::File::from_std(file);
    let mut buf = vec![0u8; 64 << 10];
    let mut done = 0u64;
    let copied: io::Result<()> = async {
        loop {
            let n = output.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(name, Doing::Exporting, done, None);
        }
        file.sync_all().await
    }
    .await;
    helper.ended("exporting").await?;
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpines_list_gives_the_root_filesystem() {
        let yaml = r#"---
-
  title: "Netboot"
  flavor: alpine-netboot
  file: alpine-netboot-3.22.2-armv7.tar.gz
  size: 99
  sha256: 00
-
  title: "Mini root filesystem"
  desc: "Minimal root filesystem.
    For use in containers
    and minimal chroots."
  branch: v3.22
  arch: armv7
  version: 3.22.2
  flavor: alpine-minirootfs
  file: alpine-minirootfs-3.22.2-armv7.tar.gz
  size: 3443437
  sha256: AB12cd
"#;
        let found = latest(yaml).unwrap();
        assert_eq!(found, Release { version: "3.22.2".into(), file: "alpine-minirootfs-3.22.2-armv7.tar.gz".into(), size: 3443437, sha256: "ab12cd".into() });
        assert_eq!(latest("---\n-\n  flavor: alpine-netboot\n"), None);
    }

    #[test]
    fn users_are_named_as_adduser_has_them() {
        for good in ["tibor", "a", "_x", "dev-1", "user_2"] {
            assert!(valid_user(good), "{good}");
        }
        for bad in ["", "Tibor", "1st", "-x", "a b", "a.b", &"x".repeat(33)] {
            assert!(!valid_user(bad), "{bad}");
        }
    }
}
