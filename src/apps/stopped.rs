//! The screen shown in place of an app that stopped by itself, or couldn't start, and why. It
//! waits to be asked to start it again, so an app that can't get going doesn't go round and
//! round: but for a kiosk's, which starts again by itself, and has no way home.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Align, button, column, expand, row, space, text};

use crate::ui::Request;

struct Stopped {
    label: &'static str,
    /// Why, if it never started.
    not_started: Option<String>,
    kiosk: bool,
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
            match &self.not_started {
                None => text(format!("{} stopped", self.label)),
                Some(_) => text(format!("{} couldn't start", self.label)),
            }
            .style(theme::title())
            .into(),
            text(match (&self.not_started, self.kiosk) {
                (Some(why), _) => why.clone(),
                (None, true) => format!("{} will start again in a moment.", self.label),
                (None, false) => format!("Unsaved changes in {} may have been lost.", self.label),
            })
            .into(),
            if self.kiosk {
                row([button("Reopen").on_press(Request::Reopen).into()])
            } else {
                row([button("Reopen").on_press(Request::Reopen).into(), button("Home").on_press(Request::Home).into()])
            }
            .spacing(theme::SPACE_M)
            .into(),
            expand(space(0, 0)).into(),
        ])
        .spacing(theme::SPACE_L)
        .padding(theme::SPACE_L)
        .align(Align::Center)
        .into()
    }
}

pub fn root(label: &'static str, not_started: Option<String>, kiosk: bool) -> Element<Request> {
    component(Stopped { label, not_started, kiosk })
}
