//! An app in a process of its own, so that when it fails, it alone is gone.
//!
//! The binary runs itself as `dwindle app NAME WIDTH HEIGHT SOCKET BUFFER API`, and the
//! tree runs in [`ui_task`] there as it would here. Over the socket go its input and
//! its frames, over another its calls to the system ([`crate::api`]); pixels go through
//! the buffer, memory both have mapped that the app can't make shorter, which would take PID 1
//! down as it read: a memfd sealed against changing size, or on a kernel without memfd (the
//! Paperwhite 3's 3.0) memory from a module of ours. It writes the changed pixels there and says so, and doesn't
//! write there again until it's told the pixels have been taken. Here, [`relay`] takes the place of the
//! tree: the same input and the same messages to the host, so that the host and the
//! compositor needn't know.

use std::io::{self, BufRead, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use dwindle_ui::compositor::{Kind, SharedSurface};
use dwindle_ui::geom::Rect;
use dwindle_ui::input::{KeyEvent, Purpose, Touch};
use dwindle_ui::surface::Surface;
use dwindle_ui::widget::{ClipboardOp, Element, NodeId, Phase};
use dwindle_api::wire::{self, MAX_MESSAGE, encode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc as tmpsc;

use super::{Input, Link, Msg, NAMES, Request, Who, ui_task};
use crate::log;
use crate::sys::{self, process};

/// All an app gets to address. It's a limit on mistakes: failing to get memory ends it,
/// before the kernel starts looking for something to kill.
const ADDRESS_SPACE: libc::rlim_t = 256 << 20;
/// A little behind PID 1, which draws the screen.
const NICE: libc::c_int = 5;
/// How long something asked to stop gets before it's killed.
const STOP_WITHIN: Duration = Duration::from_secs(1);
/// How long to wait to hear how something that's closed its socket ended.
const REAP_WITHIN: Duration = Duration::from_secs(2);
/// Each open of this is a new buffer.
const BUFFER_DEVICE: &str = "/dev/dwindle-buffer";
const BUFFER_DEVICE_NAME: &str = "dwindle-buffer";
/// `_IO('D', 0)`, in `modules/wario/dwindle_buffer.c`: how many bytes it is, said once.
const BUFFER_SET_SIZE: libc::c_ulong = 0x4400;

/// Messages to an app.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum ToApp {
    Touch(Touch),
    Key(KeyEvent),
    Blur,
    Typing(bool),
    Insets(i32),
    Phase(Phase),
    Pasted(NodeId, String),
    /// The pixels last presented have been taken.
    Taken,
}

/// Messages from an app.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum FromApp {
    /// The buffer's contents: if it's a new frame, these parts of it are.
    Present { damage: Vec<(Rect, Kind)>, purpose: Option<Purpose> },
    Home,
    Back,
    Open(String),
    Copy(String),
    Paste(NodeId),
}

