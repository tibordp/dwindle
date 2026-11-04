//! The settings app: a list of pages, each going deeper as needed, with a back
//! button at the top. In recovery it's the way to join Wi-Fi with no cable, and
//! what's set lasts until the next boot.

use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::input::Purpose;
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Icon, button, checkbox, column, dialog, expand, icon_button, list_item, modal, page, row, scroll, slider, text, text_input};

use super::sheet::{LIGHT_STEPS, level_of, step_of};
use super::status::later;
use crate::net::wifi::{self, nl80211::Bss, wpa::Rsn};
use crate::power::{self, backlight};
use crate::settings::{self, Key, keys};
use crate::ui::Request;
use crate::{net, sys::clock, usb};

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
            Timeout::Sleep => "Sleep after",
            Timeout::UsbSleep => "Sleep on USB power after",
        }
    }
}

/// A setting edited as text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Hostname,
    TimeServer,
    #[cfg(feature = "apps")]
    VncPassword,
}

impl Field {
    fn path(self) -> &'static str {
        match self {
            Field::Hostname => keys::HOSTNAME.path,
            Field::TimeServer => keys::TIME_SERVER.path,
            #[cfg(feature = "apps")]
            Field::VncPassword => keys::VNC_PASSWORD.path,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Field::Hostname => "Device name",
            Field::TimeServer => "Time server",
            #[cfg(feature = "apps")]
            Field::VncPassword => "VNC password",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Field::Hostname => "What it's called on the network, as NAME.local.",
            Field::TimeServer => "Where the clock is set from, or off to leave it alone.",
            #[cfg(feature = "apps")]
            Field::VncPassword => "What a VNC client has to give, or nothing to not ask. Only its first 8 characters count, as that's all VNC can use.",
        }
    }

    fn current(self) -> String {
        match self {
            Field::Hostname => net::hostname(),
            Field::TimeServer => settings::get(&keys::TIME_SERVER).0.into_owned(),
            #[cfg(feature = "apps")]
            Field::VncPassword => settings::get(&keys::VNC_PASSWORD).0.into_owned(),
        }
    }
}

#[derive(Clone, PartialEq)]
enum Page {
    Root,
    Wifi,
    Join(String),
    Power,
    ChooseTimeout(Timeout),
    Time,
    #[cfg(feature = "timezones")]
    Regions,
    #[cfg(feature = "timezones")]
    Zones(String),
    Edit(Field),
    Device,
    Usb,
    #[cfg(feature = "apps")]
    Printer,
    #[cfg(feature = "apps")]
    Vnc,
}

/// A network in range, as many APs as have its name reduced to the strongest.
#[derive(Clone)]
struct Found {
    ssid: String,
    signal: Option<i32>,
    usable: bool,
}

