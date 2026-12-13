use std::cell::Cell;
use std::future::{pending, ready};

use super::*;
use crate::component::{Component, Task, Update, component};
use crate::widget::Keyed;
use crate::widgets::{button, checkbox, column, dialog, list_item, modal, scroll, space, text, text_input};

const W: i32 = 600;
const H: i32 = 800;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn touch(ui: &mut Ui, phase: TouchPhase, at: Point, now: Duration) {
    ui.touch(Touch { finger: 0, at, phase }, now);
}

fn tap(ui: &mut Ui, at: Point, now: Duration) {
    touch(ui, TouchPhase::Down, at, now);
    touch(ui, TouchPhase::Up, at, now);
}

/// The middle of the `n`th focusable widget, on screen.
fn centre(ui: &Ui, n: usize) -> Point {
    let mut order = Vec::new();
    ui.tree.focusables(&mut order);
    let id = order[n];
    let at = ui.tree.position(id).unwrap();
    let t = ui.tree.find(id).unwrap();
    Point::new(at.x + t.size.w / 2, at.y + t.size.h / 2)
}

/// Renders, copying the changed areas to `s` as an app's layer gets it.
fn render(ui: &mut Ui, s: &mut Surface) -> Vec<(Rect, Kind)> {
    let damage = ui.render();
    for (r, _) in &damage {
        s.copy_from(ui.frame(), *r);
    }
    damage
}

fn screen() -> Surface {
    Surface::new(W, H, 255)
}

/// Renders and returns the damage, after a first render that shows all.
fn start(root: Element<()>) -> (Ui, Surface) {
    let mut ui = Ui::new(root, W, H);
    let mut s = screen();
    render(&mut ui, &mut s);
    (ui, s)
}

#[derive(Default)]
struct Counter;

#[derive(Default)]
struct Count {
    n: u32,
    ticked: bool,
}

#[derive(Clone)]
enum CMsg {
    Inc,
    Tick(bool),
}

impl Component for Counter {
    type State = Count;
    type Msg = CMsg;
    type Out = ();

    fn update(&self, s: &mut Count, msg: CMsg) -> Update<CMsg, ()> {
        match msg {
            CMsg::Inc => s.n += 1,
            CMsg::Tick(t) => s.ticked = t,
        }
        Update::none()
    }

    fn view(&self, s: &Count) -> Element<CMsg> {
        column([
            text(format!("count {}", s.n)).into(),
            button("Add").on_press(CMsg::Inc).into(),
            checkbox("Tick", s.ticked).on_toggle(CMsg::Tick).into(),
        ])
        .spacing(20)
        .padding(20)
        .into()
    }
}

#[test]
fn a_tap_publishes_and_only_what_changed_is_damaged() {
    let (mut ui, mut s) = start(component(Counter));
    let add = centre(&ui, 0);
    touch(&mut ui, TouchPhase::Down, add, ms(0));
    let pressed = render(&mut ui, &mut s);
    assert!(!pressed.is_empty() && pressed.iter().all(|(_, k)| *k == Kind::Feedback), "{pressed:?}");
    touch(&mut ui, TouchPhase::Up, add, ms(50));
    let released = render(&mut ui, &mut s);
    // The button goes back (feedback), and the count changes (content).
    assert!(released.iter().any(|(_, k)| *k == Kind::Feedback));
    let content: Vec<Rect> = released.iter().filter(|(_, k)| *k == Kind::Content).map(|(r, _)| *r).collect();
    assert!(!content.is_empty() && content.iter().all(|r| r.y < add.y - 40), "only the text above: {content:?}");
    assert_eq!(live::<Counter>(&ui.tree).unwrap().n, 1);
    // Nothing changed, nothing to show.
    assert!(render(&mut ui, &mut s).is_empty());
}

#[test]
fn ticking_a_checkbox_damages_only_the_checkbox() {
    let (mut ui, mut s) = start(component(Counter));
    let tick = centre(&ui, 1);
    tap(&mut ui, tick, ms(0));
    let damage = render(&mut ui, &mut s);
    let all = damage.iter().fold(Rect::default(), |a, (r, _)| a.union(r));
    assert!(all.y <= tick.y && all.bottom() >= tick.y && all.h <= 2 * theme::TOUCH, "{all:?}");
}

/// A component with its own state, telling its parent about changes.
struct Toggle {
    on_flip: fn(bool) -> PMsg,
}

#[derive(Default)]
struct Flip(bool);

impl Component for Toggle {
    type State = Flip;
    type Msg = ();
    type Out = PMsg;

    fn update(&self, s: &mut Flip, _: ()) -> Update<(), PMsg> {
        s.0 = !s.0;
        Update::emit((self.on_flip)(s.0))
    }

    fn view(&self, s: &Flip) -> Element<()> {
        button(if s.0 { "on" } else { "off" }).on_press(()).into()
    }
}

struct Parent;

#[derive(Default)]
struct Flips(u32, bool);

#[derive(Clone)]
enum PMsg {
    Flipped(bool),
}

impl Component for Parent {
    type State = Flips;
    type Msg = PMsg;
    type Out = ();

    fn update(&self, s: &mut Flips, msg: PMsg) -> Update<PMsg, ()> {
        let PMsg::Flipped(on) = msg;
        s.0 += 1;
        s.1 = on;
        Update::none()
    }

    fn view(&self, s: &Flips) -> Element<PMsg> {
        column([text(format!("flips {}", s.0)).into(), component(Toggle { on_flip: PMsg::Flipped })]).into()
    }
}

fn live<C: Component>(tree: &Tree) -> Option<&C::State> {
    use crate::component::state_of;
    state_of::<C>(tree).or_else(|| tree.children.iter().find_map(|c| live::<C>(c)))
}

#[test]
fn a_component_keeps_its_state_and_tells_its_parent() {
    let (mut ui, mut s) = start(component(Parent));
    let b = centre(&ui, 0);
    tap(&mut ui, b, ms(0));
    render(&mut ui, &mut s);
    tap(&mut ui, b, ms(10));
    render(&mut ui, &mut s);
    tap(&mut ui, b, ms(20));
    render(&mut ui, &mut s);
    let parent = live::<Parent>(&ui.tree).unwrap();
    assert_eq!((parent.0, parent.1), (3, true), "told each time, with the new value");
    // The parent re-rendered three times; the toggle kept its own state.
    assert!(live::<Toggle>(&ui.tree).unwrap().0);
}

/// Loads something when it appears.
struct Loader {
    job: fn() -> Task<String>,
}

#[derive(Default)]
struct Loaded(Option<String>);

impl Component for Loader {
    type State = Loaded;
    type Msg = String;
    type Out = ();

    fn mount(&self, _: &mut Loaded) -> Task<String> {
        (self.job)()
    }

    fn update(&self, s: &mut Loaded, msg: String) -> Update<String, ()> {
        s.0 = Some(msg);
        Update::none()
    }

    fn view(&self, s: &Loaded) -> Element<String> {
        text(s.0.clone().unwrap_or("loading".into())).into()
    }
}

#[test]
fn tasks_report_back_as_messages() {
    let (mut ui, mut s) = start(component(Loader { job: || Task::future(ready("done".to_owned())) }));
    ui.tick(ms(0));
    assert!(!render(&mut ui, &mut s).is_empty());
    assert_eq!(live::<Loader>(&ui.tree).unwrap().0.as_deref(), Some("done"));
}

thread_local! {
    static ALIVE: Cell<u32> = const { Cell::new(0) };
}

/// Counts itself alive, as a running task would hold something.
struct Guard;

impl Guard {
    fn new() -> Guard {
        ALIVE.with(|a| a.set(a.get() + 1));
        Guard
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        ALIVE.with(|a| a.set(a.get() - 1));
    }
}

fn forever() -> Task<String> {
    let guard = Guard::new();
    Task::future(async move {
        let _guard = guard;
        pending::<String>().await
    })
}

struct Host;

#[derive(Default)]
struct Shown(bool);

impl Component for Host {
    type State = Shown;
    type Msg = ();
    type Out = ();

    fn update(&self, s: &mut Shown, _: ()) -> Update<(), ()> {
        s.0 = !s.0;
        Update::none()
    }

    fn view(&self, s: &Shown) -> Element<()> {
        let mut children = vec![button("toggle").on_press(()).into()];
        if s.0 {
            children.push(component(Loader { job: forever }));
        }
        column(children).into()
    }
}

#[test]
fn leaving_the_tree_cancels_tasks() {
    let (mut ui, mut s) = start(component(Host));
    let b = centre(&ui, 0);
    tap(&mut ui, b, ms(0));
    render(&mut ui, &mut s);
    assert_eq!(ALIVE.with(Cell::get), 1);
    tap(&mut ui, b, ms(10));
    render(&mut ui, &mut s);
    assert_eq!(ALIVE.with(Cell::get), 0);
}

struct List;

#[derive(Default)]
struct Picks {
    picked: Option<u32>,
}

impl Component for List {
    type State = Picks;
    type Msg = u32;
    type Out = ();

    fn update(&self, s: &mut Picks, n: u32) -> Update<u32, ()> {
        s.picked = Some(n);
        Update::none()
    }

    fn view(&self, _: &Picks) -> Element<u32> {
        scroll(column((0..40).map(|i| list_item(format!("item {i}")).on_press(i).key(i)))).into()
    }
}

#[test]
fn a_drag_in_a_scroll_container_scrolls_instead_of_pressing() {
    let (mut ui, mut s) = start(component(List));
    let at = centre(&ui, 2);
    touch(&mut ui, TouchPhase::Down, at, ms(0));
    // Inside a scroll container the press waits a moment.
    assert!(render(&mut ui, &mut s).is_empty());
    touch(&mut ui, TouchPhase::Move, Point::new(at.x, at.y - 200), ms(40));
    // Paged: nothing moves until the finger lets go.
    assert!(render(&mut ui, &mut s).is_empty());
    ui.tick(ms(200));
    touch(&mut ui, TouchPhase::Up, Point::new(at.x, at.y - 200), ms(250));
    let turned = render(&mut ui, &mut s);
    assert!(!turned.is_empty() && turned.iter().all(|(_, k)| *k == Kind::Content), "{turned:?}");
    assert_eq!(live::<List>(&ui.tree).unwrap().picked, None);
    // It turned to the next page.
    assert!(centre(&ui, 2).y < at.y - H / 2, "{:?}", centre(&ui, 2));
}

#[test]
fn a_held_press_in_a_scroll_container_shows_after_the_delay() {
    let (mut ui, mut s) = start(component(List));
    let at = centre(&ui, 1);
    touch(&mut ui, TouchPhase::Down, at, ms(0));
    assert!(render(&mut ui, &mut s).is_empty());
    assert_eq!(ui.tick(ms(50)), Some(crate::widgets::PRESS_DELAY));
    ui.tick(crate::widgets::PRESS_DELAY);
    let shown = render(&mut ui, &mut s);
    assert!(!shown.is_empty() && shown.iter().all(|(_, k)| *k == Kind::Feedback));
    touch(&mut ui, TouchPhase::Up, at, ms(300));
    render(&mut ui, &mut s);
    assert_eq!(live::<List>(&ui.tree).unwrap().picked, Some(1));
}

struct Form;

#[derive(Default)]
struct Fields {
    name: String,
    submitted: bool,
}

#[derive(Clone)]
enum FMsg {
    Name(String),
    Submit,
}

impl Component for Form {
    type State = Fields;
    type Msg = FMsg;
    type Out = ();

    fn update(&self, s: &mut Fields, msg: FMsg) -> Update<FMsg, ()> {
        match msg {
            FMsg::Name(n) => s.name = n,
            FMsg::Submit => s.submitted = true,
        }
        Update::none()
    }

    fn view(&self, s: &Fields) -> Element<FMsg> {
        column([
            text_input(&s.name).placeholder("Name").on_change(FMsg::Name).on_submit(FMsg::Submit).into(),
            button("Go").on_press(FMsg::Submit).into(),
            text(format!("hello {}", s.name)).into(),
        ])
        .spacing(20)
        .into()
    }
}

