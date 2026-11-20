//! Settings: the values dwindle keeps across boots, as dconf-style paths
//! (`/power/dim`) in one file. It is read once at boot; from then on the
//! copy in memory is the truth, and changes are saved a moment later,
//! safely. Edits made to the file while dwindle runs are overwritten.
//!
//! Every setting is declared in [`keys`] with its type and default. Only
//! the values set are written, so a new default reaches everyone who never
//! changed it. A value this build can't read, or a key it doesn't know,
//! gets a warning at load and the default for just that key, and stays in
//! the file as it was, for the build that wrote it. Changes are checked
//! against the schema.
//!
//! Things that come in numbers are directories made from a template:
//! `/wifi/networks/*/pmk`, one directory per network, named with [`name`].
//! Change several keys at once with [`write`], so that nobody sees half of
//! it and it is saved together. Services that care [`watch`] a directory.

pub mod keys;
mod store;

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use self::store::{Edit, Schema, Store, under};
use crate::{log, sys};

/// How long to wait after a change for more before saving: dragging the
/// light should write once.
const SETTLE: Duration = Duration::from_secs(1);

/// A setting's type: how its value reads and is written, in the file and
/// in the shell alike.
pub trait Type: Clone + PartialEq + Send + Sync + 'static {
    fn parse(text: &str) -> Result<Self, String>;
    fn format(&self) -> String;
}

impl Type for u32 {
    fn parse(text: &str) -> Result<u32, String> {
        text.parse().map_err(|_| format!("{text:?} is not a whole number"))
    }

    fn format(&self) -> String {
        self.to_string()
    }
}

/// A whole number, or `default`.
impl Type for Option<u32> {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "default" => Ok(None),
            t => u32::parse(t).map(Some),
        }
    }

    fn format(&self) -> String {
        self.map_or("default".into(), |n| n.to_string())
    }
}

impl Type for bool {
    fn parse(text: &str) -> Result<bool, String> {
        text.parse().map_err(|_| format!("{text:?} is neither true nor false"))
    }

    fn format(&self) -> String {
        self.to_string()
    }
}

/// A name for the device: one DNS label, as it goes in `NAME.local` and DHCP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hostname(pub Cow<'static, str>);

impl Type for Hostname {
    fn parse(text: &str) -> Result<Hostname, String> {
        let fine = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if text.is_empty() || text.len() > 63 || !text.chars().all(fine) || text.starts_with('-') || text.ends_with('-') {
            return Err(format!("{text:?} isn't a host name: up to 63 letters, digits and hyphens, not at either end"));
        }
        Ok(Hostname(Cow::Owned(text.to_owned())))
    }

    fn format(&self) -> String {
        self.0.clone().into_owned()
    }
}

/// Any text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text(pub Cow<'static, str>);

impl Type for Text {
    fn parse(text: &str) -> Result<Text, String> {
        Ok(Text(Cow::Owned(text.to_owned())))
    }

    fn format(&self) -> String {
        self.0.clone().into_owned()
    }
}

/// A password kept as no more than its Argon2id hash, in PHC form, or `none`.
#[cfg(feature = "persistence")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordHash(pub Option<String>);

#[cfg(feature = "persistence")]
impl Type for PasswordHash {
    fn parse(text: &str) -> Result<PasswordHash, String> {
        if text == "none" {
            return Ok(PasswordHash(None));
        }
        crate::admin::logins::Phc::parse(text).ok_or("not an Argon2id hash: set one with `ssh password`")?;
        Ok(PasswordHash(Some(text.to_owned())))
    }

    fn format(&self) -> String {
        self.0.clone().unwrap_or_else(|| "none".to_owned())
    }
}

/// An IPv4 address and how long its network's prefix is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticAddress {
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

impl StaticAddress {
    pub fn mask(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::MAX.checked_shl(32 - u32::from(self.prefix)).unwrap_or(0))
    }
}

