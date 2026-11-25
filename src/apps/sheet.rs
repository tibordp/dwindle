//! The system sheet, which a swipe down from the top edge opens over any
//! app: a status bar, the frontlight, buttons for home, Wi-Fi, Bluetooth on a
//! board that has it, settings and power, and the apps that are open. Holding
//! Wi-Fi or Bluetooth opens its page in Settings. Power offers its choices in a dialog
//! of its own, in a layer of its own, as the sheet is too short to hold one.
//!
//! The open apps are a row of tiles, five to a page, with arrows either side to turn
//! the pages. Tapping a tile brings its app to the front; holding one offers to close
//! the app, or to kill an app in a process of its own.
//!
//! These ask for the actions they can't take themselves, and [`crate::ui`] takes them.

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, Dialog, Icon, Track, app_tile, column, context_menu, dialog, expand, grid, icon_button, meter, on_long_press, row, rule, slider, space, text};

use super::settings::Shown;
use super::status::later;
#[cfg(feature = "bluetooth")]
use crate::bluetooth;
use crate::net::wifi::{self, Status};
use crate::power::{self, backlight};
use crate::sys::clock;
use crate::ui::{OpenApp, Request};
use crate::net;

/// How tall the sheet is with apps open, and with none.
pub const HEIGHT: i32 = 562;
const HEIGHT_ALONE: i32 = 323;
/// How many open apps a page has.
const PAGE: usize = 5;
/// How tall a page of open apps is: a small tile with a line under its name.
const TILE_HEIGHT: i32 = 189;
/// How wide the arrows either side of the open apps are.
const ARROW_WIDTH: i32 = 56;
/// How big the power dialog is.
pub const POWER_WIDTH: i32 = 860;
pub const POWER_HEIGHT: i32 = 800;

/// Steps of the frontlight, above off.
pub(super) const LIGHT_STEPS: u32 = 12;

/// The frontlight level for a step: the eye sees steps in the square root,
/// so low levels get the most steps.
pub(super) fn level_of(step: u32, max: u32) -> u32 {
    (max as u64 * (step * step) as u64 / (LIGHT_STEPS * LIGHT_STEPS) as u64) as u32
}

/// The step nearest a level.
pub(super) fn step_of(level: u32, max: u32) -> u32 {
    (0..=LIGHT_STEPS).min_by_key(|&s| level_of(s, max).abs_diff(level)).unwrap_or(0)
}

/// The open apps are the props: the sheet is shown again with others when they change.
struct Sheet {
    apps: Vec<OpenApp>,
}

#[derive(Default)]
struct Page {
    hostname: String,
    time: String,
    now: i64,
    battery: Option<(u32, bool)>,
    light: u32,
    max_light: u32,
    wifi: Option<Status>,
    /// Whether Bluetooth is on, on a board that has it.
    #[cfg(feature = "bluetooth")]
    bluetooth: Option<bool>,
    /// Which page of open apps is showing.
    page: usize,
}

impl Page {
    fn read(&mut self) {
        self.hostname = net::hostname();
        self.now = clock::now();
        let now = clock::local(self.now);
        self.time = format!("{:02}:{:02} {}", now.civil.hour, now.civil.minute, now.zone);
        self.battery = power::battery().ok().map(|b| (b.capacity, b.status == "Charging"));
        self.max_light = backlight::max().unwrap_or(4095);
        self.light = step_of(crate::power::light_preference(), self.max_light);
        self.wifi = Some(wifi::status());
        #[cfg(feature = "bluetooth")]
        {
            self.bluetooth = bluetooth::present().then(bluetooth::is_on);
        }
    }
}

#[derive(Clone)]
enum Msg {
    Look,
    /// Read again, without a timer of its own.
    #[cfg(feature = "bluetooth")]
    Read,
    Light(u32),
    Wifi(bool),
    #[cfg(feature = "bluetooth")]
    Bluetooth(bool),
    /// A page of Settings, from holding its button.
    Settings(Shown),
    Page(usize),
    Out(Request),
}

