//! The settings app: a list of pages, each going deeper as needed, with a back
//! button at the top. In recovery it's the way to join Wi-Fi with no cable, and
//! its settings last until the next boot.

use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::input::Purpose;
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Icon, button, checkbox, column, dialog, expand, icon_button, list_item, modal, page, row, scroll, slider, text, text_input};
#[cfg(feature = "persistence")]
use russh::keys::PublicKey;

use super::sheet::{LIGHT_STEPS, level_of, step_of};
use super::status::later;
#[cfg(feature = "persistence")]
use crate::admin::logins;
use crate::net::wifi::{self, nl80211::Bss, wpa::Rsn};
use crate::power::{self, backlight};
use crate::settings::{self, Key, keys};
use crate::ui::Request;
use crate::{net, sys::clock, usb};
#[cfg(feature = "bluetooth")]
use crate::bluetooth;

/// A page of Settings to show, asked for from outside the app: the system sheet's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Wifi,
    #[cfg(feature = "bluetooth")]
    Bluetooth,
}

impl Shown {
    fn page(self) -> Page {
        match self {
            Shown::Wifi => Page::Wifi,
            #[cfg(feature = "bluetooth")]
            Shown::Bluetooth => Page::Bluetooth,
        }
    }
}

/// The page asked for and not shown yet, and the wake-up for Settings if it's running.
static ASKED: std::sync::Mutex<Option<Shown>> = std::sync::Mutex::new(None);
static ASKING: std::sync::LazyLock<tokio::sync::Notify> = std::sync::LazyLock::new(tokio::sync::Notify::new);

/// Has Settings show `page` next: at once if it's running, or when it starts. Bringing the
/// app to the front is the asker's.
pub fn show(page: Shown) {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(page);
    ASKING.notify_one();
}

fn asked() -> Option<Shown> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Settings told that a page has been asked for.
fn asked_for() -> Task<Msg> {
    Task::future(async {
        ASKING.notified().await;
        Msg::Asked
    })
}

/// Timeouts to choose from, in seconds, and never.
const TIMEOUTS: [Option<u64>; 7] = [Some(60), Some(120), Some(300), Some(600), Some(1800), Some(3600), None];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timeout {
    Dim,
    Sleep,
    UsbSleep,
}

impl Timeout {
    fn key(self) -> &'static Key<Option<Duration>> {
        match self {
            Timeout::Dim => &keys::DIM,
            Timeout::Sleep => &keys::SLEEP,
            Timeout::UsbSleep => &keys::USB_SLEEP,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Timeout::Dim => "Dim the light after",
            Timeout::Sleep => "Lock and sleep after",
            Timeout::UsbSleep => "Sleep on USB power after",
        }
    }
}

/// A setting edited as text.
#[derive(Clone, PartialEq, Eq)]
enum Field {
    Hostname,
    TimeServer,
    #[cfg(feature = "apps")]
    VncPassword,
    Nameservers,
    /// A remembered network's fixed address, by the network's settings name.
    Address(String),
    /// Where a remembered network's fixed address sends packets for other networks.
    Router(String),
    /// The same, for IPv6.
    Address6(String),
    Router6(String),
}

impl Field {
    fn path(&self) -> String {
        match self {
            Field::Hostname => keys::HOSTNAME.path.to_owned(),
            Field::TimeServer => keys::TIME_SERVER.path.to_owned(),
            #[cfg(feature = "apps")]
            Field::VncPassword => keys::VNC_PASSWORD.path.to_owned(),
            Field::Nameservers => keys::NAMESERVERS.path.to_owned(),
            Field::Address(name) => keys::WIFI_ADDRESS.path.replace('*', name),
            Field::Router(name) => keys::WIFI_ROUTER.path.replace('*', name),
            Field::Address6(name) => keys::WIFI_ADDRESS6.path.replace('*', name),
            Field::Router6(name) => keys::WIFI_ROUTER6.path.replace('*', name),
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Field::Hostname => "Device name",
            Field::TimeServer => "Time server",
            #[cfg(feature = "apps")]
            Field::VncPassword => "VNC password",
            Field::Nameservers => "Name servers",
            Field::Address(_) => "IPv4 address",
            Field::Router(_) => "IPv4 router",
            Field::Address6(_) => "IPv6 address",
            Field::Router6(_) => "IPv6 router",
        }
    }