/// `192.168.0.64/24`, or without the length `192.168.0.64`, which is taken as /24, as most
/// home networks are; `auto` (or nothing) for none, which is to say DHCP.
impl Type for Option<StaticAddress> {
    fn parse(text: &str) -> Result<Self, String> {
        if text.is_empty() || text == "auto" {
            return Ok(None);
        }
        let (ip, prefix) = text.split_once('/').unwrap_or((text, "24"));
        let ip = ip.parse().map_err(|_| format!("{ip:?} isn't an IPv4 address"))?;
        let prefix = prefix.parse().ok().filter(|p| *p <= 32).ok_or_else(|| format!("{prefix:?} isn't a prefix length, 0 to 32"))?;
        Ok(Some(StaticAddress { ip, prefix }))
    }

    fn format(&self) -> String {
        self.map_or("auto".into(), |a| format!("{}/{}", a.ip, a.prefix))
    }
}

/// An IPv6 address and how long its network's prefix is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticAddress6 {
    pub ip: Ipv6Addr,
    pub prefix: u8,
}

/// `2a02:8084:2162:c580::64/64`, or without the length, which is taken as /64, as networks
/// almost always are; `auto` (or nothing) for none, which is to say SLAAC.
impl Type for Option<StaticAddress6> {
    fn parse(text: &str) -> Result<Self, String> {
        if text.is_empty() || text == "auto" {
            return Ok(None);
        }
        let (ip, prefix) = text.split_once('/').unwrap_or((text, "64"));
        let ip = ip.parse().map_err(|_| format!("{ip:?} isn't an IPv6 address"))?;
        let prefix = prefix.parse().ok().filter(|p| *p <= 128).ok_or_else(|| format!("{prefix:?} isn't a prefix length, 0 to 128"))?;
        Ok(Some(StaticAddress6 { ip, prefix }))
    }

    fn format(&self) -> String {
        self.map_or("auto".into(), |a| format!("{}/{}", a.ip, a.prefix))
    }
}

/// An IPv6 address, or `none` (or nothing).
impl Type for Option<Ipv6Addr> {
    fn parse(text: &str) -> Result<Self, String> {
        if text.is_empty() || text == "none" {
            return Ok(None);
        }
        text.parse().map(Some).map_err(|_| format!("{text:?} isn't an IPv6 address"))
    }

    fn format(&self) -> String {
        self.map_or("none".into(), |ip| ip.to_string())
    }
}

/// An IPv4 address, or `none` (or nothing).
impl Type for Option<Ipv4Addr> {
    fn parse(text: &str) -> Result<Self, String> {
        if text.is_empty() || text == "none" {
            return Ok(None);
        }
        text.parse().map(Some).map_err(|_| format!("{text:?} isn't an IPv4 address"))
    }

    fn format(&self) -> String {
        self.map_or("none".into(), |ip| ip.to_string())
    }
}

/// Name servers' addresses, separated by spaces or commas; `auto` for none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addresses(pub Vec<IpAddr>);

impl Type for Addresses {
    fn parse(text: &str) -> Result<Addresses, String> {
        if text == "auto" {
            return Ok(Addresses(Vec::new()));
        }
        let word = |w: &str| w.parse().map_err(|_| format!("{w:?} isn't an IP address"));
        text.split([' ', ',']).filter(|w| !w.is_empty()).map(word).collect::<Result<_, _>>().map(Addresses)
    }

    fn format(&self) -> String {
        if self.0.is_empty() {
            return "auto".to_owned();
        }
        self.0.iter().map(IpAddr::to_string).collect::<Vec<_>>().join(" ")
    }
}

/// A time zone: a name in the tz database, or a POSIX TZ string.
#[cfg(feature = "timezones")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone(pub Cow<'static, str>);

#[cfg(feature = "timezones")]
impl Type for Zone {
    fn parse(text: &str) -> Result<Zone, String> {
        crate::sys::timezone::parse(text)?;
        Ok(Zone(Cow::Owned(text.to_owned())))
    }

    fn format(&self) -> String {
        self.0.clone().into_owned()
    }
}

/// Whole seconds, or `never`.
impl Type for Option<Duration> {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "never" => Ok(None),
            t => t.parse().map(|s| Some(Duration::from_secs(s))).map_err(|_| format!("{t:?} is neither seconds nor never")),
        }
    }

    fn format(&self) -> String {
        self.map_or("never".into(), |d| d.as_secs().to_string())
    }
}

