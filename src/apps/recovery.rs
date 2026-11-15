//! Recovery's first screen: how to get in, where it is on the network, tiles for the
//! actions on offer, and the log. Everything's a fixed size, so that a change redraws no
//! more than itself.

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, Dialog, Icon, Track, app_tile, column, dialog, expand, grid, icon_button, modal, panel, row, rule, tail, text};

use super::SETTINGS;
use super::settings::{EJECT_FIRST, usb_title};
use super::status::{later, recent_log};
use crate::admin::ssh;
use crate::net::{self, wifi};
use crate::sys::{self, clock};
use crate::ui::Request;
use crate::{power, usb};

/// The app that opens on the Wi-Fi page.
pub const WIFI: &str = "wifi";

const PASSWORD_SIZE: f32 = 84.0;
const ADDRESS_SIZE: f32 = 36.0;
const LOG_SIZE: f32 = 26.0;
const NO_ADDRESS: &str = "no address";

struct Recovery;

#[derive(Default)]
struct Page {
    clock: String,
    battery: String,
    usb_address: String,
    usb_state: String,
    wifi_address: String,
    wifi_state: String,
    wifi_short: &'static str,
    wifi_on: bool,
    wifi_connected: bool,
    mode: Option<usb::Mode>,
    log: Vec<String>,
    asking: Option<Asking>,
    /// Where the build running now was booted from, when that isn't the recovery slot: a build
    /// that can replace recovery. Known at mount, so that the Replace recovery tile is there or
    /// not for the whole boot.
    candidate: Option<String>,
    /// Whether the recovery slot holds this build.
    is_recovery: bool,
    replace_error: String,
}

impl Page {
    fn read(&mut self) {
        let now = clock::local(clock::now());
        self.clock = format!("{:02}:{:02}", now.civil.hour, now.civil.minute);
        self.battery = power::battery().map_or(String::new(), |b| format!("{}%", b.capacity));
        let mode = usb::mode();
        self.mode = Some(mode);
        if mode == usb::Mode::Network {
            self.usb_address = net::KINDLE_IP.to_string();
            self.usb_state = if net::usb_connected() { "connected" } else { "not connected" }.to_owned();
        } else {
            self.usb_address = NO_ADDRESS.to_owned();
            self.usb_state = usb_title(mode).to_owned();
        }
        let status = wifi::status();
        self.wifi_on = status != wifi::Status::Off;
        self.wifi_connected = matches!(status, wifi::Status::Connected { .. });
        self.wifi_address = NO_ADDRESS.to_owned();
        (self.wifi_state, self.wifi_short) = match status {
            wifi::Status::Off => ("off".to_owned(), "Off"),
            wifi::Status::Failed(_) => ("failed".to_owned(), "Failed"),
            wifi::Status::Idle => ("no network".to_owned(), "No network"),
            wifi::Status::Searching(ssid) => (ssid, "Looking"),
            wifi::Status::Connecting(ssid) => (ssid, "Joining"),
            wifi::Status::Connected { ssid, ip, .. } => {
                self.wifi_address = ip.to_string();
                (ssid, "Connected")
            }
        };
        self.log = recent_log();
        if self.candidate.is_some() {
            self.is_recovery = sys::is_recovery();
        }
    }
}

#[derive(Clone, Copy)]
enum Asking {
    Boot,
    Restart,
    PowerOff,
    Usb,
    Eject(usb::Mode),
    Problem,
    Replace,
    Replaced,
    ReplaceFailed,
    AlreadyRecovery,
}

#[derive(Clone)]
enum Msg {
    Look,
    Ask(Asking),
    Dismiss,
    Do(Request),
    PickUsb(usb::Mode),
    SetUsb(usb::Mode),
    SetUsbDone(Result<(), String>),
    PickReplace,
    Replace,
    ReplaceDone(Result<(), String>),
    /// A random SSH password in place of the one there is.
    NewPassword,
}

fn look() -> Task<Msg> {
    later("recovery", Msg::Look)
}

