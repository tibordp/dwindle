//! The shell: dwindle's command interpreter, running inside PID 1. It does
//! not know how it is reached; [`super::ssh`] carries it, one command per
//! `ssh kindle <command>` ([`run`]) or a session at a time
//! ([`super::repl`], which completes words with [`complete`]).
//! It reaches the screen apps only through [`crate::ui`], by name.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::changes::{self, Change};
use crate::{log, net::wifi, power::{self, backlight}, service, settings, sys::{self, clock, control, udc}, ui, usb};

#[cfg(feature = "persistence")]
const BOOT_LOG: &str = "/var/local/dwindle/boot.log";
const MAX_INSTALL: usize = 32 << 20;

pub enum After {
    Nothing,
    Reboot,
    PowerOff,
    /// Into the kernel that's been loaded.
    #[cfg(feature = "kexec")]
    Kexec,
    /// Suspend, waking after the given time or on the power button.
    Suspend(Option<Duration>),
}

pub struct Output {
    /// The bytes for stdout: text, but for an image or a file being read.
    pub bytes: Vec<u8>,
    pub status: u32,
    pub after: After,
}

impl Output {
    pub fn with_status(text: String, status: u32) -> Output {
        Output { bytes: text.into_bytes(), status, after: After::Nothing }
    }

    fn ok(text: String) -> Output {
        Output::with_status(text, 0)
    }

    fn err(text: String) -> Output {
        Output::with_status(text, 1)
    }
}

const HELP: &str = "\
commands:
  status              uptime, battery, clock, dead-man timer, memory
  battery             battery and charger
  date [UNIX]         show the clock, or set it and the RTC
                      (ssh kindle date $(date +%s))
  light [N|N%|off]    show or set the frontlight, 0 to its maximum or a percentage
  cpu [GOVERNOR]      CPU frequency and governor (ondemand, powersave, ...)
  usb [network|drive|serial|charge]
                      show or set the USB port's mode, now and whenever a cable
                      goes in: networking, the user store as a drive, this shell
                      on a serial port, or charging only. Changing it ends a
                      session over USB
  lock                lock the screen, with the Dwindle running on
  suspend [SECS]      sleep until the power button, or SECS seconds
                      (USB goes down while asleep; this session ends)
  power               holds keeping the system awake, timers, idle timeouts
  power dim|sleep|usb-sleep SECS|never
                      idle time before dimming, before sleeping, and
                      before sleeping on USB power
  settings [PATH]     settings under PATH (default /), or the one at PATH;
                      a secret's value shows only when PATH is that setting
  settings PATH VALUE [PATH VALUE..]
                      change settings, all or none
  settings reset PATH..
                      reset a setting, or a whole directory, to the default
  app [NAME]          list the screen apps, or bring NAME to the front
  app signal NAME N   send signal N to an app in a process of its own
  app check NAME      test NAME's confinement: try, as NAME, accesses it
                      shouldn't have
  services            background services and their state
  services stop|start NAME
                      stop a service until the next boot, or start it again
  screen [dump [PATH]]
                      redraw the front app, or save the screen as a PGM to PATH,
                      or to stdout (ssh kindle screen dump > screen.pgm)
  screen sheet        open or close the system sheet
  screen tap X Y [MS] tap at X Y, held for MS ms (default 50)
  clipboard [TEXT]    show the clipboard, or set it to TEXT; with -, read it from
                      stdin, or from the keyboard on a terminal
  stay [SECS]         disarm the dead-man timer, or arm it to reboot in SECS
  log [N]             last N lines of this boot's log (default 40)
  log -f              follow the log, until ^C on a terminal
  dmesg               kernel log
  fetch URL           print the body of an https:// URL (main build only)
  udc                 USB controller registers and queues
  write PATH VALUE    write VALUE to a file, as `echo -n VALUE > PATH`
  wifi                Wi-Fi status and radio capabilities
  wifi scan           networks in range
  wifi join SSID [PASSPHRASE]
                      remember SSID and join it; without PASSPHRASE, it's read
                      from stdin, or asked for on a terminal (read -s p;
                      echo \"$p\" | ssh kindle wifi join SSID)
  wifi join SSID --open
                      remember SSID, an open network, and join it
  wifi forget [SSID]  forget SSID, or every network, disconnecting if joined
  wifi address SSID [auto | ADDRESS[/LENGTH] [ROUTER]]
                      show or set how SSID gets its IPv4 address: DHCP (auto), or
                      a fixed ADDRESS, /24 by default, with ROUTER as the default
                      route. Name servers come from /net/nameservers either way
                      (settings /net/nameservers 1.1.1.1,9.9.9.9)
  wifi address6 SSID [auto | ADDRESS[/LENGTH] [ROUTER]]
                      the same for IPv6: SLAAC (auto), or a fixed ADDRESS, /64 by
                      default, with ROUTER as the default route and router
                      advertisements ignored
  wifi on|off         turn the radio on or off, also across reboots
  insmod PATH [ARG..] load a module; PATH is relative to /lib/modules/<release>
  rmmod NAME          unload a module
  ls [PATH]           list a directory
  cat PATH            print a file of any size (ssh kindle cat PATH > file); at
                      the prompt, only its first MiB
  ps                  processes
  install [SLOT|PATH] write the binary on stdin to SLOT (default main), or to
                      PATH, such as /sbin/init for the shim
                      (ssh kindle install < target/.../dwindle)
  arm [SLOT]          boot SLOT (default main) on the next boot only; slots are
                      /sbin/dwindle.NAME
  reboot              reboot (into recovery unless armed)
  poweroff            power off; the power button turns it on again (into
                      recovery unless armed)
  help                this text
";

#[cfg(feature = "persistence")]
const HELP_SSH: &str = "  ssh                 list the keys that can log in over SSH, and whether a
                      password is set
  ssh add [github USER | store]
                      add keys from stdin or pasted on a terminal
                      (ssh kindle ssh add < ~/.ssh/id_ed25519.pub), USER's keys
                      on GitHub, or the keys in *.pub and authorized_keys at the
                      top of the user store
  ssh remove N|FINGERPRINT
                      remove a key, by its number in the ssh list or its
                      fingerprint
  ssh password [PASSWORD]
                      allow a password as well as keys; only its hash is kept.
                      Without PASSWORD, it's read from stdin, or asked for twice
                      on a terminal (read -s p; echo \"$p\" | ssh kindle ssh
                      password). Each wrong one locks everyone out for longer,
                      up to a minute
  ssh password --off  remove the password; only keys can log in
  ssh on|off          turn the SSH server on or off, also across reboots. Off
                      ends every session, this one too; the shell is still
                      reachable with usb serial, and in recovery
";
#[cfg(not(feature = "persistence"))]
const HELP_SSH: &str = "";

#[cfg(not(feature = "persistence"))]
const HELP_RECOVERY: &str = "  recovery            where this build was started from, and whether it's recovery
  recovery replace    make this build recovery, as the Replace recovery tile does:
                      /sbin/dwindle.recovery becomes the file it was started from,
                      and the previous recovery is kept as /sbin/dwindle.recovery.prev
";
#[cfg(feature = "persistence")]
const HELP_RECOVERY: &str = "";

#[cfg(feature = "persistence")]
const HELP_CLEAN: &str = "  clean [--delete]    list the files Amazon's system and the jailbreak left on
                      the disk that dwindle doesn't use; --delete removes them
";
#[cfg(not(feature = "persistence"))]
const HELP_CLEAN: &str = "";

#[cfg(feature = "bluetooth")]
const HELP_BLUETOOTH: &str = "  bluetooth           whether Bluetooth is on, the controller's address and
                      versions, and the devices paired with
  bluetooth on|off    turn Bluetooth on or off, also across reboots: on, paired
                      headphones connect, and are called as it comes on
  bluetooth scan [SECS]
                      look for devices for up to SECS (default 20); a device
                      must be in pairing mode, or visible, to be found
  bluetooth pair ADDRESS
                      pair with the device at ADDRESS (08:84:9D:6E:AD:C7) and
                      keep its link key; the device must be in pairing mode
  bluetooth forget ADDRESS
                      forget a device paired with
  bluetooth play [PATH]
                      play a WAV file (16-bit, 44.1 or 48 kHz), or a tone of 5 s,
                      to the headphones connected
  bluetooth test [SECS]
                      write names of 248 bytes to the controller and read each
                      back for SECS (default 10), counting those that come back
                      different
";
#[cfg(not(feature = "bluetooth"))]
const HELP_BLUETOOTH: &str = "";

#[cfg(feature = "resolver")]
const HELP_DNS: &str = "  dns flush           clear the DNS cache
";
#[cfg(not(feature = "resolver"))]
const HELP_DNS: &str = "";

#[cfg(feature = "apps")]
const HELP_KIOSK: &str = "  kiosk [APP | off]   keep APP in front until the next boot, restarting it if it
                      stops, with no sheet and no switching apps from the screen
";
#[cfg(not(feature = "apps"))]
const HELP_KIOSK: &str = "";

#[cfg(feature = "chroots")]
const HELP_CHROOT: &str = "  chroot              list the chroots and the programs running in them
  chroot add NAME IMAGE
                      add a chroot for an ext3 or squashfs image
  chroot create NAME SIZE [IMAGE]
                      create an empty ext3 image of SIZE (512M, 2G) and a chroot
                      for it, at IMAGE or Chroots/NAME.ext3 on the user store
  chroot import NAME PATH|URL|-
                      unpack a .tar or .tar.gz into it, from a file, an https://
                      URL, or stdin
  chroot export NAME [PATH]
                      write its files as a .tar.gz to PATH, or to stdout
  chroot run NAME [-u USER | --root] [--] [CMD..]
                      run CMD in it, or a shell
  chroot stop NAME    stop everything in it
  chroot remove NAME  remove a stopped chroot; its image stays
";
#[cfg(not(feature = "chroots"))]
const HELP_CHROOT: &str = "";

#[cfg(feature = "kernel")]
const HELP_KEXEC: &str = "  kexec PATH [CMDLINE] boot the zImage at PATH in place of this kernel
  kexec built-in [CMDLINE]
                      boot the kernel built into dwindle again
";
#[cfg(all(feature = "kexec", not(feature = "kernel")))]
const HELP_KEXEC: &str = "  kexec PATH [CMDLINE] boot the zImage at PATH in place of this kernel
";
#[cfg(not(feature = "kexec"))]
const HELP_KEXEC: &str = "";

fn help() -> String {
    format!("{HELP}{HELP_BLUETOOTH}{HELP_DNS}{HELP_SSH}{HELP_CLEAN}{HELP_CHROOT}{HELP_KEXEC}{HELP_KIOSK}{HELP_RECOVERY}")
}

/// Every command, for completion; as in [`help`].
const COMMANDS: &[&str] = &[
    "app", "arm", "battery",
    #[cfg(feature = "bluetooth")]
    "bluetooth",
    "cat",
    #[cfg(feature = "chroots")]
    "chroot",
    #[cfg(feature = "persistence")]
    "clean",
    "clipboard", "cpu", "date", "dmesg",
    #[cfg(feature = "resolver")]
    "dns",
    "fetch", "help", "insmod", "install",
    #[cfg(feature = "kexec")]
    "kexec",
    #[cfg(feature = "apps")]
    "kiosk",
    "light", "lock", "log", "ls", "power",
    "poweroff", "ps", "reboot",
    #[cfg(not(feature = "persistence"))]
    "recovery", "rmmod", "screen", "services", "settings", 
    #[cfg(feature = "persistence")]
    "ssh",
    "status", "stay", "suspend", "udc", "usb", "wifi", "write",
];

/// Files and directories whose path starts with `partial`, relative to
/// `base` unless it is absolute.
fn files(partial: &str, base: &Path) -> Vec<String> {
    let (dir, prefix) = match partial.rfind('/') {
        Some(i) => partial.split_at(i + 1),
        None => ("", partial),
    };
    let path = if dir.starts_with('/') { Path::new(dir).to_owned() } else { base.join(dir) };
    let Ok(entries) = fs::read_dir(path) else { return Vec::new() };
    let mut out: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let shown = name.starts_with(prefix) && (prefix.starts_with('.') || !name.starts_with('.'));
            let slash = if e.path().is_dir() { "/" } else { "" };
            shown.then(|| format!("{dir}{name}{slash}"))
        })
        .collect();
    out.sort();
    out
}

