//! The shell: dwindle's command interpreter, running inside PID 1. It does
//! not know how it is reached; `ssh.rs` carries it, one command per
//! `ssh kindle <command>` ([`run`]) or interactively ([`Interactive`]).
//! It reaches the screen apps only through [`crate::ui`], by name.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::{backlight, clock, control, log, power, settings, sys, udc, ui, wifi};

const BINARY: &str = "/sbin/dwindle";
const ARM_FILE: &str = "/etc/dwindle.arm";
const BOOT_LOG: &str = "/var/local/dwindle/boot.log";
const MAX_INSTALL: usize = 32 << 20;
const PROMPT: &str = "dwindle> ";
const MAX_LINE: usize = 1024;

pub enum After {
    Nothing,
    Reboot,
    /// Suspend, waking after the given time or on the power button.
    Suspend(Option<Duration>),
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
  status              uptime, battery, clock, dead-man timer, memory
  battery             battery and charger
  date [UNIX]         show the clock, or set it and the RTC
                      (ssh kindle date $(date +%s))
  light [N|N%|off]    frontlight level, 0-4095 or a percentage; it dims
                      when idle
  cpu [GOVERNOR]      CPU frequency and governor (ondemand, powersave, ...)
  suspend [SECS]      sleep until the power button, or SECS seconds
                      (USB goes down while asleep; this session ends)
  power               what keeps the system awake, timers, idle timeouts
  power dim|sleep|usb-sleep SECS|never
                      idle time before dimming, before sleeping, and
                      before sleeping on USB power
  settings [PATH]     settings under PATH (default /), or the one at PATH;
                      secrets show only when asked for by name
  settings PATH VALUE [PATH VALUE..]
                      change settings, all or none
  settings reset PATH..
                      back to the default: a setting or a whole directory
  app [NAME]          list the screen apps, or bring NAME to the front
  screen [dump PATH]  redraw the front app, or save the screen as a PGM
  stay [SECS]         disarm the dead-man timer, or arm it to reboot in SECS
  log [N]             last N lines of this boot's log (default 40)
  log -f              follow the log (ssh kindle log -f)
  dmesg               kernel log
  udc                 USB controller registers and queues
  write PATH VALUE    write VALUE to a file, as `echo -n VALUE > PATH`
  wifi                Wi-Fi status and radio capabilities
  wifi scan           networks in range
  wifi join SSID [PASSPHRASE]
                      remember SSID and join it; without PASSPHRASE it comes
                      on stdin and stays out of sight and the log
                      (read -s p; echo \"$p\" | ssh kindle wifi join SSID)
  wifi forget [SSID]  forget SSID, or every network, leaving it if joined
  insmod PATH [ARG..] load a module; PATH is relative to /lib/modules/<release>
  rmmod NAME          unload a module
  ls [PATH]           list a directory
  cat PATH            print a file
  ps                  processes
  install             replace /sbin/dwindle with the binary on stdin
                      (ssh kindle install < target/.../dwindle)
  arm                 boot dwindle once more on the next boot
  reboot              reboot (into stock unless armed)
  help                this text

Words are split at spaces; quote one that has them, as 'My Network' or
\"My Network\" (from your machine: ssh kindle 'wifi join \"My Network\"').
";

fn crlf(text: &str) -> Vec<u8> {
    text.replace('\n', "\r\n").into_bytes()
}

/// What feeding terminal input to an [`Interactive`] session produced.
pub struct Reply {
    /// To send back to the terminal.
    pub output: Vec<u8>,
    /// For the transport to carry out once `output` is on its way.
    pub after: Vec<After>,
    /// The user logged out.
    pub done: bool,
}

/// An interactive session: a line editor in front of [`run`].
#[derive(Default)]
pub struct Interactive {
    line: Vec<u8>,
    /// Progress through an escape sequence (arrow keys and friends), which
    /// is swallowed: 0 outside one, 1 after ESC, 2 inside CSI.
    escape: u8,
}

impl Interactive {
    /// The banner and the first prompt.
    pub fn greeting(&self) -> Vec<u8> {
        let deadman = match control::deadman_remaining() {
            Some(d) => format!("dead-man timer: reboot in {}s; `stay` to keep running\n", d.as_secs()),
            None => String::new(),
        };
        crlf(&format!("dwindle {}: no shell here, type `help`\n{deadman}{PROMPT}", env!("CARGO_PKG_VERSION")))
    }

    pub fn feed(&mut self, data: &[u8]) -> Reply {
        let mut reply = Reply { output: Vec::new(), after: Vec::new(), done: false };
        for &b in data {
            match (self.escape, b) {
                (0, 0x1b) => {
                    self.escape = 1;
                    continue;
                }
                (1, b'[' | b'O') => {
                    self.escape = 2;
                    continue;
                }
                (1, _) | (2, 0x40..=0x7e) => {
                    self.escape = 0;
                    continue;
                }
                (2, _) => continue,
                _ => {}
            }
            match b {
                b'\r' | b'\n' => {
                    reply.output.extend_from_slice(b"\r\n");
                    let command = String::from_utf8_lossy(&std::mem::take(&mut self.line)).trim().to_owned();
                    if command == "exit" || command == "logout" {
                        reply.done = true;
                        return reply;
                    }
                    if wants_stdin(&command) || wants_follow(&command) {
                        reply.output.extend(crlf(&format!("run this one as `ssh kindle {command}`\n")));
                    } else {
                        let out = run(&command, &[]);
                        reply.output.extend(crlf(&out.text));
                        reply.after.push(out.after);
                    }
                    reply.output.extend_from_slice(PROMPT.as_bytes());
                }
                0x7f | 0x08 => {
                    if self.line.pop().is_some() {
                        reply.output.extend_from_slice(b"\x08 \x08");
                    }
                }
                0x03 => {
                    self.line.clear();
                    reply.output.extend_from_slice(b"^C\r\n");
                    reply.output.extend_from_slice(PROMPT.as_bytes());
                }
                0x04 if self.line.is_empty() => {
                    reply.done = true;
                    return reply;
                }
                0x20..=0x7e if self.line.len() < MAX_LINE => {
                    self.line.push(b);
                    reply.output.push(b);
                }
                _ => {}
            }
        }
        reply
    }
}

/// Splits a command line into words at spaces. '...' and "..." quote,
/// and a backslash takes the next character as it is, except inside '...'.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => words.extend(word.take()),
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => w.push(c),
                        None => return Err("a ' is not closed".into()),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => w.extend(chars.next()),
                        Some(c) => w.push(c),
                        None => return Err("a \" is not closed".into()),
                    }
                }
            }
            '\\' => word.get_or_insert_default().extend(chars.next()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

/// A word as it would be typed.
fn quote(word: &str) -> String {
    if !word.is_empty() && !word.contains([' ', '\t', '\'', '"', '\\']) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The command line as logged: secrets typed into it hidden.
fn loggable(line: &str, words: &[String]) -> String {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    let hidden = match w.as_slice() {
        ["wifi", "join", _, _] => vec![3],
        ["settings", first, ..] if first.starts_with('/') => (2..w.len()).step_by(2).filter(|&i| settings::secret(w[i - 1])).collect(),
        _ => vec![],
    };
    if hidden.is_empty() {
        return line.to_owned();
    }
    let shown: Vec<String> = w.iter().enumerate().map(|(i, w)| if hidden.contains(&i) { "(hidden)".into() } else { quote(w) }).collect();
    shown.join(" ")
}

/// Whether a command reads stdin until EOF before it runs.
pub fn wants_stdin(line: &str) -> bool {
    let words = words(line).unwrap_or_default();
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    matches!(w.as_slice(), ["install"] | ["wifi", "join", _])
}

/// Whether a command streams the log instead of producing one output.
pub fn wants_follow(line: &str) -> bool {
    words(line).is_ok_and(|w| w == ["log", "-f"])
}

pub fn run(line: &str, stdin: &[u8]) -> Output {
    let words = match words(line) {
        Ok(words) => words,
        Err(e) => return Output::err(format!("{e}\n")),
    };
    let Some(cmd) = words.first().map(String::as_str) else { return Output::ok(String::new()) };
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    log!("shell: {}", loggable(line, &words));
    let result = match cmd {
        "help" | "?" => Ok(Output::ok(HELP.to_owned())),
        "status" => Ok(Output::ok(status())),
        "battery" => battery().map(Output::ok),
        "date" => date(args.first().copied()),
        "light" => light(args.first().copied()),
        "cpu" => cpu(args.first().copied()),
        "power" => Ok(power_command(&args)),
        "settings" => Ok(settings_command(&args)),
        "suspend" => match args.first().map(|s| s.parse::<u64>()) {
            None => Ok(Output { text: "suspending; press power to wake\n".into(), status: 0, after: After::Suspend(None) }),
            Some(Ok(secs)) => Ok(Output {
                text: format!("suspending for {secs}s\n"),
                status: 0,
                after: After::Suspend(Some(Duration::from_secs(secs))),
            }),
            Some(Err(_)) => Ok(Output::err("usage: suspend [SECS]\n".into())),
        },
        "app" => match args.as_slice() {
            [] => ui::apps().map(|(names, front)| {
                let list: Vec<String> =
                    names.iter().map(|n| if *n == front { format!("{n} (front)") } else { n.to_string() }).collect();
                Output::ok(format!("{}\n", list.join("\n")))
            }),
            [name] => ui::switch(name).map(|()| Output::ok(String::new())),
            _ => Ok(Output::err("usage: app [NAME]\n".into())),
        },
        "screen" => match args.as_slice() {
            [] => ui::redraw().map(|()| Output::ok(String::new())),
            ["dump", path] => ui::dump(path).map(|()| Output::ok(format!("saved {path}\n"))),
            _ => Ok(Output::err("usage: screen [dump PATH]\n".into())),
        },
        "stay" => Ok(stay(args.first().copied())),
        "log" => tail(BOOT_LOG, args.first().and_then(|n| n.parse().ok()).unwrap_or(40)),
        "dmesg" => sys::kernel_log().map(Output::ok),
        "udc" => Ok(Output::ok(udc::dump())),
        "ls" => ls(args.first().copied().unwrap_or("/")),
        "cat" => match args.first() {
            Some(path) => fs::read(path).map(|b| Output::ok(String::from_utf8_lossy(&b).into_owned())),
            None => Ok(Output::err("usage: cat PATH\n".into())),
        },
        "ps" => Ok(Output::ok(ps())),
        "write" => match args.as_slice() {
            [path, value @ ..] if !value.is_empty() => fs::write(path, value.join(" ")).map(|()| Output::ok(String::new())),
            _ => Ok(Output::err("usage: write PATH VALUE\n".into())),
        },
        "wifi" => Ok(wifi_command(&args, stdin)),
        "insmod" => match args.split_first() {
            Some((path, params)) => {
                let path = Path::new("/lib/modules").join(sys::uname_release()).join(path);
                sys::load_module(&path, &params.join(" ")).map(|()| Output::ok(format!("loaded {}\n", path.display())))
            }
            None => Ok(Output::err("usage: insmod PATH [ARG...]\n".into())),
        },
        "rmmod" => match args.first() {
            Some(name) => sys::unload_module(name).map(|()| Output::ok(String::new())),
            None => Ok(Output::err("usage: rmmod NAME\n".into())),
        },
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
    let _ = writeln!(out, "clock {}", clock::format(clock::now()));
    let up = clock::since_boot().as_secs_f64();
    let _ = writeln!(out, "uptime {up:.1}s ({:.1}s asleep)", (up - log::uptime()).max(0.0));
    if let Ok(b) = power::battery() {
        let _ = writeln!(out, "battery {}% {}", b.capacity, b.status.to_lowercase());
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
    let _ = writeln!(out, "temperature {} (driver units, likely F)", b.temperature);
    let _ = writeln!(out, "cycles {}", b.cycle_count);
    let _ = writeln!(out, "charger {}", if c.online { c.kind.as_str() } else { "none" });
    Ok(out)
}

fn date(arg: Option<&str>) -> std::io::Result<Output> {
    match arg.map(str::parse::<i64>) {
        None => Ok(Output::ok(format!("{}\n", clock::format(clock::now())))),
        Some(Ok(t)) => {
            let before = clock::now();
            clock::set(t)?;
            log!("clock: set to {} (was {:+}s off)", clock::format(t), before - t);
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
                None => return Ok(Output::err("usage: light [0-4095|N%|off]\n".into())),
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

fn settings_command(args: &[&str]) -> Output {
    let line = |i: &settings::Item, reveal: bool| {
        let value = match (&i.set, &i.default) {
            _ if i.secret && !reveal => if i.set.is_some() { "(secret, set)".into() } else { "(secret, not set)".into() },
            (Some(v), None) => format!("{v} (not a setting this build knows)"),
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
            Ok(changed) => Output::ok(changed.iter().map(|p| format!("{p}: back to the default\n")).collect()),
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

fn wifi_command(args: &[&str], stdin: &[u8]) -> Output {
    let result = match args {
        [] => Ok(wifi::info()),
        ["scan"] => wifi::scan().map(|found| {
            let mut found = found;
            found.sort_by_key(|b| -b.signal_dbm);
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
                    b.signal_dbm,
                    b.freq,
                    wifi::nl80211::mac(&b.bssid),
                    security,
                    if ssid.is_empty() { "(hidden)" } else { &ssid },
                    if b.associated { " *" } else { "" }
                );
            }
            out
        }),
        ["join", ssid, given @ ..] if given.len() <= 1 => {
            let piped = String::from_utf8_lossy(stdin);
            let passphrase = given.first().copied().unwrap_or(piped.trim_end_matches(['\r', '\n']));
            if passphrase.is_empty() {
                return Output::err("wifi join: no passphrase; give it after the SSID, or on stdin (read -s p; echo \"$p\" | ssh kindle wifi join SSID)\n".into());
            }
            wifi::join(ssid.as_bytes(), passphrase.as_bytes()).map(|()| format!("joining {ssid}; watch with: log -f\n"))
        }
        ["forget", ssid @ ..] if ssid.len() <= 1 => wifi::forget(ssid.first().map(|s| s.as_bytes())).map(|names| match (names.as_slice(), ssid) {
            ([], [ssid]) => format!("{ssid} was not remembered\n"),
            ([], _) => "no networks remembered\n".into(),
            (names, _) => format!("forgot {}\n", names.join(", ")),
        }),
        _ => return Output::err("usage: wifi [scan | join SSID [PASSPHRASE] | forget [SSID]]\n".into()),
    };
    match result {
        Ok(text) => Output::ok(text),
        Err(e) => Output::err(format!("wifi: {e}\n")),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_at_spaces_unless_quoted() {
        assert_eq!(words("  wifi join  Home  ").unwrap(), ["wifi", "join", "Home"]);
        assert_eq!(words(r#"wifi join "My Net" 'pass word'"#).unwrap(), ["wifi", "join", "My Net", "pass word"]);
        assert_eq!(words(r#"a\ b "x\"y" 'it\s' ''"#).unwrap(), ["a b", "x\"y", "it\\s", ""]);
        assert_eq!(words("pre'fix'ed").unwrap(), ["prefixed"]);
        assert!(words("say 'hi").is_err() && words("say \"hi").is_err());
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
    }

    #[test]
    fn stdin_only_when_the_passphrase_is_not_given() {
        assert!(wants_stdin("wifi join 'My Net'"));
        assert!(!wants_stdin("wifi join 'My Net' hunter2hunter2"));
        assert!(wants_stdin("install") && !wants_stdin("wifi forget"));
    }
}