    fn explanation(&self) -> &'static str {
        match self {
            Field::Hostname => "Other devices can reach the Dwindle as NAME.local.",
            Field::TimeServer => "An NTP server, or off to not set the clock.",
            #[cfg(feature = "apps")]
            Field::VncPassword => "Leave empty for no password. VNC uses only the first 8 characters.",
            Field::Nameservers => "Separate several with commas. Leave empty to use the network's.",
            Field::Address(_) => "A fixed address, like 192.168.0.64/24. With the field empty, DHCP gives the address. Without a prefix length, the prefix is /24.",
            Field::Router(_) => "The gateway for a fixed address. Leave empty to reach only this network.",
            Field::Address6(_) => "A fixed address, like 2001:db8::64/64. With the field empty, SLAAC gives the address. Without a prefix length, the prefix is /64.",
            Field::Router6(_) => "The gateway for a fixed IPv6 address, often the router's fe80:: address. Leave empty to reach only this network.",
        }
    }

    /// The field's starting text: the current setting, with nothing for none, as saving nothing
    /// goes back to that.
    fn current(&self) -> String {
        match self {
            Field::Hostname => net::hostname(),
            Field::TimeServer => settings::get(&keys::TIME_SERVER).0.into_owned(),
            #[cfg(feature = "apps")]
            Field::VncPassword => settings::get(&keys::VNC_PASSWORD).0.into_owned(),
            Field::Nameservers => settings::get(&keys::NAMESERVERS).0.iter().map(|ip| ip.to_string()).collect::<Vec<_>>().join(", "),
            Field::Address(name) => settings::get_at(&keys::WIFI_ADDRESS, &[name]).map(|a| format!("{}/{}", a.ip, a.prefix)).unwrap_or_default(),
            Field::Router(name) => settings::get_at(&keys::WIFI_ROUTER, &[name]).map(|ip| ip.to_string()).unwrap_or_default(),
            Field::Address6(name) => settings::get_at(&keys::WIFI_ADDRESS6, &[name]).map(|a| format!("{}/{}", a.ip, a.prefix)).unwrap_or_default(),
            Field::Router6(name) => settings::get_at(&keys::WIFI_ROUTER6, &[name]).map(|ip| ip.to_string()).unwrap_or_default(),
        }
    }

    /// Which keyboard it takes.
    fn purpose(&self) -> Purpose {
        match self {
            Field::Nameservers | Field::Address(_) | Field::Router(_) | Field::Address6(_) | Field::Router6(_) => Purpose::Address,
            _ => Purpose::Text,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Page {
    Root,
    Wifi,
    Join(String),
    /// A remembered network, by name.
    Network(String),
    Power,
    ChooseTimeout(Timeout),
    ChooseButton,
    Time,
    #[cfg(feature = "timezones")]
    Regions,
    #[cfg(feature = "timezones")]
    Zones(String),
    Edit(Field),
    Device,
    Usb,
    #[cfg(feature = "bluetooth")]
    Bluetooth,
    /// A device paired with, by its address.
    #[cfg(feature = "bluetooth")]
    BluetoothDevice([u8; 6]),
    /// Devices nearby, to pair with.
    #[cfg(feature = "bluetooth")]
    BluetoothPair,
    #[cfg(feature = "apps")]
    Printer,
    #[cfg(feature = "apps")]
    Vnc,
    #[cfg(feature = "persistence")]
    Ssh,
    #[cfg(feature = "persistence")]
    SshPassword,
    #[cfg(feature = "https")]
    GitHub,
    /// Keys found somewhere, to add.
    #[cfg(feature = "persistence")]
    NewKeys,
    About,
    /// The third-party libraries and fonts in the binary, under licences of their own.
    #[cfg(feature = "apps")]
    Licences,
    /// One of those licences, by its place among them.
    #[cfg(feature = "apps")]
    Licence(usize),
}

/// A network in range, as many APs as have its name reduced to the strongest.
#[derive(Clone)]
struct Found {
    ssid: String,
    signal: Option<i32>,
    /// WPA2-PSK with CCMP, joined with a passphrase.
    wpa2: bool,
    /// No privacy at all, joined with none.
    open: bool,
}

impl Found {
    fn usable(&self) -> bool {
        self.wpa2 || self.open
    }
}

fn found(bss: Vec<Bss>) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for b in bss {
        let ssid = String::from_utf8_lossy(&b.ssid()).into_owned();
        if ssid.is_empty() {
            continue;
        }
        let wpa2 = b.ie(48).and_then(Rsn::parse).is_some_and(|r| r.supported());
        let open = !b.privacy();
        match out.iter_mut().find(|f| f.ssid == ssid) {
            Some(f) => {
                f.wpa2 |= wpa2;
                f.open |= open;
                f.signal = f.signal.max(b.signal_dbm);
            }
            None => out.push(Found { ssid, signal: b.signal_dbm, wpa2, open }),
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.signal));
    out
}

#[derive(Clone)]
enum Asking {
    Forget(String),
    /// A computer may be using the drive that would go, to become this.
    Eject(usb::Mode),
    #[cfg(feature = "persistence")]
    RemoveKey(PublicKey),
    /// A Bluetooth device to forget: its address and name.
    #[cfg(feature = "bluetooth")]
    ForgetDevice([u8; 6], String),
    Problem(String),
}

struct Settings {
    /// The page it opens on, if not the first.
    start: Option<Page>,
}

#[derive(Default)]
struct State {
    /// Where we've come from; the last is the page showing.
    stack: Vec<Page>,
    found: Vec<Found>,
    scanning: bool,
    joining: bool,
    /// The text being typed.
    input: String,
    show_passphrase: bool,
    asking: Option<Asking>,
    /// Keys found to add, and where.
    #[cfg(feature = "persistence")]
    new_keys: Vec<PublicKey>,
    #[cfg(feature = "persistence")]
    new_from: String,
    /// Looking for keys or hashing a password, which take a moment.
    #[cfg(feature = "persistence")]
    busy: bool,
    /// Bluetooth devices found nearby, and whether it's still looking.
    #[cfg(feature = "bluetooth")]
    nearby: Vec<bluetooth::Nearby>,
    #[cfg(feature = "bluetooth")]
    looking: bool,
    /// Bluetooth's slow work under way: turning on, connecting, pairing.
    #[cfg(feature = "bluetooth")]
    bluetooth_busy: Option<String>,
}

impl State {
    fn page(&self) -> &Page {
        self.stack.last().unwrap_or(&Page::Root)
    }
}

#[derive(Clone)]
enum Msg {
    Open(Page),
    /// A page asked for from outside the app ([`show`]).
    Asked,
    Back,
    Look,
    Scan,
    Scanned(Result<Vec<Found>, String>),
    WifiOn(bool),
    Input(String),
    ShowPassphrase(bool),
    Join(String),
    /// An open network, with no passphrase.
    JoinOpen(String),
    Joined(Result<(), String>),
    AskForget(String),
    Forget(String),
    Dismiss,
    Light(u32),
    SetTimeout(Timeout, Option<u64>),
    SetButton(crate::power::ButtonPress),
    #[cfg(feature = "timezones")]
    SetZone(String),
    Save(Field),
    SetUsb(usb::Mode),
    AskedUsb(usb::Mode),
    SetUsbDone(Result<(), String>),
    #[cfg(feature = "apps")]
    PrintOn(bool),
    #[cfg(feature = "apps")]
    VncOn(bool),
    #[cfg(feature = "apps")]
    VncLocalOnly(bool),
    #[cfg(feature = "persistence")]
    SshOn(bool),
    #[cfg(feature = "persistence")]
    KeysFromClipboard,
    #[cfg(feature = "persistence")]
    KeysFromStore,
    #[cfg(feature = "https")]
    KeysFromGitHub,
    /// Keys found, and where, or why not.
    #[cfg(feature = "persistence")]
    FoundKeys(String, Result<Vec<PublicKey>, String>),
    #[cfg(feature = "persistence")]
    AddKeys,
    #[cfg(feature = "persistence")]
    AddedKeys(Result<(), String>),
    #[cfg(feature = "persistence")]
    AskRemoveKey(PublicKey),
    #[cfg(feature = "persistence")]
    RemoveKey(PublicKey),
    /// A new password, or none.
    #[cfg(feature = "persistence")]
    SetPassword(Option<String>),
    #[cfg(feature = "persistence")]
    PasswordSet(Result<(), String>),
    #[cfg(feature = "bluetooth")]
    BluetoothOn(bool),
    /// Something Bluetooth was doing is done, or failed.
    #[cfg(feature = "bluetooth")]
    BluetoothDone(Result<(), String>),
    #[cfg(feature = "bluetooth")]
    LookAround,
    #[cfg(feature = "bluetooth")]
    LookedAround(Result<Vec<bluetooth::Nearby>, String>),
    #[cfg(feature = "bluetooth")]
    Pair([u8; 6], String),
    #[cfg(feature = "bluetooth")]
    Paired(Result<(), String>),
    #[cfg(feature = "bluetooth")]
    Connect([u8; 6], String),
    #[cfg(feature = "bluetooth")]
    Disconnect([u8; 6]),
    #[cfg(feature = "bluetooth")]
    AskForgetDevice([u8; 6], String),
    #[cfg(feature = "bluetooth")]
    ForgetDevice([u8; 6]),
}

/// `work`, off the runtime, as it blocks, and `done` with how it went.
#[cfg(feature = "bluetooth")]
fn in_background<T: Send + 'static>(work: impl FnOnce() -> std::io::Result<T> + Send + 'static, done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static) -> Task<Msg> {
    Task::future(async move {
        let result = tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string()));
        done(result)
    })
}

#[cfg(feature = "bluetooth")]
fn look_around() -> Task<Msg> {
    in_background(|| bluetooth::nearby(Duration::from_secs(12)), Msg::LookedAround)
}

fn look() -> Task<Msg> {
    later("settings", Msg::Look)
}

fn scan() -> Task<Msg> {
    Task::future(async { Msg::Scanned(wifi::scan().await.map(found).map_err(|e| e.to_string())) })
}

/// Goes to `page`, and returns the task to start for it, if any.
fn open(s: &mut State, page: Page) -> Option<Task<Msg>> {
    #[cfg(feature = "bluetooth")]
    if page == Page::BluetoothPair && bluetooth::is_on() {
        s.stack.push(page);
        s.nearby.clear();
        s.looking = true;
        return Some(look_around());
    }
    let scans = page == Page::Wifi && wifi::status() != wifi::Status::Off;
    s.input = match &page {
        Page::Edit(field) => field.current(),
        _ => String::new(),
    };
    s.show_passphrase = false;
    s.stack.push(page);
    scans.then(|| {
        s.scanning = true;
        scan()
    })
}