/// Settings paths starting with `partial`, a directory at a time.
fn setting_paths(partial: &str) -> Vec<String> {
    let mut out: Vec<String> = settings::list("/")
        .into_iter()
        .filter(|i| i.path.starts_with(partial))
        .map(|i| match i.path[partial.len()..].find('/') {
            Some(n) => i.path[..partial.len() + n + 1].to_owned(),
            None => i.path,
        })
        .collect();
    out.dedup();
    out
}

/// The completions for the word after `words`, given it starts with `partial`.
pub(super) fn complete(words: &[String], partial: &str) -> Vec<String> {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    let words = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let options = match w.as_slice() {
        [] => words(COMMANDS),
        ["app"] => ui::names().iter().map(|n| n.to_string()).collect(),
        #[cfg(feature = "apps")]
        ["kiosk"] => ui::names().iter().map(|n| n.to_string()).chain(["off".to_owned()]).collect(),
        #[cfg(feature = "chroots")]
        ["chroot"] => words(&["add", "create", "import", "export", "run", "stop", "remove"]),
        #[cfg(feature = "chroots")]
        ["chroot", "run" | "stop" | "remove" | "import" | "export"] => crate::chroots::all().into_iter().map(|c| c.name).collect(),
        #[cfg(feature = "chroots")]
        ["chroot", "import" | "export", _] => return files(partial, Path::new("/")),
        #[cfg(feature = "chroots")]
        ["chroot", "add", _] => return files(partial, Path::new("/")),
        #[cfg(feature = "bluetooth")]
        ["bluetooth"] => words(&["on", "off", "scan", "pair", "forget", "play", "test"]),
        #[cfg(feature = "bluetooth")]
        ["bluetooth", "play"] => return files(partial, Path::new("/")),
        #[cfg(feature = "bluetooth")]
        ["bluetooth", "forget"] => crate::bluetooth::paired_addresses(),
        ["services"] => vec!["stop".into(), "start".into()],
        ["services", "stop" | "start"] => service::reports().iter().map(|r| r.name.to_string()).collect(),
        ["cat" | "ls" | "write"] | ["screen", "dump"] => return files(partial, Path::new("/")),
        #[cfg(feature = "kexec")]
        ["kexec"] => return files(partial, Path::new("/")),
        #[cfg(feature = "persistence")]
        ["clean"] => words(&["--delete"]),
        ["cpu"] => power::cpufreq().map(|f| f.governors).unwrap_or_default(),
        ["insmod"] => return files(partial, &Path::new("/lib/modules").join(sys::uname_release())),
        ["light"] => words(&["off"]),
        #[cfg(feature = "persistence")]
        ["ssh"] => words(&["add", "remove", "password", "on", "off"]),
        #[cfg(feature = "persistence")]
        ["ssh", "add"] => words(&["github", "store"]),
        #[cfg(feature = "persistence")]
        ["ssh", "remove"] => super::logins::keys().unwrap_or_default().iter().map(super::logins::fingerprint).collect(),
        #[cfg(feature = "persistence")]
        ["ssh", "password"] => words(&["--off"]),
        ["log"] => words(&["-f"]),
        ["power"] => words(&["dim", "sleep", "usb-sleep"]),
        ["power", _] => words(&["never"]),
        ["screen"] => words(&["dump", "sheet", "tap"]),
        ["usb"] => words(&["network", "drive", "serial", "charge"]),
        ["settings"] => {
            let mut paths = setting_paths(partial);
            paths.extend(words(&["reset"]));
            paths
        }
        ["settings", "reset", ..] => return setting_paths(partial),
        ["settings", rest @ ..] if rest.len() % 2 == 0 => return setting_paths(partial),
        ["wifi"] => words(&["scan", "join", "forget", "address", "address6", "on", "off"]),
        ["wifi", "address" | "address6"] => wifi::remembered(),
        ["wifi", "address" | "address6", _] => words(&["auto"]),
        ["wifi", "forget"] => settings::children("/wifi/networks")
            .iter()
            .filter_map(|n| settings::unname(n))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .collect(),
        _ => Vec::new(),
    };
    options.into_iter().filter(|o| o.starts_with(partial)).collect()
}

/// A command line split into words, as far as it goes.
pub(super) struct Lexed {
    pub words: Vec<String>,
    /// Where the last word starts, in characters; `None` when the line
    /// ends between words.
    pub start: Option<usize>,
    /// The quote left open at the end.
    pub open: Option<char>,
}

/// Splits a command line into words at spaces. '...' and "..." quote,
/// and a backslash takes the next character as it is, except inside '...'.
pub(super) fn lex(line: &str) -> Lexed {
    let mut lexed = Lexed { words: Vec::new(), start: None, open: None };
    let mut word: Option<String> = None;
    let mut chars = line.chars().enumerate();
    while let Some((i, c)) = chars.next() {
        if c == ' ' || c == '\t' {
            lexed.words.extend(word.take());
            continue;
        }
        if word.is_none() {
            lexed.start = Some(i);
        }
        let w = word.get_or_insert_default();
        match c {
            '\'' | '"' => loop {
                match chars.next().map(|(_, c)| c) {
                    Some(q) if q == c => break,
                    Some('\\') if c == '"' => w.extend(chars.next().map(|(_, c)| c)),
                    Some(c) => w.push(c),
                    None => {
                        lexed.open = Some(c);
                        break;
                    }
                }
            },
            '\\' => w.extend(chars.next().map(|(_, c)| c)),
            c => w.push(c),
        }
    }
    if word.is_none() {
        lexed.start = None;
    }
    lexed.words.extend(word);
    lexed
}

