//! The built-in console. There is no shell; an SSH session runs these
//! commands inside PID 1, either one per `ssh kindle <command>` or
//! interactively.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::{control, log, sys};

const BINARY: &str = "/sbin/dwindle";
const ARM_FILE: &str = "/etc/dwindle.arm";
const BOOT_LOG: &str = "/var/local/dwindle/boot.log";
const MAX_INSTALL: usize = 32 << 20;

pub enum After {
    Nothing,
    Reboot,
}

pub struct Output {
    pub text: String,
    pub status: u32,
    pub after: After,
}

impl Output {
    fn ok(text: String) -> Output {
        Output { text, status: 0, after: After::Nothing }
    }

    fn err(text: String) -> Output {
        Output { text, status: 1, after: After::Nothing }
    }
}

const HELP: &str = "\
commands:
  status              uptime, dead-man timer, memory, entropy
  stay [SECS]         disarm the dead-man timer, or arm it to reboot in SECS
  log [N]             last N lines of this boot's log (default 40)
  dmesg               kernel log
  ls [PATH]           list a directory
  cat PATH            print a file
  ps                  processes
  install             replace /sbin/dwindle with the binary on stdin
                      (ssh kindle install < target/.../dwindle)
  arm                 boot dwindle once more on the next boot
  reboot              reboot (into stock unless armed)
  help                this text
";

/// Whether a command reads stdin until EOF before it runs.
pub fn wants_stdin(line: &str) -> bool {
    line.split_whitespace().next() == Some("install")
}

pub fn run(line: &str, stdin: &[u8]) -> Output {
    let mut words = line.split_whitespace();
    let Some(cmd) = words.next() else { return Output::ok(String::new()) };
    let args: Vec<&str> = words.collect();
    log!("console: {line}");
    let result = match cmd {
        "help" | "?" => Ok(Output::ok(HELP.to_owned())),
        "status" => Ok(Output::ok(status())),
        "stay" => Ok(stay(args.first().copied())),
        "log" => tail(BOOT_LOG, args.first().and_then(|n| n.parse().ok()).unwrap_or(40)),
        "dmesg" => sys::kernel_log().map(Output::ok),
        "ls" => ls(args.first().copied().unwrap_or("/")),
        "cat" => match args.first() {
            Some(path) => fs::read(path).map(|b| Output::ok(String::from_utf8_lossy(&b).into_owned())),
            None => Ok(Output::err("usage: cat PATH\n".into())),
        },
        "ps" => Ok(Output::ok(ps())),
        "install" => Ok(install(stdin)),
        "arm" => sys::with_writable_root(|| fs::write(ARM_FILE, "")).map(|()| {
            Output::ok(format!("armed: next boot runs {BINARY}\n"))
        }),
        "reboot" => Ok(Output { text: "rebooting\n".into(), status: 0, after: After::Reboot }),
        _ => Ok(Output { text: format!("unknown command {cmd:?}; try help\n"), status: 127, after: After::Nothing }),
    };
    result.unwrap_or_else(|e| Output::err(format!("{cmd}: {e}\n")))
}

fn status() -> String {
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    let mut out = String::new();
    let _ = writeln!(out, "dwindle {} (pid {})", env!("CARGO_PKG_VERSION"), std::process::id());
    let _ = writeln!(out, "uptime {:.1}s", log::uptime());
    let _ = match control::deadman_remaining() {
        Some(d) => writeln!(out, "dead-man timer: reboot in {}s (stay to disarm)", d.as_secs()),
        None => writeln!(out, "dead-man timer: off"),
    };
    for line in read("/proc/meminfo").lines().take(3) {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "entropy {}", read("/proc/sys/kernel/random/entropy_avail").trim());
    out
}

fn stay(arg: Option<&str>) -> Output {
    match arg.map(str::parse::<u64>) {
        None => {
            control::set_deadman(None);
            Output::ok("dead-man timer off\n".into())
        }
        Some(Ok(secs)) => {
            control::set_deadman(Some(Duration::from_secs(secs)));
            Output::ok(format!("dead-man timer: reboot in {secs}s\n"))
        }
        Some(Err(_)) => Output::err("usage: stay [SECS]\n".into()),
    }
}

fn tail(path: &str, n: usize) -> std::io::Result<Output> {
    let text = fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let mut out = lines[lines.len().saturating_sub(n)..].join("\n");
    out.push('\n');
    Ok(Output::ok(out))
}

fn ls(path: &str) -> std::io::Result<Output> {
    let mut entries: Vec<_> = fs::read_dir(path)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut out = String::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let _ = match fs::symlink_metadata(entry.path()) {
            Ok(m) if m.is_dir() => writeln!(out, "{:>10}  {name}/", ""),
            Ok(m) if m.file_type().is_symlink() => {
                let target = fs::read_link(entry.path()).map(|t| t.display().to_string()).unwrap_or_default();
                writeln!(out, "{:>10}  {name} -> {target}", "")
            }
            Ok(m) => writeln!(out, "{:>10}  {name}", m.len()),
            Err(_) => writeln!(out, "{:>10}  {name}", "?"),
        };
    }
    Ok(Output::ok(out))
}

fn ps() -> String {
    let mut pids: Vec<u32> = fs::read_dir("/proc")
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    pids.sort_unstable();
    let mut out = String::from("  PID  NAME\n");
    for pid in pids {
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        let _ = writeln!(out, "{pid:>5}  {}", comm.trim());
    }
    out
}

/// Whether `path` is the executable this process is running.
fn is_running(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(path), fs::metadata("/proc/self/exe")) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

fn install(image: &[u8]) -> Output {
    // A 32-bit little-endian ARM ELF executable.
    let elf_ok = image.len() > 4096
        && image.starts_with(b"\x7fELF")
        && image[4] == 1
        && image[5] == 1
        && u16::from_le_bytes([image[18], image[19]]) == 40;
    if !elf_ok {
        return Output::err(format!("install: {} bytes on stdin is not an ARM ELF executable\n", image.len()));
    }
    if image.len() > MAX_INSTALL {
        return Output::err(format!("install: {} bytes is too large\n", image.len()));
    }
    let digest: String = Sha256::digest(image).iter().map(|b| format!("{b:02x}")).collect();
    let result = sys::with_writable_root(|| {
        let new = format!("{BINARY}.new");
        let mut file = fs::File::create(&new)?;
        file.write_all(image)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
        file.sync_all()?;
        // Keep the running binary linked as .prev: a running executable
        // with no name left on disk makes the remount read-only fail with
        // EBUSY. If an earlier install already moved it there, .prev
        // stays as it is.
        let prev = format!("{BINARY}.prev");
        if is_running(BINARY) || fs::metadata(&prev).is_err() {
            let _ = fs::remove_file(&prev);
            fs::hard_link(BINARY, &prev)?;
        }
        fs::rename(&new, BINARY)
    });
    match result {
        Ok(()) => Output::ok(format!(
            "installed {BINARY}: {} bytes, sha256 {digest}\nrunning version kept as {BINARY}.prev\n",
            image.len()
        )),
        Err(e) => Output::err(format!("install: {e}\n")),
    }
}