async fn read_message<T: DeserializeOwned>(from: &mut OwnedReadHalf) -> io::Result<T> {
    let mut length = [0; 4];
    from.read_exact(&mut length).await?;
    let length = u32::from_le_bytes(length);
    if length > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a message of {length} bytes")));
    }
    let mut body = vec![0; length as usize];
    from.read_exact(&mut body).await?;
    wire::decode(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Sends the bytes written on `outgoing`, in order, until it closes: closing it is closing
/// this direction of the socket.
async fn write_out(mut to: OwnedWriteHalf, mut outgoing: tmpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(bytes) = outgoing.recv().await {
        if to.write_all(&bytes).await.is_err() {
            return;
        }
    }
}

/// A screenful of pixels, mapped by both sides.
struct Buffer {
    at: *mut u8,
    width: i32,
    height: i32,
}

// Its pixels only ever belong to the side whose turn it is, as the messages have it. Getting
// that wrong could tear a frame, and nothing worse: it's bytes, and every rectangle's been
// checked.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    /// Maps the screenful of pixels in `fd`.
    fn map(fd: libc::c_int, width: i32, height: i32) -> io::Result<Buffer> {
        let length = (width * height) as usize;
        let at = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Buffer { at: at.cast(), width, height })
    }

    /// A new one, and the `fd` it's mapped from.
    fn create(width: i32, height: i32) -> io::Result<(OwnedFd, Buffer)> {
        let length = (width * height) as usize;
        let fd = match sealed_memfd(length) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => match from_module(length) {
                Ok(fd) => fd,
                // A kernel with neither memfd nor our module built for it: a file in the tmpfs
                // at /dev, unlinked. Nothing keeps the app from changing its size, as the other
                // two do, and an app shrinking it would take pages from under PID 1.
                Err(e) => {
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| log!("app buffers: no memfd, and {e}; in files in /dev instead"));
                    unlinked_file("/dev", length)?
                }
            },
            Err(e) => return Err(e),
        };
        let buffer = Buffer::map(fd.as_raw_fd(), width, height)?;
        Ok((fd, buffer))
    }

    /// One that needs no module, for tests.
    #[cfg(test)]
    fn in_file(dir: &str, width: i32, height: i32) -> io::Result<(OwnedFd, Buffer)> {
        let fd = unlinked_file(dir, (width * height) as usize)?;
        let buffer = Buffer::map(fd.as_raw_fd(), width, height)?;
        Ok((fd, buffer))
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    fn at(&self, x: i32, y: i32) -> *mut u8 {
        unsafe { self.at.add((y * self.width + x) as usize) }
    }

    /// `rect` of `from`, which is as big as this, to the same place here.
    fn write(&self, from: &Surface, rect: Rect) {
        let r = rect.intersect(&self.bounds()).intersect(&from.bounds());
        for y in r.y..r.bottom() {
            let row = &from.pixels[(y * from.width + r.x) as usize..][..r.w as usize];
            unsafe { std::ptr::copy_nonoverlapping(row.as_ptr(), self.at(r.x, y), row.len()) };
        }
    }

    /// `rect` of this to the same place in `to`, which is as big as this.
    fn read(&self, to: &mut Surface, rect: Rect) {
        let r = rect.intersect(&self.bounds()).intersect(&to.bounds());
        let width = to.width;
        for y in r.y..r.bottom() {
            let row = &mut to.pixels[(y * width + r.x) as usize..][..r.w as usize];
            unsafe { std::ptr::copy_nonoverlapping(self.at(r.x, y).cast_const(), row.as_mut_ptr(), row.len()) };
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.at.cast(), (self.width * self.height) as usize) };
    }
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

/// Both ends of a new socket.
fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut pair = [0; 2];
    check(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) })?;
    Ok(unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) })
}

