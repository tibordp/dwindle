//! Pseudo-terminals: a master for whoever shows it, a slave for the program on it.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;

fn check(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// A new pty of `cols` by `rows`: its master, and its slave, opened.
pub fn open(cols: u16, rows: u16) -> io::Result<(OwnedFd, File)> {
    let master = unsafe { OwnedFd::from_raw_fd(check(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))?) };
    check(unsafe { libc::unlockpt(master.as_raw_fd()) })?;
    let mut n: libc::c_uint = 0;
    check(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &mut n) })?;
    resize(&master, cols, rows);
    let slave = File::options().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC).open(format!("/dev/pts/{n}"))?;
    Ok((master, slave))
}

/// Tells the program on it the window's this big, which it hears as SIGWINCH.
pub fn resize(master: &impl AsRawFd, cols: u16, rows: u16) {
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
}

/// How big it is, from either end.
pub fn size(fd: &impl AsRawFd) -> (u16, u16) {
    let mut size = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
    (size.ws_col, size.ws_row)
}

/// Bytes as they come and go, untouched: no echo, no line editing, no signals from keys,
/// for a program that does all that itself, as dwindle's own prompt does.
pub fn make_raw(fd: &impl AsRawFd) -> io::Result<()> {
    let mut modes: libc::termios = unsafe { std::mem::zeroed() };
    check(unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut modes) })?;
    unsafe { libc::cfmakeraw(&mut modes) };
    check(unsafe { libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &modes) }).map(drop)
}