fn look() -> Task<Msg> {
    later("sheet", Msg::Look)
}

impl Component for Sheet {
    type State = Page;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, page: &mut Page) -> Task<Msg> {
        let next = look();
        page.read();
        next
    }

    fn update(&self, page: &mut Page, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                page.read();
                Update::task(next)
            }
            #[cfg(feature = "bluetooth")]
            Msg::Read => {
                page.read();
                Update::none()
            }
            Msg::Light(step) => {
                page.light = step;
                power::set_light(level_of(step, page.max_light));
                Update::none()
            }
            Msg::Wifi(on) => {
                wifi::set_enabled(on);
                Update::none()
            }
            // The button shows the change at once: bringing the controller up takes seconds,
            // and the sheet reads it again when it's done, or failed.
            #[cfg(feature = "bluetooth")]
            Msg::Bluetooth(on) => {
                page.bluetooth = Some(on);
                Update::task(set_bluetooth(on))
            }
            Msg::Settings(shown) => {
                super::settings::show(shown);
                Update::emit(Request::Open(super::SETTINGS))
            }
            Msg::Page(to) => {
                page.page = to;
                Update::none()
            }
            Msg::Out(request) => Update::emit(request),
        }
    }

    fn view(&self, page: &Page) -> Element<Msg> {
        // The layer shows only as much as [`height`] says, which ends with the rule.
        column([content(page, &self.apps), rule().strong().into()]).into()
    }
}

/// The sheet's contents, over its bottom edge.
fn content(page: &Page, apps: &[OpenApp]) -> Element<Msg> {
    let (on, connected) = match &page.wifi {
        None | Some(Status::Off) | Some(Status::Failed(_)) => (false, false),
        Some(Status::Connected { .. }) => (true, true),
        Some(_) => (true, false),
    };
    let mut status: Vec<Element<Msg>> = vec![
        text(&page.hostname).style(theme::body().bold()).into(),
        expand(space(0, 0)).into(),
        text(&page.time).into(),
        expand(space(0, 0)).into(),
    ];
    if let Some((percent, charging)) = page.battery {
        status.push(meter(percent, 88, 36).into());
        status.push(text(format!("{percent}%{}", if charging { " charging" } else { "" })).into());
    }
    let mut icons: Vec<Element<Msg>> = vec![
        icon_button(Icon::Home).on_press(Msg::Out(Request::Home)).into(),
        on_long_press(icon_button(Icon::Wifi { on, connected }).lit(on).on_press(Msg::Wifi(!on)), Msg::Settings(Shown::Wifi)).into(),
    ];
    #[cfg(feature = "bluetooth")]
    if let Some(on) = page.bluetooth {
        icons.push(on_long_press(icon_button(Icon::Bluetooth).lit(on).on_press(Msg::Bluetooth(!on)), Msg::Settings(Shown::Bluetooth)).into());
    }
    icons.push(icon_button(Icon::Gear).on_press(Msg::Out(Request::Open(super::SETTINGS))).into());
    icons.push(icon_button(Icon::Power).on_press(Msg::Out(Request::PowerMenu)).into());
    let columns = vec![Track::Fr(1); icons.len()];
    let mut items: Vec<Element<Msg>> = vec![
        row(status).spacing(theme::SPACE_M).into(),
        slider(page.light, LIGHT_STEPS).on_change(Msg::Light).into(),
        grid(columns, icons).spacing(theme::SPACE_M).into(),
    ];
    if !apps.is_empty() {
        items.push(rule().into());
        items.push(open_apps(page, apps));
    }
    column(items)
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .align(Align::Stretch)
    .into()
}

/// Bluetooth turned on or off, and the sheet told to read it again.
#[cfg(feature = "bluetooth")]
fn set_bluetooth(on: bool) -> Task<Msg> {
    Task::future(async move {
        match tokio::task::spawn_blocking(move || bluetooth::set_enabled(on)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => crate::log!("sheet: turning Bluetooth {}: {e}", if on { "on" } else { "off" }),
            Err(e) => crate::log!("sheet: turning Bluetooth {}: {e}", if on { "on" } else { "off" }),
        }
        Msg::Read
    })
}