impl Component for Recovery {
    type State = Page;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, page: &mut Page) -> Task<Msg> {
        let next = look();
        page.candidate = sys::started_from().map(|path| path.display().to_string());
        page.read();
        next
    }

    fn update(&self, page: &mut Page, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                page.read();
                return Update::task(next);
            }
            Msg::Ask(what) => page.asking = Some(what),
            Msg::NewPassword => {
                ssh::new_password();
            }
            Msg::Dismiss => page.asking = None,
            Msg::Do(request) => {
                page.asking = None;
                return Update::emit(request);
            }
            Msg::PickUsb(mode) => {
                if usb::drive_in_use() && mode != usb::Mode::Drive {
                    page.asking = Some(Asking::Eject(mode));
                } else {
                    return self.update(page, Msg::SetUsb(mode));
                }
            }
            Msg::SetUsb(mode) => {
                page.asking = None;
                return Update::task(Task::future(async move {
                    let set = tokio::task::spawn_blocking(move || usb::choose(mode)).await;
                    Msg::SetUsbDone(match set {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    })
                }));
            }
            Msg::SetUsbDone(result) => {
                if let Err(e) = result {
                    crate::log!("recovery: usb: {e}");
                    page.asking = Some(Asking::Problem);
                }
                page.read();
            }
            Msg::PickReplace => page.asking = Some(if page.is_recovery { Asking::AlreadyRecovery } else { Asking::Replace }),
            Msg::Replace => {
                page.asking = None;
                return Update::task(Task::future(async move {
                    let done = tokio::task::spawn_blocking(sys::become_recovery).await;
                    Msg::ReplaceDone(match done {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    })
                }));
            }
            Msg::ReplaceDone(result) => {
                page.asking = Some(match result {
                    Ok(()) => {
                        crate::log!("recovery: {} is now {}", sys::RECOVERY, page.candidate.as_deref().unwrap_or("?"));
                        Asking::Replaced
                    }
                    Err(e) => {
                        crate::log!("recovery: replacing {}: {e}", sys::RECOVERY);
                        page.replace_error = e;
                        Asking::ReplaceFailed
                    }
                });
                page.read();
            }
        }
        Update::none()
    }

    fn view(&self, page: &Page) -> Element<Msg> {
        let log = TextStyle { grey: theme::DARK, ..TextStyle::new(FontClass::Mono, LOG_SIZE) };
        let content = column([
            row([
                expand(text("RECOVERY").style(theme::title())).into(),
                text(format!("{}  {}", page.clock, page.battery)).style(quiet()).into(),
            ])
            .into(),
            getting_in(),
            address("USB", &page.usb_address, &page.usb_state),
            rule().into(),
            address("Wi-Fi", &page.wifi_address, &page.wifi_state),
            rule().into(),
            tiles(page),
            rule().strong().into(),
            expand(tail(page.log.clone(), log).selectable()).into(),
        ])
        .spacing(theme::SPACE_S)
        .padding(theme::SPACE_L)
        .align(Align::Stretch);
        modal(content, page.asking.map(|what| asking(what, page))).into()
    }
}

fn quiet() -> TextStyle {
    TextStyle { grey: theme::DARK, ..theme::small() }
}

/// White on black, as the text someone's come to this screen to read, and beside it, a button
/// for a random password in place of the one shown.
fn getting_in() -> Element<Msg> {
    let on_ink = |style: TextStyle| TextStyle { grey: theme::PAPER, ..style };
    let card = panel(
        column([
            text("Password").style(TextStyle { grey: theme::LIGHT, ..theme::small() }).into(),
            text(ssh::password()).style(on_ink(TextStyle::new(FontClass::Mono, PASSWORD_SIZE).bold())).lines(1).into(),
            text(format!("ssh root@{}.local", net::hostname())).style(on_ink(TextStyle::new(FontClass::Mono, theme::SMALL))).lines(1).into(),
        ])
        .spacing(theme::SPACE_XS)
        .padding(theme::SPACE_M)
        .align(Align::Stretch),
    );
    row([expand(card).into(), icon_button(Icon::Restart).on_press(Msg::NewPassword).into()]).spacing(theme::SPACE_M).align(Align::Center).into()
}

/// A row of the table of where it is on the network.
fn address(name: &str, address: &str, state: &str) -> Element<Msg> {
    grid(
        [Track::Fixed(140), Track::Fr(5), Track::Fr(4)],
        [
            text(name.to_owned()).style(quiet()).lines(1).into(),
            text(address.to_owned()).style(TextStyle::new(FontClass::Mono, ADDRESS_SIZE)).lines(1).into(),
            text(state.to_owned()).style(quiet()).lines(1).into(),
        ],
    )
    .into()
}

