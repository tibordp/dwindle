//! The launcher: every other app, as a tile to open it with. The sheet's
//! home button comes back here.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Track, button, column, grid, text};

use crate::ui::Request;

/// What this app is called.
pub const NAME: &str = "launcher";

struct Launcher {
    /// The other apps.
    names: Vec<&'static str>,
}

/// "sketch" -> "Sketch".
fn title(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

impl Component for Launcher {
    type State = ();
    type Msg = Request;
    type Out = Request;

    fn update(&self, _: &mut (), request: Request) -> Update<Request, Request> {
        Update::emit(request)
    }

    fn view(&self, _: &()) -> Element<Request> {
        let tiles = self.names.iter().map(|&name| button(title(name)).on_press(Request::Open(name)).into());
        column([
            text("Apps").style(TextStyle::new(FontClass::Sans, theme::TITLE).bold()).into(),
            grid([Track::Fr(1), Track::Fr(1)], tiles).spacing(theme::SPACE_M).into(),
        ])
        .spacing(theme::SPACE_L)
        .padding(theme::SPACE_L)
        .into()
    }
}

pub fn root(names: Vec<&'static str>) -> Element<Request> {
    component(Launcher { names })
}
