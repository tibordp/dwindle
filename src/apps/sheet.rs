//! The system sheet, which a swipe down from the top edge opens over any
//! app: a status bar, the frontlight, and buttons for home, Wi-Fi, settings
//! and power. Power offers its choices in a dialog of its own, in a layer of
//! its own, as the sheet is too short to hold one.
//!
//! These publish what they can't do themselves, and [`crate::ui`] does it.

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, Dialog, Icon, Track, column, dialog, expand, grid, icon_button, meter, row, rule, slider, space, text};

use super::status::later;
use crate::net::wifi::{self, Status};
use crate::power::{self, backlight};
use crate::settings::{self, keys};
use crate::sys::clock;
use crate::net;

/// How tall the sheet is.
pub const HEIGHT: i32 = 328;
/// How big the power dialog is.
pub const POWER_WIDTH: i32 = 860;
pub const POWER_HEIGHT: i32 = 656;

/// Steps of the frontlight, above off.
pub(super) const LIGHT_STEPS: u32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Home,
    Settings,
    PowerMenu,
    CancelPower,
    /// Arm, and reboot into dwindle.
    Reboot,
    /// Arm, and power off.
    PowerOff,
    /// Reboot without arming, which comes up in stock.
    Recovery,
}

/// The frontlight level for a step: the eye sees steps in the square root,
/// so low levels get the most steps.
pub(super) fn level_of(step: u32, max: u32) -> u32 {
    (max as u64 * (step * step) as u64 / (LIGHT_STEPS * LIGHT_STEPS) as u64) as u32
}

/// The step nearest a level.
pub(super) fn step_of(level: u32, max: u32) -> u32 {
    (0..=LIGHT_STEPS).min_by_key(|&s| level_of(s, max).abs_diff(level)).unwrap_or(0)
}

struct Sheet;

#[derive(Default)]
struct Page {
    hostname: String,
    time: String,
    battery: Option<(u32, bool)>,
    light: u32,
    max_light: u32,
    wifi: Option<Status>,
}

impl Page {
    fn read(&mut self) {
        self.hostname = net::hostname();
        let now = clock::local(clock::now());
        self.time = format!("{:02}:{:02} {}", now.civil.hour, now.civil.minute, now.zone);
        self.battery = power::battery().ok().map(|b| (b.capacity, b.status == "Charging"));
        self.max_light = backlight::max().unwrap_or(4095);
        self.light = step_of(settings::get(&keys::LIGHT), self.max_light);
        self.wifi = Some(wifi::status());
    }
}

#[derive(Clone)]
enum Msg {
    Look,
    Light(u32),
    Wifi(bool),
    Out(Action),
}

fn look() -> Task<Msg> {
    Task::future(async {
        later("sheet").await;
        Msg::Look
    })
}

impl Component for Sheet {
    type State = Page;
    type Msg = Msg;
    type Out = Action;

    fn mount(&self, page: &mut Page) -> Task<Msg> {
        page.read();
        look()
    }

    fn update(&self, page: &mut Page, msg: Msg) -> Update<Msg, Action> {
        match msg {
            Msg::Look => {
                page.read();
                Update::task(look())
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
            Msg::Out(action) => Update::emit(action),
        }
    }

    fn view(&self, page: &Page) -> Element<Msg> {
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
        let icons = [
            icon_button(Icon::Home).on_press(Msg::Out(Action::Home)).into(),
            icon_button(Icon::Wifi { on, connected }).lit(on).on_press(Msg::Wifi(!on)).into(),
            icon_button(Icon::Gear).on_press(Msg::Out(Action::Settings)).into(),
            icon_button(Icon::Power).on_press(Msg::Out(Action::PowerMenu)).into(),
        ];
        column([
            expand(
                column([
                    row(status).spacing(theme::SPACE_M).into(),
                    slider(page.light, LIGHT_STEPS).on_change(Msg::Light).into(),
                    grid([Track::Fr(1), Track::Fr(1), Track::Fr(1), Track::Fr(1)], icons).spacing(theme::SPACE_M).into(),
                ])
                .spacing(theme::SPACE_M)
                .padding(theme::SPACE_M)
                .align(Align::Stretch),
            )
            .into(),
            rule().strong().into(),
        ])
        .into()
    }
}

/// The sheet, read afresh each time `opened` changes.
pub fn root(opened: u64) -> Element<Action> {
    component(Sheet).key(opened)
}

/// The power button's choices.
pub fn power_menu() -> Element<Action> {
    power_dialog().into()
}

fn power_dialog() -> Dialog<Action> {
    dialog("Restart the Kindle, or turn it off.")
        .title("Power")
        .button("Reboot", Action::Reboot)
        .button("Power off", Action::PowerOff)
        .button("Reboot to recovery", Action::Recovery)
        .primary("Cancel", Action::CancelPower)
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
        let mut ui: Ui<Action> = Ui::new(modal(space(0, 0), Some(power_dialog())).into(), w, h);
        ui.render();
        let frame = ui.frame();
        let inked: Vec<i32> = (0..h).filter(|&y| (0..w).any(|x| frame.get(x, y) < 128)).collect();
        // The box, and the paper margin around it on both sides.
        let wants = inked.last().unwrap() - inked.first().unwrap() + 1 + 2 * theme::SPACE_S;
        assert!((wants..wants + theme::SPACE_S).contains(&POWER_HEIGHT), "it wants {wants}");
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
