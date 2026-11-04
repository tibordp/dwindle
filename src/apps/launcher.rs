//! The launcher: a clock over every other app, as tiles to open them with. The
//! sheet's home button comes back here.

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Icon, Track, app_tile, column, expand, grid, scroll, text};

use super::status::later;
use crate::sys::clock;
use crate::ui::Request;

/// What this app is called.
pub const NAME: &str = "launcher";
const COLUMNS: usize = 4;
const CLOCK: f32 = 140.0;

struct Launcher {
    /// The other apps: what they're called, what to show and what to show it as.
    apps: Vec<(&'static str, &'static str, Icon)>,
}

#[derive(Default)]
struct Clock {
    time: String,
    date: String,
}

impl Clock {
    fn read(&mut self) {
        let now = clock::local(clock::now()).civil;
        self.time = format!("{:02}:{:02}", now.hour, now.minute);
        self.date = format!("{} {} {}", now.weekday(), now.day, now.month_name());
    }
}

#[derive(Clone)]
enum Msg {
    Look,
    Open(&'static str),
}

fn look() -> Task<Msg> {
    later("launcher", Msg::Look)
}

impl Component for Launcher {
    type State = Clock;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, clock: &mut Clock) -> Task<Msg> {
        let next = look();
        clock.read();
        next
    }

    fn phase(&self, clock: &mut Clock, phase: Phase) -> Update<Msg, Request> {
        if matches!(phase, Phase::Shown | Phase::Waking) {
            clock.read();
        }
        Update::none()
    }

    fn update(&self, clock: &mut Clock, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                clock.read();
                Update::task(next)
            }
            Msg::Open(name) => Update::emit(Request::Open(name)),
        }
    }

    fn view(&self, clock: &Clock) -> Element<Msg> {
        let tiles = self.apps.iter().map(|&(name, label, icon)| app_tile(icon, label).on_press(Msg::Open(name)).into());
        column([
            column([
                text(&clock.time).style(TextStyle::new(FontClass::Sans, CLOCK).bold()).into(),
                text(&clock.date).into(),
            ])
            .spacing(theme::SPACE_XS)
            .padding(theme::SPACE_L)
            .into(),
            expand(scroll(column([grid([Track::Fr(1); COLUMNS], tiles).spacing(theme::SPACE_S).into()]).padding(theme::SPACE_M))).into(),
        ])
        .into()
    }
}

pub fn root(apps: Vec<(&'static str, &'static str, Icon)>) -> Element<Request> {
    component(Launcher { apps })
}