#[test]
fn typing_into_a_field_goes_through_the_app() {
    let (mut ui, mut s) = start(component(Form));
    assert_eq!(ui.purpose(), None);
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    for c in "Ana".chars() {
        ui.key(KeyEvent::char(c), ms(10));
    }
    ui.key(KeyEvent::press(Key::Backspace), ms(20));
    ui.key(KeyEvent::char('n'), ms(30));
    let damage = render(&mut ui, &mut s);
    assert!(damage.iter().any(|(_, k)| *k == Kind::Feedback), "keystrokes are feedback: {damage:?}");
    assert_eq!(live::<Form>(&ui.tree).unwrap().name, "Ann");
    ui.key(KeyEvent::press(Key::Enter), ms(40));
    assert!(live::<Form>(&ui.tree).unwrap().submitted);
}

#[test]
fn tab_moves_focus_and_a_tap_elsewhere_leaves_the_field() {
    let (mut ui, mut s) = start(component(Form));
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    let first = ui.focused();
    ui.key(KeyEvent::press(Key::Tab), ms(10));
    assert_ne!(ui.focused(), first, "on to the button");
    assert_eq!(ui.purpose(), None);
    render(&mut ui, &mut s);
    tap(&mut ui, field, ms(20));
    assert_eq!(ui.focused(), first);
    tap(&mut ui, Point::new(W - 5, H - 5), ms(30));
    assert_eq!(ui.focused(), None);
}

/// A button that brings up a field to type into.
struct Opening;

#[derive(Clone)]
struct Open;

impl Component for Opening {
    type State = bool;
    type Msg = Open;
    type Out = ();

    fn update(&self, open: &mut bool, _: Open) -> Update<Open, ()> {
        *open = true;
        Update::none()
    }

    fn view(&self, open: &bool) -> Element<Open> {
        let mut items = vec![button("Open").on_press(Open).into()];
        if *open {
            items.push(text_input("").autofocus());
        }
        column(items).spacing(20).into()
    }
}

#[test]
fn a_field_that_appears_to_be_typed_into_takes_focus_once() {
    let (mut ui, mut s) = start(component(Opening));
    assert_eq!(ui.focused(), None);
    let open = centre(&ui, 0);
    tap(&mut ui, open, ms(0));
    render(&mut ui, &mut s);
    assert_eq!(ui.purpose(), Some(Purpose::Text), "the keyboard comes up");
    // Left, it stays left: it took focus as it appeared, not whenever it's there.
    tap(&mut ui, Point::new(W - 5, H - 5), ms(10));
    render(&mut ui, &mut s);
    assert_eq!(ui.focused(), None);
    tap(&mut ui, open, ms(20));
    render(&mut ui, &mut s);
    assert_ne!(ui.purpose(), Some(Purpose::Text));
}

#[test]
fn the_focus_ring_goes_at_a_touch_or_out_of_sight_and_focus_stays() {
    let (mut ui, _) = start(component(Form));
    ui.key(KeyEvent::press(Key::Tab), ms(0));
    let focused = ui.focused();
    assert!(focused.is_some() && ui.focus_visible);
    tap(&mut ui, Point::new(W - 5, H - 5), ms(10));
    assert!(!ui.focus_visible, "a touch hides it");
    ui.key(KeyEvent::press(Key::Tab), ms(20));
    assert!(ui.focus_visible);
    ui.phase(Phase::Hidden, ms(30));
    assert!(!ui.focus_visible, "going out of sight hides it");
    assert!(ui.focused().is_some(), "but not the focus");
}

#[test]
fn damage_merges_into_rectangles_by_kind() {
    let a = Surface::new(64, 64, 255);
    let mut b = a.clone();
    b.painter().fill_rect(Rect::new(0, 0, 40, 10), 0);
    b.painter().fill_rect(Rect::new(48, 48, 10, 10), 0);
    let d = diff(&a, &b, &[(Rect::new(40, 40, 24, 24), Kind::Feedback)]);
    // Content in tiles; the marked change exactly as it is.
    assert_eq!(d, vec![(Rect::new(0, 0, 48, 16), Kind::Content), (Rect::new(48, 48, 10, 10), Kind::Feedback)]);
    // Partly outside a marked area, the change is still fast, all of it.
    let d = diff(&a, &b, &[(Rect::new(44, 44, 8, 8), Kind::Feedback)]);
    assert!(d.contains(&(Rect::new(48, 48, 10, 10), Kind::Feedback)), "{d:?}");
}

#[test]
fn repainting_marked_areas_matches_painting_everything() {
    let (mut ui, mut s) = start(component(Counter));
    let add = centre(&ui, 0);
    touch(&mut ui, TouchPhase::Down, add, ms(0));
    // Only the press changed: just its area is painted again.
    assert!(!ui.whole);
    let partial = render(&mut ui, &mut s);
    assert!(!partial.is_empty() && partial.iter().all(|(_, k)| *k == Kind::Feedback));
    // Painting the whole frame now finds nothing different.
    ui.whole = true;
    ui.dirty = true;
    assert_eq!(render(&mut ui, &mut s), vec![]);
}

#[test]
fn a_message_paints_the_whole_frame() {
    let (mut ui, mut s) = start(component(Counter));
    let add = centre(&ui, 0);
    tap(&mut ui, add, ms(0));
    assert!(ui.whole, "the count changed, outside any marked area");
    render(&mut ui, &mut s);
}

/// A field 600 px down, 80 px tall or so, in a column or in a scroll
/// container.
fn low_field(scrolls: bool) -> Element<()> {
    let col = column([space(10, 600).into(), text_input("").into(), space(10, 600).into()]);
    if scrolls { scroll(col).into() } else { col.into() }
}

#[test]
fn a_covered_field_shifts_the_app_up_and_back() {
    let (mut ui, mut s) = start(low_field(false));
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    render(&mut ui, &mut s);
    ui.set_insets(300);
    let damage = render(&mut ui, &mut s);
    assert!(!damage.is_empty());
    let id = ui.focused().unwrap();
    let bottom = ui.tree.position(id).unwrap().y + ui.tree.find(id).unwrap().size.h;
    assert!(ui.shift > 0 && bottom - ui.shift <= H - 300 - theme::SPACE_M, "shifted {} with the field ending at {bottom}", ui.shift);
    // The frame moved: the field's border is where it shows now.
    let border = |s: &Surface, y: i32| (0..W).any(|x| s.get(x, y) == 0);
    assert!(border(&s, bottom - 1 - ui.shift) && !border(&s, bottom - 1));
    // Touches go where things show: tapping the field there keeps it.
    let shown = Point::new(field.x, field.y - ui.shift);
    tap(&mut ui, shown, ms(10));
    assert_eq!(ui.focused(), Some(id));
    ui.set_insets(0);
    render(&mut ui, &mut s);
    assert_eq!(ui.shift, 0);
    assert!(border(&s, bottom - 1));
}

#[test]
fn a_covered_field_in_a_scroll_container_scrolls_instead() {
    let (mut ui, mut s) = start(low_field(true));
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    ui.set_insets(300);
    render(&mut ui, &mut s);
    assert_eq!(ui.shift, 0);
    let id = ui.focused().unwrap();
    let bottom = ui.tree.position(id).unwrap().y + ui.tree.find(id).unwrap().size.h;
    assert_eq!(bottom, H - 300 - theme::SPACE_M);
}

#[test]
fn a_field_that_shows_moves_nothing() {
    let (mut ui, mut s) = start(column([text_input("").into()]).into());
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    render(&mut ui, &mut s);
    ui.set_insets(300);
    assert_eq!(render(&mut ui, &mut s), vec![]);
    assert_eq!(ui.shift, 0);
}

/// An app that asks: a field and two buttons, and a dialog when it's open.
struct Asking;

#[derive(Default)]
struct Asked {
    open: bool,
    name: String,
    behind: u32,
    answer: Option<&'static str>,
}

#[derive(Clone)]
enum AMsg {
    Open,
    Behind,
    Name(String),
    Answer(&'static str),
}

impl Component for Asking {
    type State = Asked;
    type Msg = AMsg;
    type Out = ();

    fn update(&self, s: &mut Asked, msg: AMsg) -> Update<AMsg, ()> {
        match msg {
            AMsg::Open => s.open = true,
            AMsg::Behind => s.behind += 1,
            AMsg::Name(n) => s.name = n,
            AMsg::Answer(a) => {
                s.open = false;
                s.answer = Some(a);
            }
        }
        Update::none()
    }

    fn view(&self, s: &Asked) -> Element<AMsg> {
        let content = column([
            text_input(&s.name).on_change(AMsg::Name).on_submit(AMsg::Open).into(),
            button("Open").on_press(AMsg::Open).into(),
            button("Behind").on_press(AMsg::Behind).into(),
        ]);
        let asking = s.open.then(|| dialog("Sure?").title("Really").button("No", AMsg::Answer("no")).primary("Yes", AMsg::Answer("yes")));
        modal(content, asking).into()
    }
}

/// The one full refresh of a dialog's box, which holds all else that changed.
fn dialog_area(damage: &[(Rect, Kind)]) -> Rect {
    let full: Vec<Rect> = damage.iter().filter(|(_, k)| *k == Kind::Full).map(|(r, _)| *r).collect();
    assert_eq!(full.len(), 1, "{damage:?}");
    assert!(damage.iter().all(|(r, _)| full[0].covers(r)), "{damage:?}");
    full[0]
}

#[test]
fn a_dialog_answers_with_its_buttons_and_nothing_behind_it_does() {
    let (mut ui, mut s) = start(component(Asking));
    let (open, behind) = (centre(&ui, 1), centre(&ui, 2));
    tap(&mut ui, open, ms(0));
    let shown = render(&mut ui, &mut s);
    let area = dialog_area(&shown);
    let (no, yes) = (centre(&ui, 0), centre(&ui, 1));
    assert!(no.x < yes.x && no.y == yes.y, "side by side: {no:?} {yes:?}");
    tap(&mut ui, behind, ms(10));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().behind, 0);
    assert_eq!(live::<Asking>(&ui.tree).unwrap().answer, None);
    tap(&mut ui, yes, ms(20));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().answer, Some("yes"));
    let gone = render(&mut ui, &mut s);
    assert_eq!(dialog_area(&gone), area, "the same refresh going");
    // Closed, and everything answers again.
    tap(&mut ui, behind, ms(30));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().behind, 1);
}

#[test]
fn closing_a_dialog_shows_exactly_what_was_there() {
    let (mut ui, mut s) = start(component(Asking));
    let before = s.clone();
    let open = centre(&ui, 1);
    tap(&mut ui, open, ms(0));
    render(&mut ui, &mut s);
    let no = centre(&ui, 0);
    tap(&mut ui, no, ms(10));
    render(&mut ui, &mut s);
    assert_eq!(s.pixels, before.pixels);
}

#[test]
fn a_press_held_when_a_dialog_opens_does_not_fire() {
    let (mut ui, mut s) = start(component(Asking));
    let (open, behind) = (centre(&ui, 1), centre(&ui, 2));
    touch(&mut ui, TouchPhase::Down, behind, ms(0));
    ui.touch(Touch { finger: 1, at: open, phase: TouchPhase::Down }, ms(1));
    ui.touch(Touch { finger: 1, at: open, phase: TouchPhase::Up }, ms(2));
    render(&mut ui, &mut s);
    touch(&mut ui, TouchPhase::Up, behind, ms(3));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().behind, 0);
}