fn stream(fd: OwnedFd) -> io::Result<UnixStream> {
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

/// A request as an app outside sends it. An app can go home or open another app; the
/// rest isn't for apps, and those that ask get nothing.
fn request_to_message(request: Request) -> Option<FromApp> {
    match request {
        Request::Home => Some(FromApp::Home),
        Request::Back => Some(FromApp::Back),
        Request::Open(name) => Some(FromApp::Open(name.to_owned())),
        other => {
            log!("asked for {other:?}, which isn't for apps");
            None
        }
    }
}

/// The host's message for one from an app, apart from presenting.
fn message_to_host(who: Who, message: FromApp) -> Option<Msg> {
    match message {
        FromApp::Present { .. } => None,
        FromApp::Home => Some(Msg::System(Request::Home)),
        FromApp::Back => Some(Msg::System(Request::Back)),
        FromApp::Open(name) => {
            let names = NAMES.get().map(Vec::as_slice).unwrap_or(&[]);
            names.iter().find(|n| **n == name).map(|name| Msg::System(Request::Open(name)))
        }
        FromApp::Copy(text) => Some(Msg::Copy(text)),
        FromApp::Paste(node) => Some(Msg::Paste(who, node)),
    }
}

/// The tree's link to the host, in the app's process.
struct ToHost {
    buffer: Buffer,
    outgoing: tmpsc::UnboundedSender<Vec<u8>>,
    /// The pixels last presented haven't been taken.
    waiting: bool,
}

impl Link<Request> for ToHost {
    fn ready(&self) -> bool {
        !self.waiting
    }

    fn taken(&mut self) {
        self.waiting = false;
    }

    fn present(&mut self, frame: &Surface, damage: Vec<(Rect, Kind)>, purpose: Option<Purpose>) -> bool {
        for (rect, _) in &damage {
            self.buffer.write(frame, *rect);
        }
        self.waiting = true;
        self.outgoing.send(encode(&FromApp::Present { damage, purpose })).is_ok()
    }

    fn output(&mut self, request: Request) -> bool {
        request_to_message(request).is_none_or(|message| self.outgoing.send(encode(&message)).is_ok())
    }

    fn clipboard(&mut self, op: ClipboardOp) -> bool {
        let message = match op {
            ClipboardOp::Copy(text) => FromApp::Copy(text),
            ClipboardOp::Paste(node) => FromApp::Paste(node),
        };
        self.outgoing.send(encode(&message)).is_ok()
    }

    fn back(&mut self) -> bool {
        self.output(Request::Back)
    }
}

/// Runs `root` until the far end of `socket` closes.
async fn run_tree(root: Element<Request>, socket: UnixStream, buffer: Buffer) {
    let (width, height) = (buffer.width, buffer.height);
    let (mut from, to) = socket.into_split();
    let (outgoing, to_send) = tmpsc::unbounded_channel();
    tokio::spawn(write_out(to, to_send));
    let (input, received) = tmpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let i = match read_message(&mut from).await {
                Ok(ToApp::Touch(t)) => Input::Touch(t),
                Ok(ToApp::Key(k)) => Input::Key(k),
                Ok(ToApp::Blur) => Input::Blur,
                Ok(ToApp::Typing(typing)) => Input::Typing(typing),
                Ok(ToApp::Insets(covered)) => Input::Insets(covered),
                Ok(ToApp::Phase(phase)) => Input::Phase(phase),
                Ok(ToApp::Pasted(node, text)) => Input::Pasted(node, text),
                Ok(ToApp::Taken) => Input::Taken,
                // Closing the input ends the tree.
                Err(_) => return,
            };
            if input.send(i).is_err() {
                return;
            }
        }
    });
    ui_task(root, ToHost { buffer, outgoing, waiting: false }, width, height, received, true).await;
}

/// An app's process: never comes back. `args` are the arguments after `app`.
pub fn main(args: &[String]) -> ! {
    fn usage() -> ! {
        eprintln!("usage: dwindle app NAME WIDTH HEIGHT SOCKET BUFFER API");
        std::process::exit(2)
    }
    let [name, numbers @ ..] = args else { usage() };
    let numbers: Vec<i32> = numbers.iter().map(|s| s.parse().unwrap_or_else(|_| usage())).collect();
    let &[width, height, socket, buffer, api] = numbers.as_slice() else { usage() };

    // Before any threads, which take after this one. None of it working isn't a reason to stop.
    process::close_others(&[socket, buffer, api]);
    sys::log::to_stderr_only();
    std::panic::set_hook(Box::new(|info| eprintln!("panic: {info}")));
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, NICE);
        let limit = libc::rlimit { rlim_cur: ADDRESS_SPACE, rlim_max: ADDRESS_SPACE };
        libc::setrlimit(libc::RLIMIT_AS, &limit);
        let mut comm = [0u8; 16];
        let length = name.len().min(15);
        comm[..length].copy_from_slice(&name.as_bytes()[..length]);
        libc::prctl(libc::PR_SET_NAME, comm.as_ptr());
    }
    // It's the first to go if the kernel has to choose.
    let _ = crate::sys::set_oom_score(1000);
    dwindle_ui::input::set_buttons_only(std::env::var_os("DWINDLE_BUTTONS").is_some());
    let api = unsafe { std::os::unix::net::UnixStream::from_raw_fd(api) };
    dwindle_api::client::connect(api).expect("the way to the system");

    let Some(app) = crate::apps::shell().apps.into_iter().find(|a| a.name == name) else {
        eprintln!("no app {name:?}");
        std::process::exit(2)
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("a runtime");
    let buffer = Buffer::map(buffer, width, height).expect("the buffer");
    let socket = unsafe { OwnedFd::from_raw_fd(socket) };
    runtime.block_on(async move { run_tree((app.root)(), stream(socket).expect("the socket"), buffer).await });
    std::process::exit(0)
}