/// N bytes as 2N hex digits, or `nothing`.
impl<const N: usize> Type for Option<[u8; N]> {
    fn parse(text: &str) -> Result<Self, String> {
        if text == "nothing" {
            return Ok(None);
        }
        let bytes: Option<Vec<u8>> = (text.len() == 2 * N)
            .then(|| (0..2 * N).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect())
            .flatten();
        bytes.map(|b| Some(b.try_into().unwrap())).ok_or_else(|| format!("not {} hex digits", 2 * N))
    }

    fn format(&self) -> String {
        self.map_or("nothing".into(), |b| b.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(feature = "apps")]
pub use dwindle_api::settings::Place;

/// A place, or `nowhere`.
#[cfg(feature = "apps")]
impl Type for Option<Place> {
    fn parse(text: &str) -> Result<Self, String> {
        Place::parse(text)
    }

    fn format(&self) -> String {
        Place::format(self.as_ref())
    }
}

/// A setting, declared in [`keys`].
pub struct Key<T> {
    pub path: &'static str,
    pub default: T,
    pub doc: &'static str,
    secret: bool,
}

impl<T> Key<T> {
    pub const fn new(path: &'static str, default: T, doc: &'static str) -> Key<T> {
        Key { path, default, doc, secret: false }
    }

    /// Left out of listings, and of the log when set from the shell; shown
    /// when asked for by name.
    pub const fn secret(mut self) -> Key<T> {
        self.secret = true;
        self
    }

    /// The path with each `*` replaced by the next of `names`.
    pub fn at(&self, names: &[&str]) -> String {
        let mut names = names.iter();
        let segments: Vec<&str> = self.path.split('/').map(|s| if s == "*" { names.next().copied().unwrap_or(s) } else { s }).collect();
        segments.join("/")
    }
}

/// A setting with its type out of the way: the interface the store and the
/// shell need.
pub(crate) trait Entry: Sync {
    fn path(&self) -> &'static str;
    fn doc(&self) -> &'static str;
    fn secret(&self) -> bool;
    /// The value in its usual form, or why `text` isn't one.
    fn normalize(&self, text: &str) -> Result<String, String>;
    fn default_text(&self) -> String;
}

impl<T: Type> Entry for Key<T> {
    fn path(&self) -> &'static str {
        self.path
    }

    fn doc(&self) -> &'static str {
        self.doc
    }

    fn secret(&self) -> bool {
        self.secret
    }

    fn normalize(&self, text: &str) -> Result<String, String> {
        T::parse(text).map(|v| v.format())
    }

    fn default_text(&self) -> String {
        self.default.format()
    }
}

/// Whether `path` is one made from `pattern`, where a `*` stands for any
/// one name.
fn matches(pattern: &str, path: &str) -> bool {
    let (mut p, mut q) = (pattern.split('/'), path.split('/'));
    loop {
        match (p.next(), q.next()) {
            (None, None) => return true,
            (Some("*"), Some(name)) if !name.is_empty() => {}
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

/// A directory name for any bytes (an SSID): UTF-8 as it is, except for
/// `/`, `%`, control characters and spaces at either end, which are
/// written %XX, as is anything that isn't UTF-8.
pub fn name(bytes: &[u8]) -> String {
    let mut out = String::new();
    let escape = |out: &mut String, bytes: &[u8]| bytes.iter().for_each(|b| out.push_str(&format!("%{b:02X}")));
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c == '/' || c == '%' || c.is_control() {
                escape(&mut out, c.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                out.push(c);
            }
        }
        escape(&mut out, chunk.invalid());
    }
    let (lead, trail) = (out.len() - out.trim_start_matches(' ').len(), out.len() - out.trim_end_matches(' ').len());
    if lead == out.len() {
        return "%20".repeat(lead);
    }
    format!("{}{}{}", "%20".repeat(lead), &out[lead..out.len() - trail], "%20".repeat(trail))
}

/// The bytes a [`name`] stands for.
pub fn unname(name: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = name.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            out.push(b);
            rest = tail;
        }
    }
    Some(out)
}

/// Changes to make together, given to [`write`].
#[derive(Default)]
pub struct Tx {
    edits: Vec<Edit>,
}