impl Component for Settings {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, s: &mut State) -> Task<Msg> {
        let start = asked().map(Shown::page).or_else(|| self.start.clone());
        let scan = start.and_then(|page| open(s, page));
        Task::batch(scan.into_iter().chain([look(), asked_for()]))
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Open(page) => {
                if let Some(scan) = open(s, page) {
                    return Update::task(scan);
                }
            }
            Msg::Asked => {
                let next = asked_for();
                let Some(shown) = asked() else { return Update::task(next) };
                // The page asked for, with the first page behind it, as though opened from there.
                s.stack.clear();
                s.asking = None;
                return Update::task(Task::batch(open(s, shown.page()).into_iter().chain([next])));
            }
            Msg::Back => {
                s.stack.pop();
            }
            // Handling a message renders, which reads the page's values afresh.
            Msg::Look => return Update::task(look()),
            Msg::Scan => {
                s.scanning = true;
                return Update::task(scan());
            }
            Msg::Scanned(result) => {
                s.scanning = false;
                match result {
                    Ok(found) => s.found = found,
                    Err(e) => s.asking = Some(Asking::Problem(format!("Couldn't look for networks: {e}"))),
                }
            }
            Msg::WifiOn(on) => {
                wifi::set_enabled(on);
                if !on {
                    s.found.clear();
                }
            }
            Msg::Input(text) => s.input = text,
            Msg::ShowPassphrase(show) => s.show_passphrase = show,
            Msg::Join(ssid) => return join(s, ssid, false),
            Msg::JoinOpen(ssid) => return join(s, ssid, true),
            Msg::Joined(result) => {
                s.joining = false;
                if let Err(e) = result {
                    s.asking = Some(Asking::Problem(e));
                }
            }
            Msg::AskForget(ssid) => s.asking = Some(Asking::Forget(ssid)),
            Msg::Forget(ssid) => {
                s.asking = None;
                match wifi::forget(Some(ssid.as_bytes())) {
                    // Its page goes with it.
                    Ok(_) => s.stack.retain(|p| *p != Page::Network(ssid.clone())),
                    Err(e) => s.asking = Some(Asking::Problem(e.to_string())),
                }
            }
            Msg::Dismiss => s.asking = None,
            #[cfg(feature = "bluetooth")]
            Msg::BluetoothOn(on) => {
                s.bluetooth_busy = Some(if on { "Turning Bluetooth on…" } else { "Turning Bluetooth off…" }.to_owned());
                return Update::task(in_background(move || bluetooth::set_enabled(on).map(drop), Msg::BluetoothDone));
            }
            #[cfg(feature = "bluetooth")]
            Msg::BluetoothDone(result) => {
                s.bluetooth_busy = None;
                if let Err(e) = result {
                    s.asking = Some(Asking::Problem(e));
                }
            }
            #[cfg(feature = "bluetooth")]
            Msg::LookAround => {
                s.looking = true;
                return Update::task(look_around());
            }
            #[cfg(feature = "bluetooth")]
            Msg::LookedAround(result) => {
                s.looking = false;
                match result {
                    Ok(found) => s.nearby = found,
                    Err(e) => s.asking = Some(Asking::Problem(format!("Couldn't look for devices: {e}"))),
                }
            }
            #[cfg(feature = "bluetooth")]
            Msg::Pair(address, name) => {
                s.bluetooth_busy = Some(format!("Pairing with {name}…"));
                let text = bluetooth::hci::format_address(&address);
                return Update::task(in_background(
                    move || {
                        bluetooth::pair(&text)?;
                        // It's for audio, most likely: connected at once rather than at its
                        // next switching on.
                        if let Err(e) = bluetooth::connect(&address) {
                            crate::log!("bluetooth: after pairing: {e}");
                        }
                        Ok(())
                    },
                    Msg::Paired,
                ));
            }
            #[cfg(feature = "bluetooth")]
            Msg::Paired(result) => {
                s.bluetooth_busy = None;
                match result {
                    Ok(()) => s.stack.retain(|p| *p != Page::BluetoothPair),
                    Err(e) => s.asking = Some(Asking::Problem(format!("Couldn't pair: {e}"))),
                }
            }
            #[cfg(feature = "bluetooth")]
            Msg::Connect(address, name) => {
                s.bluetooth_busy = Some(format!("Connecting to {name}…"));
                return Update::task(in_background(move || bluetooth::connect(&address), Msg::BluetoothDone));
            }
            #[cfg(feature = "bluetooth")]
            Msg::Disconnect(address) => {
                return Update::task(in_background(move || bluetooth::disconnect(&address), Msg::BluetoothDone));
            }
            #[cfg(feature = "bluetooth")]
            Msg::AskForgetDevice(address, name) => s.asking = Some(Asking::ForgetDevice(address, name)),
            #[cfg(feature = "bluetooth")]
            Msg::ForgetDevice(address) => {
                s.asking = None;
                match bluetooth::forget(&bluetooth::hci::format_address(&address)) {
                    Ok(_) => s.stack.retain(|p| *p != Page::BluetoothDevice(address)),
                    Err(e) => s.asking = Some(Asking::Problem(e.to_string())),
                }
            }
            Msg::Light(step) => power::set_light(level_of(step, backlight::max().unwrap_or(4095))),
            Msg::SetTimeout(which, seconds) => {
                settings::set(which.key(), seconds.map(Duration::from_secs));
                s.stack.pop();
            }
            Msg::SetButton(press) => {
                settings::set(&keys::BUTTON, press);
                s.stack.pop();
            }
            #[cfg(feature = "timezones")]
            Msg::SetZone(name) => {
                if let Err(e) = settings::write(|tx| tx.set_text(keys::TIME_ZONE.path, &name)) {
                    s.asking = Some(Asking::Problem(e));
                }
                // Back past however deep the choosing went.
                s.stack.retain(|p| !matches!(p, Page::Regions | Page::Zones(_)));
            }
            Msg::Save(field) => match settings::write(|tx| tx.set_text(&field.path(), s.input.trim())) {
                Ok(_) => {
                    s.stack.pop();
                }
                Err(e) => s.asking = Some(Asking::Problem(e)),
            },
            Msg::AskedUsb(mode) => {
                if usb::drive_in_use() {
                    s.asking = Some(Asking::Eject(mode));
                } else {
                    return self.update(s, Msg::SetUsb(mode));
                }
            }
            Msg::SetUsb(mode) => {
                s.asking = None;
                return Update::task(Task::future(async move {
                    let set = tokio::task::spawn_blocking(move || usb::choose(mode)).await;
                    Msg::SetUsbDone(match set {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    })
                }));
            }
            #[cfg(feature = "apps")]
            Msg::PrintOn(on) => {
                settings::set(&keys::PRINT_ENABLED, on);
            }
            #[cfg(feature = "apps")]
            Msg::VncOn(on) => {
                settings::set(&keys::VNC_ENABLED, on);
            }
            #[cfg(feature = "apps")]
            Msg::VncLocalOnly(on) => {
                settings::set(&keys::VNC_LOCAL_ONLY, on);
            }
            #[cfg(feature = "persistence")]
            Msg::SshOn(on) => {
                settings::set(&keys::SSH_ENABLED, on);
            }
            #[cfg(feature = "persistence")]
            Msg::KeysFromClipboard => {
                return Update::task(Task::future(async {
                    let found = match crate::ui::clipboard(None).await {
                        Ok(text) => {
                            let keys = logins::parse(&text);
                            if keys.is_empty() { Err(NO_KEY_ON_THE_CLIPBOARD.to_owned()) } else { Ok(keys) }
                        }
                        Err(e) => Err(format!("Couldn't read the clipboard: {e}")),
                    };
                    Msg::FoundKeys("the clipboard".to_owned(), found)
                }));
            }
            #[cfg(feature = "persistence")]
            Msg::KeysFromStore => {
                return Update::task(Task::future(async {
                    let found = tokio::task::spawn_blocking(logins::from_store).await.unwrap_or_else(|e| Err(e.to_string()));
                    Msg::FoundKeys("the user store".to_owned(), found)
                }));
            }
            #[cfg(feature = "https")]
            Msg::KeysFromGitHub => {
                s.busy = true;
                let user = s.input.trim().to_owned();
                return Update::task(Task::future(async move {
                    let found = logins::from_github(&user).await;
                    Msg::FoundKeys(format!("github.com/{user}"), found)
                }));
            }
            #[cfg(feature = "persistence")]
            Msg::FoundKeys(from, found) => {
                s.busy = false;
                match found {
                    Ok(keys) => {
                        s.new_keys = keys;
                        s.new_from = from;
                        // Back from here goes to the list, not to where they were found.
                        s.stack.retain(|p| !matches!(p, Page::NewKeys));
                        #[cfg(feature = "https")]
                        s.stack.retain(|p| !matches!(p, Page::GitHub));
                        s.stack.push(Page::NewKeys);
                    }
                    Err(why) => s.asking = Some(Asking::Problem(why)),
                }
            }
            #[cfg(feature = "persistence")]
            Msg::AddKeys => {
                s.busy = true;
                let keys = s.new_keys.clone();
                return Update::task(Task::future(async move {
                    let added = tokio::task::spawn_blocking(move || logins::add(&keys)).await;
                    Msg::AddedKeys(match added {
                        Ok(Ok(_)) => Ok(()),
                        Ok(Err(e)) => Err(format!("Couldn't add keys: {e}")),
                        Err(e) => Err(e.to_string()),
                    })
                }));
            }
            #[cfg(feature = "persistence")]
            Msg::AddedKeys(result) => {
                s.busy = false;
                match result {
                    Ok(()) => {
                        s.stack.retain(|p| !matches!(p, Page::NewKeys));
                        s.new_keys.clear();
                    }
                    Err(why) => s.asking = Some(Asking::Problem(why)),
                }
            }
            #[cfg(feature = "persistence")]
            Msg::AskRemoveKey(key) => s.asking = Some(Asking::RemoveKey(key)),
            #[cfg(feature = "persistence")]
            Msg::RemoveKey(key) => {
                s.asking = None;
                if let Err(e) = logins::remove(&key) {
                    s.asking = Some(Asking::Problem(format!("Couldn't remove the key: {e}")));
                }
            }
            #[cfg(feature = "persistence")]
            Msg::SetPassword(password) => {
                s.busy = true;
                s.input.clear();
                return Update::task(Task::future(async move {
                    let set = tokio::task::spawn_blocking(move || logins::set_password(password.as_deref())).await;
                    Msg::PasswordSet(set.unwrap_or_else(|e| Err(e.to_string())))
                }));
            }
            #[cfg(feature = "persistence")]
            Msg::PasswordSet(result) => {
                s.busy = false;
                match result {
                    Ok(()) => {
                        s.stack.retain(|p| !matches!(p, Page::SshPassword));
                    }
                    Err(why) => s.asking = Some(Asking::Problem(why)),
                }
            }
            Msg::SetUsbDone(result) => {
                if let Err(e) = result {
                    s.asking = Some(Asking::Problem(format!("Couldn't change USB: {e}")));
                }
            }
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let (title, body) = match s.page() {
            Page::Root => ("Settings".to_owned(), root_page()),
            Page::Wifi => ("Wi-Fi".to_owned(), wifi_page(s)),
            Page::Join(ssid) => (ssid.clone(), join_page(s, ssid)),
            Page::Network(ssid) => (ssid.clone(), network_page(ssid)),
            Page::Power => ("Display & power".to_owned(), power_page()),
            Page::ChooseTimeout(which) => (which.title().to_owned(), timeout_page(*which)),
            Page::ChooseButton => ("Power button".to_owned(), button_page()),
            Page::Time => ("Time".to_owned(), time_page()),
            #[cfg(feature = "timezones")]
            Page::Regions => ("Time zone".to_owned(), regions_page()),
            #[cfg(feature = "timezones")]
            Page::Zones(region) => (region.clone(), zones_page(region)),
            Page::Edit(field) => (field.title().to_owned(), edit_page(s, field)),
            Page::Device => ("Device".to_owned(), device_page()),
            Page::Usb => ("USB".to_owned(), usb_page()),
            #[cfg(feature = "bluetooth")]
            Page::Bluetooth => ("Bluetooth".to_owned(), bluetooth_page(s)),
            #[cfg(feature = "bluetooth")]
            Page::BluetoothDevice(address) => (bluetooth::device_name(address), bluetooth_device_page(s, *address)),
            #[cfg(feature = "bluetooth")]
            Page::BluetoothPair => ("Pair a device".to_owned(), bluetooth_pair_page(s)),
            #[cfg(feature = "apps")]
            Page::Printer => ("Printer".to_owned(), printer_page()),
            #[cfg(feature = "apps")]
            Page::Vnc => ("Remote screen".to_owned(), vnc_page()),
            #[cfg(feature = "persistence")]
            Page::Ssh => ("SSH".to_owned(), ssh_page()),
            #[cfg(feature = "persistence")]
            Page::SshPassword => ("SSH password".to_owned(), ssh_password_page(s)),
            #[cfg(feature = "https")]
            Page::GitHub => ("Keys from GitHub".to_owned(), github_page(s)),
            #[cfg(feature = "persistence")]
            Page::NewKeys => ("Add keys".to_owned(), new_keys_page(s)),
            Page::About => ("About".to_owned(), about_page()),
            #[cfg(feature = "apps")]
            Page::Licences => ("Third-party licences".to_owned(), licences_page()),
            #[cfg(feature = "apps")]
            Page::Licence(i) => {
                let name = super::licences::notices().get(*i).map_or("Licence", |n| n.name.as_str());
                (name.to_owned(), licence_page(*i))
            }
        };
        let heading = TextStyle::new(FontClass::Sans, theme::LARGE).bold();
        let header: Element<Msg> = if s.stack.is_empty() {
            text(title).style(theme::title()).into()
        } else {
            row([icon_button(Icon::Back).small().on_press(Msg::Back).into(), text(title).style(heading).lines(1).into()])
                .spacing(theme::SPACE_M)
                .into()
        };
        let content = column([header, expand(body).into()]).spacing(theme::SPACE_M).padding(theme::SPACE_L);
        let asking = s.asking.as_ref().map(|a| match a {
            Asking::Forget(ssid) => {
                dialog(format!("You'll need the passphrase to join {ssid} again.")).title("Forget this network?").button("Keep", Msg::Dismiss).primary("Forget", Msg::Forget(ssid.clone()))
            }
            Asking::Eject(mode) => dialog(EJECT_FIRST)
                .title("Stop the USB drive?")
                .button("Wait", Msg::Dismiss)
                .primary("Stop", Msg::SetUsb(*mode)),
            #[cfg(feature = "persistence")]
            Asking::RemoveKey(key) => dialog(format!("{} ({}) won't be able to log in.", logins::name(key), logins::fingerprint(key)))
                .title("Remove this key?")
                .button("Keep", Msg::Dismiss)
                .primary("Remove", Msg::RemoveKey(key.clone())),
            #[cfg(feature = "bluetooth")]
            Asking::ForgetDevice(address, name) => dialog(format!("To use {name} again, pair with {name} again, in pairing mode."))
                .title("Forget this device?")
                .button("Keep", Msg::Dismiss)
                .primary("Forget", Msg::ForgetDevice(*address)),
            Asking::Problem(why) => dialog(why.clone()).primary("OK", Msg::Dismiss),
        });
        modal(page(s.stack.len() as u64, content), asking).into()
    }
}