/// A page of the open apps, with arrows to the pages before and after while there are
/// more than fit.
fn open_apps(page: &Page, apps: &[OpenApp]) -> Element<Msg> {
    let pages = apps.len().div_ceil(PAGE).max(1);
    // Closing apps can leave fewer pages than there were.
    let shown = page.page.min(pages - 1);
    let first = shown * PAGE;
    let tiles = (first..first + PAGE).map(|i| match apps.get(i) {
        Some(app) => tile(app, page.now),
        // The row is there only with an app in it, which keeps it as tall as a tile.
        None => space(0, 0).into(),
    });
    let arrow = |icon, to: Option<usize>| -> Element<Msg> {
        if pages == 1 {
            return space(ARROW_WIDTH, 0).into();
        }
        let arrow = icon_button(icon).bare().wide(ARROW_WIDTH).tall(TILE_HEIGHT).enabled(to.is_some());
        match to {
            Some(to) => arrow.on_press(Msg::Page(to)).into(),
            None => arrow.into(),
        }
    };
    row([
        arrow(Icon::Back, shown.checked_sub(1)),
        expand(grid([Track::Fr(1); PAGE], tiles).spacing(theme::SPACE_XS)).into(),
        arrow(Icon::Forward, (shown + 1 < pages).then_some(shown + 1)),
    ])
    .align(Align::Center)
    .into()
}

/// An open app's tile, saying when the app was last in front. Holding the tile offers to
/// close the app, and to kill the app's process if it has one of its own.
fn tile(app: &OpenApp, now: i64) -> Element<Msg> {
    let when = if app.front { "in front".to_owned() } else { last_used(app.used, now, clock::zone_at(now).0 as i64) };
    let tile = app_tile(app.icon, app.label).small().detail(when).on_press(Msg::Out(Request::Open(app.name)));
    let mut menu = context_menu(tile);
    menu = menu.item(format!("Close {}", app.label), Msg::Out(Request::Close(app.name)));
    if app.kills {
        menu = menu.item(format!("Kill {}", app.label), Msg::Out(Request::Kill(app.name)));
    }
    menu.into()
}

/// When something was last used, as short as it can be said: the time on the same day,
/// "yesterday", the day of the week within a week, and otherwise the date. `offset` is
/// the time zone's, in seconds.
fn last_used(at: i64, now: i64, offset: i64) -> String {
    let day = |t: i64| (t + offset).div_euclid(86400);
    let civil = clock::Civil::from_unix(at + offset);
    match day(now) - day(at) {
        ..=0 => format!("{:02}:{:02}", civil.hour, civil.minute),
        1 => "yesterday".to_owned(),
        2..=6 => civil.weekday().to_owned(),
        _ => format!("{} {}", civil.day, &civil.month_name()[..3]),
    }
}

/// How tall the sheet is with `apps` open: with none, there's no row for them.
pub fn height(apps: &[OpenApp]) -> i32 {
    if apps.is_empty() { HEIGHT_ALONE } else { HEIGHT }
}

/// The sheet, read afresh each time `opened` changes, showing `apps`.
pub fn root(opened: u64, apps: &[OpenApp]) -> Element<Request> {
    component(Sheet { apps: apps.to_vec() }).key(opened)
}

/// The power button's choices.
pub fn power_menu() -> Element<Request> {
    power_dialog().into()
}

