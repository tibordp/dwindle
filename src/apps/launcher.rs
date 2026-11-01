//! The launcher: every other app, as a tile to open it with. The sheet's
//! home button comes back here.

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Track, button, column, grid, text};

use crate::{log, ui};

/// What this app is called, which it leaves out.
pub const NAME: &str = "launcher";

struct Launcher;

#[derive(Default)]
struct Apps {
    names: Vec<&'static str>,
}

#[derive(Clone)]
enum Msg {
    Open(&'static str),
    Opened,
}

/// "sketch" -> "Sketch".
fn title(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

impl Component for Launcher {
    type State = Apps;
    type Msg = Msg;
    type Out = ();

    fn mount(&self, apps: &mut Apps) -> Task<Msg> {
        apps.names = ui::names().into_iter().filter(|n| *n != NAME).collect();
        Task::none()
    }

    fn update(&self, _: &mut Apps, msg: Msg) -> Update<Msg, ()> {
        match msg {
            Msg::Open(name) => Update::task(Task::future(async move {
                if let Err(e) = ui::switch(name).await {
                    log!("launcher: {name}: {e}");
                }
                Msg::Opened
            })),
            Msg::Opened => Update::none(),
        }
    }

    fn view(&self, apps: &Apps) -> Element<Msg> {
        let tiles = apps.names.iter().map(|&name| button(title(name)).on_press(Msg::Open(name)).into());
        column([
            text("Apps").style(TextStyle::new(FontClass::Sans, theme::TITLE).bold()).into(),
            grid([Track::Fr(1), Track::Fr(1)], tiles).spacing(theme::SPACE_M).into(),
        ])
        .spacing(theme::SPACE_L)
        .padding(theme::SPACE_L)
        .into()
    }
}

pub fn root() -> Element<()> {
    component(Launcher)
}