#[test]
fn focus_stays_inside_a_dialog_and_comes_back_after() {
    let (mut ui, mut s) = start(component(Asking));
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(0));
    let typing = ui.focused();
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    // Submitting the field opens the dialog here.
    ui.key(KeyEvent::press(Key::Enter), ms(10));
    render(&mut ui, &mut s);
    assert_eq!(ui.focused(), None);
    assert_eq!(ui.purpose(), None, "the keyboard goes");
    // Keys don't reach the field, and Tab only goes round the dialog.
    ui.key(KeyEvent::char('x'), ms(20));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().name, "");
    let mut order = Vec::new();
    ui.tree.focusables(&mut order);
    assert_eq!(order.len(), 2);
    for i in [0, 1, 0] {
        ui.key(KeyEvent::press(Key::Tab), ms(30));
        assert_eq!(ui.focused(), Some(order[i]));
    }
    // Enter on the focused button answers, and the field is focused again.
    ui.key(KeyEvent::press(Key::Enter), ms(40));
    assert_eq!(live::<Asking>(&ui.tree).unwrap().answer, Some("no"));
    render(&mut ui, &mut s);
    assert_eq!(ui.focused(), typing);
    assert_eq!(ui.purpose(), Some(Purpose::Text));
}

#[test]
fn a_dialogs_buttons_stack_when_their_labels_do_not_fit() {
    let asking = dialog("Pick one.")
        .button("A label much too wide to sit beside the others", ())
        .button("Second", ())
        .button("Third", ());
    let (ui, _) = start(modal(space(0, 0), Some(asking)).into());
    let (a, b, c) = (centre(&ui, 0), centre(&ui, 1), centre(&ui, 2));
    assert!(a.x == b.x && b.x == c.x && a.y < b.y && b.y < c.y, "{a:?} {b:?} {c:?}");
}

#[test]
fn a_press_inside_an_open_dialog_is_only_feedback() {
    let (mut ui, mut s) = start(component(Asking));
    let open = centre(&ui, 1);
    tap(&mut ui, open, ms(0));
    render(&mut ui, &mut s);
    let yes = centre(&ui, 1);
    touch(&mut ui, TouchPhase::Down, yes, ms(10));
    let pressed = render(&mut ui, &mut s);
    assert!(!pressed.is_empty() && pressed.iter().all(|(_, k)| *k == Kind::Feedback), "{pressed:?}");
}

#[test]
fn a_slider_follows_a_finger_and_marks_only_itself() {
    struct Bright;
    #[derive(Default)]
    struct Level(u32);
    impl Component for Bright {
        type State = Level;
        type Msg = u32;
        type Out = ();
        fn update(&self, s: &mut Level, v: u32) -> Update<u32, ()> {
            s.0 = v;
            Update::none()
        }
        fn view(&self, s: &Level) -> Element<u32> {
            column([crate::widgets::slider(s.0, 10).on_change(|v| v).into()]).into()
        }
    }
    let (mut ui, mut s) = start(component(Bright));
    let value = |ui: &Ui| live::<Bright>(&ui.tree).unwrap().0;
    touch(&mut ui, TouchPhase::Down, Point::new(W / 2 + 5, 40), ms(0));
    assert_eq!(value(&ui), 5);
    let damage = render(&mut ui, &mut s);
    assert!(!damage.is_empty() && damage.iter().all(|(_, k)| *k == Kind::Feedback), "{damage:?}");
    // Dragged off to the left end, which is zero, and past the right.
    touch(&mut ui, TouchPhase::Move, Point::new(-30, 400), ms(10));
    assert_eq!(value(&ui), 0);
    touch(&mut ui, TouchPhase::Move, Point::new(W + 30, 40), ms(20));
    assert_eq!(value(&ui), 10);
    touch(&mut ui, TouchPhase::Up, Point::new(W + 30, 40), ms(30));
    assert_eq!(value(&ui), 10);
}

#[test]
fn a_sketchpad_draws_with_any_finger_and_each_its_own_line() {
    let (mut ui, mut s) = start(crate::widgets::sketchpad().into());
    // Fingers are numbered up from boot, without limit.
    let line = |ui: &mut Ui, finger: u32, y: i32| {
        ui.touch(Touch { finger, at: Point::new(100, y), phase: TouchPhase::Down }, ms(0));
        ui.touch(Touch { finger, at: Point::new(300, y), phase: TouchPhase::Move }, ms(10));
    };
    line(&mut ui, 1000, 100);
    line(&mut ui, 70000, 300);
    let damage = render(&mut ui, &mut s);
    assert!(damage.iter().all(|(_, k)| *k == Kind::Feedback), "{damage:?}");
    assert_eq!((s.get(200, 100), s.get(200, 300), s.get(200, 200)), (theme::INK, theme::INK, theme::PAPER));
    ui.touch(Touch { finger: 1000, at: Point::new(300, 500), phase: TouchPhase::Up }, ms(20));
    render(&mut ui, &mut s);
    assert_eq!(s.get(300, 400), theme::INK, "on to where it lifted");
    // Lifted, it draws no more; the other still does.
    ui.touch(Touch { finger: 1000, at: Point::new(500, 700), phase: TouchPhase::Move }, ms(30));
    ui.touch(Touch { finger: 70000, at: Point::new(500, 300), phase: TouchPhase::Move }, ms(30));
    render(&mut ui, &mut s);
    assert_eq!((s.get(400, 300), s.get(400, 600)), (theme::INK, theme::PAPER));
}

/// A sketchpad that starts afresh when told, with a button in its corner.
struct Clears;

impl Component for Clears {
    type State = u32;
    type Msg = ();
    type Out = ();

    fn update(&self, cleared: &mut u32, _: ()) -> Update<(), ()> {
        *cleared += 1;
        Update::none()
    }

    fn view(&self, cleared: &u32) -> Element<()> {
        let pad = Element::from(crate::widgets::sketchpad()).key(*cleared);
        crate::widgets::corner(pad, button("Clear").small().on_press(())).into()
    }
}

#[test]
fn a_corner_widget_takes_its_touches_and_the_rest_reach_what_is_under_it() {
    let (mut ui, mut s) = start(component(Clears));
    let clear = centre(&ui, 0);
    assert!(clear.x > W - 200 && clear.y < 150, "in the corner: {clear:?}");
    // Drawing right up to the edges, and under the button.
    ui.touch(Touch { finger: 0, at: Point::new(0, 10), phase: TouchPhase::Down }, ms(0));
    ui.touch(Touch { finger: 0, at: Point::new(W - 1, 10), phase: TouchPhase::Move }, ms(10));
    ui.touch(Touch { finger: 0, at: Point::new(W - 1, 10), phase: TouchPhase::Up }, ms(20));
    render(&mut ui, &mut s);
    assert_eq!(s.get(W / 2, 10), theme::INK);
    let stroke = s.clone();
    // The button doesn't draw, and clears the drawing.
    touch(&mut ui, TouchPhase::Down, clear, ms(30));
    render(&mut ui, &mut s);
    assert_eq!(s.get(W / 2, 10), theme::INK, "drawn stays while it's pressed");
    assert_ne!(s.pixels, stroke.pixels);
    touch(&mut ui, TouchPhase::Up, clear, ms(40));
    render(&mut ui, &mut s);
    assert_eq!(*live::<Clears>(&ui.tree).unwrap(), 1);
    assert_eq!(s.get(W / 2, 10), theme::PAPER);
    assert_eq!(s.get(W - 1, 10), theme::PAPER);
}

#[test]
fn a_sketchpad_draws_with_the_pen_it_has_and_the_eraser_takes_it_away() {
    use crate::widgets::sketchpad;
    let stroke = |ui: &mut Ui, finger: u32, y: i32| {
        ui.touch(Touch { finger, at: Point::new(100, y), phase: TouchPhase::Down }, ms(0));
        ui.touch(Touch { finger, at: Point::new(300, y), phase: TouchPhase::Up }, ms(10));
    };
    let (mut ui, mut s) = start(sketchpad().pen(20).into());
    stroke(&mut ui, 0, 100);
    render(&mut ui, &mut s);
    assert_eq!((s.get(200, 100), s.get(200, 108), s.get(200, 120)), (theme::INK, theme::INK, theme::PAPER));
    ui.set_root(sketchpad().eraser(40).into());
    stroke(&mut ui, 1, 100);
    // Its drawing stays through a new tool, until it's erased.
    ui.whole = true;
    render(&mut ui, &mut s);
    assert_eq!((s.get(200, 100), s.get(50, 100)), (theme::PAPER, theme::PAPER));
}

#[test]
fn a_tail_shows_the_newest_whole_lines_that_fit() {
    use crate::widgets::tail;
    let frame = |last: &str, first: &str| {
        let mut lines = vec![first.to_owned()];
        lines.extend((0..100).map(|i| format!("line {i}")));
        lines.push(last.to_owned());
        let (mut ui, s) = start(column([crate::widgets::expand(tail(lines, theme::small())).into()]).into());
        drop(ui.render());
        s
    };
    let base = frame("newest", "oldest");
    assert_ne!(frame("NEWEST!", "oldest").pixels, base.pixels, "the last line shows");
    assert_eq!(frame("newest", "OLDEST!").pixels, base.pixels, "the first doesn't");
}

#[test]
fn a_short_tail_starts_at_the_top() {
    use crate::widgets::tail;
    let (_, s) = start(column([crate::widgets::expand(tail(["only".to_owned()], theme::small())).into()]).into());
    let inked: Vec<i32> = (0..H).filter(|&y| (0..W).any(|x| s.get(x, y) < 128)).collect();
    assert!(*inked.first().unwrap() < 60 && *inked.last().unwrap() < 60, "{inked:?}");
}

/// An app of two pages, with a field on one and a press to go between them.
struct Paged;

impl Component for Paged {
    type State = u64;
    type Msg = ();
    type Out = ();

    fn update(&self, at: &mut u64, _: ()) -> Update<(), ()> {
        *at += 1;
        Update::none()
    }

    fn view(&self, at: &u64) -> Element<()> {
        crate::widgets::page(*at, column([button(format!("Page {at}")).on_press(()).into(), text_input("").into()]))
    }
}

#[test]
fn going_to_another_page_is_one_full_refresh_of_the_screen() {
    let (mut ui, mut s) = start(component(Paged));
    let go = centre(&ui, 0);
    touch(&mut ui, TouchPhase::Down, go, ms(0));
    let pressed = render(&mut ui, &mut s);
    assert!(pressed.iter().all(|(_, k)| *k == Kind::Feedback), "pressing is only that: {pressed:?}");
    touch(&mut ui, TouchPhase::Up, go, ms(10));
    let damage = render(&mut ui, &mut s);
    let full: Vec<Rect> = damage.iter().filter(|(_, k)| *k == Kind::Full).map(|(r, _)| *r).collect();
    assert_eq!(full, [Rect::new(0, 0, W, H)], "{damage:?}");
    assert!(render(&mut ui, &mut s).is_empty());
}

#[test]
fn a_page_starts_afresh_and_the_first_one_is_no_change() {
    let (mut ui, mut s) = start(component(Paged));
    assert!(ui.page == Some(0));
    assert_eq!(render(&mut ui, &mut s), vec![], "nothing since the first frame");
    let field = centre(&ui, 1);
    tap(&mut ui, field, ms(0));
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    ui.key(KeyEvent::press(Key::Tab), ms(5));
    ui.key(KeyEvent::press(Key::Enter), ms(5));
    render(&mut ui, &mut s);
    assert_eq!(ui.purpose(), None, "the field that had focus went with its page");
}

#[test]
fn a_phase_reaches_components_all_the_way_down_and_what_they_do_with_it_shows() {
    use crate::component::{Component, Phase, Update, component};
    use crate::widgets::{column, text};

    #[derive(Clone)]
    struct Inner;

    impl Component for Inner {
        type State = u32;
        type Msg = ();
        type Out = u32;

        fn phase(&self, seen: &mut u32, phase: Phase) -> Update<(), u32> {
            *seen += 1;
            if phase == Phase::Sleeping {
                return Update::emit(*seen);
            }
            Update::none()
        }

        fn update(&self, _: &mut u32, _: ()) -> Update<(), u32> {
            Update::none()
        }

        fn view(&self, seen: &u32) -> Element<()> {
            text(format!("{seen}")).into()
        }
    }

    struct Outer;

    impl Component for Outer {
        type State = ();
        type Msg = u32;
        type Out = u32;

        fn update(&self, _: &mut (), n: u32) -> Update<u32, u32> {
            Update::emit(n * 10)
        }

        fn view(&self, _: &()) -> Element<u32> {
            column([component(Inner)]).into()
        }
    }

    let now = Duration::ZERO;
    let mut ui: Ui<u32> = Ui::new(component(Outer), 200, 100);
    ui.render();
    let before = ui.frame().pixels.clone();
    ui.phase(Phase::Hidden, now);
    assert!(ui.output().is_empty());
    assert!(ui.dirty());
    assert!(!ui.render().is_empty(), "the view showing the count changed");
    assert_ne!(ui.frame().pixels, before);
    ui.phase(Phase::Sleeping, now);
    assert_eq!(ui.output(), [20], "up through the parent");
}