impl Tx {
    pub fn set<T: Type>(&mut self, key: &Key<T>, value: T) {
        self.set_at(key, &[], value);
    }

    /// Sets a key in the directories named `names`, for a key with `*`s.
    pub fn set_at<T: Type>(&mut self, key: &Key<T>, names: &[&str], value: T) {
        self.edits.push(Edit::Set(key.at(names), value.format()));
    }

    /// Sets a key from text, as typed: it is checked when written.
    pub fn set_text(&mut self, path: &str, text: &str) {
        self.edits.push(Edit::Set(path.into(), text.into()));
    }

    /// Back to the default: a key, or everything in a directory.
    pub fn reset(&mut self, path: &str) {
        self.edits.push(Edit::Reset(path.into()));
    }
}

type Watch = (String, Arc<dyn Fn() + Send + Sync>);

struct State {
    store: Store,
    /// Where to save, once loaded from there.
    file: Option<PathBuf>,
    /// Changed since last saved.
    dirty: bool,
}

/// The settings and who watches them; one for real, others in tests.
struct Settings {
    state: Mutex<State>,
    changed: Condvar,
    /// One save at a time.
    saving: Mutex<()>,
    watches: Mutex<Vec<Watch>>,
}

impl Settings {
    const fn new(schema: Schema) -> Settings {
        Settings {
            state: Mutex::new(State { store: Store::new(schema), file: None, dirty: false }),
            changed: Condvar::new(),
            saving: Mutex::new(()),
            watches: Mutex::new(Vec::new()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads `file`, if there is one, and saves there from now on. Returns
    /// the messages worth logging.
    fn load(&self, file: &Path) -> Vec<String> {
        let schema = self.state().store.schema;
        let (store, mut notes) = match std::fs::read_to_string(file) {
            Ok(text) => Store::parse(schema, &text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Store::new(schema), Vec::new()),
            Err(e) => {
                // Saving would replace a file that may only be unreadable for now.
                return vec![format!("reading {}: {e}; nothing will be saved this boot", file.display())];
            }
        };
        let count = store.set_under("/").count();
        notes.push(format!("{count} set in {}", file.display()));
        *self.state() = State { store, file: Some(file.to_owned()), dirty: false };
        notes
    }

    fn commit(&self, edits: &[Edit]) -> Result<Vec<String>, String> {
        let changed = {
            let mut state = self.state();
            let changed = state.store.apply(edits)?;
            if !changed.is_empty() {
                state.dirty = true;
                self.changed.notify_all();
            }
            changed
        };
        // Outside the lock: watchers read settings.
        let watches: Vec<_> = self.watches.lock().unwrap().iter().filter(|(dir, _)| changed.iter().any(|p| under(p, dir))).map(|(_, f)| f.clone()).collect();
        for f in watches {
            f();
        }
        if !changed.is_empty() {
            crate::changes::notify(crate::changes::Change::Settings);
        }
        Ok(changed)
    }

    /// Writes the file if anything changed since it was last written.
    fn save(&self) -> std::io::Result<bool> {
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let (file, text) = {
            let mut state = self.state();
            let Some(file) = state.file.clone() else {
                // Not loaded, or not readable: nowhere to save.
                state.dirty = false;
                return Ok(false);
            };
            if !std::mem::take(&mut state.dirty) {
                return Ok(false);
            }
            (file, state.store.render())
        };
        let saved = sys::write_atomic(&file, text.as_bytes(), 0o600);
        if saved.is_err() {
            self.state().dirty = true;
        }
        saved.map(|()| true)
    }

    fn get<T: Type>(&self, key: &Key<T>, names: &[&str]) -> T {
        self.state().store.text(&key.at(names)).and_then(|t| T::parse(t).ok()).unwrap_or_else(|| key.default.clone())
    }

    fn lookup(&self, path: &str) -> Option<Item> {
        item(&self.state().store, path)
    }

    fn list(&self, dir: &str) -> Vec<Item> {
        let state = self.state();
        let store = &state.store;
        let mut paths: Vec<String> = store.set_under(dir).map(|(p, _)| p.to_owned()).collect();
        paths.extend(store.schema.iter().map(|e| e.path()).filter(|p| !p.contains('*') && under(p, dir)).map(String::from));
        paths.sort();
        paths.dedup();
        paths.iter().filter_map(|p| item(store, p)).collect()
    }

    /// Saves a moment after each change, for ever.
    fn writer(&self) {
        loop {
            {
                let mut state = self.state();
                while !state.dirty {
                    state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
            std::thread::sleep(SETTLE);
            if let Err(e) = self.save() {
                log!("settings: saving: {e}; trying again");
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    }
}

static SETTINGS: Settings = Settings::new(keys::ALL);

/// Reads the settings from `file` and saves them there from now on. Before
/// this, everything is at its default.
pub fn load(file: &Path) {
    for note in SETTINGS.load(file) {
        log!("settings: {note}");
    }
    static WRITER: std::sync::Once = std::sync::Once::new();
    WRITER.call_once(|| {
        std::thread::Builder::new().name("settings".into()).spawn(|| SETTINGS.writer()).expect("spawn settings");
    });
}

/// Saves the unsaved changes now: before a reboot or a sleep that
/// the battery might not survive.
pub fn flush() {
    if let Err(e) = SETTINGS.save() {
        log!("settings: saving: {e}");
    }
}

pub fn get<T: Type>(key: &Key<T>) -> T {
    SETTINGS.get(key, &[])
}

/// A key in the directories named `names`, for a key with `*`s.
pub fn get_at<T: Type>(key: &Key<T>, names: &[&str]) -> T {
    SETTINGS.get(key, names)
}

/// The directories in `dir` with something set, by [`name`].
pub fn children(dir: &str) -> Vec<String> {
    SETTINGS.state().store.children(dir)
}

/// Makes the changes `f` asks for, all or (if one is wrong) none, and
/// tells the watchers. Returns the paths that changed.
pub fn write(f: impl FnOnce(&mut Tx)) -> Result<Vec<String>, String> {
    let mut tx = Tx::default();
    f(&mut tx);
    SETTINGS.commit(&tx.edits)
}

/// Sets one key; returns whether that changed it.
pub fn set<T: Type>(key: &Key<T>, value: T) -> bool {
    match write(|tx| tx.set(key, value)) {
        Ok(changed) => !changed.is_empty(),
        Err(e) => {
            log!("settings: {e}");
            false
        }
    }
}

/// Calls `f` after each change in `dir` (once for all the changes one
/// [`write`] makes), on the thread that made it.
pub fn watch(dir: &str, f: impl Fn() + Send + Sync + 'static) {
    SETTINGS.watches.lock().unwrap().push((dir.into(), Arc::new(f)));
}

/// A setting as the shell shows it.
pub struct Item {
    pub path: String,
    /// The value as set, if it is.
    pub set: Option<String>,
    /// `None` for a key this build doesn't know.
    pub default: Option<String>,
    /// Why the value set doesn't read.
    pub problem: Option<String>,
    pub secret: bool,
    pub doc: &'static str,
}

fn item(store: &Store, path: &str) -> Option<Item> {
    let entry = store.entry(path);
    let set = store.text(path).map(str::to_owned);
    if entry.is_none() && set.is_none() {
        return None;
    }
    Some(Item {
        path: path.to_owned(),
        problem: entry.zip(set.as_deref()).and_then(|(e, t)| e.normalize(t).err()),
        default: entry.map(|e| e.default_text()),
        secret: entry.is_some_and(|e| e.secret()),
        doc: entry.map_or("", |e| e.doc()),
        set,
    })
}

/// The setting at `path`, set or not; `None` if there's no such setting
/// and nothing set there.
pub fn lookup(path: &str) -> Option<Item> {
    SETTINGS.lookup(path)
}

/// Every setting in `dir`: the ones set, and the others' defaults. Keys
/// with `*`s show only where something is set.
pub fn list(dir: &str) -> Vec<Item> {
    SETTINGS.list(dir)
}

/// Whether `path` names a secret setting.
pub fn secret(path: &str) -> bool {
    SETTINGS.state().store.entry(path).is_some_and(|e| e.secret())
}

#[cfg(test)]
mod tests;
