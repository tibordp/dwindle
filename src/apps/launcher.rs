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
    /// The other apps.
    apps: Vec<(&'static str, Icon)>,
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
    Task::future(async {
        later("launcher").await;
        Msg::Look
    })
}

/// "sketch" -> "Sketch".
fn title(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

impl Component for Launcher {
    type State = Clock;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, clock: &mut Clock) -> Task<Msg> {
        clock.read();
        look()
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
                clock.read();
                Update::task(look())
            }
            Msg::Open(name) => Update::emit(Request::Open(name)),
        }
    }

    fn view(&self, clock: &Clock) -> Element<Msg> {
        let tiles = self.apps.iter().map(|&(name, icon)| app_tile(icon, title(name)).on_press(Msg::Open(name)).into());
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

pub fn root(apps: Vec<(&'static str, Icon)>) -> Element<Request> {
    component(Launcher { apps })
}