#[test]
fn an_app_tile_is_as_wide_as_its_column_and_opens_when_tapped() {
    use crate::widgets::{Icon, Track, app_tile, grid};

    let tiles = [1u32, 2, 3, 4, 5].map(|n| app_tile(Icon::Gear, format!("App {n}")).on_press(n).into());
    let root: Element<u32> = grid([Track::Fr(1); 4], tiles).into();
    let mut ui = Ui::new(root, 400, 800);
    ui.render();
    let now = Duration::ZERO;
    let tap = |ui: &mut Ui<u32>, x, y| {
        for phase in [TouchPhase::Down, TouchPhase::Up] {
            ui.touch(Touch { finger: 1, at: Point::new(x, y), phase }, now);
        }
        ui.output()
    };
    assert_eq!(tap(&mut ui, 350, 20), [4], "the fourth of four columns");
    assert_eq!(tap(&mut ui, 50, 250), [5], "the fifth wraps to the next row");
}

#[test]
fn every_icon_is_centred_across_its_tile() {
    use crate::widgets::{Icon, app_tile};

    let on = |connected| Icon::Wifi { on: true, connected };
    let icons = [
        Icon::Home, on(true), on(false), Icon::Wifi { on: false, connected: false }, Icon::Gear, Icon::Power, Icon::Back, Icon::Pen(8), Icon::Eraser,
        Icon::Trash, Icon::Pulse, Icon::Squares, Icon::Pencil, Icon::Sun, Icon::Moon, Icon::Clock, Icon::World, Icon::Server, Icon::Tablet, Icon::Tag,
        Icon::Battery, Icon::Usb, Icon::Info, Icon::Key, Icon::Forward, Icon::Calculator, Icon::Calendar, Icon::Notes, Icon::QrCode, Icon::Gamepad, Icon::Snail, Icon::Bomb, Icon::Flag, Icon::Grid3x3, Icon::SquareTwo, Icon::Undo, Icon::Users,
        Icon::Robot, Icon::Network, Icon::Chess { piece: crate::widgets::ChessPiece::King, filled: false }, Icon::Chess { piece: crate::widgets::ChessPiece::Pawn, filled: true }, Icon::Divide, Icon::Times, Icon::Minus,
        Icon::Plus, Icon::Equals, Icon::Backspace, Icon::Shuffle, Icon::Repeat, Icon::RepeatOne, Icon::Playlist, Icon::PlaylistAdd, Icon::Disc,
        Icon::Microphone, Icon::Queue,
    ];
    for icon in icons {
        let root: Element<()> = app_tile(icon, "").into();
        let mut ui = Ui::new(root, 300, 200);
        ui.render();
        let frame = ui.frame();
        let inked: Vec<i32> = (0..300).filter(|&x| (0..200).any(|y| frame.get(x, y) < 128)).collect();
        let (left, right) = (inked[0], inked[inked.len() - 1]);
        assert!(((left + right) / 2 - 150).abs() <= 2, "{icon:?} is at {left}..{right}");
    }
}

#[test]
fn fitted_text_shrinks_to_fit_and_keeps_its_height_and_right_edge() {
    use crate::widgets::fit_text;

    let extent = |s: &str| {
        let root: Element<()> = fit_text(s, 150.0, 40.0).into();
        let mut ui = Ui::new(root, 300, 400);
        ui.render();
        let f = ui.frame();
        let inked: Vec<i32> = (0..300).filter(|&x| (0..400).any(|y| f.get(x, y) < 128)).collect();
        (inked[0], inked[inked.len() - 1])
    };
    let (left, right) = extent("12");
    assert!(right > 280 && left > 50, "a short one is big and at the right: {left}..{right}");
    let (left, right) = extent("123456789");
    assert!(right > 280 && left < 50, "a long one fills the line: {left}..{right}");
    let (left, right) = extent(&"1234567890".repeat(4));
    assert!(right > 280 && left == 0, "too long for the smallest, it shows its end: {left}..{right}");
}

mod selecting {
    use std::time::Duration;

    use super::*;
    use crate::widget::ClipboardOp;
    use crate::widgets::{Tail, fit_text, tail, text, text_area, text_input};

    const LONG: Duration = Duration::from_millis(600);

    fn press<O>(ui: &mut Ui<O>, x: i32, y: i32, phase: TouchPhase, now: Duration) {
        ui.touch(Touch { finger: 1, at: Point::new(x, y), phase }, now);
    }

