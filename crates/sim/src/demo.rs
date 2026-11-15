//! A demo app built from components, to try the toolkit in the simulator:
//! buttons, a checkbox, a text field, and a list filled by a task that
//! takes a while, in a paged scroll container.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::Span;
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, button, checkbox, column, dialog, expand, list_item, modal, rich, row, scroll, text, text_input};

pub struct Demo;

#[derive(Default)]
pub struct State {
    presses: u32,
    ticked: bool,
    name: String,
    picked: Option<String>,
    resetting: bool,
}

#[derive(Clone)]
pub enum Msg {
    Press,
    Reset,
    Tick(bool),
    Name(String),
    Picked(String),
    Resetting(bool),
}

impl Component for Demo {
    type State = State;
    type Msg = Msg;
    type Out = ();

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, ()> {
        match msg {
            Msg::Press => s.presses += 1,
            Msg::Reset => {
                s.presses = 0;
                s.resetting = false;
            }
            Msg::Resetting(r) => s.resetting = r,
            Msg::Tick(t) => s.ticked = t,
            Msg::Name(n) => s.name = n,
            Msg::Picked(p) => s.picked = Some(p),
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        let body = theme::body();
        let greeting = if s.name.is_empty() { "Type your name above.".to_owned() } else { format!("Hello, {}!", s.name) };
        let content = column([
            text("dwindle").style(theme::title()).into(),
            rich([
                Span::new("Buttons invert with a ", body),
                Span::new("fast", body.bold()),
                Span::new(" update and are cleaned up once things are quiet. The list ", body),
                Span::new("pages", body.italic()),
                Span::new(" when dragged. D shows the updates.", body),
            ])
            .into(),
            row([
                button("Press me").primary().on_press(Msg::Press).into(),
                button("Reset").on_press(Msg::Resetting(true)).enabled(s.presses > 0).into(),
            ])
            .spacing(theme::SPACE_M)
            .into(),
            checkbox("A checkbox", s.ticked).on_toggle(Msg::Tick).into(),
            text(format!("Pressed {} times; the box is {}.", s.presses, if s.ticked { "ticked" } else { "clear" })).into(),
            text_input(&s.name).placeholder("Your name").on_change(Msg::Name).into(),
            text(greeting).into(),
            text(match &s.picked {
                Some(p) => format!("Picked {p}"),
                None => "Pick a network:".to_owned(),
            })
            .into(),
            expand(component(Networks { on_pick: Msg::Picked })).into(),
        ])
        .spacing(theme::SPACE_M)
        .padding(theme::SPACE_L)
        .align(Align::Stretch);
        let asking = s.resetting.then(|| {
            dialog(format!("Forget all {} presses?", s.presses)).title("Reset").button("Keep", Msg::Resetting(false)).primary("Reset", Msg::Reset)
        });
        modal(content, asking).into()
    }
}

/// Scans by itself when it appears and when asked; tells its parent only
/// which network was picked.
struct Networks {
    on_pick: fn(String) -> Msg,
}

#[derive(Default)]
struct Found {
    networks: Vec<(String, i32)>,
    scanning: bool,
}

#[derive(Clone)]
enum NMsg {
    Scan,
    Scanned(Vec<(String, i32)>),
    Pick(String),
}

fn scan(found: &mut Found) -> Task<NMsg> {
    found.scanning = true;
    Task::future(async {
        Sleep::new(Duration::from_millis(1500)).await;
        let names = ["domus", "Café Ljubljana", "eduroam", "Free Wi-Fi", "Žabica", "Пчела", "Καφενείο"];
        let mut list: Vec<(String, i32)> = (0..30).map(|i| (format!("{} {}", names[i % names.len()], i / names.len() + 1), -40 - (i as i32 * 7) % 50)).collect();
        list.sort_by_key(|(_, s)| -s);
        NMsg::Scanned(list)
    })
}

impl Component for Networks {
    type State = Found;
    type Msg = NMsg;
    type Out = Msg;

    fn mount(&self, found: &mut Found) -> Task<NMsg> {
        scan(found)
    }

    fn update(&self, found: &mut Found, msg: NMsg) -> Update<NMsg, Msg> {
        match msg {
            NMsg::Scan => return Update::task(scan(found)),
            NMsg::Scanned(list) => {
                found.scanning = false;
                found.networks = list;
            }
            NMsg::Pick(name) => return Update::emit((self.on_pick)(name)),
        }
        Update::none()
    }

    fn view(&self, found: &Found) -> Element<NMsg> {
        let items = found.networks.iter().map(|(name, dbm)| list_item(name.clone()).detail(format!("{dbm} dBm")).on_press(NMsg::Pick(name.clone())).key(name));
        column([
            button(if found.scanning { "Scanning…" } else { "Scan" }).on_press(NMsg::Scan).enabled(!found.scanning).into(),
            expand(scroll(column(items))).into(),
        ])
        .spacing(theme::SPACE_S)
        .align(Align::Start)
        .into()
    }
}

pub fn app() -> Element<()> {
    component(Demo)
}

/// A delay, finished by a thread: the toolkit doesn't need an async
/// runtime, and the simulator doesn't have one.
pub(crate) struct Sleep {
    done: Arc<AtomicBool>,
    started: bool,
    after: Duration,
}

impl Sleep {
    pub(crate) fn new(after: Duration) -> Sleep {
        Sleep { done: Arc::default(), started: false, after }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<()> {
        if self.done.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        if !self.started {
            self.started = true;
            let (done, after, waker) = (self.done.clone(), self.after, cx.waker().clone());
            std::thread::spawn(move || {
                std::thread::sleep(after);
                done.store(true, Ordering::SeqCst);
                waker.wake();
            });
        }
        Poll::Pending
    }
}