/// Booted from another slot, `Replace recovery` takes the place of `USB`, which Settings has too.
fn tiles(page: &Page) -> Element<Msg> {
    let fourth = match &page.candidate {
        Some(path) => {
            let name = path.rsplit('/').next().unwrap_or(path);
            let detail = if page.is_recovery { "done".to_owned() } else { format!("with {name}") };
            app_tile(Icon::Check, "Replace recovery").detail(detail).boxed().on_press(Msg::PickReplace).into()
        }
        None => app_tile(Icon::Usb, "USB").detail(page.mode.map_or("", usb_title)).boxed().on_press(Msg::Ask(Asking::Usb)).into(),
    };
    grid(
        [Track::Fr(1); 3],
        [
            app_tile(Icon::Play, "Boot dwindle").detail("arm and reboot").boxed().primary().on_press(Msg::Ask(Asking::Boot)).into(),
            app_tile(Icon::Restart, "Restart recovery").detail("reboot, not armed").boxed().on_press(Msg::Ask(Asking::Restart)).into(),
            app_tile(Icon::Power, "Power off").detail("dwindle next").boxed().on_press(Msg::Ask(Asking::PowerOff)).into(),
            fourth,
            app_tile(Icon::Wifi { on: page.wifi_on, connected: page.wifi_connected }, "Wi-Fi").detail(page.wifi_short).boxed().on_press(Msg::Do(Request::Open(WIFI))).into(),
            app_tile(Icon::Gear, "Settings").detail("everything else").boxed().on_press(Msg::Do(Request::Open(SETTINGS))).into(),
        ],
    )
    .spacing(theme::SPACE_S)
    .into()
}

fn asking(what: Asking, page: &Page) -> Dialog<Msg> {
    let candidate = page.candidate.as_deref().unwrap_or("");
    let recovery = sys::RECOVERY;
    match what {
        Asking::Boot => dialog("The Dwindle will restart, out of recovery and into dwindle.").title("Boot dwindle?").button("Stay", Msg::Dismiss).primary("Boot", Msg::Do(Request::Reboot)),
        Asking::Restart => dialog("The Dwindle will restart into recovery again.").title("Restart recovery?").button("Stay", Msg::Dismiss).primary("Restart", Msg::Do(Request::Recovery)),
        Asking::PowerOff => dialog("The power button turns the Dwindle back on, into dwindle.").title("Power off?").button("Stay", Msg::Dismiss).primary("Power off", Msg::Do(Request::PowerOff)),
        Asking::Usb => dialog("Choose how a computer sees the USB port.")
            .title("USB")
            .button(usb_title(usb::Mode::Network), Msg::PickUsb(usb::Mode::Network))
            .button(usb_title(usb::Mode::Drive), Msg::PickUsb(usb::Mode::Drive))
            .button(usb_title(usb::Mode::Serial), Msg::PickUsb(usb::Mode::Serial))
            .button(usb_title(usb::Mode::Charge), Msg::PickUsb(usb::Mode::Charge))
            .primary("Cancel", Msg::Dismiss),
        Asking::Eject(mode) => dialog(EJECT_FIRST).title("Stop the USB drive?").button("Wait", Msg::Dismiss).primary("Stop", Msg::SetUsb(mode)),
        Asking::Problem => dialog("Couldn't change USB. See the log for why.").primary("OK", Msg::Dismiss),
        Asking::Replace => dialog(format!("{recovery} will become {candidate}, the build running now. The current recovery will be kept as {recovery}.prev."))
            .title("Replace recovery?")
            .button("Cancel", Msg::Dismiss)
            .primary("Replace", Msg::Replace),
        Asking::Replaced => dialog(format!("{recovery} is {candidate}, the build running now. The previous recovery is kept as {recovery}.prev."))
            .title("Recovery replaced")
            .primary("OK", Msg::Dismiss),
        Asking::ReplaceFailed => dialog(page.replace_error.clone()).title("Couldn't replace recovery").primary("OK", Msg::Dismiss),
        Asking::AlreadyRecovery => dialog(format!("{recovery} is already {candidate}, the build running now.")).title("Recovery is this build").primary("OK", Msg::Dismiss),
    }
}

pub fn root() -> Element<Request> {
    component(Recovery)
}