    fn long_press<O: 'static>(ui: &mut Ui<O>, x: i32, y: i32) -> Duration {
        press(ui, x, y, TouchPhase::Down, Duration::ZERO);
        ui.tick(LONG);
        press(ui, x, y, TouchPhase::Up, LONG);
        ui.render();
        LONG
    }

    fn copied<O>(ui: &mut Ui<O>) -> Vec<String> {
        ui.clipboard_ops().into_iter().filter_map(|op| if let ClipboardOp::Copy(t) = op { Some(t) } else { None }).collect()
    }

    /// Taps the first item of the open menu, which is somewhere above the text, or the
    /// nth counting along the top of the menu.
    fn choose<O: 'static>(ui: &mut Ui<O>, item: usize, now: Duration) {
        let area = ui.menu_rects();
        let r = area[item];
        press(ui, r.x + r.w / 2, r.y + r.h / 2, TouchPhase::Down, now);
        press(ui, r.x + r.w / 2, r.y + r.h / 2, TouchPhase::Up, now);
        ui.render();
    }

    #[test]
    fn a_button_with_a_menu_offers_it_and_sends_whats_chosen() {
        let root: Element<u8> = column([crate::widgets::icon_button(crate::widgets::Icon::More).menu([("Stop", 1), ("Remove", 2)]).into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        press(&mut ui, 10, 10, TouchPhase::Down, Duration::ZERO);
        press(&mut ui, 10, 10, TouchPhase::Up, Duration::from_millis(50));
        ui.render();
        assert_eq!(ui.menu_rects().len(), 2);
        assert!(ui.output().is_empty(), "pressing only opens it");
        choose(&mut ui, 1, Duration::from_millis(100));
        assert_eq!(ui.output(), [2]);
    }

    #[test]
    fn a_menu_opened_as_the_keyboard_goes_stays_open() {
        // Tapping the button takes focus from the field, so the keyboard goes as the menu opens.
        let root: Element<u8> = column([
            crate::widgets::icon_button(crate::widgets::Icon::More).menu([("Stop", 1), ("Remove", 2)]).into(),
            text_input("").autofocus().into(),
        ])
        .into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        ui.set_insets(300);
        ui.render();
        assert!(ui.purpose().is_some());
        press(&mut ui, 10, 10, TouchPhase::Down, Duration::ZERO);
        press(&mut ui, 10, 10, TouchPhase::Up, Duration::from_millis(50));
        ui.render();
        assert!(ui.purpose().is_none());
        ui.set_insets(0);
        ui.render();
        assert_eq!(ui.menu_rects().len(), 2);
        choose(&mut ui, 1, Duration::from_millis(100));
        assert_eq!(ui.output(), [2]);
    }

    #[test]
    fn a_long_press_selects_a_word_and_offers_to_copy_it() {
        let root: Element<()> = column([space(0, 300).into(), text("hello world").selectable().into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        let now = long_press(&mut ui, 20, 320);
        assert_eq!(ui.menu_rects().len(), 2, "copy and all");
        choose(&mut ui, 0, now);
        assert_eq!(copied(&mut ui), ["hello"]);
        assert!(ui.menu_rects().is_empty(), "choosing closes it");
    }

    #[test]
    fn text_that_isnt_selectable_does_nothing_and_moving_cancels_a_long_press() {
        let root: Element<()> = column([space(0, 300).into(), text("hello").into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        long_press(&mut ui, 20, 320);
        assert!(ui.menu_rects().is_empty());

        let root: Element<()> = column([space(0, 300).into(), text("hello").selectable().into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        press(&mut ui, 20, 320, TouchPhase::Down, Duration::ZERO);
        press(&mut ui, 20, 420, TouchPhase::Move, Duration::from_millis(100));
        ui.tick(LONG);
        assert!(ui.menu_rects().is_empty());
    }

    #[test]
    fn fitted_text_selects_all_of_itself() {
        let root: Element<()> = column([space(0, 300).into(), fit_text("12345", 60.0, 30.0).selectable().into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        let now = long_press(&mut ui, 590, 320);
        assert_eq!(ui.menu_rects().len(), 1, "just copy");
        choose(&mut ui, 0, now);
        assert_eq!(copied(&mut ui), ["12345"]);
    }

    #[test]
    fn a_tap_elsewhere_ends_a_selection_and_goes_through_the_menu() {
        let pressed = |n: u32| n;
        let root: Element<u32> = column([
            space(0, 300).into(),
            text("hello world").selectable().into(),
            space(0, 200).into(),
            button("Elsewhere").on_press(pressed(7)).into(),
        ])
        .into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        let before = ui.frame().pixels.clone();
        let now = long_press(&mut ui, 20, 320);
        assert_ne!(ui.frame().pixels, before);
        press(&mut ui, 300, 590, TouchPhase::Down, now);
        press(&mut ui, 300, 590, TouchPhase::Up, now);
        ui.render();
        assert_eq!(ui.output(), [7], "the touch carried on to the button");
        assert!(ui.menu_rects().is_empty());
        assert_eq!(ui.frame().pixels, before, "the selection and the menu are gone");
    }

    /// A text area with this in it, far enough down for a menu to go above.
    fn area_with(content: &'static str) -> Ui<String> {
        struct Note(&'static str);
        impl Component for Note {
            type State = String;
            type Msg = String;
            type Out = String;
            fn mount(&self, state: &mut String) -> Task<String> {
                *state = self.0.to_owned();
                Task::none()
            }
            fn update(&self, state: &mut String, msg: String) -> Update<String, String> {
                *state = msg.clone();
                Update::emit(msg)
            }
            fn view(&self, state: &String) -> Element<String> {
                column([space(0, 300).into(), text_area(state.clone()).height(200).on_change(|s| s).into()]).into()
            }
        }
        let mut ui = Ui::new(component(Note(content)), 600, 800);
        ui.render();
        ui
    }

    fn tap<O: 'static>(ui: &mut Ui<O>, x: i32, y: i32, now: Duration) {
        press(ui, x, y, TouchPhase::Down, now);
        press(ui, x, y, TouchPhase::Up, now);
        ui.render();
    }

    #[test]
    fn a_tap_in_the_field_keeps_the_menu_and_says_where_to_paste() {
        let mut ui = area_with("one two three");
        let now = long_press(&mut ui, 40, 330);
        assert_eq!(ui.menu_rects().len(), 4, "cut, copy, paste and all");

        tap(&mut ui, 500, 330, now);
        assert_eq!(ui.menu_rects().len(), 2, "nothing's selected now, so paste and all");

        choose(&mut ui, 0, now);
        let node = ui.clipboard_ops().into_iter().find_map(|op| if let ClipboardOp::Paste(n) = op { Some(n) } else { None }).expect("it asked");
        ui.pasted(node, "!".to_owned(), now);
        ui.render();
        assert_eq!(ui.output().last().unwrap(), "one two three!", "it went where the tap put the cursor");
    }

    #[test]
    fn a_tap_near_a_handle_moves_the_cursor_too() {
        let mut ui = area_with("one two three");
        let now = long_press(&mut ui, 40, 330);
        let selected = ui.frame().pixels.clone();
        tap(&mut ui, 70, 330, now);
        assert_eq!(ui.menu_rects().len(), 2, "the word isn't selected any more");
        assert_ne!(ui.frame().pixels, selected);
    }

    #[test]
    fn dragging_a_handle_takes_the_menu_away_until_the_finger_lifts() {
        let mut ui = area_with("one two three");
        let now = long_press(&mut ui, 40, 330);
        let selected = ui.frame().pixels.clone();
        press(&mut ui, 60, 330, TouchPhase::Down, now);
        assert_eq!(ui.menu_rects().len(), 4, "it could still be a tap");
        press(&mut ui, 120, 330, TouchPhase::Move, now);
        assert!(ui.menu_rects().is_empty());
        press(&mut ui, 120, 330, TouchPhase::Up, now);
        assert_eq!(ui.menu_rects().len(), 4, "there's a selection to offer it for");
        ui.render();
        assert_ne!(ui.frame().pixels, selected);
    }

    #[test]
    fn a_long_press_on_another_word_starts_again() {
        let mut ui = area_with("one two three");
        let now = long_press(&mut ui, 40, 330);
        press(&mut ui, 400, 330, TouchPhase::Down, now);
        ui.tick(now + LONG);
        press(&mut ui, 400, 330, TouchPhase::Up, now + LONG);
        assert_eq!(ui.menu_rects().len(), 4);
        choose(&mut ui, 1, now + LONG);
        assert_eq!(copied(&mut ui), ["three"]);
    }

    #[test]
    fn a_tap_on_text_thats_only_shown_ends_it_and_the_menu() {
        let root: Element<()> = column([space(0, 300).into(), text("hello world").selectable().into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        let before = ui.frame().pixels.clone();
        let now = long_press(&mut ui, 20, 320);
        assert_eq!(ui.menu_rects().len(), 2);
        tap(&mut ui, 300, 320, now);
        assert!(ui.menu_rects().is_empty());
        assert_eq!(ui.frame().pixels, before);
    }

    #[test]
    fn a_tap_on_another_field_closes_the_menu() {
        let root: Element<()> = column([space(0, 300).into(), text_area("one two").height(100).into(), space(0, 50).into(), text_area("three").height(100).into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        let now = long_press(&mut ui, 40, 330);
        assert_eq!(ui.menu_rects().len(), 4);
        tap(&mut ui, 40, 480, now);
        assert!(ui.menu_rects().is_empty());
    }

    #[test]
    fn a_secret_field_only_offers_to_paste() {
        let root: Element<()> = column([space(0, 300).into(), text_input("hunter2").secret(true).into()]).into();
        let mut ui = Ui::new(root, 600, 800);
        ui.render();
        long_press(&mut ui, 40, 320);
        assert_eq!(ui.menu_rects().len(), 1);
    }

    mod progress_bars {
        use super::*;
        use crate::widgets::progress_bar;

        #[test]
        fn a_tap_seeks_to_the_step_under_it() {
            let root: Element<u32> = column([space(0, 100).into(), progress_bar(10, 40).on_seek(|step| step).into()]).into();
            let mut ui = Ui::new(root, 600, 400);
            ui.render();
            tap(&mut ui, 450, 140, Duration::ZERO);
            assert_eq!(ui.output(), [30]);
        }

        #[test]
        fn a_drag_seeks_once_where_it_lifts() {
            let root: Element<u32> = column([space(0, 100).into(), progress_bar(10, 40).on_seek(|step| step).into()]).into();
            let mut ui = Ui::new(root, 600, 400);
            ui.render();
            press(&mut ui, 100, 140, TouchPhase::Down, Duration::ZERO);
            press(&mut ui, 300, 140, TouchPhase::Move, Duration::ZERO);
            press(&mut ui, 450, 140, TouchPhase::Up, Duration::ZERO);
            assert_eq!(ui.output(), [30]);
        }

        #[test]
        fn it_is_filled_thickly_up_to_its_value_and_a_thin_line_after() {
            let root: Element<()> = column([progress_bar(10, 40).into()]).into();
            let mut ui = Ui::new(root, 400, 100);
            ui.render();
            let frame = ui.frame();
            let inked = |x: i32| (0..100).filter(|&y| frame.get(x, y) < 128).count();
            assert!(inked(50) >= 10, "filled at a quarter's left: {}", inked(50));
            assert!((1..=3).contains(&inked(300)), "a line further on: {}", inked(300));
        }
    }

    mod context_menus {
        use super::*;
        use crate::widgets::{context_menu, on_long_press, scroll};

        /// A button with a menu on it, in a tall column.
        fn held() -> Ui<u32> {
            let root: Element<u32> = column([
                space(0, 300).into(),
                context_menu(button("Hold me").on_press(1)).item("Rename", 2).item("Delete", 3).into(),
                space(0, 200).into(),
                button("Elsewhere").on_press(4).into(),
            ])
            .into();
            let mut ui = Ui::new(root, 600, 800);
            ui.render();
            ui
        }

        #[test]
        fn a_long_press_offers_the_items_and_the_button_doesnt_fire() {
            let mut ui = held();
            let now = long_press(&mut ui, 50, 330);
            let rects = ui.menu_rects();
            assert_eq!(rects.len(), 2);
            assert_eq!(rects[0].x, rects[1].x, "one under another");
            assert!(ui.output().is_empty(), "the finger lifting does nothing");
            choose(&mut ui, 1, now);
            assert_eq!(ui.output(), [3]);
            assert!(ui.menu_rects().is_empty());
        }

        /// A button whose long press sends a message of its own.
        fn held_for_a_message() -> Ui<u32> {
            let root: Element<u32> = column([space(0, 300).into(), on_long_press(button("Hold me").on_press(1), 5).into()]).into();
            let mut ui = Ui::new(root, 600, 800);
            ui.render();
            ui
        }

        #[test]
        fn a_long_press_can_send_a_message_and_the_button_doesnt_fire() {
            let mut ui = held_for_a_message();
            long_press(&mut ui, 50, 330);
            assert_eq!(ui.output(), [5]);
            assert!(ui.menu_rects().is_empty(), "no menu");
        }

        #[test]
        fn a_tap_on_a_button_with_a_long_press_is_still_a_tap() {
            let mut ui = held_for_a_message();
            tap(&mut ui, 50, 330, Duration::ZERO);
            ui.tick(LONG);
            assert_eq!(ui.output(), [1]);
        }

        #[test]
        fn a_tap_is_still_a_tap() {
            let mut ui = held();
            tap(&mut ui, 50, 330, Duration::ZERO);
            ui.tick(LONG);
            assert_eq!(ui.output(), [1]);
            assert!(ui.menu_rects().is_empty());
        }

        #[test]
        fn a_touch_off_the_menu_only_closes_it() {
            let mut ui = held();
            let now = long_press(&mut ui, 50, 330);
            tap(&mut ui, 50, 590, now);
            assert!(ui.menu_rects().is_empty());
            assert!(ui.output().is_empty(), "the button under it wasn't pressed");
            tap(&mut ui, 50, 590, now);
            assert_eq!(ui.output(), [4]);
        }

        #[test]
        fn it_works_on_text_that_ignores_touches() {
            let root: Element<u32> = column([space(0, 300).into(), context_menu(text("Just words")).item("Rename", 2).into()]).into();
            let mut ui = Ui::new(root, 600, 800);
            ui.render();
            let now = long_press(&mut ui, 20, 320);
            choose(&mut ui, 0, now);
            assert_eq!(ui.output(), [2]);
        }

        fn in_a_list() -> Ui<u32> {
            let rows = (0..40).map(|i| context_menu(button(format!("Row {i}")).on_press(i)).item("Rename", 100 + i).into());
            let mut ui = Ui::new(scroll(column(rows)).into(), 600, 800);
            ui.render();
            ui
        }

        #[test]
        fn in_a_list_it_works_and_moving_makes_it_a_scroll() {
            let mut ui = in_a_list();
            let now = long_press(&mut ui, 50, 30);
            choose(&mut ui, 0, now);
            assert_eq!(ui.output(), [100]);

            press(&mut ui, 50, 300, TouchPhase::Down, now);
            press(&mut ui, 50, 100, TouchPhase::Move, now + Duration::from_millis(100));
            ui.tick(now + LONG);
            assert!(ui.menu_rects().is_empty());
            press(&mut ui, 50, 100, TouchPhase::Up, now + LONG);
            assert!(ui.output().is_empty());
        }

        #[test]
        fn scrolling_with_the_finger_still_down_closes_it() {
            let mut ui = in_a_list();
            press(&mut ui, 50, 300, TouchPhase::Down, Duration::ZERO);
            ui.tick(LONG);
            assert_eq!(ui.menu_rects().len(), 1);
            press(&mut ui, 50, 100, TouchPhase::Move, LONG);
            assert!(ui.menu_rects().is_empty());
        }
    }

    #[test]
    fn a_tile_stays_the_same_size_whatever_its_detail_says() {
        use crate::widgets::{Icon, app_tile};
        let tile = |detail: &str| -> Element<u32> { column([app_tile(Icon::Usb, "USB").detail(detail.to_owned()).boxed().primary().on_press(1).into(), button("Below").on_press(2).into()]).into() };
        let mut ui = Ui::new(tile("Network"), 300, 800);
        ui.render();
        let short = ui.frame().pixels.clone();
        ui.set_root(tile("something far too long to fit on one line of a tile like this one"));
        ui.render();
        assert_ne!(ui.frame().pixels, short);
        // The button below hasn't moved: a press where it was still lands on it.
        tap(&mut ui, 30, 240, Duration::ZERO);
        ui.tick(LONG);
        assert_eq!(ui.output(), [2]);
    }

    #[test]
    fn a_selection_holds_a_tail_still() {
        fn log(lines: &[&str]) -> Tail {
            tail(lines.iter().map(|l| l.to_string()), theme::body()).selectable()
        }
        let mut ui: Ui<()> = Ui::new(log(&["first line", "second line"]).into(), 600, 800);
        ui.render();
        long_press(&mut ui, 20, 10);
        let held = ui.frame().pixels.clone();
        ui.set_root(log(&["first line", "second line", "third line"]).into());
        ui.render();
        // The menu stays where it was, and the new line doesn't show.
        assert_eq!(ui.frame().pixels, held);
    }

    #[test]
    fn cutting_and_pasting_change_a_text_area() {
        let mut ui = area_with("one two");
        let now = long_press(&mut ui, 40, 330);
        assert_eq!(ui.menu_rects().len(), 4, "cut, copy, paste and all");
        choose(&mut ui, 0, now);
        ui.render();
        assert_eq!(copied(&mut ui), ["one"]);
        assert_eq!(ui.output(), [" two"]);

        // Past the end, the nearest word is selected. Paste asks, and the clipboard's
        // text takes its place.
        let now = long_press(&mut ui, 400, 330);
        choose(&mut ui, 2, now);
        let node = ui.clipboard_ops().into_iter().find_map(|op| if let ClipboardOp::Paste(n) = op { Some(n) } else { None }).expect("it asked");
        ui.pasted(node, "!".to_owned(), now);
        ui.render();
        let out = ui.output();
        assert!(out.last().unwrap().contains('!'), "{out:?}");
    }
}

#[test]
fn a_detail_wraps_only_on_to_the_lines_it_is_given_and_needs() {
    let height = |detail: &str, lines: usize| {
        let root: Element<()> = column([list_item("key").detail(detail.to_owned()).detail_lines(lines).on_press(()).into()]).into();
        let mut ui = Ui::new(root, W, H);
        ui.render();
        let mut order = Vec::new();
        ui.tree.focusables(&mut order);
        ui.tree.find(order[0]).unwrap().size.h
    };
    let long = "SHA256:+DiY3wvvV6TuJJhbpZisF/0uLz3kV8bZaqyPptEK13EBUiG7JV+9Zxzt ".repeat(3);
    assert_eq!(height("short", 2), height("short", 1));
    assert!(height(&long, 2) > height(&long, 1));
    assert!(height(&long, 9) > height(&long, 2));
}

#[test]
fn text_that_keeps_its_lines_is_as_tall_whatever_it_says() {
    let height = |said: &str| {
        let root: Element<()> = column([text(said.to_owned()).keep_lines(3).into(), button("below").on_press(()).into()]).into();
        let mut ui = Ui::new(root, W, H);
        ui.render();
        centre(&ui, 0).y
    };
    let long = "words that go on for a while ".repeat(20);
    assert_eq!(height(""), height("short"));
    assert_eq!(height("short"), height(&long));
}

#[test]
fn a_field_given_shorter_text_shows_it() {
    let field = |v: &str| -> Element<()> { column([text_input(v).into()]).into() };
    let mut ui = Ui::new(field(&"a long address that goes well past the end of the field ".repeat(3)), W, H);
    ui.render();
    ui.set_root(field("short"));
    ui.render();
    let f = ui.frame();
    let ink = (12..W / 3).flat_map(|x| (12..68).map(move |y| (x, y))).filter(|&(x, y)| f.get(x, y) < 128).count();
    assert!(ink > 200, "the short text shows at the start of the field ({ink} dark pixels)");
}

fn tap_any<O: 'static>(ui: &mut Ui<O>, at: Point, now: Duration) {
    ui.touch(Touch { finger: 0, at, phase: TouchPhase::Down }, now);
    ui.touch(Touch { finger: 0, at, phase: TouchPhase::Up }, now);
}

/// The pixels inside a field at the top of the screen, without its border.
fn inside_field(ui: &Ui<String>) -> Vec<u8> {
    let f = ui.frame();
    (12..60).flat_map(|y| (16..W - 16).map(move |x| (x, y))).map(|(x, y)| f.get(x, y)).collect()
}

const LONG: &str = "https://en.wikipedia.org/wiki/E_Ink_with_a_path_that_goes_on_well_past_the_end_of_the_field";

fn field_and_room(field: crate::widgets::TextInput<String>) -> Element<String> {
    column([field.into(), space(0, 600).into()]).into()
}

#[test]
fn shift_and_the_arrows_select() {
    let mut ui = Ui::new(field_and_room(text_input("hello world").on_change(|s| s)).into(), W, H);
    ui.render();
    tap_any(&mut ui, Point::new(100, 40), ms(0));
    let shifted = |key| KeyEvent { modifiers: crate::input::Modifiers { shift: true, ..Default::default() }, ..KeyEvent::press(key) };
    ui.key(KeyEvent::press(Key::End), ms(1));
    for _ in 0..5 {
        ui.key(shifted(Key::Left), ms(2));
    }
    ui.key(KeyEvent::char('x'), ms(3));
    assert_eq!(ui.output().last().map(String::as_str), Some("hello x"));
    ui.key(shifted(Key::Home), ms(4));
    ui.key(KeyEvent::char('y'), ms(5));
    assert_eq!(ui.output().last().map(String::as_str), Some("y"));
}

#[test]
fn sliding_a_finger_across_a_field_shows_whats_past_its_edge_and_leaving_it_shows_its_start() {
    let mut start = Ui::new(field_and_room(text_input(LONG)).into(), W, H);
    start.render();

    let mut ui = Ui::new(field_and_room(text_input(LONG)).into(), W, H);
    ui.render();
    tap_any(&mut ui, Point::new(W - 40, 40), ms(0));
    ui.key(KeyEvent::press(Key::End), ms(1));
    ui.render();
    assert_ne!(inside_field(&ui), inside_field(&start), "typing at the end, it shows the end");
    // A finger slides the text right, as far as it goes.
    ui.touch(Touch { finger: 0, at: Point::new(100, 40), phase: TouchPhase::Down }, ms(100));
    ui.touch(Touch { finger: 0, at: Point::new(300, 40), phase: TouchPhase::Move }, ms(150));
    ui.touch(Touch { finger: 0, at: Point::new(W * 4, 40), phase: TouchPhase::Move }, ms(200));
    ui.touch(Touch { finger: 0, at: Point::new(W * 4, 40), phase: TouchPhase::Up }, ms(250));
    ui.render();
    let shows = inside_field(&ui);
    let same = shows.iter().zip(inside_field(&start)).filter(|(a, b)| **a == *b).count();
    assert!(same * 100 / shows.len() >= 99, "it shows the start, with the cursor somewhere in it");

    // Typing at the end again, then leaving the field: its start.
    ui.key(KeyEvent::press(Key::End), ms(300));
    ui.render();
    assert_ne!(inside_field(&ui), inside_field(&start));
    tap_any(&mut ui, Point::new(100, 400), ms(400));
    ui.render();
    assert_eq!(inside_field(&ui), inside_field(&start));
}

#[test]
fn a_field_that_selects_all_on_focus_is_replaced_by_whats_typed() {
    let mut start = Ui::new(field_and_room(text_input(LONG)).into(), W, H);
    start.render();
    let mut ui = Ui::new(field_and_room(text_input(LONG).on_change(|s| s).select_all_on_focus()).into(), W, H);
    ui.render();
    tap_any(&mut ui, Point::new(W - 40, 40), ms(0));
    ui.render();
    // Selected, it's inverted, but it's the start that shows: the same text, dark for light.
    let band = |ui: &Ui<String>| -> Vec<bool> { (28..52).flat_map(|y| (16..W - 16).map(move |x| (x, y))).map(|(x, y)| ui.frame().get(x, y) < 128).collect() };
    let (a, b) = (band(&ui), band(&start));
    let flipped = a.iter().zip(&b).filter(|(x, y)| x != y).count();
    assert!(flipped * 100 / a.len() >= 97, "inverted, as selected, at the start ({}%)", flipped * 100 / a.len());
    ui.key(KeyEvent::char('x'), ms(10));
    assert_eq!(ui.output().last().map(String::as_str), Some("x"));
}

#[test]
fn a_finger_sliding_a_field_leaves_its_cursor_and_a_tap_puts_it_down_as_it_lifts() {
    let mut ui = Ui::new(field_and_room(text_input("hello world").on_change(|s| s)).into(), W, H);
    ui.render();
    tap_any(&mut ui, Point::new(W - 40, 40), ms(0));
    ui.key(KeyEvent::press(Key::End), ms(1));
    // The text fits, so sliding it can't move it: still, the cursor stays at the end.
    ui.touch(Touch { finger: 0, at: Point::new(60, 40), phase: TouchPhase::Down }, ms(100));
    ui.touch(Touch { finger: 0, at: Point::new(300, 40), phase: TouchPhase::Move }, ms(150));
    ui.touch(Touch { finger: 0, at: Point::new(300, 40), phase: TouchPhase::Up }, ms(200));
    ui.key(KeyEvent::char('!'), ms(300));
    assert_eq!(ui.output().last().map(String::as_str), Some("hello world!"));
    // A tap near the start: once it lifts, the cursor's there.
    ui.touch(Touch { finger: 0, at: Point::new(20, 40), phase: TouchPhase::Down }, ms(400));
    ui.touch(Touch { finger: 0, at: Point::new(20, 40), phase: TouchPhase::Up }, ms(450));
    ui.key(KeyEvent::char('>'), ms(500));
    assert_eq!(ui.output().last().map(String::as_str), Some(">hello world!"));
}


/// A finger that moves a little where it is changes nothing, and most touches are that:
/// nothing's laid out, painted or compared for it.
#[test]
fn a_finger_moving_where_it_is_asks_for_no_frame() {
    let (mut ui, mut s) = start(button("Press").on_press(()).into());
    let at = centre(&ui, 0);
    touch(&mut ui, TouchPhase::Down, at, ms(0));
    assert!(!render(&mut ui, &mut s).is_empty(), "the press shows");
    for dx in 1..6 {
        touch(&mut ui, TouchPhase::Move, Point::new(at.x + dx, at.y), ms(10 * dx as u64));
        assert!(!ui.dirty(), "still pressed, as it shows");
    }
    touch(&mut ui, TouchPhase::Up, Point::new(at.x + 5, at.y), ms(100));
    assert!(ui.dirty());
    let let_go = render(&mut ui, &mut s);
    assert!(!let_go.is_empty() && let_go.iter().all(|(_, k)| *k == Kind::Feedback), "{let_go:?}");
}

#[test]
fn a_touch_on_what_takes_none_asks_for_no_frame() {
    let (mut ui, _) = start(column([text("Only to be read").into(), space(0, 400).into()]).into());
    for at in [Point::new(60, 20), Point::new(W - 5, H - 5)] {
        touch(&mut ui, TouchPhase::Down, at, ms(0));
        touch(&mut ui, TouchPhase::Move, Point::new(at.x, at.y - 3), ms(10));
        touch(&mut ui, TouchPhase::Up, at, ms(20));
        assert!(!ui.dirty(), "{at:?}");
    }
}

#[test]
fn a_finger_dragging_a_scroll_container_asks_for_a_frame_only_as_it_lifts() {
    let (mut ui, mut s) = start(component(List));
    let at = centre(&ui, 2);
    touch(&mut ui, TouchPhase::Down, at, ms(0));
    assert!(!ui.dirty(), "the press waits");
    for step in 1..=10 {
        touch(&mut ui, TouchPhase::Move, Point::new(at.x, at.y - 20 * step), ms(5 * step as u64));
        assert!(!ui.dirty(), "paged: nothing moves at {step}");
    }
    touch(&mut ui, TouchPhase::Up, Point::new(at.x, at.y - 200), ms(80));
    assert!(ui.dirty());
    assert!(!render(&mut ui, &mut s).is_empty(), "the page turns");
}

#[test]
fn a_finger_moving_on_a_held_key_asks_for_no_frame() {
    let mut keys = Ui::new(crate::keyboard::keyboard(Purpose::Text), W, crate::keyboard::HEIGHT);
    keys.render();
    let at = Point::new(W / 2, crate::keyboard::HEIGHT / 2);
    keys.touch(Touch { finger: 0, at, phase: TouchPhase::Down }, ms(0));
    let pressed = keys.render();
    assert!(!pressed.is_empty() && pressed.iter().all(|(_, k)| *k == Kind::Feedback), "{pressed:?}");
    keys.touch(Touch { finger: 0, at: Point::new(at.x + 2, at.y + 1), phase: TouchPhase::Move }, ms(10));
    assert!(!keys.dirty(), "the same key, still held");
    // Off it, the key lets go, which shows.
    keys.touch(Touch { finger: 0, at: Point::new(at.x, 4), phase: TouchPhase::Move }, ms(20));
    assert!(keys.dirty());
    assert!(!keys.render().is_empty());
}

#[test]
fn a_finger_resting_in_a_field_asks_for_no_frame() {
    let mut ui = Ui::new(field_and_room(text_input("hello world").on_change(|s| s)).into(), W, H);
    ui.render();
    tap_any(&mut ui, Point::new(100, 40), ms(0));
    ui.render();
    ui.touch(Touch { finger: 0, at: Point::new(100, 40), phase: TouchPhase::Down }, ms(100));
    ui.render();
    ui.touch(Touch { finger: 0, at: Point::new(103, 41), phase: TouchPhase::Move }, ms(120));
    assert!(!ui.dirty());
    // Slid along, the text is looked at again, as it may have moved.
    ui.touch(Touch { finger: 0, at: Point::new(300, 40), phase: TouchPhase::Move }, ms(140));
    assert!(ui.dirty());
}

/// Tab with one thing to go to leaves focus where it is, and shows it there.
#[test]
fn tab_shows_the_ring_on_the_only_thing_that_takes_focus() {
    let (mut ui, mut s) = start(column([button("Only").on_press(()).into(), space(0, 300).into()]).into());
    ui.key(KeyEvent::press(Key::Tab), ms(0));
    assert!(!render(&mut ui, &mut s).is_empty(), "the ring shows");
    let ringed = ui.frame().pixels.clone();
    tap(&mut ui, Point::new(W - 5, H - 5), ms(10));
    assert!(!render(&mut ui, &mut s).is_empty(), "and goes at a touch");
    assert!(ui.focused().is_some());
    ui.key(KeyEvent::press(Key::Tab), ms(20));
    assert!(ui.dirty());
    render(&mut ui, &mut s);
    assert_eq!(ui.frame().pixels, ringed, "back as it was");
    // A key nothing takes changes nothing.
    ui.key(KeyEvent::press(Key::F(5)), ms(30));
    assert!(!ui.dirty());
}

/// Buttons in rows for the arrows to move among, a back arrow, and a dialog or a tray
/// that can be up.
#[derive(Default)]
struct Pad {
    dialog: bool,
    tray: bool,
}

#[derive(Default)]
struct PadState {
    pressed: Vec<&'static str>,
    /// The tray was put away.
    dismissed: bool,
}

#[derive(Clone)]
enum PadMsg {
    Press(&'static str),
    Dismiss,
}

impl Component for Pad {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, s: &mut PadState, msg: PadMsg) -> Update<PadMsg, ()> {
        match msg {
            PadMsg::Press(name) => s.pressed.push(name),
            PadMsg::Dismiss => s.dismissed = true,
        }
        Update::none()
    }

    fn view(&self, s: &PadState) -> Element<PadMsg> {
        use crate::widgets::{Icon, icon_button, row, tray};
        let content = column([
            icon_button(Icon::Back).on_press(PadMsg::Press("back")).into(),
            row([button("A").on_press(PadMsg::Press("A")).into(), button("B").on_press(PadMsg::Press("B")).into()]).spacing(100).into(),
            button("Wide one").on_press(PadMsg::Press("wide")).into(),
        ])
        .spacing(40)
        .padding(20);
        let dialog = self.dialog.then(|| dialog("Sure?").button("Yes", PadMsg::Press("yes")));
        let inner = modal(content, dialog);
        let up = (self.tray && !s.dismissed).then(|| Element::from(button("In the tray").on_press(PadMsg::Press("tray"))));
        let mut t = tray(inner, up);
        t = t.on_dismiss(PadMsg::Dismiss);
        t.into()
    }
}

fn pressed(ui: &Ui) -> Vec<&'static str> {
    live::<Pad>(&ui.tree).unwrap().pressed.clone()
}

/// The label of the focused widget's message, by pressing it with Enter.
fn press_focused(ui: &mut Ui, now: Duration) -> &'static str {
    assert!(ui.key(KeyEvent::press(Key::Enter), now));
    *pressed(ui).last().unwrap()
}

#[test]
fn arrows_move_focus_by_direction_starting_from_the_top() {
    let (mut ui, _) = start(component(Pad::default()));
    assert!(ui.key(KeyEvent::press(Key::Down), ms(0)));
    assert!(ui.focus_visible);
    assert_eq!(press_focused(&mut ui, ms(1)), "back", "nothing focused: the first on the screen");
    ui.key(KeyEvent::press(Key::Down), ms(10));
    assert_eq!(press_focused(&mut ui, ms(11)), "A");
    ui.key(KeyEvent::press(Key::Right), ms(20));
    assert_eq!(press_focused(&mut ui, ms(21)), "B");
    ui.key(KeyEvent::press(Key::Down), ms(30));
    assert_eq!(press_focused(&mut ui, ms(31)), "wide");
    ui.key(KeyEvent::press(Key::Up), ms(40));
    assert_eq!(press_focused(&mut ui, ms(41)), "A", "the nearer of the two above");
    // At an edge, focus comes round to the other end of the row.
    assert!(ui.key(KeyEvent::press(Key::Left), ms(50)));
    assert_eq!(press_focused(&mut ui, ms(51)), "B");
    assert!(ui.key(KeyEvent::press(Key::Right), ms(60)));
    assert_eq!(press_focused(&mut ui, ms(61)), "A");
}

#[test]
fn after_a_touch_an_arrow_shows_the_ring_before_it_moves() {
    let (mut ui, _) = start(component(Pad::default()));
    ui.key(KeyEvent::press(Key::Down), ms(0));
    ui.key(KeyEvent::press(Key::Down), ms(10));
    tap(&mut ui, Point::new(W - 5, H - 5), ms(20));
    assert!(!ui.focus_visible);
    ui.key(KeyEvent::press(Key::Right), ms(30));
    assert!(ui.focus_visible);
    assert_eq!(press_focused(&mut ui, ms(31)), "A", "shown where it was, not moved");
}

#[test]
fn escape_presses_the_screens_back_arrow_and_is_otherwise_the_systems() {
    let (mut ui, _) = start(component(Pad::default()));
    assert!(ui.key(KeyEvent::press(Key::Escape), ms(0)));
    assert_eq!(pressed(&ui), ["back"]);
    // Without a back arrow, the key isn't taken: an app's tree hands Escape to the system as Back.
    let (mut bare, _) = start(component(Form));
    assert!(!bare.key(KeyEvent::press(Key::Escape), ms(0)));
    assert!(!bare.key(KeyEvent { state: KeyState::Released, ..KeyEvent::press(Key::Escape) }, ms(1)), "nor its release");
}

#[test]
fn escape_puts_a_tray_away_but_leaves_a_dialog_to_its_buttons() {
    let (mut ui, mut s) = start(component(Pad { tray: true, dialog: false }));
    assert!(ui.key(KeyEvent::press(Key::Escape), ms(0)));
    render(&mut ui, &mut s);
    assert!(live::<Pad>(&ui.tree).unwrap().dismissed, "the tray is put away");
    assert!(pressed(&ui).is_empty(), "and the back arrow behind it isn't pressed");

    ui.set_root(component(Pad { tray: false, dialog: true }));
    render(&mut ui, &mut s);
    assert!(ui.key(KeyEvent::press(Key::Escape), ms(10)), "taken");
    assert!(pressed(&ui).is_empty(), "but nothing pressed");
    ui.key(KeyEvent::press(Key::Down), ms(20));
    assert_eq!(press_focused(&mut ui, ms(21)), "yes", "the arrows reach only the dialog's buttons");
}

/// A long column of buttons, in a scroll container.
struct Long;

impl Component for Long {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, s: &mut PadState, msg: PadMsg) -> Update<PadMsg, ()> {
        if let PadMsg::Press(name) = msg {
            s.pressed.push(name);
        }
        Update::none()
    }

    fn view(&self, _: &PadState) -> Element<PadMsg> {
        const NAMES: [&str; 30] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29"];
        scroll(column(NAMES.iter().map(|n| button(*n).on_press(PadMsg::Press(n)).into())).spacing(20)).into()
    }
}

fn long_pressed(ui: &Ui) -> Vec<&'static str> {
    live::<Long>(&ui.tree).unwrap().pressed.clone()
}

#[test]
fn page_keys_turn_the_page_and_focus_goes_with_it() {
    let (mut ui, mut s) = start(component(Long));
    // Nothing focused: the page turns all the same.
    assert!(ui.key(KeyEvent::press(Key::PageDown), ms(0)));
    let turned = render(&mut ui, &mut s);
    assert!(!turned.is_empty());
    assert_eq!(ui.focused(), None);
    ui.key(KeyEvent::press(Key::Down), ms(10));
    ui.key(KeyEvent::press(Key::Enter), ms(11));
    let first_on_page2: usize = long_pressed(&ui)[0].parse().unwrap();
    assert!(first_on_page2 > 3, "the first button on the second page, not the first of all: {first_on_page2}");
    // Focused, the page turns and focus goes to the first on the new page.
    ui.key(KeyEvent::press(Key::PageDown), ms(20));
    ui.key(KeyEvent::press(Key::Enter), ms(21));
    let first_on_page3: usize = long_pressed(&ui)[1].parse().unwrap();
    assert!(first_on_page3 > first_on_page2 + 3, "{first_on_page3} after {first_on_page2}");
    ui.key(KeyEvent::press(Key::PageUp), ms(30));
    ui.key(KeyEvent::press(Key::Enter), ms(31));
    assert_eq!(long_pressed(&ui)[2].parse::<usize>().unwrap(), first_on_page2, "back a page");
}

#[test]
fn arrows_past_the_page_scroll_the_focus_into_view() {
    let (mut ui, mut s) = start(component(Long));
    for i in 0..12 {
        ui.key(KeyEvent::press(Key::Down), ms(i * 10));
        render(&mut ui, &mut s);
    }
    let f = ui.focused().unwrap();
    let shows = ui.shows(f).unwrap();
    assert_eq!(Some(shows), ui.rect_of(f), "all of it on the screen");
}

/// A button above a long list that scrolls.
struct Headed;

impl Component for Headed {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, s: &mut PadState, msg: PadMsg) -> Update<PadMsg, ()> {
        if let PadMsg::Press(name) = msg {
            s.pressed.push(name);
        }
        Update::none()
    }

    fn view(&self, _: &PadState) -> Element<PadMsg> {
        use crate::widgets::expand;
        const NAMES: [&str; 30] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29"];
        let list = scroll(column(NAMES.iter().map(|n| button(*n).on_press(PadMsg::Press(n)).into())).spacing(20));
        column([button("Top").on_press(PadMsg::Press("top")).into(), expand(list).into()]).spacing(20).into()
    }
}

fn headed_last(ui: &mut Ui, now: Duration) -> &'static str {
    ui.key(KeyEvent::press(Key::Enter), now);
    *live::<Headed>(&ui.tree).unwrap().pressed.last().unwrap()
}

#[test]
fn a_page_turned_in_a_list_keeps_focus_in_the_list_and_whats_hidden_is_skipped() {
    let (mut ui, mut s) = start(component(Headed));
    ui.key(KeyEvent::press(Key::Down), ms(0));
    ui.key(KeyEvent::press(Key::Down), ms(10));
    render(&mut ui, &mut s);
    assert_eq!(headed_last(&mut ui, ms(11)), "0");
    ui.key(KeyEvent::press(Key::PageDown), ms(20));
    render(&mut ui, &mut s);
    let first: usize = headed_last(&mut ui, ms(21)).parse().expect("still in the list, not the button above it");
    assert!(first > 3, "on the new page: {first}");
    // Up to the button and down again: the first item that shows, not one scrolled away above.
    for i in 0..30 {
        if headed_last(&mut ui, ms(30 + i)) == "top" {
            break;
        }
        ui.key(KeyEvent::press(Key::Up), ms(30 + i));
        render(&mut ui, &mut s);
    }
    ui.key(KeyEvent::press(Key::Down), ms(100));
    render(&mut ui, &mut s);
    let below: usize = headed_last(&mut ui, ms(101)).parse().unwrap();
    let f = ui.focused().unwrap();
    assert_eq!(ui.shows(f), ui.rect_of(f), "item {below} shows whole");
}

#[test]
fn focus_passing_through_a_field_leaves_nothing_behind() {
    let (mut ui, mut s) = start(component(Form));
    // As the host does: the keyboard comes up for the field, and goes.
    for (i, key) in [Key::Down, Key::Down].into_iter().enumerate() {
        ui.key(KeyEvent::press(key), ms(i as u64 * 10));
        ui.set_insets(if ui.purpose().is_some() { 400 } else { 0 });
        render(&mut ui, &mut s);
    }
    assert!(s.pixels == ui.frame().pixels, "what was presented is the frame");
}

/// A button and an app tile with no box, for the arrows to focus.
struct Rings;

impl Component for Rings {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, _: &mut PadState, _: PadMsg) -> Update<PadMsg, ()> {
        Update::none()
    }

    fn view(&self, _: &PadState) -> Element<PadMsg> {
        use crate::widgets::{Icon, app_tile};
        column([button("Bordered").on_press(PadMsg::Press("button")).into(), app_tile(Icon::Back, "Bare").on_press(PadMsg::Press("tile")).into()])
            .spacing(40)
            .padding(20)
            .into()
    }
}

#[test]
fn a_ring_inside_the_border_marks_focus_only_where_a_border_was_there_already() {
    let (mut ui, mut s) = start(component(Rings));
    // Where the ring goes: inside the thick border, past the gap, at the middle of the top.
    let ring = |ui: &Ui| {
        let r = ui.rect_of(ui.focused().unwrap()).unwrap();
        ui.frame().get(r.x + r.w / 2, r.y + theme::FOCUS + 5)
    };
    ui.key(KeyEvent::press(Key::Down), ms(0));
    render(&mut ui, &mut s);
    assert_eq!(ring(&ui), theme::INK, "a button's border only thickens: a ring shows focus");
    ui.key(KeyEvent::press(Key::Down), ms(10));
    render(&mut ui, &mut s);
    assert_eq!(ring(&ui), theme::PAPER, "a tile with no box gets a border, which is enough");
}

/// Three buttons in a row, the middle one with something to do when held.
struct Held;

impl Component for Held {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, s: &mut PadState, msg: PadMsg) -> Update<PadMsg, ()> {
        if let PadMsg::Press(name) = msg {
            s.pressed.push(name);
        }
        Update::none()
    }

    fn view(&self, _: &PadState) -> Element<PadMsg> {
        use crate::widgets::{on_long_press, row};
        row([
            button("A").on_press(PadMsg::Press("A")).into(),
            on_long_press(button("B").on_press(PadMsg::Press("B")), PadMsg::Press("held")).into(),
            button("C").on_press(PadMsg::Press("C")).into(),
        ])
        .spacing(40)
        .padding(20)
        .into()
    }
}

#[test]
fn arrows_pass_through_a_widget_with_a_long_press() {
    let (mut ui, _) = start(component(Held));
    let last = |ui: &mut Ui, now| {
        ui.key(KeyEvent::press(Key::Enter), now);
        ui.key(KeyEvent { state: KeyState::Released, ..KeyEvent::press(Key::Enter) }, now);
        *live::<Held>(&ui.tree).unwrap().pressed.last().unwrap()
    };
    ui.key(KeyEvent::press(Key::Right), ms(0));
    ui.key(KeyEvent::press(Key::Right), ms(10));
    assert_eq!(last(&mut ui, ms(11)), "B");
    ui.key(KeyEvent::press(Key::Right), ms(20));
    assert_eq!(last(&mut ui, ms(21)), "C", "on past the button that's held for more");
    ui.key(KeyEvent::press(Key::Left), ms(30));
    ui.key(KeyEvent::press(Key::Tab), ms(40));
    assert_eq!(last(&mut ui, ms(41)), "C", "and Tab too");
}

#[test]
fn a_field_the_arrows_reach_waits_for_enter_before_the_keyboard() {
    let (mut ui, mut s) = start(component(Form));
    ui.key(KeyEvent::press(Key::Down), ms(0));
    render(&mut ui, &mut s);
    let field = ui.focused();
    assert!(field.is_some());
    assert_eq!(ui.purpose(), None, "passing over a field brings up no keyboard");
    // Back and the arrows pass the field by, rather than leaving the field or moving its cursor.
    assert!(!ui.key(KeyEvent::press(Key::Escape), ms(10)));
    assert_eq!(ui.focused(), field);
    assert!(ui.key(KeyEvent::press(Key::Down), ms(20)));
    assert_ne!(ui.focused(), field);
    ui.key(KeyEvent::press(Key::Up), ms(30));
    assert_eq!(ui.focused(), field);
    // Enter starts typing, and doesn't submit.
    assert!(ui.key(KeyEvent::press(Key::Enter), ms(40)));
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    assert!(!live::<Form>(&ui.tree).unwrap().submitted);
    // Stopping keeps focus on the field, with the ring showing.
    ui.set_typing(false, ms(50));
    assert_eq!((ui.purpose(), ui.focused(), ui.focus_visible), (None, field, true));
    // A character starts typing too, and goes in.
    ui.key(KeyEvent::char('a'), ms(60));
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    assert_eq!(live::<Form>(&ui.tree).unwrap().name, "a");
}

#[test]
fn a_tap_on_a_field_waiting_for_enter_types_into_it() {
    let (mut ui, mut s) = start(component(Form));
    ui.key(KeyEvent::press(Key::Down), ms(0));
    render(&mut ui, &mut s);
    assert_eq!(ui.purpose(), None);
    let field = centre(&ui, 0);
    tap(&mut ui, field, ms(10));
    assert_eq!(ui.purpose(), Some(Purpose::Text));
    // And a tap elsewhere leaves a field that's waiting, as one being typed into.
    ui.set_typing(false, ms(20));
    tap(&mut ui, Point::new(W - 5, H - 5), ms(30));
    assert_eq!(ui.focused(), None);
}

#[test]
fn starting_to_type_with_no_field_focused_does_nothing() {
    let (mut ui, _) = start(component(Pad::default()));
    ui.key(KeyEvent::press(Key::Down), ms(0));
    let focused = ui.focused();
    ui.set_typing(true, ms(10));
    assert_eq!((ui.purpose(), ui.focused()), (None, focused));
}

/// A month with no scroll container, whose page keys turn the month, and one button.
struct Months;

#[derive(Default)]
struct MonthsState {
    month: i32,
}

impl Component for Months {
    type State = MonthsState;
    type Msg = i32;
    type Out = ();

    fn update(&self, s: &mut MonthsState, by: i32) -> Update<i32, ()> {
        s.month += by;
        Update::none()
    }

    fn view(&self, _: &MonthsState) -> Element<i32> {
        crate::widgets::turns(column([button("Today").on_press(0).into()]), -1, 1).into()
    }
}

#[test]
fn page_keys_turn_a_screens_own_pages_focused_or_not() {
    let (mut ui, _) = start(component(Months));
    let month = |ui: &Ui| live::<Months>(&ui.tree).unwrap().month;
    assert!(ui.key(KeyEvent::press(Key::PageDown), ms(0)), "nothing focused");
    assert_eq!(month(&ui), 1);
    ui.key(KeyEvent::press(Key::Down), ms(10));
    assert!(ui.key(KeyEvent::press(Key::PageUp), ms(20)), "from the focused button, up to the turns around the button");
    assert!(ui.key(KeyEvent::press(Key::PageUp), ms(30)));
    assert_eq!(month(&ui), -1);
}

/// A board that holds the arrows, autofocused or not, with a button below the board.
struct Holder {
    autofocus: bool,
}

/// What the board heard.
#[derive(Default)]
struct HolderState {
    heard: Vec<Key>,
}

struct HeldBoard;

impl crate::widget::Widget<Key> for HeldBoard {
    fn layout(&self, _: &mut Tree, _: &mut crate::widget::LayoutCx, c: crate::widget::Constraints) -> Size {
        c.constrain(Size::new(300, 300))
    }

    fn focusable(&self) -> bool {
        true
    }

    fn holds_arrows(&self) -> bool {
        true
    }

    fn event(&self, _: &mut Tree, cx: &mut EventCx<Key>, event: &Event) -> Status {
        match event {
            Event::Key(k) if crate::widget::for_me(cx) && k.state == KeyState::Pressed => {
                cx.publish(k.key);
                Status::Handled
            }
            _ => Status::Ignored,
        }
    }
}

impl Component for Holder {
    type State = HolderState;
    type Msg = Key;
    type Out = ();

    fn update(&self, s: &mut HolderState, key: Key) -> Update<Key, ()> {
        s.heard.push(key);
        Update::none()
    }

    fn view(&self, _: &HolderState) -> Element<Key> {
        let board = Element::new(HeldBoard);
        let board = if self.autofocus { board.autofocus() } else { board };
        column([board, button("New game").on_press(Key::Char('n')).into()]).into()
    }
}

#[test]
fn a_board_holds_the_arrows_until_back_and_again_after_enter() {
    let (mut ui, mut s) = start(component(Holder { autofocus: true }));
    render(&mut ui, &mut s);
    let heard = |ui: &Ui| live::<Holder>(&ui.tree).unwrap().heard.clone();
    ui.key(KeyEvent::press(Key::Down), ms(0));
    ui.key(KeyEvent::press(Key::Enter), ms(10));
    assert_eq!(heard(&ui), [Key::Down, Key::Enter], "autofocused: held from the start");
    assert!(ui.key(KeyEvent::press(Key::Escape), ms(20)));
    assert_eq!(heard(&ui), [Key::Down, Key::Enter, Key::Escape], "Back lets go, and the board hears Back");
    ui.key(KeyEvent::press(Key::Down), ms(30));
    ui.key(KeyEvent::press(Key::Enter), ms(40));
    assert_eq!(heard(&ui), [Key::Down, Key::Enter, Key::Escape, Key::Char('n')], "let go: Down reaches the button");
    ui.key(KeyEvent::press(Key::Up), ms(50));
    assert_eq!(heard(&ui).len(), 4, "arriving by arrow, the board waits for Enter");
    ui.key(KeyEvent::press(Key::Enter), ms(60));
    ui.key(KeyEvent::press(Key::Left), ms(70));
    assert_eq!(heard(&ui)[4..], [Key::Left]);
}

#[test]
fn enter_held_as_long_as_a_long_press_is_one() {
    let (mut ui, _) = start(component(Held));
    let pressed = |ui: &Ui| live::<Held>(&ui.tree).unwrap().pressed.clone();
    let up = KeyEvent { state: KeyState::Released, ..KeyEvent::press(Key::Enter) };
    ui.key(KeyEvent::press(Key::Right), ms(0));
    ui.key(KeyEvent::press(Key::Right), ms(10));
    ui.key(KeyEvent::press(Key::Enter), ms(100));
    ui.tick(ms(300));
    assert!(pressed(&ui).is_empty(), "not yet: Enter may still be a press");
    ui.key(up, ms(350));
    assert_eq!(pressed(&ui), ["B"], "let go early: a press");
    ui.key(KeyEvent::press(Key::Enter), ms(1000));
    assert_eq!(ui.tick(ms(1100)), Some(ms(1500)), "woken when Enter has been held as long as a long press");
    ui.tick(ms(1500));
    ui.key(up, ms(1700));
    assert_eq!(pressed(&ui), ["B", "held"], "held: the long press, and no press");
}

/// A button with a menu of three.
struct Menued;

impl Component for Menued {
    type State = PadState;
    type Msg = PadMsg;
    type Out = ();

    fn update(&self, s: &mut PadState, msg: PadMsg) -> Update<PadMsg, ()> {
        if let PadMsg::Press(name) = msg {
            s.pressed.push(name);
        }
        Update::none()
    }

    fn view(&self, _: &PadState) -> Element<PadMsg> {
        use crate::widgets::{Icon, icon_button};
        let more = icon_button(Icon::More).menu([("One", PadMsg::Press("one")), ("Two", PadMsg::Press("two")), ("Three", PadMsg::Press("three"))]);
        column([more.into()]).padding(200).into()
    }
}

#[test]
fn a_menu_is_gone_through_with_the_arrows_and_chosen_with_enter() {
    let (mut ui, _) = start(component(Menued));
    let pressed = |ui: &Ui| live::<Menued>(&ui.tree).unwrap().pressed.clone();
    let up = |key| KeyEvent { state: KeyState::Released, ..KeyEvent::press(key) };
    ui.key(KeyEvent::press(Key::Down), ms(0));
    ui.key(KeyEvent::press(Key::Enter), ms(10));
    ui.key(up(Key::Enter), ms(20));
    assert_eq!(ui.menu_rects().len(), 3, "open, and still open after Enter goes up");
    ui.key(KeyEvent::press(Key::Up), ms(30));
    ui.key(KeyEvent::press(Key::Enter), ms(40));
    assert_eq!(pressed(&ui), ["three"], "from the first, up comes round to the last");
    assert!(ui.menu_rects().is_empty());
    ui.key(KeyEvent::press(Key::Enter), ms(50));
    ui.key(KeyEvent::press(Key::Escape), ms(60));
    assert!(ui.menu_rects().is_empty(), "Back closes the menu");
    assert_eq!(pressed(&ui), ["three"]);
}
