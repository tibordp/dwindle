//! What's shown in place of an app that stopped by itself. It waits to be asked to start
//! it again, so an app that can't get going doesn't go round and round.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, button, column, expand, row, space, text};

use crate::ui::Request;

struct Stopped {
    label: &'static str,
}

impl Component for Stopped {
    type State = ();
    type Msg = Request;
    type Out = Request;

    fn update(&self, _: &mut (), request: Request) -> Update<Request, Request> {
        Update::emit(request)
    }

    fn view(&self, _: &()) -> Element<Request> {
        column([
            expand(space(0, 0)).into(),
            text(format!("{} stopped", self.label)).style(theme::title()).into(),
            text("Anything it hadn't saved is gone.").into(),
            row([button("Reopen").on_press(Request::Reopen).into(), button("Home").on_press(Request::Home).into()]).spacing(theme::SPACE_M).into(),
            expand(space(0, 0)).into(),
        ])
        .spacing(theme::SPACE_L)
        .padding(theme::SPACE_L)
        .align(Align::Center)
        .into()
    }
}

pub fn root(label: &'static str) -> Element<Request> {
    component(Stopped { label })
}