fn power_dialog() -> Dialog<Request> {
    dialog("Lock the screen, restart the Dwindle, or turn it off.")
        .title("Power")
        .button("Lock screen", Request::Lock)
        .button("Reboot", Request::Reboot)
        .button("Power off", Request::PowerOff)
        .button("Reboot to recovery", Request::Recovery)
        .primary("Cancel", Request::CancelPower)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;
    use dwindle_ui::widgets::modal;

    use super::*;

    #[test]
    fn the_power_dialog_fits_its_layer() {
        // Drawn with room to spare, it's as tall as it wants to be.
        let (w, h) = (1072, 1448);
        let mut ui: Ui<Request> = Ui::new(modal(space(0, 0), Some(power_dialog())).into(), w, h);
        ui.render();
        let frame = ui.frame();
        let inked: Vec<i32> = (0..h).filter(|&y| (0..w).any(|x| frame.get(x, y) < 128)).collect();
        // The box, and the paper margin around it on both sides.
        let wants = inked.last().unwrap() - inked.first().unwrap() + 1 + 2 * theme::SPACE_S;
        assert!((wants..wants + theme::SPACE_S).contains(&POWER_HEIGHT), "it wants {wants}");
    }

    /// How many rows down `root` inks, laid out with room to spare.
    fn inked_height<M: 'static>(root: Element<M>) -> i32 {
        let (w, h) = (1072, 1448);
        let mut ui: Ui<M> = Ui::new(root, w, h);
        ui.render();
        let frame = ui.frame();
        (0..h).rev().find(|&y| (0..w).any(|x| frame.get(x, y) < 128)).unwrap() + 1
    }

    fn app(name: &'static str, front: bool) -> OpenApp {
        OpenApp { name, label: "Terminal", icon: Icon::Terminal, front, used: 0, kills: true }
    }

    #[test]
    fn the_sheet_is_as_tall_as_it_says_with_apps_open_and_without() {
        let apps: Vec<OpenApp> = (0..7).map(|i| app(["a", "b", "c", "d", "e", "f", "g"][i], i == 0)).collect();
        #[allow(unused_mut)]
        let mut pages = vec![Page { hostname: "dwindle".into(), time: "14:33 CET".into(), battery: Some((76, true)), ..Page::default() }];
        // With Bluetooth's button too, five to the row.
        #[cfg(feature = "bluetooth")]
        pages.push(Page { bluetooth: Some(true), ..Page { hostname: "dwindle".into(), time: "14:33 CET".into(), battery: Some((76, true)), ..Page::default() } });
        for page in &pages {
            for apps in [&apps[..], &[]] {
                let wants = inked_height(column([content(page, apps), rule().strong().into()]).into());
                assert_eq!(wants, height(apps), "with {} apps", apps.len());
            }
        }
        assert_eq!(HEIGHT, height(&apps));
    }

    #[test]
    fn the_arrows_are_as_tall_as_a_tile() {
        // Filled in, a tile inks all of itself.
        let tile: Element<()> = column([app_tile(Icon::Terminal, "Terminal").small().primary().detail("13:58").into()]).into();
        assert_eq!(inked_height(tile), TILE_HEIGHT);
    }

    #[test]
    fn when_an_app_was_last_used_says_as_little_as_it_can() {
        // Wednesday 11 November 2026, 14:33 UTC, and an hour ahead.
        let now = 1_794_407_580;
        let hour = 3600;
        assert_eq!(last_used(now - 2 * hour, now, 0), "12:33");
        assert_eq!(last_used(now - 2 * hour, now, hour), "13:33");
        assert_eq!(last_used(now - 15 * hour, now, 0), "yesterday");
        // Half past eleven the night before is already today an hour ahead.
        let late = now - 15 * hour - 3 * 60;
        assert_eq!(last_used(late, now, 0), "yesterday");
        assert_eq!(last_used(late, now, hour), "00:30");
        assert_eq!(last_used(now - 3 * 24 * hour, now, 0), "Sunday");
        assert_eq!(last_used(now - 7 * 24 * hour, now, 0), "4 Nov");
    }

    #[test]
    fn light_steps_start_at_off_and_end_at_full() {
        assert_eq!(level_of(0, 4095), 0);
        assert_eq!(level_of(LIGHT_STEPS, 4095), 4095);
    }

    #[test]
    fn a_level_comes_back_to_its_step_and_the_default_is_about_the_middle() {
        for step in 0..=LIGHT_STEPS {
            assert_eq!(step_of(level_of(step, 4095), 4095), step);
        }
        assert_eq!(step_of(1024, 4095), 6);
        assert_eq!(step_of(0, 4095), 0);
    }
}
