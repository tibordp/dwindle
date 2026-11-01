//! Every widget, to try how they feel: buttons, checkboxes, text fields for
//! each keyboard layout, a grid, rich text, a long list in a scroll
//! container, and a field at the bottom that the keyboard would cover.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::input::Purpose;
use dwindle_ui::text::Span;
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Track, button, checkbox, column, expand, grid, list_item, rich, row, rule, scroll, text, text_input};

struct Widgets;

#[derive(Default)]
struct State {
    presses: u32,
    ticked: bool,
    note: String,
    email: String,
    secret: String,
    pin: String,
    bottom: String,
    last: Option<String>,
}

#[derive(Clone)]
enum Msg {
    Press,
    Reset,
    Tick(bool),
    Note(String),
    Email(String),
    Secret(String),
    Pin(String),
    Bottom(String),
    Picked(String),
}

impl Component for Widgets {
    type State = State;
    type Msg = Msg;
    type Out = ();

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, ()> {
        match msg {
            Msg::Press => s.presses += 1,
            Msg::Reset => s.presses = 0,
            Msg::Tick(t) => s.ticked = t,
            Msg::Note(n) => s.note = n,
            Msg::Email(e) => s.email = e,
            Msg::Secret(p) => s.secret = p,
            Msg::Pin(p) => s.pin = p,
            Msg::Bottom(b) => s.bottom = b,
            Msg::Picked(p) => s.last = Some(p),
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let body = theme::body();
        let cells = (1..=6).map(|i| button(format!("{i}")).on_press(Msg::Picked(format!("cell {i}"))).into());
        let items = (1..=60).map(|i| {
            list_item(format!("Item {i}"))
                .detail(if i % 3 == 0 { "with a detail line" } else { "tap to pick" })
                .on_press(Msg::Picked(format!("item {i}")))
                .key(i)
        });
        let list = scroll(column(items));
        column([
            text("Widgets").style(theme::title()).into(),
            rich([
                Span::new("Presses show ", body),
                Span::new("at once", body.bold()),
                Span::new(", or a moment late inside the list, in case you're ", body),
                Span::new("scrolling", body.italic()),
                Span::new(".", body),
            ])
            .into(),
            row([
                button("Press").primary().on_press(Msg::Press).into(),
                button("Reset").on_press(Msg::Reset).enabled(s.presses > 0).into(),
                button("Disabled").enabled(false).on_press(Msg::Press).into(),
            ])
            .spacing(theme::SPACE_M)
            .into(),
            text(format!("Pressed {} times", s.presses)).into(),
            checkbox("A checkbox", s.ticked).on_toggle(Msg::Tick).into(),
            text_input(&s.note).placeholder("A text field").on_change(Msg::Note).into(),
            grid(
                [Track::Fr(2), Track::Fr(2), Track::Fr(1)],
                [
                    text_input(&s.email).placeholder("Email").purpose(Purpose::Email).on_change(Msg::Email).into(),
                    text_input(&s.secret).placeholder("Password").secret(true).on_change(Msg::Secret).into(),
                    text_input(&s.pin).placeholder("PIN").purpose(Purpose::Pin).on_change(Msg::Pin).into(),
                ],
            )
            .spacing(theme::SPACE_S)
            .into(),
            grid([Track::Fr(1), Track::Fr(1), Track::Fr(1)], cells).spacing(theme::SPACE_S).into(),
            text(match &s.last {
                Some(p) => format!("Picked {p}"),
                None => "Pick something below".to_owned(),
            })
            .into(),
            rule().into(),
            expand(list).into(),
            text_input(&s.bottom).placeholder("At the bottom: the app moves up").on_change(Msg::Bottom).into(),
        ])
        .spacing(theme::SPACE_S)
        .padding(theme::SPACE_L)
        .align(Align::Stretch)
        .into()
    }
}

pub fn root() -> Element<()> {
    component(Widgets)
}