fn words(line: &str) -> Result<Vec<String>, String> {
    let lexed = lex(line);
    match lexed.open {
        Some(q) => Err(format!("a {q} is not closed")),
        None => Ok(lexed.words),
    }
}

/// A word as it would be typed.
pub(super) fn quote(word: &str) -> String {
    if !word.is_empty() && !word.contains([' ', '\t', '\'', '"', '\\']) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The command line as logged: secrets typed into it hidden.
fn loggable(line: &str, words: &[String]) -> String {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    let hidden = match w.as_slice() {
        ["wifi", "join", _, p] if *p != "--open" => vec![3],
        ["clipboard", _, ..] => (1..w.len()).collect(),
        ["ssh", "password", p] if *p != "--off" => vec![2],
        ["settings", first, ..] if first.starts_with('/') => (2..w.len()).step_by(2).filter(|&i| settings::secret(w[i - 1])).collect(),
        _ => vec![],
    };
    if hidden.is_empty() {
        return line.to_owned();
    }
    let shown: Vec<String> = w.iter().enumerate().map(|(i, w)| if hidden.contains(&i) { "(hidden)".into() } else { quote(w) }).collect();
    shown.join(" ")
}

/// The input to prompt for at a terminal, for a command that reads stdin, rather than leaving
/// someone to know to end it with ^D. Not `install`, which takes a binary.
fn typed(line: &str, w: &[&str]) -> Option<super::terminal::Typed> {
    use super::terminal::Typed;
    let ask = |prompt, secret, twice| Some(Typed { line: line.to_owned(), prompt, secret, twice });
    match w {
        ["wifi", "join", _] => ask("passphrase: ", true, false),
        #[cfg(feature = "persistence")]
        ["ssh", "password"] => ask("password: ", true, true),
        #[cfg(feature = "persistence")]
        ["ssh", "add"] => ask("paste the keys, then ^D on an empty line:\r\n", false, false),
        ["clipboard", "-"] => ask("type the text, then ^D on an empty line:\r\n", false, false),
        _ => None,
    }
}

/// Whether a command reads stdin until EOF before it runs.
pub fn wants_stdin(line: &str) -> bool {
    let words = words(line).unwrap_or_default();
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    matches!(w.as_slice(), ["install"] | ["install", _] | ["wifi", "join", _] | ["clipboard", "-"] | ["ssh", "add"] | ["ssh", "password"])
}

/// The file a command wants sent as it's read, which the transport does if it can.
pub fn file_to_send(line: &str) -> Option<String> {
    match <[String; 2]>::try_from(words(line).ok()?) {
        Ok([cat, path]) if cat == "cat" => Some(path),
        _ => None,
    }
}

/// How much of a file `cat` shows where it can't be sent as it's read.
const CAT_AT_PROMPT: u64 = 1024 * 1024;

/// The output `cat` shows at a prompt: the file, or with a note, as much as fits there.
async fn start_of_file(path: &str) -> std::io::Result<Vec<u8>> {
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut tokio::io::AsyncReadExt::take(file, CAT_AT_PROMPT + 1), &mut bytes).await?;
    if bytes.len() as u64 > CAT_AT_PROMPT {
        bytes.truncate(CAT_AT_PROMPT as usize);
        bytes.extend_from_slice(format!("\n[first MiB only; for the whole file: ssh kindle cat {path} > file]\n").as_bytes());
    }
    Ok(bytes)
}

/// Whether a command's output is an image, which is for a file or a pipe and not
/// for a terminal.
pub fn wants_raw_stdout(line: &str) -> bool {
    words(line).is_ok_and(|w| w == ["screen", "dump"])
}

/// A command that takes the terminal over for as long as it runs, rather than answering once
/// it's done: see [`super::terminal`].
/// On a terminal, that's also a command that reads stdin, which is prompted for: see [`typed`],
/// whose command is logged when it runs, as any is. The rest are logged here.
pub fn takeover(line: &str, terminal: bool) -> Option<super::terminal::Takeover> {
    use super::terminal::Takeover;
    let words = words(line).ok()?;
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    if terminal && let Some(typed) = typed(line, &w) {
        return Some(Takeover::Typed(typed));
    }
    let what = takes_over(&w)?;
    log!("shell: {line}");
    Some(what)
}

fn takes_over(w: &[&str]) -> Option<super::terminal::Takeover> {
    use super::terminal::Takeover;
    match w {
        ["log", "-f"] => Some(Takeover::Follow),
        #[cfg(feature = "chroots")]
        ["chroot", "run", name, rest @ ..] => {
            let (who, command) = run_args(rest);
            Some(Takeover::Chroot { name: name.to_string(), who, command })
        }
        #[cfg(feature = "chroots")]
        ["chroot", "create", rest @ ..] => {
            let (quick, rest) = match rest {
                ["--full", rest @ ..] => (false, rest),
                rest => (true, rest),
            };
            let [name, size, image @ ..] = rest else { return None };
            if image.len() > 1 {
                return None;
            }
            Some(Takeover::ChrootCreate { name: name.to_string(), bytes: parse_size(size)?, image: image.first().map(|i| i.to_string()), quick })
        }
        #[cfg(feature = "chroots")]
        ["chroot", "import", name, from] => Some(Takeover::ChrootImport { name: name.to_string(), from: from.to_string() }),
        #[cfg(feature = "chroots")]
        ["chroot", "export", name, to @ ..] if to.len() <= 1 => Some(Takeover::ChrootExport { name: name.to_string(), to: to.first().map(|t| t.to_string()) }),
        _ => None,
    }
}

/// Runs `f` on the runtime's blocking threads: for commands that touch
/// files, devices or the kernel, which can take a while or never return.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> std::io::Result<T> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(std::io::Error::other(e)))
}