fn found(bss: Vec<Bss>) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for b in bss {
        let ssid = String::from_utf8_lossy(&b.ssid()).into_owned();
        if ssid.is_empty() {
            continue;
        }
        let usable = b.ie(48).and_then(Rsn::parse).is_some_and(|r| r.supported());
        match out.iter_mut().find(|f| f.ssid == ssid) {
            Some(f) => {
                f.usable |= usable;
                f.signal = f.signal.max(b.signal_dbm);
            }
            None => out.push(Found { ssid, signal: b.signal_dbm, usable }),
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
    Problem(String),
}

struct Settings {
    /// The page it opens on, if not the first.
    start: Option<Page>,
}

#[derive(Default)]
struct State {
    /// Where we've come from; the last is what shows.
    stack: Vec<Page>,
    found: Vec<Found>,
    scanning: bool,
    joining: bool,
    /// What's being typed.
    input: String,
    show_passphrase: bool,
    asking: Option<Asking>,
}

impl State {
    fn page(&self) -> &Page {
        self.stack.last().unwrap_or(&Page::Root)
    }
}

#[derive(Clone)]
enum Msg {
    Open(Page),
    Back,
    Look,
    Scan,
    Scanned(Result<Vec<Found>, String>),
    WifiOn(bool),
    Input(String),
    ShowPassphrase(bool),
    Join(String),
    Joined(Result<(), String>),
    AskForget(String),
    Forget(String),
    Dismiss,
    Light(u32),
    SetTimeout(Timeout, Option<u64>),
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
}

fn look() -> Task<Msg> {
    Task::future(async {
        later("settings").await;
        Msg::Look
    })
}

fn scan() -> Task<Msg> {
    Task::future(async { Msg::Scanned(wifi::scan().await.map(found).map_err(|e| e.to_string())) })
}

/// Goes to `page`, and what to start for it, if anything.
fn open(s: &mut State, page: Page) -> Option<Task<Msg>> {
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
        let scan = self.start.clone().and_then(|page| open(s, page));
        Task::batch(scan.into_iter().chain([look()]))
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Open(page) => {
                if let Some(scan) = open(s, page) {
                    return Update::task(scan);
                }
            }
            Msg::Back => {
                s.stack.pop();
            }
            // Handling a message renders, which reads what's shown afresh.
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
            Msg::Join(ssid) => {
                s.stack.pop();
                s.joining = true;
                let passphrase = std::mem::take(&mut s.input);
                return Update::task(Task::future(async move {
                    // Deriving the key takes its time.
                    let joined = tokio::task::spawn_blocking(move || wifi::join(ssid.as_bytes(), passphrase.as_bytes())).await;
                    Msg::Joined(match joined {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    })
                }));
            }
            Msg::Joined(result) => {
                s.joining = false;
                if let Err(e) = result {
                    s.asking = Some(Asking::Problem(e));
                }
            }
            Msg::AskForget(ssid) => s.asking = Some(Asking::Forget(ssid)),
            Msg::Forget(ssid) => {
                s.asking = None;
                if let Err(e) = wifi::forget(Some(ssid.as_bytes())) {
                    s.asking = Some(Asking::Problem(e.to_string()));
                }
            }
            Msg::Dismiss => s.asking = None,
            Msg::Light(step) => power::set_light(level_of(step, backlight::max().unwrap_or(4095))),
            Msg::SetTimeout(which, seconds) => {
                settings::set(which.key(), seconds.map(Duration::from_secs));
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
            Msg::Save(field) => match settings::write(|tx| tx.set_text(field.path(), s.input.trim())) {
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
            Page::Power => ("Display & power".to_owned(), power_page()),
            Page::ChooseTimeout(which) => (which.title().to_owned(), timeout_page(*which)),
            Page::Time => ("Time".to_owned(), time_page()),
            #[cfg(feature = "timezones")]
            Page::Regions => ("Time zone".to_owned(), regions_page()),
            #[cfg(feature = "timezones")]
            Page::Zones(region) => (region.clone(), zones_page(region)),
            Page::Edit(field) => (field.title().to_owned(), edit_page(s, *field)),
            Page::Device => ("Device".to_owned(), device_page()),
            Page::Usb => ("USB".to_owned(), usb_page()),
            #[cfg(feature = "apps")]
            Page::Printer => ("Printer".to_owned(), printer_page()),
            #[cfg(feature = "apps")]
            Page::Vnc => ("Remote screen".to_owned(), vnc_page()),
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
                dialog(format!("It won't join {ssid} again until you give it the passphrase.")).title("Forget this network?").button("Keep", Msg::Dismiss).primary("Forget", Msg::Forget(ssid.clone()))
            }
            Asking::Eject(mode) => dialog(EJECT_FIRST)
                .title("Stop being a drive?")
                .button("Wait", Msg::Dismiss)
                .primary("Stop", Msg::SetUsb(*mode)),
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
        #[cfg(feature = "apps")]
        entry(Icon::Printer, "Printer", if settings::get(&keys::PRINT_ENABLED) { "on".to_owned() } else { "off".to_owned() }, Page::Printer),
        #[cfg(feature = "apps")]
        entry(Icon::ScreenShare, "Remote screen", if crate::vnc::state().is_some() { "on".to_owned() } else { "off".to_owned() }, Page::Vnc),
    ])
}