/// A page of rows, turned by dragging if there are many.
fn rows(items: impl IntoIterator<Item = Element<Msg>>) -> Element<Msg> {
    scroll(column(items)).into()
}

fn root_page() -> Element<Msg> {
    let entry = |icon, title: &str, detail: String, page| list_item(title.to_owned()).icon(icon).detail(detail).on_press(Msg::Open(page)).into();
    let status = wifi::status();
    let signal = Icon::Wifi { on: status != wifi::Status::Off, connected: matches!(status, wifi::Status::Connected { .. }) };
    rows([
        entry(signal, "Wi-Fi", status.to_string(), Page::Wifi),
        entry(Icon::Sun, "Display & power", "brightness, dimming, sleeping".to_owned(), Page::Power),
        entry(Icon::Clock, "Time", clock::format_local(clock::now()), Page::Time),
        entry(Icon::Tablet, "Device", net::hostname(), Page::Device),
        entry(Icon::Usb, "USB", usb_title(usb::active()).to_owned(), Page::Usb),
        #[cfg(feature = "bluetooth")]
        if bluetooth::present() { entry(Icon::Bluetooth, "Bluetooth", bluetooth_summary(), Page::Bluetooth) } else { column([]).into() },
        #[cfg(feature = "apps")]
        entry(Icon::Printer, "Printer", if settings::get(&keys::PRINT_ENABLED) { "on".to_owned() } else { "off".to_owned() }, Page::Printer),
        #[cfg(feature = "apps")]
        entry(Icon::ScreenShare, "Remote screen", if crate::vnc::state().is_some() { "on".to_owned() } else { "off".to_owned() }, Page::Vnc),
        #[cfg(feature = "persistence")]
        entry(Icon::Key, "SSH", ssh_summary(), Page::Ssh),
        entry(Icon::Info, "About", format!("dwindle {}", env!("CARGO_PKG_VERSION")), Page::About),
    ])
}

/// Bluetooth in a few words: off, or on, and the device connected.
#[cfg(feature = "bluetooth")]
fn bluetooth_summary() -> String {
    if !bluetooth::is_on() {
        return "Off".into();
    }
    match bluetooth::devices().into_iter().find(|d| d.connected) {
        Some(device) => format!("Connected to {}", device.name),
        None => "On".into(),
    }
}