pub async fn run(line: &str, stdin: &[u8]) -> Output {
    let words = match words(line) {
        Ok(words) => words,
        Err(e) => return Output::err(format!("{e}\n")),
    };
    let Some(cmd) = words.first().map(String::as_str) else { return Output::ok(String::new()) };
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    log!("shell: {}", loggable(line, &words));
    let result = match cmd {
        "help" | "?" => Ok(Output::ok(help())),
        "status" => Ok(Output::ok(status())),
        "battery" => battery().map(Output::ok),
        "date" => date(args.first().copied()),
        "light" => light(args.first().copied()),
        "cpu" => cpu(args.first().copied()),
        "power" => Ok(power_command(&args)),
        "settings" => Ok(settings_command(&args)),
        "lock" => {
            power::lock();
            Ok(Output::ok("locked; press the power button to unlock\n".into()))
        }
        // Said now, rather than saying it's going to and then not.
        "suspend" if let Err(e) = power::may_sleep().await => Ok(Output::err(format!("suspend: {e}\n"))),
        "suspend" => match args.first().map(|s| s.parse::<u64>()) {
            None => Ok(Output { after: After::Suspend(None), ..Output::ok("suspending; press power to wake\n".into()) }),
            Some(Ok(secs)) => Ok(Output { after: After::Suspend(Some(Duration::from_secs(secs))), ..Output::ok(format!("suspending for {secs}s\n")) }),
            Some(Err(_)) => Ok(Output::err("usage: suspend [SECS]\n".into())),
        },
        "app" => match args.as_slice() {
            [] => ui::apps().await.map(|apps| {
                let line = |a: &ui::AppInfo| {
                    let pid = a.pid.map_or(String::new(), |pid| format!(", pid {pid}"));
                    match (a.front, a.running) {
                        (true, _) => format!("{} (front{pid})", a.name),
                        (false, true) => format!("{} (in the background{pid})", a.name),
                        (false, false) => a.name.to_string(),
                    }
                };
                let list: Vec<String> = apps.iter().map(line).collect();
                Output::ok(format!("{}\n", list.join("\n")))
            }),
            [name] => ui::switch(name).await.map(|()| Output::ok(String::new())),
            #[cfg(feature = "apps")]
            ["check", name] => {
                let imports = crate::apps::shell().apps.iter().find(|a| a.name == *name && a.process).map(|a| a.imports);
                match imports {
                    Some(imports) => ui::child::check_app(name, imports).await.map(Output::ok),
                    None => Ok(Output::err(format!("{name} isn't an app in a process of its own\n"))),
                }
            }
            ["signal", name, signal] => match signal.parse() {
                Ok(signal) => ui::apps().await.map(|apps| {
                    let pid = apps.iter().find(|a| a.name == *name).and_then(|a| a.pid);
                    match pid.filter(|pid| sys::process::signal(*pid, signal)) {
                        Some(pid) => Output::ok(format!("sent signal {signal} to pid {pid}\n")),
                        None => Output::err(format!("{name} isn't running in a process of its own\n")),
                    }
                }),
                Err(_) => Ok(Output::err("usage: app signal NAME SIGNAL\n".into())),
            },
            _ => Ok(Output::err("usage: app [NAME | signal NAME SIGNAL]\n".into())),
        },
        "screen" => match args.as_slice() {
            [] => ui::redraw().await.map(|()| Output::ok(String::new())),
            ["dump"] => ui::dump().await.map(|bytes| Output { bytes, status: 0, after: After::Nothing }),
            ["dump", path] => match ui::dump().await {
                Ok(image) => {
                    let (to, saved) = (path.to_string(), format!("saved {path}\n"));
                    blocking(move || fs::write(to, image)).await.map(|()| Output::ok(saved))
                }
                Err(e) => Err(e),
            },
            ["sheet"] => ui::toggle_sheet().await.map(|()| Output::ok(String::new())),
            ["tap", x, y, rest @ ..] => match (x.parse(), y.parse(), rest.first().map_or(Ok(50), |ms| ms.parse())) {
                (Ok(x), Ok(y), Ok(ms)) if rest.len() <= 1 => {
                    ui::remote_touch(ui::touch::Phase::Down, x, y);
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    ui::remote_touch(ui::touch::Phase::Up, x, y);
                    Ok(Output::ok(String::new()))
                }
                _ => Ok(Output::err("usage: screen tap X Y [MS]\n".into())),
            },
            _ => Ok(Output::err("usage: screen [dump [PATH] | sheet | tap X Y [MS]]\n".into())),
        },
        "clipboard" => {
            let text = match args.as_slice() {
                [] => None,
                ["-"] => Some(String::from_utf8_lossy(stdin).into_owned()),
                words => Some(words.join(" ")),
            };
            let setting = text.is_some();
            ui::clipboard(text).await.map(|on_it| Output::ok(if setting { String::new() } else if on_it.ends_with('\n') || on_it.is_empty() { on_it } else { format!("{on_it}\n") }))
        }
        "stay" => Ok(stay(args.first().copied())),
        "log" => {
            let n = args.first().and_then(|n| n.parse().ok()).unwrap_or(40);
            #[cfg(feature = "persistence")]
            let lines = tail(BOOT_LOG, n);
            #[cfg(not(feature = "persistence"))]
            let lines = Ok(Output::ok(crate::sys::log::recent(n).join("\n") + "\n"));
            lines
        }
        "dmesg" => sys::kernel_log().map(Output::ok),
        #[cfg(feature = "resolver")]
        "dns" => Ok(match args.as_slice() {
            ["flush"] => {
                let n = crate::net::stub::flush();
                Output::ok(format!("cleared {n} cached {}\n", if n == 1 { "answer" } else { "answers" }))
            }
            _ => Output::err("usage: dns flush\n".into()),
        }),
        #[cfg(feature = "bluetooth")]
        "bluetooth" => match args.as_slice() {
            [] => crate::bluetooth::status().map(Output::ok),
            ["on"] => blocking(|| crate::bluetooth::set_enabled(true)).await.map(Output::ok),
            ["off"] => blocking(|| crate::bluetooth::set_enabled(false)).await.map(Output::ok),
            ["scan", rest @ ..] => {
                let secs = match rest {
                    [] => Some(20),
                    [secs] => secs.parse::<u64>().ok(),
                    _ => None,
                };
                match secs {
                    Some(secs) => blocking(move || crate::bluetooth::scan(Duration::from_secs(secs))).await.map(Output::ok),
                    None => Ok(Output::err("usage: bluetooth scan [SECS]\n".into())),
                }
            }
            ["pair", address] => {
                let address = address.to_string();
                blocking(move || crate::bluetooth::pair(&address)).await.map(Output::ok)
            }
            ["play", rest @ ..] if rest.len() <= 1 => {
                let path = rest.first().map(|p| p.to_string());
                blocking(move || crate::bluetooth::play(path.as_deref())).await.map(Output::ok)
            }
            ["forget", address] => {
                let address = address.to_string();
                blocking(move || crate::bluetooth::forget(&address)).await.map(Output::ok)
            }
            ["test", rest @ ..] => {
                let secs = match rest {
                    [] => Some(10),
                    [secs] => secs.parse::<u64>().ok(),
                    _ => None,
                };
                match secs {
                    Some(secs) => blocking(move || crate::bluetooth::test(Duration::from_secs(secs))).await.map(Output::ok),
                    None => Ok(Output::err("usage: bluetooth test [SECS]\n".into())),
                }
            }
            _ => Ok(Output::err("usage: bluetooth [on | off | scan [SECS] | pair ADDRESS | forget ADDRESS | play [PATH] | test [SECS]]\n".into())),
        },
        "udc" => blocking(|| Ok(udc::dump())).await.map(Output::ok),
        "usb" => match args.as_slice() {
            [] => {
                let (now, chosen) = (usb::active(), usb::mode());
                let then = if now == usb::Mode::Hid { format!(", then {chosen}") } else { String::new() };
                let drive = if usb::waiting_for_computer() {
                    ", waiting for a computer; the store is on the Kindle until then"
                } else if usb::ejected() {
                    ", ejected"
                } else {
                    ""
                };
                Ok(Output::ok(format!("{now}{then}{drive}\n")))
            }
            [mode] => match usb::Mode::parse(mode) {
                Some(mode) => blocking(move || usb::choose(mode)).await.map(|()| Output::ok(String::new())),
                None => Ok(Output::err("usage: usb [network|drive|serial|charge]\n".into())),
            },
            _ => Ok(Output::err("usage: usb [network|drive|serial|charge]\n".into())),
        },
        "ls" => {
            let path = args.first().copied().unwrap_or("/").to_owned();
            blocking(move || ls(&path)).await
        }
        "cat" => match args.as_slice() {
            [path] => start_of_file(path).await.map(|bytes| Output { bytes, status: 0, after: After::Nothing }),
            _ => Ok(Output::err("usage: cat PATH\n".into())),
        },
        #[cfg(feature = "persistence")]
        "clean" => match args.as_slice() {
            [] => blocking(|| super::clean::run(false)).await.map(Output::ok),
            ["--delete"] => blocking(|| {
                let _running = power::hold("clean").keep_running();
                super::clean::run(true)
            })
            .await
            .map(Output::ok),
            _ => Ok(Output::err("usage: clean [--delete]\n".into())),
        },
        #[cfg(feature = "persistence")]
        "ssh" => Ok(ssh_command(&args, stdin).await),
        #[cfg(feature = "chroots")]
        "chroot" => Ok(chroot_command(&args).await),
        #[cfg(feature = "apps")]
        "kiosk" => {
            let change = match args.as_slice() {
                [] => None,
                ["off"] => Some(None),
                [app] => Some(Some(app.to_string())),
                _ => return Output::err("usage: kiosk [APP | off]\n".into()),
            };
            ui::kiosk(change).await.map(|app| {
                Output::ok(match app {
                    Some(app) => format!("kiosk: {app}, until the next boot or kiosk off\n"),
                    None => "no kiosk\n".to_owned(),
                })
            })
        }
        #[cfg(feature = "kexec")]
        "kexec" => match args.as_slice() {
            [path, cmdline @ ..] => {
                let path = path.to_string();
                let cmdline = cmdline.join(" ");
                blocking(move || {
                    let cmdline = if cmdline.is_empty() { sys::kexec::command_line(&fs::read_to_string("/proc/cmdline")?, sys::MAIN_SLOT, crate::board::get().our_kernel_options) } else { cmdline };
                    #[cfg(feature = "kernel")]
                    let image = if path == "built-in" { sys::modules::bundle::ZIMAGE.to_vec() } else { fs::read(&path)? };
                    #[cfg(not(feature = "kernel"))]
                    let image = fs::read(&path)?;
                    sys::kexec::load(&image, &cmdline)?;
                    Ok(Output { after: After::Kexec, ..Output::ok(format!("starting {path}, {} bytes, with: {cmdline}\n", image.len())) })
                })
                .await
            }
            _ => Ok(Output::err("usage: kexec PATH [CMDLINE]\n".into())),
        },
        "ps" => Ok(Output::ok(ps())),
        "services" => match args.as_slice() {
            [] => Ok(Output::ok(services())),
            ["stop", name] => Ok(answered(service::stop(name))),
            ["start", name] => Ok(answered(service::resume(name))),
            _ => Ok(Output::err("usage: services [stop|start NAME]\n".into())),
        },
        "write" => match args.as_slice() {
            [path, value @ ..] if !value.is_empty() => {
                tokio::fs::write(path, value.join(" ")).await.map(|()| Output::ok(String::new()))
            }
            _ => Ok(Output::err("usage: write PATH VALUE\n".into())),
        },
        "wifi" => Ok(wifi_command(&args, stdin).await),
        #[cfg(feature = "https")]
        "fetch" => match args.as_slice() {
            [url] => dwindle_api::http::get(url).await.map(|r| Output { bytes: r.body, status: u32::from(!(200..300).contains(&r.status)), after: After::Nothing }),
            _ => Ok(Output::err("usage: fetch URL\n".into())),
        },
        #[cfg(not(feature = "https"))]
        "fetch" => Ok(Output::err("this build has no HTTPS\n".into())),
        "insmod" => match args.split_first() {
            Some((path, params)) => {
                let path = Path::new("/lib/modules").join(sys::uname_release()).join(path);
                let params = params.join(" ");
                blocking(move || sys::load_module(&path, &params).map(|()| Output::ok(format!("loaded {}\n", path.display())))).await
            }
            None => Ok(Output::err("usage: insmod PATH [ARG...]\n".into())),
        },
        "rmmod" => match args.first() {
            Some(name) => {
                let name = name.to_string();
                blocking(move || sys::unload_module(&name)).await.map(|()| Output::ok(String::new()))
            }
            None => Ok(Output::err("usage: rmmod NAME\n".into())),
        },
        "install" => {
            let image = stdin.to_vec();
            let target = match args.first() {
                Some(path) if path.starts_with('/') => path.to_string(),
                Some(slot) => sys::slot_path(slot),
                None => sys::slot_path(sys::MAIN_SLOT),
            };
            blocking(move || {
                // A slot half written would be worse than none: the button waits for it.
                let _running = power::hold("install").keep_running();
                Ok(install(&target, &image))
            })
            .await
        }
        "arm" => {
            let slot = args.first().copied().unwrap_or(sys::MAIN_SLOT).to_owned();
            let binary = sys::slot_path(&slot);
            if !Path::new(&binary).exists() {
                return Output::err(format!("arm: there's no {binary}\n"));
            }
            blocking(move || sys::arm(&slot)).await.map(|()| Output::ok(format!("armed: next boot runs {}\n", args.first().copied().unwrap_or(sys::MAIN_SLOT))))
        }
        #[cfg(not(feature = "persistence"))]
        "recovery" => match args.as_slice() {
            [] => Ok(Output::ok(match sys::started_from() {
                Some(from) if sys::is_recovery() => format!("started from {}, which is also recovery\n", from.display()),
                Some(from) => format!("started from {}; recovery replace makes it recovery\n", from.display()),
                None => format!("started from {}: this is recovery\n", sys::RECOVERY),
            })),
            ["replace"] => {
                let Some(from) = sys::started_from().filter(|_| !sys::is_recovery()) else {
                    return Output::err("recovery: this build is recovery already\n".into());
                };
                blocking(sys::become_recovery).await.map(|()| {
                    crate::log!("recovery: {} is now {}", sys::RECOVERY, from.display());
                    Output::ok(format!(
                        "{recovery} is now {from}, the build running now; the previous recovery is kept as {recovery}.prev\n",
                        recovery = sys::RECOVERY,
                        from = from.display()
                    ))
                })
            }
            _ => Ok(Output::err("usage: recovery [replace]\n".into())),
        },
        "reboot" => Ok(Output { after: After::Reboot, ..Output::ok("rebooting\n".into()) }),
        "poweroff" => Ok(Output { after: After::PowerOff, ..Output::ok("powering off\n".into()) }),
        _ => Ok(Output::with_status(format!("unknown command {cmd:?}; try help\n"), 127)),
    };
    result.unwrap_or_else(|e| Output::err(format!("{cmd}: {e}\n")))
}