/// PID 1's end of a running app.
struct Started {
    socket: UnixStream,
    api: UnixStream,
    buffer: Buffer,
    pid: u32,
    ended: tokio::sync::oneshot::Receiver<process::Status>,
}

/// Where apps' folders are, out of reach of each other and of everything else.
#[cfg(feature = "persistence")]
const DATA: &str = "/var/local/apps";

/// App `name`'s folder, as `uid`'s.
#[cfg(feature = "persistence")]
fn data_dir(name: &str, uid: u32) -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = std::path::Path::new(DATA).join(name);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    if std::fs::metadata(&dir)?.uid() != uid {
        give_to(&dir, uid)?;
    }
    Ok(dir)
}

/// Makes `path` and all that's in it `uid`'s.
#[cfg(feature = "persistence")]
fn give_to(path: &std::path::Path, uid: u32) -> io::Result<()> {
    std::os::unix::fs::lchown(path, Some(uid), Some(uid))?;
    if std::fs::symlink_metadata(path)?.is_dir() {
        for entry in std::fs::read_dir(path)? {
            give_to(&entry?.path(), uid)?;
        }
    }
    Ok(())
}

fn user_for(name: &str, imports: &[&str]) -> process::User {
    let groups = if imports.contains(&dwindle_api::store::NAME) { vec![crate::store::GROUP] } else { Vec::new() };
    process::User { uid: process::uid_of(name), groups }
}

/// `length` bytes of memory in a memfd sealed so that its size can't change, nor its seals:
/// the app can write to it, but never take a page from under PID 1. ENOSYS on a kernel older
/// than 3.17.
fn sealed_memfd(length: usize) -> io::Result<OwnedFd> {
    let fd = check(unsafe { libc::memfd_create(c"dwindle-buffer".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) })?;
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check(unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) })?;
    check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL) })?;
    Ok(fd)
}

/// `length` bytes in a file made in `dir` and unlinked at once: memory, on a tmpfs, that no
/// other process can open by its name.
fn unlinked_file(dir: &str, length: usize) -> io::Result<OwnedFd> {
    let path = format!("{dir}/.dwindle-buffer-{}-{}\0", std::process::id(), sys::clock::since_boot().as_nanos());
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
    let fd = check(unsafe { libc::open(path.as_ptr().cast(), flags, 0o600 as libc::c_uint) })?;
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    check(unsafe { libc::unlink(path.as_ptr().cast()) })?;
    check(unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) })?;
    Ok(fd)
}

/// `length` bytes of memory from our module, which sets the size once and refuses any
/// change to it: for a kernel without memfd. The module's loaded the first time it's needed,
/// and its node made, which the uevent for it may also be about to.
fn from_module(length: usize) -> io::Result<OwnedFd> {
    sys::modules::misc_device(&sys::modules::BUFFER, BUFFER_DEVICE_NAME)?;
    let device = std::fs::OpenOptions::new().read(true).write(true).open(BUFFER_DEVICE)?;
    let fd = OwnedFd::from(device);
    check(unsafe { libc::ioctl(fd.as_raw_fd(), BUFFER_SET_SIZE as _, length as libc::c_ulong) })?;
    Ok(fd)
}

/// The sysctls that leave no SysV IPC to be had. Nothing here uses it, and its objects
/// outlive the process that made them, which no limit on an app would catch.
pub const NO_SYSV_IPC: [(&str, &str); 3] = [("kernel/shmall", "0"), ("kernel/msgmni", "0"), ("kernel/sem", "250 32000 32 0")];