/// Why to wait before taking a drive away from a computer.
pub(super) const EJECT_FIRST: &str = "If it's on a computer, eject it there first, or the computer could lose what it's writing.";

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
        choice(usb::Mode::Network, "the shell, over IP"),
        choice(usb::Mode::Drive, "shows a computer the user store"),
        choice(usb::Mode::Serial, "the shell, over a serial port"),
        choice(usb::Mode::Charge, "nothing for a computer to see"),
    ]))
}

#[cfg(feature = "apps")]
fn printer_page() -> Element<Msg> {
    let on = settings::get(&keys::PRINT_ENABLED);
    let said = if on {
        format!("Anything on this network can print to {} while it's awake. Pages show up in Paper.", net::hostname())
    } else {
        "Nothing can print to it, and it isn't offered to anything on this network.".to_owned()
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
        format!("Only through an SSH tunnel, {who}: ssh -L 5900:localhost:5900 root@{address}, then connect to localhost.")
    } else if on {
        format!("A VNC client on this network can connect to {address}, {who}, and see and use this screen. VNC isn't encrypted.")
    } else {
        format!("A VNC client on this network could see and use this screen, {who}. VNC isn't encrypted.")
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

fn wifi_page(s: &State) -> Element<Msg> {
    let status = wifi::status();
    let on = status != wifi::Status::Off;
    let remembered = wifi::remembered();
    let mut parts: Vec<Element<Msg>> = vec![checkbox("Wi-Fi", on).on_toggle(Msg::WifiOn).into()];
    parts.push(text(status.to_string()).lines(2).into());
    if s.joining {
        parts.push(text("Working out the key…").into());
    }
    if let Some(why) = wifi::last_failure() {
        parts.push(text(why).style(theme::body().bold()).lines(2).into());
    }
    if on {
        parts.push(button(if s.scanning { "Looking…" } else { "Look again" }).on_press(Msg::Scan).enabled(!s.scanning).into());
    }
    let mut items: Vec<Element<Msg>> = s
        .found
        .iter()
        .map(|f| {
            let known = remembered.contains(&f.ssid);
            let signal = wifi::nl80211::signal(f.signal);
            let detail = match (f.usable, known) {
                (false, _) => format!("{signal} dBm, not WPA2: can't be joined"),
                (true, true) => format!("{signal} dBm, remembered"),
                (true, false) => format!("{signal} dBm"),
            };
            let item = list_item(f.ssid.clone()).icon(Icon::Wifi { on: f.usable, connected: true }).detail(detail);
            let item = if f.usable { item.on_press(Msg::Open(Page::Join(f.ssid.clone()))) } else { item };
            item.key(&f.ssid)
        })
        .collect();
    for ssid in &remembered {
        items.push(list_item(ssid.clone()).icon(Icon::Wifi { on: true, connected: true }).detail("remembered: tap to forget").on_press(Msg::AskForget(ssid.clone())).key(("forget", ssid)));
    }
    parts.push(expand(scroll(column(items))).into());
    column(parts).spacing(theme::SPACE_S).into()
}

fn join_page(s: &State, ssid: &str) -> Element<Msg> {
    column([
        text("It's only remembered once it works.").into(),
        text_input(&s.input)
            .placeholder("Passphrase")
            .purpose(Purpose::Password)
            .secret(!s.show_passphrase)
            .on_change(Msg::Input)
            .on_submit(Msg::Join(ssid.to_owned()))
            .into(),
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
    let step = step_of(settings::get(&keys::LIGHT), max);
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
    }
    column([text("Brightness").into(), slider(step, LIGHT_STEPS).on_change(Msg::Light).into(), expand(rows(items)).into()]).spacing(theme::SPACE_M).into()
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

fn edit_page(s: &State, field: Field) -> Element<Msg> {
    column([
        text(field.explanation()).into(),
        text_input(&s.input).on_change(Msg::Input).on_submit(Msg::Save(field)).into(),
        button("Save").primary().on_press(Msg::Save(field)).into(),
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
    }
}
