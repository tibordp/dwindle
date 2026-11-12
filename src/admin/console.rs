//! The shell over USB serial, for when the USB port is a serial console: a line editor
//! on `/dev/ttyGS0`, for anything that can open a serial port. Nothing asks who's there:
//! getting USB into this mode takes the screen or a shell already.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

use tokio::io::unix::AsyncFd;

use super::repl;
use super::terminal::{Input, Terminal};
use crate::log;

const TTY: &str = "/dev/ttyGS0";

/// The error the driver returns once the computer has gone: reopening gets a fresh tty.
fn hung_up(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EIO)
}

async fn open() -> io::Result<AsyncFd<File>> {
    // The device takes a moment to appear after the module loads.
    let mut tries = 50;
    let tty = loop {
        match File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(TTY) {
            Ok(tty) => break tty,
            Err(e) if e.kind() == io::ErrorKind::NotFound && tries > 0 => {
                tries -= 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(io::Error::new(e.kind(), format!("{TTY}: {e}"))),
        }
    };
    let fd = tty.as_raw_fd();
    let mut modes: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut modes) } != 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe { libc::cfmakeraw(&mut modes) };
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &modes) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // The file owns its descriptor, and nothing else closes it.
    unsafe { AsyncFd::register(tty) }.map_err(|e| e.into_parts().1)
}

async fn write_all(tty: &AsyncFd<File>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let mut ready = tty.writable().await?;
        if let Ok(written) = ready.try_io(|tty| tty.get_ref().write(bytes)) {
            bytes = &bytes[written?..];
        }
    }
    Ok(())
}

async fn read(tty: &AsyncFd<File>, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        let mut ready = tty.readable().await?;
        if let Ok(read) = ready.try_io(|tty| tty.get_ref().read(&mut *buf)) {
            return read;
        }
    }
}

/// The tty, as a session's terminal. A serial line doesn't say how big the window at the other
/// end is, nor its terminal type.
struct Tty(AsyncFd<File>);

impl Terminal for Tty {
    async fn input(&mut self) -> Input {
        let mut buf = [0u8; 512];
        match read(&self.0, &mut buf).await {
            Ok(n) if n > 0 => Input::Data(buf[..n].to_vec()),
            _ => Input::HungUp,
        }
    }

    async fn output(&self, bytes: &[u8]) -> io::Result<()> {
        write_all(&self.0, bytes).await
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn kind(&self) -> &str {
        "vt100"
    }

    fn size(&self) -> (u32, u32) {
        (80, 24)
    }
}

/// One session, until the user logs out or the computer goes, which is an error, for a fresh
/// tty.
async fn session() -> io::Result<()> {
    let mut tty = Tty(open().await?);
    match repl::serve(&mut tty).await {
        Some(_) => Ok(()),
        None => Err(io::Error::from_raw_os_error(libc::EIO)),
    }
}

/// Offers the shell, a session at a time. It's dropped when USB stops being a serial
/// console, which closes the tty, and the module can't be unloaded until that's done.
pub async fn serve() -> io::Result<()> {
    log!("console: the shell is on USB serial");
    loop {
        match session().await {
            Err(e) if !hung_up(&e) => return Err(e),
            _ => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}