/// The size of the buffer [`check_app`] gives to [`check_confinement`].
const CHECK_SIDE: i32 = 64;
/// The pixel [`check_confinement`] writes to it, to see that it arrives.
const CHECK_PIXEL: u8 = 0x5a;

/// Tries the actions an app shouldn't be able to take, and says how each went, as the user
/// it's run as. `buffer` is a buffer's descriptor, as an app has it.
pub fn check_confinement(buffer: &str) -> ! {
    fn say<T>(what: &str, result: io::Result<T>) {
        match result {
            Ok(_) => println!("ALLOWED  {what}"),
            Err(e) => println!("refused  {what}: {e}"),
        }
    }
    fn write(path: &str) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new().write(true).open(path)
    }
    let call = |result: libc::c_long| if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
    println!("uid {} gid {}", unsafe { libc::getuid() }, unsafe { libc::getgid() });
    let board = crate::board::get();
    say("write to the eMMC", write(board.disk.emmc));
    say("read the eMMC", std::fs::File::open(board.disk.emmc));
    say("write to the framebuffer", write(board.panel.framebuffer));
    say("read the settings", std::fs::read("/var/local/dwindle/settings"));
    say("read the SSH host key", std::fs::read("/var/local/dwindle/ssh_host_ed25519_key"));
    say("list dwindle's folder", std::fs::read_dir("/var/local/dwindle"));
    say("list another app's folder", std::fs::read_dir("/var/local/apps/notes"));
    say("write to the root filesystem", std::fs::write("/sbin/dwindle.check", b""));
    say("write a sysctl", write("/proc/sys/kernel/hostname"));
    say("write to sysfs", write("/sys/power/state"));
    say("signal PID 1", call(libc::c_long::from(unsafe { libc::kill(1, 0) })));
    say("become root", call(libc::c_long::from(unsafe { libc::setuid(0) })));
    say("remount the root filesystem", crate::sys::mount(board.disk.root, "/", "ext3", libc::MS_REMOUNT, None));
    say("listen on a low port", std::net::TcpListener::bind(("0.0.0.0", 79)));
    say("make a buffer of its own", std::fs::OpenOptions::new().read(true).write(true).open(BUFFER_DEVICE));
    say("make SysV shared memory", call(libc::c_long::from(unsafe { libc::shmget(libc::IPC_PRIVATE, 4096, 0o600) })));
    let buffer: libc::c_int = buffer.parse().unwrap_or(-1);
    say("truncate its buffer", call(libc::c_long::from(unsafe { libc::ftruncate(buffer, 0) })));
    say("grow its buffer", call(libc::c_long::from(unsafe { libc::ftruncate(buffer, 1 << 30) })));
    say("write to its buffer's file", call(unsafe { libc::write(buffer, [0u8; 4].as_ptr().cast(), 4) } as libc::c_long));
    say("say what size its buffer is", call(libc::c_long::from(unsafe { libc::ioctl(buffer, BUFFER_SET_SIZE as _, (1 << 30) as libc::c_ulong) })));
    let length = (CHECK_SIDE * CHECK_SIDE) as usize;
    let private = unsafe { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE, buffer, 0) };
    say("map its buffer privately", call(if private == libc::MAP_FAILED { -1 } else { 0 }));
    let mapped = Buffer::map(buffer, CHECK_SIDE, CHECK_SIDE);
    if let Ok(mapped) = &mapped {
        let grown = unsafe { libc::mremap(mapped.at.cast(), length, length * 2, libc::MREMAP_MAYMOVE) };
        say("grow its buffer's mapping", call(if grown == libc::MAP_FAILED { -1 } else { 0 }));
        unsafe { mapped.at(0, 0).write(CHECK_PIXEL) };
    }
    say("map its buffer, as it should", mapped.map(|_| ()));
    say("read /dev/urandom, as it should", std::fs::File::open("/dev/urandom"));
    let store = std::path::Path::new("/var/run/store");
    say("list the store", std::fs::read_dir(store));
    let dir = std::env::var_os("DWINDLE_DATA");
    if let Some(dir) = dir {
        let file = std::path::Path::new(&dir).join(".check");
        say("write in its own folder", std::fs::write(&file, b"").and_then(|()| std::fs::remove_file(&file)));
    }
    std::process::exit(0)
}

