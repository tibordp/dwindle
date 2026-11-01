//! A page that fingers draw on, up to ten at once.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::text::TextStyle;
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{column, expand, sketchpad, text};

struct Sketch;

impl Component for Sketch {
    type State = ();
    type Msg = ();
    type Out = ();

    fn update(&self, _: &mut (), _: ()) -> Update<(), ()> {
        Update::none()
    }

    fn view(&self, _: &()) -> Element<()> {
        column([
            text("draw with your fingers").style(TextStyle { grey: theme::MID, ..theme::body() }).into(),
            expand(sketchpad()).into(),
        ])
        .spacing(theme::SPACE_M)
        .padding(theme::SPACE_L)
        .into()
    }
}

pub fn root() -> Element<()> {
    component(Sketch)
}