#[cfg(feature = "bluetooth")]
fn bluetooth_page(s: &State) -> Element<Msg> {
    let on = bluetooth::is_on();
    let line = s.bluetooth_busy.clone().unwrap_or_else(|| match (on, bluetooth::devices().into_iter().find(|d| d.connected)) {
        (false, _) => "Headphones and speakers can play the Dwindle's sound.".into(),
        (true, Some(device)) => format!("Connected to {}.", device.name),
        (true, None) => "No headphones are connected. Switch yours on, or connect them here.".into(),
    });
    let mut items: Vec<Element<Msg>> = vec![checkbox("Bluetooth", on).on_toggle(Msg::BluetoothOn).into(), text(line).lines(2).into()];
    if on {
        for device in bluetooth::devices() {
            let detail = if device.connected { "connected" } else { "paired" };
            items.push(list_item(device.name.clone()).icon(Icon::Bluetooth).detail(detail).on_press(Msg::Open(Page::BluetoothDevice(device.address))).key(device.address));
        }
        items.push(list_item("Pair a device").icon(Icon::Plus).detail("headphones or a speaker, in pairing mode").on_press(Msg::Open(Page::BluetoothPair)).into());
    }
    rows(items)
}

#[cfg(feature = "bluetooth")]
fn bluetooth_device_page(s: &State, address: [u8; 6]) -> Element<Msg> {
    let Some(device) = bluetooth::devices().into_iter().find(|d| d.address == address) else { return text("This device isn't paired any more.").into() };
    let line = s.bluetooth_busy.clone().unwrap_or_else(|| if device.connected { "Connected.".into() } else { "Not connected.".into() });
    let busy = s.bluetooth_busy.is_some() || !bluetooth::is_on();
    let connection = if device.connected {
        button("Disconnect").enabled(!busy).on_press(Msg::Disconnect(address))
    } else {
        button("Connect").primary().enabled(!busy).on_press(Msg::Connect(address, device.name.clone()))
    };
    rows([
        text(line).lines(2).into(),
        text(bluetooth::hci::format_address(&address)).style(theme::small()).into(),
        row([connection.into(), button("Forget").enabled(!busy).on_press(Msg::AskForgetDevice(address, device.name.clone())).into()]).spacing(theme::SPACE_M).into(),
    ])
}

#[cfg(feature = "bluetooth")]
fn bluetooth_pair_page(s: &State) -> Element<Msg> {
    let line = s.bluetooth_busy.clone().unwrap_or_else(|| {
        if s.looking { "Looking for devices in pairing mode…" } else { "Put the headphones or speaker in pairing mode, then tap it here." }.to_owned()
    });
    let mut items: Vec<Element<Msg>> = vec![
        text(line).lines(2).into(),
        button(if s.looking { "Looking…" } else { "Look again" }).enabled(!s.looking && s.bluetooth_busy.is_none()).on_press(Msg::LookAround).into(),
    ];
    for found in &s.nearby {
        let detail = match (found.paired, found.kind) {
            (true, _) => "paired already".to_owned(),
            (false, Some(kind)) => kind.to_owned(),
            (false, None) => String::new(),
        };
        let item = list_item(found.name.clone()).icon(Icon::Bluetooth).detail(detail);
        let item = if found.paired || s.bluetooth_busy.is_some() { item } else { item.on_press(Msg::Pair(found.address, found.name.clone())) };
        items.push(item.key(found.address));
    }
    if !s.looking && s.nearby.is_empty() {
        items.push(text("Nothing found.").into());
    }
    rows(items)
}

/// The repository with dwindle's source and the kernel's.
const SOURCE: &str = "github.com/tibordp/dwindle";

/// The version, the licence and the source's location, as the GPL asks an interactive
/// program to show; and the third-party licences.
fn about_page() -> Element<Msg> {
    // The licences are only in the main build.
    #[cfg_attr(not(feature = "apps"), allow(unused_mut))]
    let mut items: Vec<Element<Msg>> = vec![
        text(format!("dwindle {}, build {}", env!("CARGO_PKG_VERSION"), crate::BUILD)).style(theme::body().bold()).into(),
        text("dwindle is free software: you can share it and change it under the terms of the GNU General Public License, version 3 or later. dwindle comes with no warranty.").into(),
        text(format!("The source of dwindle, and of the kernel it runs, is at {SOURCE}, with the licence in full.")).into(),
    ];
    #[cfg(feature = "apps")]
    {
        items.push(list_item("Third-party licences").icon(Icon::File).detail("The libraries and fonts in dwindle").on_press(Msg::Open(Page::Licences)).into());
    }
    rows([column(items).spacing(theme::SPACE_M).into()])
}

#[cfg(feature = "apps")]
fn licences_page() -> Element<Msg> {
    rows(super::licences::notices().iter().enumerate().map(|(i, n)| {
        let crates: Vec<&str> = n.crates.iter().map(|c| c.split(' ').next().unwrap_or(c)).collect();
        list_item(n.name.clone()).detail(crates.join(", ")).on_press(Msg::Open(Page::Licence(i))).key(i)
    }))
}

#[cfg(feature = "apps")]
fn licence_page(i: usize) -> Element<Msg> {
    let Some(notice) = super::licences::notices().get(i) else { return text("").into() };
    let mut items: Vec<Element<Msg>> = vec![text(format!("Used by {}.", notice.crates.join(", "))).style(theme::small()).into()];
    items.extend(notice.text.split("\n\n").map(|p| text(p.to_owned()).style(theme::small()).into()));
    rows([column(items).spacing(theme::SPACE_S).into()])
}

/// Why to wait before taking a drive away from a computer.
pub(super) const EJECT_FIRST: &str = "Eject the drive on the computer first, or the computer may lose data it's still writing.";

pub(super) fn usb_title(mode: usb::Mode) -> &'static str {
    match mode {
        usb::Mode::Network => "Network",
        usb::Mode::Drive => "Drive",
        usb::Mode::Serial => "Serial console",
        usb::Mode::Charge => "Charge only",
        usb::Mode::Hid => "HID",
    }
}

fn usb_page() -> Element<Msg> {
    let (active, chosen) = (usb::active(), usb::mode());
    let borrowed = active == usb::Mode::Hid;
    let choice = |mode, detail: &str| {
        let label = if mode == active {
            format!("{} (now)", usb_title(mode))
        } else if borrowed && mode == chosen {
            format!("{} (afterwards)", usb_title(mode))
        } else {
            usb_title(mode).to_owned()
        };
        let item = list_item(label).detail(detail.to_owned());
        if mode == chosen { item } else { item.on_press(Msg::AskedUsb(mode)) }.into()
    };
    let hid = borrowed.then(|| list_item(format!("{} (now)", usb_title(active))).detail("an app is using the port as a mouse".to_owned()).into());
    rows(hid.into_iter().chain([
        choice(usb::Mode::Network, &format!("SSH at {}", net::KINDLE_IP)),
        choice(usb::Mode::Drive, "the user store, as a USB drive"),
        choice(usb::Mode::Serial, "a shell on a serial port"),
        choice(usb::Mode::Charge, "no data"),
    ]))
}

#[cfg(feature = "apps")]
fn printer_page() -> Element<Msg> {
    let on = settings::get(&keys::PRINT_ENABLED);
    let said = if on {
        format!("Devices on this network can print to {} while the Dwindle is awake. Pages appear in Paper.", net::hostname())
    } else {
        format!("Nothing on this network can print to {}.", net::hostname())
    };
    column([checkbox("Printer", on).on_toggle(Msg::PrintOn).into(), text(said).into()]).spacing(theme::SPACE_M).into()
}