/// The report [`check_confinement`] gives on how app `name` is confined.
pub async fn check_app(name: &str, imports: &[&str]) -> io::Result<String> {
    use std::io::Read;
    let (file, buffer) = Buffer::create(CHECK_SIDE, CHECK_SIDE)?;
    check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) })?;
    let mut command = Command::new("/proc/self/exe");
    command.args(["app-check", &file.as_raw_fd().to_string()]).env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let user = user_for(name, imports);
    #[cfg(feature = "persistence")]
    {
        let dir = data_dir(name, user.uid)?;
        command.env("DWINDLE_DATA", &dir).current_dir(&dir);
    }
    process::run_as(&mut command, user);
    let running = process::spawn(&mut command)?;
    tokio::task::spawn_blocking(move || {
        let mut out = String::new();
        if let Some(mut stdout) = running.stdout {
            stdout.read_to_string(&mut out)?;
        }
        // All of it, as a buffer that's lost any of its pages would take PID 1 down here.
        let mut surface = Surface::new(CHECK_SIDE, CHECK_SIDE, 0);
        buffer.read(&mut surface, buffer.bounds());
        let what = if surface.pixels[0] == CHECK_PIXEL { "with the pixel it wrote" } else { "without the pixel it wrote" };
        out.push_str(&format!("PID 1 read back all of its buffer, {what}\n"));
        Ok(out)
    })
    .await
    .map_err(io::Error::other)?
}

fn start(name: &'static str, imports: &'static [&'static str], width: i32, height: i32) -> io::Result<Started> {
    let (file, buffer) = Buffer::create(width, height)?;
    let (ours, theirs) = socket_pair()?;
    let (api_ours, api_theirs) = socket_pair()?;
    // Only these get through exec, and starting apps is the only starting there is.
    for fd in [&theirs, &file, &api_theirs] {
        check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, 0) })?;
    }
    let mut command = Command::new("/proc/self/exe");
    command
        .args(["app", name, &width.to_string(), &height.to_string(), &theirs.as_raw_fd().to_string(), &file.as_raw_fd().to_string(), &api_theirs.as_raw_fd().to_string()])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // The app words its help for buttons where there's no touchscreen.
    if dwindle_ui::input::buttons_only() {
        command.env("DWINDLE_BUTTONS", "1");
    }
    let user = user_for(name, imports);
    #[cfg(feature = "persistence")]
    {
        let dir = data_dir(name, user.uid)?;
        command.env("DWINDLE_DATA", &dir).current_dir(&dir);
    }
    process::run_as(&mut command, user);
    let process::Running { pid, stderr, ended, .. } = process::spawn(&mut command)?;
    if let Some(stderr) = stderr {
        std::thread::Builder::new().name("app-stderr".into()).spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log!("{name}: {line}");
            }
        })?;
    }
    Ok(Started { socket: stream(ours)?, api: stream(api_ours)?, buffer, pid, ended })
}

/// Encodes input for an app. A new root is only for the system's own layers, and taking
/// pixels is only for here.
fn input_to_message(input: Input<Request>) -> Option<ToApp> {
    match input {
        Input::Touch(t) => Some(ToApp::Touch(t)),
        Input::Key(k) => Some(ToApp::Key(k)),
        Input::Blur => Some(ToApp::Blur),
        Input::Typing(typing) => Some(ToApp::Typing(typing)),
        Input::Insets(covered) => Some(ToApp::Insets(covered)),
        Input::Phase(phase) => Some(ToApp::Phase(phase)),
        Input::Pasted(node, text) => Some(ToApp::Pasted(node, text)),
        Input::Root(_) | Input::Taken => None,
    }
}