fn status() -> String {
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    let mut out = String::new();
    let _ = writeln!(out, "dwindle {} build {} (pid {})", env!("CARGO_PKG_VERSION"), crate::BUILD, std::process::id());
    let which = sys::modules::which().map_or(String::new(), |which| format!(" ({which})"));
    let _ = writeln!(out, "kernel {} {}{which}", sys::uname_release(), sys::uname_version());
    let _ = writeln!(out, "clock {}", clock::format_local(clock::now()));
    let up = clock::since_boot().as_secs_f64();
    let _ = writeln!(out, "uptime {up:.1}s ({:.1}s asleep)", (up - sys::log::uptime()).max(0.0));
    if let Ok(b) = power::battery() {
        let _ = writeln!(out, "battery {}% {}", b.capacity, b.status.to_lowercase());
    }
    if let Ok(closed) = power::lid_closed() {
        let _ = writeln!(out, "lid {}", if closed { "closed" } else { "open" });
    }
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

fn battery() -> std::io::Result<String> {
    let b = power::battery()?;
    let c = power::charger()?;
    let mut out = String::new();
    let _ = writeln!(out, "battery {}% {}", b.capacity, b.status.to_lowercase());
    let _ = writeln!(out, "voltage {} mV, current {} mA", b.voltage_mv, b.current_ma);
    let _ = writeln!(out, "temperature {} °C", b.temperature);
    let _ = writeln!(out, "cycles {}", b.cycle_count);
    let _ = writeln!(out, "charger {}", if c.online { c.kind.as_str() } else { "none" });
    Ok(out)
}

fn date(arg: Option<&str>) -> std::io::Result<Output> {
    match arg.map(str::parse::<i64>) {
        None => {
            let now = clock::now();
            Ok(Output::ok(format!("{}\n{}\n", clock::format_local(now), clock::format(now))))
        }
        Some(Ok(t)) => {
            let before = clock::now();
            clock::set(t)?;
            log!("clock: set to {} (was {:+}s off)", clock::format(t), before - t);
            changes::notify(Change::Time);
            Ok(Output::ok(format!("{}\n", clock::format(t))))
        }
        Some(Err(_)) => Ok(Output::err("usage: date [UNIX_SECONDS]\n".into())),
    }
}

fn light(arg: Option<&str>) -> std::io::Result<Output> {
    let max = backlight::max()?;
    let level = match arg {
        None => power::report().preference,
        Some("off") => 0,
        Some(a) => {
            let level = match a.strip_suffix('%') {
                Some(pct) => pct.parse::<u32>().ok().map(|p| (p.min(100) * max + 50) / 100),
                None => a.parse().ok(),
            };
            match level {
                Some(level) => level.min(max),
                None => return Ok(Output::err(format!("usage: light [0-{max}|N%|off]\n"))),
            }
        }
    };
    if arg.is_some() {
        power::set_light(level);
    }
    Ok(Output::ok(format!("light {level} / {max} ({}%)\n", (level * 100 + max / 2) / max)))
}

fn power_command(args: &[&str]) -> Output {
    let (key, value) = match args {
        [] => return Output::ok(power::report().to_string()),
        [key, value] => (*key, *value),
        _ => return Output::err("usage: power [dim|sleep|usb-sleep SECS|never]\n".into()),
    };
    let value = match value {
        "never" => None,
        v => match v.parse() {
            Ok(secs) => Some(Duration::from_secs(secs)),
            Err(_) => return Output::err(format!("power: {v:?} is neither seconds nor never\n")),
        },
    };
    let mut policy = power::report().policy.unwrap_or_default();
    match key {
        "dim" => policy.dim_after = value,
        "sleep" => policy.sleep_after = value,
        "usb-sleep" => policy.sleep_after_on_usb = value,
        _ => return Output::err(format!("power: no setting {key:?}; dim, sleep or usb-sleep\n")),
    }
    power::set_policy(policy);
    Output::ok(format!("{key}: {}\n", value.map_or("never".into(), |d| format!("after {}s idle", d.as_secs()))))
}

/// `ssh`: who can log in over SSH, and changing that.
#[cfg(feature = "chroots")]
async fn chroot_command(args: &[&str]) -> Output {
    use crate::chroots;
    let result = match args {
        [] => Ok(Output::ok(chroot_list())),
        ["add", name, image] => {
            let (name, image) = (name.to_string(), image.to_string());
            blocking(move || chroots::add(&name, &image)).await.map(|()| Output::ok(String::new()))
        }
        ["remove", name] => chroots::remove(name).map(|()| Output::ok(String::new())),
        ["stop", name] => {
            let name = name.to_string();
            blocking(move || chroots::stop(&name)).await.map(|n| Output::ok(format!("stopped {n} {}\n", if n == 1 { "process" } else { "processes" })))
        }
        ["create", ..] => return Output::err("usage: chroot create [--full] NAME SIZE [IMAGE] (SIZE as 512M or 2G; --full writes every block of the image)\n".into()),
        ["import", ..] => return Output::err("usage: chroot import NAME PATH|URL|-\n".into()),
        ["export", ..] => return Output::err("usage: chroot export NAME [PATH]\n".into()),
        _ => return Output::err("usage: chroot [add NAME IMAGE | create [--full] NAME SIZE [IMAGE] | import NAME PATH|URL|- | export NAME [PATH] | run NAME [-u USER | --root] [--] [CMD..] | stop NAME | remove NAME]\n".into()),
    };
    result.unwrap_or_else(|e| Output::err(format!("chroot: {e}\n")))
}

/// A size as `512M`, `2G` or `2GiB`, binary either way, or bytes.
#[cfg(feature = "chroots")]
fn parse_size(text: &str) -> Option<u64> {
    let upper = text.to_ascii_uppercase();
    let digits = upper.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &upper[digits.len()..] {
        "" | "B" => 0,
        "K" | "KB" | "KIB" => 10,
        "M" | "MB" | "MIB" => 20,
        "G" | "GB" | "GIB" => 30,
        _ => return None,
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// The user `chroot run`'s words after the name ask for, and the command to run.
#[cfg(feature = "chroots")]
fn run_args(rest: &[&str]) -> (crate::chroots::Who, Vec<String>) {
    use crate::chroots::Who;
    let (who, command) = match rest {
        ["-u", user, command @ ..] => (Who::User(user.to_string()), command),
        ["--root", command @ ..] => (Who::Root, command),
        command => (Who::Default, command),
    };
    (who, command.strip_prefix(&["--"]).unwrap_or(command).iter().map(|s| s.to_string()).collect())
}

#[cfg(feature = "chroots")]
fn chroot_list() -> String {
    use crate::chroots;
    let all = chroots::all();
    if all.is_empty() {
        return "no chroots; add one with chroot add or chroot create\n".into();
    }
    let mut out = String::new();
    for c in all {
        let tasks = chroots::tasks(&c.name);
        let state = if tasks.is_empty() {
            "stopped".to_owned()
        } else {
            let cpu = chroots::cpu(&c.name).map_or(String::new(), |d| format!(", {:.1}s of CPU", d.as_secs_f64()));
            let device = chroots::loop_of(&c.image).map_or(String::new(), |d| format!(", on {d}"));
            format!("running: {} {}{cpu}{device}", tasks.len(), if tasks.len() == 1 { "process" } else { "processes" })
        };
        let mode = if c.writable { "" } else { ", read-only" };
        let _ = writeln!(out, "{}: {}{mode}\n  {state}", c.name, c.image);
    }
    out
}

#[cfg(feature = "persistence")]
async fn ssh_command(args: &[&str], stdin: &[u8]) -> Output {
    use super::logins;
    use russh::keys::PublicKey;

    async fn add(found: Result<Vec<PublicKey>, String>) -> Output {
        let found = match found {
            Ok(found) => found,
            Err(e) => return Output::err(format!("ssh add: {e}\n")),
        };
        let count = found.len();
        match blocking(move || logins::add(&found)).await {
            Ok(0) => Output::ok(format!("{} already allowed\n", if count == 1 { "that key is" } else { "those keys are" })),
            Ok(1) => Output::ok("added a key\n".into()),
            Ok(n) => Output::ok(format!("added {n} keys\n")),
            Err(e) => Output::err(format!("ssh add: {e}\n")),
        }
    }

    match args {
        [] => match blocking(logins::keys).await {
            Ok(keys) => {
                let mut out = String::new();
                if keys.is_empty() {
                    out.push_str("no keys can log in\n");
                } else {
                    out.push_str("keys that can log in:\n");
                }
                for (i, key) in keys.iter().enumerate() {
                    let _ = writeln!(out, "{:>3}  {}  {}", i + 1, logins::fingerprint(key), logins::name(key));
                }
                out.push_str(if logins::has_password() { "password: set\n" } else { "password: not set\n" });
                Output::ok(out)
            }
            Err(e) => Output::err(format!("ssh: {}: {e}\n", logins::AUTHORIZED_KEYS)),
        },
        ["add"] => {
            let keys = logins::parse(&String::from_utf8_lossy(stdin));
            let found = if keys.is_empty() { Err("no key on stdin (ssh kindle ssh add < ~/.ssh/id_ed25519.pub)".to_owned()) } else { Ok(keys) };
            add(found).await
        }
        #[cfg(feature = "https")]
        ["add", "github", user] => add(logins::from_github(user).await).await,
        ["add", "store"] => add(blocking(|| Ok(logins::from_store())).await.unwrap_or_else(|e| Err(e.to_string()))).await,
        ["remove", which] => {
            let which = which.to_string();
            let removed = blocking(move || {
                let keys = logins::keys()?;
                let bare = |f: &str| f.trim_start_matches("SHA256:").to_owned();
                let key = match which.parse::<usize>() {
                    Ok(n) => keys.get(n.wrapping_sub(1)),
                    Err(_) => keys.iter().find(|k| bare(&logins::fingerprint(k)) == bare(&which)),
                };
                match key {
                    Some(key) => logins::remove(key).map(|_| Some(format!("removed {}\n", logins::name(key)))),
                    None => Ok(None),
                }
            });
            match removed.await {
                Ok(Some(said)) => Output::ok(said),
                Ok(None) => Output::err("ssh remove: no such key; ssh lists them\n".into()),
                Err(e) => Output::err(format!("ssh remove: {e}\n")),
            }
        }
        [state @ ("on" | "off")] => {
            let on = *state == "on";
            match settings::write(|tx| tx.set(&settings::keys::SSH_ENABLED, on)) {
                Ok(_) if on => Output::ok("SSH on\n".into()),
                // Over SSH, this may be the last of it to arrive.
                Ok(_) => Output::ok("SSH off, ending every session; the shell is still reachable with usb serial, and in recovery\n".into()),
                Err(e) => Output::err(format!("ssh {state}: {e}\n")),
            }
        }
        ["password", "--off"] => match blocking(|| Ok(logins::set_password(None))).await {
            Ok(Ok(())) => Output::ok("password removed; only keys can log in\n".into()),
            Ok(Err(e)) => Output::err(format!("ssh password: {e}\n")),
            Err(e) => Output::err(format!("ssh password: {e}\n")),
        },
        ["password", given @ ..] if given.len() <= 1 => {
            let password = match given.first() {
                Some(given) => given.to_string(),
                None if !stdin.is_empty() => String::from_utf8_lossy(stdin).trim_end_matches(['\r', '\n']).to_owned(),
                // Nothing on stdin is nothing given, as at a prompt; an empty password is
                // there for the asking, as ''.
                None => return Output::err("ssh password: no password given; pass one on stdin (read -s p; echo \"$p\" | ssh kindle ssh password), or '' for an empty one\n".into()),
            };
            match blocking(move || Ok(logins::set_password(Some(&password)))).await {
                Ok(Ok(())) => Output::ok("password set; keys still work too\n".into()),
                Ok(Err(e)) => Output::err(format!("ssh password: {e}\n")),
                Err(e) => Output::err(format!("ssh password: {e}\n")),
            }
        }
        _ => Output::err("usage: ssh [add [github USER | store] | remove N|FINGERPRINT | password [PASSWORD | --off] | on | off]\n".into()),
    }
}

fn settings_command(args: &[&str]) -> Output {
    let line = |i: &settings::Item, reveal: bool| {
        let value = match (&i.set, &i.default) {
            _ if i.secret && !reveal => if i.set.is_some() { "(secret, set)".into() } else { "(secret, not set)".into() },
            (Some(v), None) => format!("{v} (unknown to this build)"),
            (Some(v), Some(d)) => match &i.problem {
                Some(why) => format!("{v} ({why}; using the default, {d})"),
                None => v.clone(),
            },
            (None, Some(d)) => format!("{d} (default)"),
            (None, None) => String::new(),
        };
        format!("{} = {value}\n", i.path)
    };
    match args {
        ["reset", paths @ ..] if !paths.is_empty() => match settings::write(|tx| paths.iter().for_each(|p| tx.reset(p))) {
            Ok(changed) if changed.is_empty() => Output::ok("nothing was set there\n".into()),
            Ok(changed) => Output::ok(changed.iter().map(|p| format!("{p}: reset to the default\n")).collect()),
            Err(e) => Output::err(format!("settings: {e}\n")),
        },
        [] | [_] => {
            let path = args.first().copied().unwrap_or("/");
            if let Some(item) = settings::lookup(path) {
                let doc = if item.doc.is_empty() { String::new() } else { format!("  {}\n", item.doc) };
                return Output::ok(line(&item, true) + &doc);
            }
            match settings::list(path) {
                items if items.is_empty() => Output::err(format!("settings: nothing at {path}\n")),
                items => Output::ok(items.iter().map(|i| line(i, false)).collect()),
            }
        }
        pairs if pairs.len() % 2 == 0 => match settings::write(|tx| pairs.chunks(2).for_each(|p| tx.set_text(p[0], p[1]))) {
            Ok(changed) if changed.is_empty() => Output::ok("unchanged\n".into()),
            Ok(changed) => Output::ok(changed.iter().filter_map(|p| settings::lookup(p)).map(|i| line(&i, false)).collect()),
            Err(e) => Output::err(format!("settings: {e}\n")),
        },
        _ => Output::err("usage: settings [PATH] | settings PATH VALUE [PATH VALUE..] | settings reset PATH..\n".into()),
    }
}

fn cpu(arg: Option<&str>) -> std::io::Result<Output> {
    if let Some(governor) = arg {
        power::set_governor(governor)?;
    }
    let f = power::cpufreq()?;
    let freqs: Vec<String> = f.frequencies_khz.iter().map(|k| format!("{}", k / 1000)).collect();
    Ok(Output::ok(format!(
        "governor {} ({})\n{} MHz now, available {} MHz\n",
        f.governor,
        f.governors.join(" "),
        f.current_khz / 1000,
        freqs.join("/")
    )))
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

#[cfg(feature = "persistence")]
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

fn answered(result: Result<(), String>) -> Output {
    match result {
        Ok(()) => Output::ok(String::new()),
        Err(e) => Output::err(format!("{e}\n")),
    }
}

fn services() -> String {
    let mut out = String::new();
    for r in service::reports() {
        let _ = write!(out, "{:<14} {} for {}s", r.name, r.state, r.lasted().as_secs());
        if let Some(e) = r.last_error {
            let _ = write!(out, " ({} failures, last: {e})", r.failures);
        }
        out.push('\n');
    }
    out
}

fn ps() -> String {
    let mut pids: Vec<u32> = fs::read_dir("/proc")
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    pids.sort_unstable();
    let mut out = String::from("  PID  NAME\n");
    for pid in pids {
        let name = fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| stat_name(&stat).map(str::to_owned)).unwrap_or_default();
        // A kernel thread has no command line; in brackets, as procps shows one.
        let kernel = fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.is_empty());
        let _ = if kernel { writeln!(out, "{pid:>5}  [{name}]") } else { writeln!(out, "{pid:>5}  {name}") };
    }
    out
}

/// The name in a `/proc/PID/stat`, between the first `(` and the last `)`, as the name may
/// have either in it. Every kernel has it there; `/proc/PID/comm` only came with 2.6.33.
fn stat_name(stat: &str) -> Option<&str> {
    Some(&stat[stat.find('(')? + 1..stat.rfind(')')?])
}

/// Whether `path` is the executable this process is running.
fn is_running(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(path), fs::metadata("/proc/self/exe")) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

async fn wifi_command(args: &[&str], stdin: &[u8]) -> Output {
    let result = match args {
        [] => Ok(wifi::info().await),
        ["scan"] => wifi::scan().await.map(|found| {
            let mut found = found;
            found.sort_by_key(|b| std::cmp::Reverse(b.signal_dbm));
            let mut out = String::new();
            for b in &found {
                let security = match b.ie(48).and_then(wifi::wpa::Rsn::parse) {
                    Some(r) if r.supported() => "wpa2",
                    Some(_) => "rsn (unsupported)",
                    None if b.wpa1() => "wpa1 (unsupported)",
                    None if b.privacy() => "wep (unsupported)",
                    None => "open",
                };
                let ssid = String::from_utf8_lossy(&b.ssid()).into_owned();
                let _ = writeln!(
                    out,
                    "{:>4} dBm {:>4} MHz {} {:<18} {}{}",
                    wifi::nl80211::signal(b.signal_dbm),
                    b.freq,
                    wifi::nl80211::mac(&b.bssid),
                    security,
                    if ssid.is_empty() { "(hidden)" } else { &ssid },
                    if b.associated { " *" } else { "" }
                );
            }
            out
        }),
        ["join", ssid, "--open"] => wifi::join(ssid.as_bytes(), b"").map(|()| format!("joining {ssid}, an open network; watch with: log -f\n")),
        ["join", ssid, given @ ..] if given.len() <= 1 => {
            let piped = String::from_utf8_lossy(stdin);
            let passphrase = given.first().copied().unwrap_or(piped.trim_end_matches(['\r', '\n']));
            if passphrase.is_empty() {
                return Output::err("wifi join: no passphrase; give one after the SSID, or on stdin (read -s p; echo \"$p\" | ssh kindle wifi join SSID), or --open for an open network\n".into());
            }
            wifi::join(ssid.as_bytes(), passphrase.as_bytes()).map(|()| format!("joining {ssid}; watch with: log -f\n"))
        }
        [state @ ("on" | "off")] => {
            wifi::set_enabled(*state == "on");
            Ok(format!("wifi {state}\n"))
        }
        ["forget", ssid @ ..] if ssid.len() <= 1 => wifi::forget(ssid.first().map(|s| s.as_bytes())).map(|names| match (names.as_slice(), ssid) {
            ([], [ssid]) => format!("{ssid} was not remembered\n"),
            ([], _) => "no networks remembered\n".into(),
            (names, _) => format!("forgot {}\n", names.join(", ")),
        }),
        ["address", ssid, how @ ..] if how.len() <= 2 => {
            use settings::Type as _;
            let name = settings::name(ssid.as_bytes());
            let set = match how {
                [] => None,
                ["auto"] => Some((None, None)),
                [address, router @ ..] => match (Option::<settings::StaticAddress>::parse(address), router.first().map(|r| Option::<std::net::Ipv4Addr>::parse(r))) {
                    (Ok(address), None) => Some((address, None)),
                    (Ok(address), Some(Ok(router))) => Some((address, router)),
                    (Err(e), _) | (_, Some(Err(e))) => return Output::err(format!("wifi address: {e}\n")),
                },
            };
            if let Some((address, router)) = set {
                let written = settings::write(|tx| {
                    tx.set_at(&settings::keys::WIFI_ADDRESS, &[&name], address);
                    tx.set_at(&settings::keys::WIFI_ROUTER, &[&name], router);
                });
                if let Err(e) = written {
                    return Output::err(format!("wifi address: {e}\n"));
                }
            }
            let address = settings::get_at(&settings::keys::WIFI_ADDRESS, &[&name]);
            let router = settings::get_at(&settings::keys::WIFI_ROUTER, &[&name]);
            Ok(match address {
                None => format!("{ssid}: DHCP\n"),
                Some(a) => format!(
                    "{ssid}: {}/{}{}{}\n",
                    a.ip,
                    a.prefix,
                    router.map_or(", no router".to_owned(), |r| format!(" via {r}")),
                    if settings::get(&settings::keys::NAMESERVERS).0.is_empty() { "; no name servers: set /net/nameservers" } else { "" }
                ),
            })
        }
        ["address6", ssid, how @ ..] if how.len() <= 2 => {
            use settings::Type as _;
            let name = settings::name(ssid.as_bytes());
            let set = match how {
                [] => None,
                ["auto"] => Some((None, None)),
                [address, router @ ..] => match (Option::<settings::StaticAddress6>::parse(address), router.first().map(|r| Option::<std::net::Ipv6Addr>::parse(r))) {
                    (Ok(address), None) => Some((address, None)),
                    (Ok(address), Some(Ok(router))) => Some((address, router)),
                    (Err(e), _) | (_, Some(Err(e))) => return Output::err(format!("wifi address6: {e}\n")),
                },
            };
            if let Some((address, router)) = set {
                let written = settings::write(|tx| {
                    tx.set_at(&settings::keys::WIFI_ADDRESS6, &[&name], address);
                    tx.set_at(&settings::keys::WIFI_ROUTER6, &[&name], router);
                });
                if let Err(e) = written {
                    return Output::err(format!("wifi address6: {e}\n"));
                }
            }
            let address = settings::get_at(&settings::keys::WIFI_ADDRESS6, &[&name]);
            let router = settings::get_at(&settings::keys::WIFI_ROUTER6, &[&name]);
            Ok(match address {
                None => format!("{ssid}: SLAAC{}\n", if crate::net::ipv6() { "" } else { ", but this kernel has no IPv6" }),
                Some(a) => format!("{ssid}: {}/{}{}\n", a.ip, a.prefix, router.map_or(", no router".to_owned(), |r| format!(" via {r}"))),
            })
        }
        _ => return Output::err("usage: wifi [scan | join SSID [PASSPHRASE] | forget [SSID] | address SSID [auto | ADDRESS[/LENGTH] [ROUTER]] | address6 SSID [auto | ADDRESS[/LENGTH] [ROUTER]] | on | off]\n".into()),
    };
    match result {
        Ok(text) => Output::ok(text),
        Err(e) => Output::err(format!("wifi: {e}\n")),
    }
}

fn install(target: &str, image: &[u8]) -> Output {
    // A 32-bit little-endian ARM ELF file, or an ARM zImage, whose magic is 0x24 in. A
    // kernel module, which is a relocatable one (type 1), can be small.
    let module = image.len() > 52 && u16::from_le_bytes([image[16], image[17]]) == 1;
    let elf_ok = (image.len() > 4096 || module)
        && image.starts_with(b"\x7fELF")
        && image[4] == 1
        && image[5] == 1
        && u16::from_le_bytes([image[18], image[19]]) == 40;
    let zimage_ok = image.len() > 4096 && image[0x24..0x28] == 0x016f_2818u32.to_le_bytes();
    if !elf_ok && !zimage_ok {
        return Output::err(format!("install: {} bytes on stdin is neither an ARM ELF executable nor a zImage\n", image.len()));
    }
    if image.len() > MAX_INSTALL {
        return Output::err(format!("install: {} bytes is too large\n", image.len()));
    }
    let digest: String = Sha256::digest(image).iter().map(|b| format!("{b:02x}")).collect();
    let result = sys::with_writable_root(|| {
        if let Some(folder) = Path::new(target).parent() {
            fs::create_dir_all(folder)?;
        }
        let new = format!("{target}.new");
        let mut file = fs::File::create(&new)?;
        file.write_all(image)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
        file.sync_all()?;
        // Keep the running binary linked as .prev: a running executable
        // with no name left on disk makes the remount read-only fail with
        // EBUSY. If an earlier install already moved it there, .prev
        // stays as it is.
        let prev = format!("{target}.prev");
        if fs::metadata(target).is_ok() && (is_running(target) || fs::metadata(&prev).is_err()) {
            let _ = fs::remove_file(&prev);
            fs::hard_link(target, &prev)?;
        }
        fs::rename(&new, target)
    });
    match result {
        Ok(()) => Output::ok(format!(
            "installed {target}: {} bytes, sha256 {digest}\nrunning version kept as {target}.prev\n",
            image.len()
        )),
        Err(e) => Output::err(format!("install: {e}\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_read_from_stat_whatever_it_has_in_it() {
        assert_eq!(stat_name("1 (dwindle.trial) S 0 0 0"), Some("dwindle.trial"));
        assert_eq!(stat_name("97 (AR6K Async) S 2 0 0"), Some("AR6K Async"));
        assert_eq!(stat_name("5 (a) (b)) R 1"), Some("a) (b)"));
        assert_eq!(stat_name("5 a"), None);
    }

    #[test]
    fn only_a_dump_with_no_path_writes_an_image_to_stdout() {
        assert!(wants_raw_stdout("screen dump"));
        assert!(wants_raw_stdout("  screen   dump "));
        assert!(!wants_raw_stdout("screen dump /tmp/screen.pgm"));
        assert!(!wants_raw_stdout("screen"));
        assert!(!wants_raw_stdout("screen \"unfinished"));
    }

    #[tokio::test]
    async fn cat_gives_back_a_file_byte_for_byte() {
        let bytes = [0x7f, b'E', 0xff, 0x00, 0xc3, 0x28, b'\r', b'\n'];
        let path = std::env::temp_dir().join(format!("dwindle-cat-{}", std::process::id()));
        fs::write(&path, bytes).unwrap();
        let out = run(&format!("cat {}", path.display()), &[]).await;
        fs::remove_file(&path).unwrap();
        assert_eq!((out.bytes.as_slice(), out.status), (bytes.as_slice(), 0));
    }

    #[tokio::test]
    async fn cat_at_a_prompt_stops_at_a_mib() {
        let path = std::env::temp_dir().join(format!("dwindle-cat-big-{}", std::process::id()));
        fs::write(&path, vec![b'x'; CAT_AT_PROMPT as usize + 1]).unwrap();
        let out = run(&format!("cat {}", path.display()), &[]).await;
        fs::remove_file(&path).unwrap();
        let (start, note) = out.bytes.split_at(CAT_AT_PROMPT as usize);
        assert!(start.iter().all(|&b| b == b'x'));
        assert!(String::from_utf8_lossy(note).contains("first MiB"), "{note:?}");
    }

    #[test]
    fn only_cat_with_one_path_is_sent_as_its_read() {
        assert_eq!(file_to_send("cat /etc/hosts").as_deref(), Some("/etc/hosts"));
        assert_eq!(file_to_send("cat 'a b'").as_deref(), Some("a b"));
        assert_eq!(file_to_send("cat"), None);
        assert_eq!(file_to_send("cat a b"), None);
        assert_eq!(file_to_send("ls /etc"), None);
        assert_eq!(file_to_send("cat 'a"), None);
    }

    #[test]
    fn words_split_at_spaces_unless_quoted() {
        assert_eq!(words("  wifi join  Home  ").unwrap(), ["wifi", "join", "Home"]);
        assert_eq!(words(r#"wifi join "My Net" 'pass word'"#).unwrap(), ["wifi", "join", "My Net", "pass word"]);
        assert_eq!(words(r#"a\ b "x\"y" 'it\s' ''"#).unwrap(), ["a b", "x\"y", "it\\s", ""]);
        assert_eq!(words("pre'fix'ed").unwrap(), ["prefixed"]);
        assert!(words("say 'hi").is_err() && words("say \"hi").is_err());
    }

    #[test]
    fn lexing_a_line_still_being_typed() {
        let l = lex("settings '/wifi/networks/My N");
        assert_eq!((l.words, l.start, l.open), (vec!["settings".into(), "/wifi/networks/My N".into()], Some(9), Some('\'')));
        let l = lex("wifi ");
        assert_eq!((l.words.len(), l.start), (1, None));
    }

    #[test]
    fn every_command_completes_and_is_documented() {
        let text = help();
        let documented: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("  ").filter(|l| l.starts_with(|c: char| c.is_ascii_lowercase())))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        let mut documented: Vec<&str> = documented.into_iter().collect();
        documented.sort();
        documented.dedup();
        assert_eq!(documented, COMMANDS);
        #[cfg(feature = "persistence")]
        assert_eq!(complete(&[], "re"), ["reboot"]);
        #[cfg(not(feature = "persistence"))]
        assert_eq!(complete(&[], "re"), ["reboot", "recovery"]);
        assert_eq!(complete(&["power".into()], ""), ["dim", "sleep", "usb-sleep"]);
    }

    #[test]
    fn quoted_words_read_back() {
        for w in ["plain", "My Net", "it's", "", r#"back\slash "q""#] {
            assert_eq!(words(&quote(w)).unwrap(), [w], "{}", quote(w));
        }
    }

    #[test]
    fn secrets_stay_out_of_the_log() {
        let log = |line: &str| loggable(line, &words(line).unwrap());
        assert_eq!(log("wifi join 'My Net' hunter2hunter2"), "wifi join 'My Net' (hidden)");
        assert_eq!(log("wifi join Home"), "wifi join Home");
        assert_eq!(log("settings /power/dim 30 /wifi/networks/Home/pmk 00"), "settings /power/dim 30 /wifi/networks/Home/pmk (hidden)");
        assert_eq!(log("settings /power/dim  30"), "settings /power/dim  30");
        assert_eq!(log("ssh password 'correct horse'"), "ssh password (hidden)");
        assert_eq!(log("ssh password --off"), "ssh password --off");
        assert_eq!(log("ssh password off"), "ssh password (hidden)");
    }

    #[test]
    fn ssh_takes_keys_and_a_password_on_stdin() {
        assert!(wants_stdin("ssh add") && wants_stdin("ssh password"));
        assert!(!wants_stdin("ssh add github someone") && !wants_stdin("ssh password 'correct horse'") && !wants_stdin("ssh password --off"));
    }

    #[test]
    fn stdin_only_when_the_passphrase_is_not_given() {
        assert!(wants_stdin("wifi join 'My Net'"));
        assert!(!wants_stdin("wifi join 'My Net' hunter2hunter2"));
        assert!(wants_stdin("install") && wants_stdin("install recovery") && !wants_stdin("wifi forget"));
    }

    #[cfg(feature = "chroots")]
    #[test]
    fn sizes_read_as_people_write_them() {
        assert_eq!(parse_size("512M"), Some(512 << 20));
        assert_eq!(parse_size("2g"), Some(2 << 30));
        assert_eq!(parse_size("2GiB"), Some(2 << 30));
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("1T"), None);
        assert_eq!(parse_size("M"), None);
        assert_eq!(parse_size("99999999999G"), None);
    }

}