#[cfg(feature = "apps")]
fn vnc_page() -> Element<Msg> {
    let has_password = !settings::get(&keys::VNC_PASSWORD).0.is_empty();
    let on = settings::get(&keys::VNC_ENABLED);
    let local_only = settings::get(&keys::VNC_LOCAL_ONLY);
    let address = net::address(wifi::IFNAME).map_or_else(|| format!("{}.local", net::hostname()), |ip| ip.to_string());
    let who = if has_password { "with the password" } else { "with no password" };
    let said = if local_only {
        format!("Run ssh -L 5900:localhost:5900 root@{address}, then connect a VNC client to localhost, {who}.")
    } else if on {
        format!("VNC clients on this network can connect to {address}, {who}, and control the screen. VNC isn't encrypted.")
    } else {
        format!("When on, VNC clients on this network can connect {who} and control the screen. VNC isn't encrypted.")
    };
    let password = list_item("Password").detail(if has_password { "set" } else { "none" }).on_press(Msg::Open(Page::Edit(Field::VncPassword)));
    column([
        checkbox("Remote screen", on).on_toggle(Msg::VncOn).into(),
        checkbox("Only through an SSH tunnel", local_only).on_toggle(Msg::VncLocalOnly).into(),
        password.into(),
        text(said).lines(3).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

/// Said when a viewer's paste or the shell's `clipboard` puts text there that isn't a key.
#[cfg(feature = "persistence")]
const NO_KEY_ON_THE_CLIPBOARD: &str = "No public key on the clipboard. Paste one in a VNC viewer, or use the shell's clipboard command.";

/// Who can log in, briefly, for the list of pages.
#[cfg(feature = "persistence")]
fn ssh_summary() -> String {
    let keys = match logins::keys() {
        Ok(keys) if keys.len() == 1 => "1 key".to_owned(),
        Ok(keys) => format!("{} keys", keys.len()),
        Err(_) => "can't read keys".to_owned(),
    };
    match (settings::get(&keys::SSH_ENABLED), logins::has_password()) {
        (false, _) => "off".to_owned(),
        (true, true) => format!("{keys} and a password"),
        (true, false) => keys,
    }
}

#[cfg(feature = "persistence")]
fn ssh_page() -> Element<Msg> {
    let keys = logins::keys();
    let password = logins::has_password();
    let address = net::address(wifi::IFNAME).map_or_else(|| format!("{}.local", net::hostname()), |ip| ip.to_string());
    let any = keys.as_ref().is_ok_and(|k| !k.is_empty());
    let on = settings::get(&keys::SSH_ENABLED);
    let said = match (on, any, password) {
        (false, ..) => "SSH is off: nothing listens on port 22.".to_owned(),
        (true, true, true) => format!("ssh root@{address} accepts the keys below and the password."),
        (true, true, false) => format!("ssh root@{address} accepts the keys below."),
        (true, false, true) => format!("ssh root@{address} accepts the password. No keys added."),
        (true, false, false) => format!("Nothing can log in with ssh root@{address} yet. Add a key or set a password."),
    };
    let action = |icon, title: &str, detail: &str, msg| list_item(title.to_owned()).icon(icon).detail(detail.to_owned()).on_press(msg).into();
    let mut parts: Vec<Element<Msg>> = vec![
        checkbox("SSH", on).on_toggle(Msg::SshOn).into(),
        column([
            text(said).keep_lines(2).into(),
            // The fingerprint a client shows the first time, to check against.
            text(match crate::admin::ssh::host_fingerprint() {
                Some(fingerprint) => format!("Host key {fingerprint}"),
                None => "Host key: created when SSH first starts".to_owned(),
            })
            .style(theme::small())
            .keep_lines(2)
            .into(),
        ])
        .into(),
        list_item("Password").icon(Icon::Eye).detail(if password { "set" } else { "none" }).on_press(Msg::Open(Page::SshPassword)).into(),
        action(Icon::Clipboard, "Add from the clipboard", "copied there, or pasted in a VNC viewer", Msg::KeysFromClipboard),
    ];
    #[cfg(feature = "https")]
    parts.push(action(Icon::World, "Add from GitHub", "a user's public keys", Msg::Open(Page::GitHub)));
    parts.push(action(Icon::Folder, "Add from the user store", ".pub and authorized_keys files at the top level", Msg::KeysFromStore));
    parts.push(text("Keys").style(theme::body().bold()).into());
    let listed: Vec<Element<Msg>> = match keys {
        Ok(keys) if keys.is_empty() => vec![text("None yet.").into()],
        Ok(keys) => keys
            .into_iter()
            .map(|key| {
                let fingerprint = logins::fingerprint(&key);
                list_item(logins::name(&key)).icon(Icon::Key).detail(fingerprint.clone()).detail_lines(2).on_press(Msg::AskRemoveKey(key)).key(fingerprint)
            })
            .collect(),
        Err(e) => vec![text(format!("Couldn't read keys: {e}")).lines(2).into()],
    };
    parts.push(expand(scroll(column(listed))).into());
    column(parts).spacing(theme::SPACE_M).into()
}

#[cfg(feature = "persistence")]
fn ssh_password_page(s: &State) -> Element<Msg> {
    let set = Msg::SetPassword(Some(s.input.clone()));
    // An empty one is there to be had, but only by saying so: never by Enter on a field
    // left empty.
    let empty = s.input.is_empty();
    let save = match (s.busy, empty) {
        (true, _) => "Saving…",
        (false, true) => "Save an empty password",
        (false, false) => "Save",
    };
    column([
        text("You can log in with this password as well as with keys. Keys are safer, because anyone who can reach this Dwindle can try to guess a password, though each wrong guess makes them wait longer.")
            .lines(5)
            .into(),
        secret_input(s, "New password", (!empty).then(|| set.clone())),
        checkbox("Show the password", s.show_passphrase).on_toggle(Msg::ShowPassphrase).into(),
        button(save).primary().enabled(!s.busy).on_press(set).into(),
        button("Remove the password").enabled(logins::has_password() && !s.busy).on_press(Msg::SetPassword(None)).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

#[cfg(feature = "https")]
fn github_page(s: &State) -> Element<Msg> {
    let ready = !s.input.trim().is_empty() && !s.busy;
    let input = text_input(&s.input).placeholder("GitHub user name").on_change(Msg::Input);
    column([
        text("This gets the public keys GitHub lists at github.com/USER.keys, so you can choose which to add.").lines(3).into(),
        if ready { input.on_submit(Msg::KeysFromGitHub) } else { input }.into(),
        button(if s.busy { "Getting keys…" } else { "Get keys" }).primary().enabled(ready).on_press(Msg::KeysFromGitHub).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

#[cfg(feature = "persistence")]
fn new_keys_page(s: &State) -> Element<Msg> {
    let there = logins::keys().unwrap_or_default();
    let is_there = |key: &PublicKey| there.iter().any(|k| k.key_data() == key.key_data());
    let new = s.new_keys.iter().filter(|k| !is_there(k)).count();
    let label = match new {
        0 if s.new_keys.len() == 1 => "Already added".to_owned(),
        0 => "All already added".to_owned(),
        1 => "Add key".to_owned(),
        n => format!("Add {n} keys"),
    };
    let listed = s.new_keys.iter().map(|key| {
        let fingerprint = logins::fingerprint(key);
        let detail = if is_there(key) { format!("{fingerprint}, already added") } else { fingerprint.clone() };
        list_item(logins::name(key)).icon(Icon::Key).detail(detail).detail_lines(2).key(fingerprint)
    });
    column([
        text(format!("Keys from {}:", s.new_from)).into(),
        button(label).primary().enabled(new > 0 && !s.busy).on_press(Msg::AddKeys).into(),
        expand(scroll(column(listed))).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

/// A field for a passphrase or password, hidden unless it's been asked to be shown.
fn secret_input(s: &State, placeholder: &str, on_submit: Option<Msg>) -> Element<Msg> {
    let input = text_input(&s.input).placeholder(placeholder.to_owned()).purpose(Purpose::Password).secret(!s.show_passphrase).on_change(Msg::Input);
    match on_submit {
        Some(msg) => input.on_submit(msg),
        None => input,
    }
    .into()
}

fn wifi_page(s: &State) -> Element<Msg> {
    let status = wifi::status();
    let on = status != wifi::Status::Off;
    let remembered = wifi::remembered();
    let mut parts: Vec<Element<Msg>> = vec![checkbox("Wi-Fi", on).on_toggle(Msg::WifiOn).into(), nameservers_item()];
    parts.push(text(status.to_string()).lines(2).into());
    if s.joining {
        parts.push(text("Computing the key…").into());
    }
    if let Some(why) = wifi::last_failure() {
        parts.push(text(why).style(theme::body().bold()).lines(2).into());
    }
    if on {
        parts.push(button(if s.scanning { "Scanning…" } else { "Scan" }).on_press(Msg::Scan).enabled(!s.scanning).into());
    }
    let joined = match &status {
        wifi::Status::Connected { ssid, .. } => Some(ssid.as_str()),
        _ => None,
    };
    // The detail for a remembered one besides its signal: whether it's the one joined, and
    // its fixed address if it has one.
    let remembered_detail = |ssid: &str| {
        let mut said = vec![if joined == Some(ssid) { "joined" } else { "remembered" }.to_owned()];
        let name = settings::name(ssid.as_bytes());
        if let Some(address) = settings::get_at(&keys::WIFI_ADDRESS, &[&name]) {
            said.push(format!("at {}/{}", address.ip, address.prefix));
        }
        if settings::get_at(&keys::WIFI_ADDRESS6, &[&name]).is_some() {
            said.push("a fixed IPv6 address".to_owned());
        }
        said.join(", ")
    };
    // One row a network, in range or not: in range by signal, then the remembered ones that
    // aren't. A remembered one opens its own page, wherever it is; another is joined.
    let mut items: Vec<Element<Msg>> = s
        .found
        .iter()
        .map(|f| {
            let known = remembered.contains(&f.ssid);
            let signal = wifi::nl80211::signal(f.signal);
            let detail = match (f.usable(), known) {
                (false, _) => format!("{signal} dBm, not WPA2: can't join"),
                (true, true) => format!("{signal} dBm, {}", remembered_detail(&f.ssid)),
                (true, false) if !f.wpa2 => format!("{signal} dBm, open"),
                (true, false) => format!("{signal} dBm"),
            };
            let item = list_item(f.ssid.clone()).icon(Icon::Wifi { on: f.usable(), connected: true }).detail(detail);
            let item = match (known, f.usable()) {
                (true, _) => item.on_press(Msg::Open(Page::Network(f.ssid.clone()))),
                (false, true) => item.on_press(Msg::Open(Page::Join(f.ssid.clone()))),
                (false, false) => item,
            };
            item.key(&f.ssid)
        })
        .collect();
    for ssid in remembered.iter().filter(|r| !s.found.iter().any(|f| &f.ssid == *r)) {
        // Only a look that found something can say a network is out of range.
        let detail = if on && !s.found.is_empty() { format!("{}, not in range", remembered_detail(ssid)) } else { remembered_detail(ssid) };
        items.push(list_item(ssid.clone()).icon(Icon::Wifi { on: true, connected: true }).detail(detail).on_press(Msg::Open(Page::Network(ssid.clone()))).key(ssid));
    }
    parts.push(expand(scroll(column(items))).into());
    column(parts).spacing(theme::SPACE_S).into()
}

/// Where names are looked up: for every network, whatever its address.
fn nameservers_item() -> Element<Msg> {
    let chosen = settings::get(&keys::NAMESERVERS).0;
    let detail = if chosen.is_empty() { "from the network".to_owned() } else { chosen.iter().map(|ip| ip.to_string()).collect::<Vec<_>>().join(", ") };
    list_item("Name servers").icon(Icon::Server).detail(detail).on_press(Msg::Open(Page::Edit(Field::Nameservers))).into()
}

/// A remembered network: how it gets its address, and forgetting it.
fn network_page(ssid: &str) -> Element<Msg> {
    let name = settings::name(ssid.as_bytes());
    let address = settings::get_at(&keys::WIFI_ADDRESS, &[&name]);
    let router = settings::get_at(&keys::WIFI_ROUTER, &[&name]);
    let address6 = settings::get_at(&keys::WIFI_ADDRESS6, &[&name]);
    let router6 = settings::get_at(&keys::WIFI_ROUTER6, &[&name]);
    let no_names = settings::get(&keys::NAMESERVERS).0.is_empty();
    let said = match (address, address6) {
        (None, None) => "Addresses, routers and name servers come from the network, by DHCP and SLAAC.".to_owned(),
        (Some(_), _) if no_names => "With a fixed address, the network doesn't give out name servers, so set them below or names won't resolve.".to_owned(),
        (Some(_), None) => "IPv4 uses a fixed address instead of DHCP. IPv6 is set up by SLAAC.".to_owned(),
        (None, Some(_)) => "IPv4 comes from DHCP. IPv6 uses a fixed address, and router advertisements are ignored.".to_owned(),
        (Some(_), Some(_)) => "IPv4 and IPv6 both use fixed addresses. DHCP isn't used, and router advertisements are ignored.".to_owned(),
    };
    let address_detail = address.map_or("automatic (DHCP)".to_owned(), |a| format!("{}/{}", a.ip, a.prefix));
    let router_detail = match (address, router) {
        (None, _) => "from DHCP".to_owned(),
        (Some(_), None) => "none (this network only)".to_owned(),
        (Some(_), Some(ip)) => ip.to_string(),
    };
    // Without IPv6 in the kernel, it's set for when there is.
    let address6_detail = match address6 {
        None if net::ipv6() => "automatic (SLAAC)".to_owned(),
        None => "automatic (SLAAC), but this kernel has no IPv6".to_owned(),
        Some(a) => format!("{}/{}", a.ip, a.prefix),
    };
    let router6_detail = match (address6, router6) {
        (None, _) => "from router advertisements".to_owned(),
        (Some(_), None) => "none (this network only)".to_owned(),
        (Some(_), Some(ip)) => ip.to_string(),
    };
    column([
        text(said).keep_lines(2).into(),
        list_item("Passphrase").icon(Icon::Key).detail("enter the passphrase to rejoin now").on_press(Msg::Open(Page::Join(ssid.to_owned()))).into(),
        list_item("IPv4 address").icon(Icon::Tag).detail(address_detail).on_press(Msg::Open(Page::Edit(Field::Address(name.clone())))).into(),
        list_item("IPv4 router").icon(Icon::Forward).detail(router_detail).on_press(Msg::Open(Page::Edit(Field::Router(name.clone())))).into(),
        list_item("IPv6 address").icon(Icon::Tag).detail(address6_detail).on_press(Msg::Open(Page::Edit(Field::Address6(name.clone())))).into(),
        list_item("IPv6 router").icon(Icon::Forward).detail(router6_detail).on_press(Msg::Open(Page::Edit(Field::Router6(name)))).into(),
        nameservers_item(),
        button("Forget this network").on_press(Msg::AskForget(ssid.to_owned())).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

/// Joins `ssid`, with the passphrase typed, or none if it's `open`.
fn join(s: &mut State, ssid: String, open: bool) -> Update<Msg, Request> {
    // Back to the list, which says how joining goes, from its page too.
    s.stack.retain(|p| !matches!(p, Page::Join(_) | Page::Network(_)));
    s.joining = true;
    let typed = std::mem::take(&mut s.input);
    let passphrase = if open { String::new() } else { typed };
    Update::task(Task::future(async move {
        // Deriving the key takes its time.
        let joined = tokio::task::spawn_blocking(move || wifi::join(ssid.as_bytes(), passphrase.as_bytes())).await;
        Msg::Joined(match joined {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        })
    }))
}

fn join_page(s: &State, ssid: &str) -> Element<Msg> {
    if s.found.iter().any(|f| f.ssid == ssid && f.open && !f.wpa2) {
        return column([
            text("An open network: anyone nearby can read the data sent over it. The network is only saved once the Dwindle has joined it.").into(),
            button("Join").primary().on_press(Msg::JoinOpen(ssid.to_owned())).into(),
        ])
        .spacing(theme::SPACE_M)
        .into();
    }
    column([
        text("The network is only saved once the Dwindle has joined it.").into(),
        secret_input(s, "Passphrase", Some(Msg::Join(ssid.to_owned()))),
        checkbox("Show the passphrase", s.show_passphrase).on_toggle(Msg::ShowPassphrase).into(),
        button("Join").primary().enabled((8..=63).contains(&s.input.len())).on_press(Msg::Join(ssid.to_owned())).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

fn describe_timeout(seconds: Option<u64>) -> String {
    match seconds {
        None => "never".to_owned(),
        Some(s) if s % 3600 == 0 => format!("{} h", s / 3600),
        Some(s) if s % 60 == 0 => format!("{} min", s / 60),
        Some(s) => format!("{s} s"),
    }
}

fn power_page() -> Element<Msg> {
    let max = backlight::max().unwrap_or(4095);
    let step = step_of(crate::power::light_preference(), max);
    let timeout = |which: Timeout| {
        let now = settings::get(which.key()).map(|d| d.as_secs());
        let icon = match which {
            Timeout::Dim => Icon::Sun,
            Timeout::Sleep => Icon::Moon,
            Timeout::UsbSleep => Icon::Usb,
        };
        list_item(which.title().to_owned()).icon(icon).detail(describe_timeout(now)).on_press(Msg::Open(Page::ChooseTimeout(which))).into()
    };
    let mut items = vec![timeout(Timeout::Dim)];
    if cfg!(feature = "sleep") {
        items.extend([timeout(Timeout::Sleep), timeout(Timeout::UsbSleep)]);
        let button = describe_button(settings::get(&keys::BUTTON));
        items.push(list_item("Power button").icon(Icon::Lock).detail(button.to_owned()).on_press(Msg::Open(Page::ChooseButton)).into());
    }
    column([text("Brightness").into(), slider(step, LIGHT_STEPS).on_change(Msg::Light).into(), expand(rows(items)).into()]).spacing(theme::SPACE_M).into()
}

/// What a press of the power button does, said as the choice is.
fn describe_button(press: crate::power::ButtonPress) -> &'static str {
    match press {
        crate::power::ButtonPress::Sleep => "Lock and sleep",
        crate::power::ButtonPress::Lock => "Lock the screen",
    }
}

fn button_page() -> Element<Msg> {
    use crate::power::ButtonPress;
    let now = settings::get(&keys::BUTTON);
    rows([ButtonPress::Sleep, ButtonPress::Lock].into_iter().map(|press| {
        let label = describe_button(press);
        let item = list_item(if press == now { format!("{label} (now)") } else { label.to_owned() });
        item.on_press(Msg::SetButton(press)).into()
    }))
}

fn timeout_page(which: Timeout) -> Element<Msg> {
    let now = settings::get(which.key()).map(|d| d.as_secs());
    rows(TIMEOUTS.iter().map(|&t| {
        let label = describe_timeout(t);
        let item = list_item(if t == now { format!("{label} (now)") } else { label });
        item.on_press(Msg::SetTimeout(which, t)).into()
    }))
}

fn time_page() -> Element<Msg> {
    let server = settings::get(&keys::TIME_SERVER).0.into_owned();
    let mut items: Vec<Element<Msg>> = Vec::new();
    #[cfg(feature = "timezones")]
    items.push(list_item("Time zone").icon(Icon::World).detail(settings::get(&keys::TIME_ZONE).0.into_owned()).on_press(Msg::Open(Page::Regions)).into());
    items.push(list_item("Time server").icon(Icon::Server).detail(server).on_press(Msg::Open(Page::Edit(Field::TimeServer))).into());
    column([text(clock::format_local(clock::now())).into(), expand(rows(items)).into()]).spacing(theme::SPACE_M).into()
}

/// The parts of the world the tz database divides itself into. It has other names
/// too, kept for old times' sake, that nobody should have to wade through.
#[cfg(feature = "timezones")]
const REGIONS: [&str; 9] = ["Africa", "America", "Antarctica", "Asia", "Atlantic", "Australia", "Europe", "Indian", "Pacific"];

#[cfg(feature = "timezones")]
fn regions_page() -> Element<Msg> {
    let regions = REGIONS.iter().map(|r| list_item(*r).on_press(Msg::Open(Page::Zones((*r).to_owned()))).into());
    rows(regions.chain([list_item("UTC").on_press(Msg::SetZone("UTC".to_owned())).into()]))
}

#[cfg(feature = "timezones")]
fn zones_page(region: &str) -> Element<Msg> {
    let prefix = format!("{region}/");
    let names = crate::sys::timezone::names().filter(|n| n.starts_with(&prefix));
    rows(names.map(|name| {
        let label = name[prefix.len()..].replace('_', " ").replace('/', ", ");
        list_item(label).on_press(Msg::SetZone(name.to_owned())).key(name)
    }))
}

fn edit_page(s: &State, field: &Field) -> Element<Msg> {
    column([
        text(field.explanation()).into(),
        text_input(&s.input).purpose(field.purpose()).on_change(Msg::Input).on_submit(Msg::Save(field.clone())).into(),
        button("Save").primary().on_press(Msg::Save(field.clone())).into(),
    ])
    .spacing(theme::SPACE_M)
    .into()
}

fn device_page() -> Element<Msg> {
    let fact = |icon, title: &str, detail: String| list_item(title.to_owned()).icon(icon).detail(detail).into();
    let mut items = vec![list_item("Name").icon(Icon::Tag).detail(net::hostname()).on_press(Msg::Open(Page::Edit(Field::Hostname))).into()];
    if let Ok(b) = power::battery() {
        items.push(fact(Icon::Battery, "Battery", format!("{}%, {}", b.capacity, b.status.to_lowercase())));
    }
    for (icon, name, ifname) in [(Icon::Wifi { on: true, connected: true }, "Wi-Fi address", wifi::IFNAME), (Icon::Usb, "USB address", net::USB_IF)] {
        items.push(fact(icon, name, net::address(ifname).map_or("none".to_owned(), |ip| ip.to_string())));
    }
    items.push(fact(Icon::Info, "Version", env!("CARGO_PKG_VERSION").to_owned()));
    let up = clock::since_boot().as_secs();
    items.push(fact(Icon::Clock, "Up for", format!("{}h {:02}m", up / 3600, up / 60 % 60)));
    rows(items)
}

pub fn root() -> Element<Request> {
    component(Settings { start: None })
}

/// Opens on the Wi-Fi page, with the rest of the app behind it.
#[cfg(not(feature = "persistence"))]
pub fn wifi_root() -> Element<Request> {
    component(Settings { start: Some(Page::Wifi) })
}

#[cfg(all(test, feature = "apps"))]
mod tests {
    use dwindle_ui::runtime::Ui;

    use super::*;

    /// Writes how the printer's page looks as PGM files where `SETTINGS_SCREENS` says, to
    /// look at: `cargo test --lib -- --ignored settings_screens`.
    #[test]
    #[ignore]
    fn settings_screens() {
        let dir = std::env::var("SETTINGS_SCREENS").unwrap();
        let save = |name: &str, s: State| {
            let mut ui = Ui::new(Settings { start: None }.view(&s), 1072, 1448);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        save("root", State::default());
        save("printer", State { stack: vec![Page::Printer], ..State::default() });
        save("vnc", State { stack: vec![Page::Vnc], ..State::default() });
        save("ssh", State { stack: vec![Page::Ssh], ..State::default() });
        settings::set(&keys::SSH_ENABLED, false);
        save("ssh-off", State { stack: vec![Page::Ssh], ..State::default() });
        settings::set(&keys::SSH_ENABLED, true);
        save("network-dhcp", State { stack: vec![Page::Wifi, Page::Network("Home".into())], ..State::default() });
        let home = settings::name(b"Home");
        let away = settings::name(b"Away");
        settings::write(|tx| {
            tx.set_at(&keys::WIFI_PMK, &[&home], Some([1; 32]));
            tx.set_at(&keys::WIFI_PMK, &[&away], Some([2; 32]));
        })
        .unwrap();
        let found = |ssid: &str, signal| Found { ssid: ssid.into(), signal: Some(signal), wpa2: true, open: false };
        save("wifi", State { stack: vec![Page::Wifi], found: vec![found("Home", -48), found("Neighbours", -60)], ..State::default() });
        settings::write(|tx| {
            tx.set_at(&keys::WIFI_ADDRESS, &[&home], Some(settings::StaticAddress { ip: [192, 168, 0, 64].into(), prefix: 24 }));
            tx.set_at(&keys::WIFI_ADDRESS6, &[&home], Some(settings::StaticAddress6 { ip: "2a02:8084:2162:c580::64".parse().unwrap(), prefix: 64 }));
            tx.set_at(&keys::WIFI_ROUTER6, &[&home], Some("fe80::9698:8fff:fe5e:e14c".parse().unwrap()));
        })
        .unwrap();
        save("network-fixed", State { stack: vec![Page::Wifi, Page::Network("Home".into())], ..State::default() });
        let field = Field::Address(home.clone());
        save("network-address", State { stack: vec![Page::Wifi, Page::Network("Home".into()), Page::Edit(field.clone())], input: field.current(), ..State::default() });
        settings::write(|tx| [&home, &away].iter().for_each(|n| tx.reset(&format!("/wifi/networks/{n}")))).unwrap();
        save("ssh-password", State { stack: vec![Page::Ssh, Page::SshPassword], input: "hunter22".into(), ..State::default() });
        save("github", State { stack: vec![Page::Ssh, Page::GitHub], input: "octocat".into(), ..State::default() });
        let ed25519 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl alice@laptop";
        let new_keys = logins::parse(ed25519);
        save("new-keys", State { stack: vec![Page::Ssh, Page::NewKeys], new_keys, new_from: "github.com/alice".into(), ..State::default() });
    }
}