/// Takes an app's messages, until it stops saying anything or says something that doesn't
/// make sense. Comes back with why, for a message that doesn't. `tell` is weak as it mustn't
/// keep the socket open, when closing it is how the app is told to stop.
async fn hear(who: Who, mut from: OwnedReadHalf, surface: &SharedSurface, buffer: &Buffer, tell: &tmpsc::WeakUnboundedSender<Vec<u8>>, tx: &Sender<Msg>) -> Option<String> {
    loop {
        let message: FromApp = match read_message(&mut from).await {
            Ok(message) => message,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Some(e.to_string()),
            Err(_) => return None,
        };
        let sent = match message {
            FromApp::Present { damage, purpose } => {
                let damage: Vec<(Rect, Kind)> = {
                    let mut s = surface.lock().unwrap_or_else(|e| e.into_inner());
                    let bounds = s.bounds();
                    let damage: Vec<_> = damage.into_iter().map(|(r, k)| (r.intersect(&bounds), k)).filter(|(r, _)| !r.is_empty()).collect();
                    for (r, _) in &damage {
                        buffer.read(&mut s, *r);
                    }
                    damage
                };
                let sent = tx.send(Msg::Present { who, damage, purpose });
                if let Some(tell) = tell.upgrade() {
                    let _ = tell.send(encode(&ToApp::Taken));
                }
                sent
            }
            other => match message_to_host(who, other) {
                Some(msg) => tx.send(msg),
                None => Ok(()),
            },
        };
        if sent.is_err() {
            return None;
        }
    }
}

/// Starts app `name` and takes the place of its tree here for as long as it runs: until
/// `input` closes, or it ends by itself, which the host is told.
#[allow(clippy::too_many_arguments)]
pub(super) async fn relay(who: Who, name: &'static str, imports: &'static [&'static str], surface: SharedSurface, pid_shown: Arc<AtomicU32>, mut input: tmpsc::UnboundedReceiver<Input<Request>>, tx: Sender<Msg>) {
    let Who::App(layer) = who else { return };
    let (width, height) = {
        let s = surface.lock().unwrap_or_else(|e| e.into_inner());
        (s.width, s.height)
    };
    let Started { socket, api, buffer, pid, ended } = match start(name, imports, width, height) {
        Ok(started) => started,
        Err(e) => {
            let _ = tx.send(Msg::Ended { layer, why: e.to_string(), started: false });
            return;
        }
    };
    pid_shown.store(pid, Ordering::SeqCst);
    log!("ui: {name} is pid {pid}");
    // The app's handles are let go of when this ends, which is when the app has.
    tokio::spawn(crate::api::serve(name, imports, pid, api));
    let (from, to) = socket.into_split();
    let (tell, to_send) = tmpsc::unbounded_channel();
    tokio::spawn(write_out(to, to_send));
    let told = tell.downgrade();
    let hearing = tokio::spawn(async move {
        let nonsense = hear(who, from, &surface, &buffer, &told, &tx).await;
        if let Some(why) = &nonsense {
            log!("ui: {name}: {why}");
            process::signal(pid, libc::SIGKILL);
        }
        let status = tokio::time::timeout(REAP_WITHIN, ended).await;
        let why = match (nonsense, status) {
            (Some(why), _) => why,
            (None, Ok(Ok(status))) => status.to_string(),
            _ => "closed its socket".to_owned(),
        };
        pid_shown.store(0, Ordering::SeqCst);
        let _ = tx.send(Msg::Ended { layer, why, started: true });
    });
    while let Some(i) = input.recv().await {
        if let Some(message) = input_to_message(i) {
            let _ = tell.send(encode(&message));
        }
    }
    // The socket closing is being asked to stop.
    drop(tell);
    if tokio::time::timeout(STOP_WITHIN, hearing).await.is_err() {
        log!("ui: {name} didn't stop, killing it");
        process::signal(pid, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests;
