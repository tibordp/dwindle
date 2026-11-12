//! Every widget, to try how they feel: buttons, checkboxes, text fields for
//! each keyboard layout, dialogs, a grid, rich text, a long list in a scroll
//! container with a context menu on each item, and a field at the bottom that the
//! keyboard would cover.

use std::fs::File;
use std::sync::Arc;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::input::Purpose;
use dwindle_ui::text::Span;
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Dialog, Track, button, checkbox, column, context_menu, dialog, expand, facts, grid, list_item, modal, rich, row, rule, scroll, tabs, text, text_input};

use dwindle_api::system::Request;

struct Widgets;

#[derive(Default)]
struct State {
    presses: u32,
    tab: usize,
    ticked: bool,
    note: String,
    email: String,
    secret: String,
    pin: String,
    bottom: String,
    last: Option<String>,
    given: Option<Arc<File>>,
    asking: Option<Asking>,
}

/// The dialogs to try.
#[derive(Clone, Copy)]
enum Asking {
    Confirm,
    Notice,
    Options,
}

fn asking(which: Asking) -> Dialog<Msg> {
    let answer = |a: &str| Msg::Answered(a.to_owned());
    match which {
        Asking::Confirm => dialog("Everything typed into the fields above will be forgotten.")
            .title("Forget the typed text?")
            .button("Keep", answer("kept"))
            .primary("Forget", Msg::Forget),
        Asking::Notice => dialog("A dialog needs no title, and may have just the one button.").primary("OK", answer("OK")),
        Asking::Options => dialog("Labels too wide to sit side by side stack up instead.")
            .title("Restart")
            .button("Reboot", answer("reboot"))
            .button("Power off", answer("power off"))
            .button("Reboot to recovery", answer("recovery"))
            .primary("Cancel", answer("cancel")),
    }
}

#[derive(Clone)]
enum Msg {
    Ask(Asking),
    Answered(String),
    Forget,
    Press,
    Reset,
    Tab(usize),
    Crash,
    Given(String, Arc<File>),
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
    type Out = Request;

    fn mount(&self, _: &mut State) -> Task<Msg> {
        given()
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Ask(which) => s.asking = Some(which),
            Msg::Answered(a) => {
                s.asking = None;
                s.last = Some(a);
            }
            Msg::Forget => {
                *s = State { presses: s.presses, ticked: s.ticked, last: Some("forgotten".to_owned()), ..State::default() };
            }
            Msg::Press => s.presses += 1,
            Msg::Reset => s.presses = 0,
            Msg::Tab(tab) => s.tab = tab,
            Msg::Crash => panic!("the Widgets app was asked to crash"),
            Msg::Given(name, file) => {
                s.last = Some(format!("{name} from another app"));
                s.given = Some(file);
                return Update::task(given());
            }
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
            let item = list_item(format!("Item {i}"))
                .detail(if i % 3 == 0 { "with a detail line" } else { "tap to pick, hold for a menu" })
                .on_press(Msg::Picked(format!("item {i}")));
            context_menu(item)
                .item("Open", Msg::Picked(format!("open on item {i}")))
                .item("Rename", Msg::Picked(format!("rename on item {i}")))
                .item("Delete", Msg::Picked(format!("delete on item {i}")))
                .key(i)
        });
        let list = scroll(column(items));
        let content = column([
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
            row([
                button("Confirm").on_press(Msg::Ask(Asking::Confirm)).into(),
                button("Notice").on_press(Msg::Ask(Asking::Notice)).into(),
                button("Options").on_press(Msg::Ask(Asking::Options)).into(),
            ])
            .spacing(theme::SPACE_M)
            .into(),
            tabs(["First", "Second", "Third"], s.tab).on_select(Msg::Tab).into(),
            button("Crash this app").on_press(Msg::Crash).into(),
            facts([("Tab", format!("{}", s.tab + 1)), ("Pressed", format!("{} times", s.presses))]).into(),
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
        .align(Align::Stretch);
        modal(content, s.asking.map(asking)).into()
    }
}

/// The next file given by another app, which this says it got and then just keeps open,
/// to see what happens when a computer wants the store.
fn given() -> Task<Msg> {
    Task::future(async {
        let opened = dwindle_api::open::next().await;
        Msg::Given(opened.name, Arc::new(opened.file))
    })
}

pub fn root() -> Element<Request> {
    component(Widgets)
}
