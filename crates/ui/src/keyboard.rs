//! The on-screen keyboard: full width at the bottom of the screen, laid out
//! for the focused field's purpose. It runs as a tree of its own, in its own
//! layer, and publishes the keys typed; it never sees the text.
//!
//! Keys invert while held and type on release, so sliding off cancels.
//! Backspace repeats while held. Shift capitalizes the next letter, and a
//! double tap locks it. For a terminal there's a row more, with Esc, Tab,
//! the arrows, and Ctrl and Alt, which go with the next key as Shift does.

use std::any::Any;
use std::time::Duration;

use crate::geom::{Point, Rect};
use crate::input::{Finger, Key, KeyEvent, Purpose, Touch, TouchPhase};
use crate::surface::Painter;
use crate::text::{Span, TextStyle};
use crate::theme;
use crate::widget::{Constraints, Element, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget};

/// The gap between keys, and around them.
const GAP: i32 = theme::SPACE_XS;
const ROW: i32 = 96;
/// Five rows of keys.
pub const HEIGHT: i32 = 5 * ROW + 6 * GAP;

/// How long Backspace waits before it repeats, and then how often.
const REPEAT_AFTER: Duration = Duration::from_millis(500);
const REPEAT_EVERY: Duration = Duration::from_millis(80);
/// Two taps on Shift within this lock it.
const DOUBLE_TAP: Duration = Duration::from_millis(400);

/// A message the keyboard publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    Key(KeyEvent),
    /// Put the keyboard away: the field loses focus.
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Letters,
    Symbols,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Char(char),
    /// A key that types nothing: Esc, Tab, an arrow.
    Press(Key),
    Shift,
    Ctrl,
    Alt,
    Backspace,
    Enter,
    Switch(Page),
    Hide,
    /// Space between keys, for a row that is indented.
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Shift {
    #[default]
    Off,
    /// The next letter only.
    Once,
    Locked,
}

/// The keyboard for fields of `purpose`.
pub fn keyboard(purpose: Purpose) -> Element<Typed> {
    Element::new(Keyboard { purpose })
}

pub struct Keyboard {
    purpose: Purpose,
}

struct State {
    purpose: Purpose,
    layer: Page,
    shift: Shift,
    /// When Shift was last tapped, to tell a double tap.
    shift_at: Option<Duration>,
    /// Ctrl and Alt, latched as Shift is, and when each was last tapped.
    ctrl: (Shift, Option<Duration>),
    alt: (Shift, Option<Duration>),
    /// The keys as laid out: where each is, and its action.
    keys: Vec<(Rect, Action)>,
    /// The key under each finger that's down.
    held: Vec<(Finger, usize)>,
    /// Backspace held: when it next repeats, and whether it has yet.
    repeat: Option<(Finger, Duration, bool)>,
}

/// A row of keys, each with its width in key widths; every row is ten wide.
type Row = Vec<(Action, f32)>;

fn chars(s: &str) -> Row {
    s.chars().map(|c| (Action::Char(c), 1.0)).collect()
}

/// The row a terminal has above the usual keys.
fn terminal_row() -> Row {
    vec![
        (Action::Press(Key::Escape), 1.0),
        (Action::Press(Key::Tab), 1.0),
        (Action::Ctrl, 1.5),
        (Action::Alt, 1.5),
        (Action::Gap, 1.0),
        (Action::Press(Key::Left), 1.0),
        (Action::Press(Key::Down), 1.0),
        (Action::Press(Key::Up), 1.0),
        (Action::Press(Key::Right), 1.0),
    ]
}

fn rows(purpose: Purpose, layer: Page) -> Vec<Row> {
    let mut rows = usual_rows(purpose, layer);
    if purpose == Purpose::Terminal {
        rows.insert(0, terminal_row());
    }
    rows
}

fn usual_rows(purpose: Purpose, layer: Page) -> Vec<Row> {
    use Action::{Backspace, Char, Enter, Gap, Hide, Shift, Switch};
    if matches!(purpose, Purpose::Number | Purpose::Pin | Purpose::Address) {
        // A keypad, four keys wide. PINs are digits only, and addresses have a slash for the
        // prefix length where numbers have a minus.
        let pin = purpose == Purpose::Pin;
        let or_gap = |c: char| if pin { (Gap, 2.5) } else { (Char(c), 2.5) };
        let digits = |s: &str| s.chars().map(|c| (Char(c), 2.5)).collect::<Row>();
        let mut rows = vec![digits("123"), digits("456"), digits("789"), vec![(Hide, 2.5), (Char('0'), 2.5), or_gap(',')]];
        rows[0].push(or_gap(if purpose == Purpose::Address { '/' } else { '-' }));
        rows[1].push(or_gap('.'));
        rows[2].push((Backspace, 2.5));
        rows[3].push((Enter, 2.5));
        return rows;
    }
    match layer {
        Page::Letters => {
            let beside_space = match purpose {
                Purpose::Email => '@',
                Purpose::Url => '/',
                _ => ',',
            };
            let mut home = vec![(Gap, 0.5)];
            home.extend(chars("asdfghjkl"));
            home.push((Gap, 0.5));
            let mut lower = vec![(Shift, 1.5)];
            lower.extend(chars("zxcvbnm"));
            lower.push((Backspace, 1.5));
            vec![
                chars("1234567890"),
                chars("qwertyuiop"),
                home,
                lower,
                vec![
                    (Switch(Page::Symbols), 1.5),
                    (Hide, 1.0),
                    (Char(beside_space), 1.0),
                    (Char(' '), 4.0),
                    (Char('.'), 1.0),
                    (Enter, 1.5),
                ],
            ]
        }
        Page::Symbols => {
            let mut lower = chars(";:'\"<>/?");
            lower.push((Backspace, 2.0));
            vec![
                chars("1234567890"),
                chars("!@#$%^&*()"),
                chars("-_=+[]{}\\|"),
                lower,
                vec![
                    (Switch(Page::Letters), 1.5),
                    (Char('~'), 1.0),
                    (Char(','), 1.0),
                    (Char(' '), 3.0),
                    (Char('.'), 1.0),
                    (Char('`'), 1.0),
                    (Enter, 1.5),
                ],
            ]
        }
    }
}

/// Where each key goes in `size`.
fn place(rows: &[Row], size: Size) -> Vec<(Rect, Action)> {
    let n = rows.len() as i32;
    let row_h = (size.h - (n + 1) * GAP) / n;
    let unit = (size.w - GAP) as f32 / 10.0;
    let mut keys = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let y = GAP + i as i32 * (row_h + GAP);
        let mut x = GAP as f32;
        for &(action, w) in row {
            let (left, right) = (x.round() as i32, (x + w * unit).round() as i32 - GAP);
            if action != Action::Gap {
                keys.push((Rect::new(left, y, right - left, row_h), action));
            }
            x += w * unit;
        }
    }
    keys
}

impl State {
    /// The key at `p`: gaps count toward the nearest key.
    fn key_at(&self, p: Point) -> Option<usize> {
        let half = GAP / 2 + 1;
        self.keys.iter().position(|(r, _)| Rect::new(r.x - half, r.y - half, r.w + 2 * half, r.h + 2 * half).contains(p))
    }

    fn shifted(&self) -> bool {
        self.shift != Shift::Off
    }
}

impl Widget<Typed> for Keyboard {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(State {
            purpose: self.purpose,
            layer: Page::Letters,
            shift: Shift::Off,
            shift_at: None,
            ctrl: (Shift::Off, None),
            alt: (Shift::Off, None),
            keys: Vec::new(),
            held: Vec::new(),
            repeat: None,
        })
    }

    fn layout(&self, tree: &mut Tree, _cx: &mut LayoutCx, c: Constraints) -> Size {
        let size = c.constrain(Size::new(c.max.w, HEIGHT));
        let s: &mut State = tree.state_mut();
        if s.purpose != self.purpose {
            // Another field: start again on letters.
            s.purpose = self.purpose;
            s.layer = Page::Letters;
            s.shift = Shift::Off;
            s.ctrl = (Shift::Off, None);
            s.alt = (Shift::Off, None);
            s.held.clear();
            s.repeat = None;
        }
        s.keys = place(&rows(s.purpose, s.layer), size);
        size
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &State = tree.state();
        p.fill(theme::PAPER);
        p.fill_rect(Rect::new(0, 0, tree.size.w, theme::HAIRLINE), theme::INK);
        for (i, &(r, action)) in s.keys.iter().enumerate() {
            let pressed = s.held.iter().any(|&(_, k)| k == i);
            let lit = match action {
                Action::Shift => s.shifted(),
                Action::Ctrl => s.ctrl.0 != Shift::Off,
                Action::Alt => s.alt.0 != Shift::Off,
                _ => false,
            };
            let (fill, ink) = if pressed != lit { (theme::INK, theme::PAPER) } else { (theme::PAPER, theme::INK) };
            p.fill_rounded(r, theme::RADIUS, fill);
            p.stroke_rounded(r, theme::RADIUS, theme::BORDER, theme::INK);
            let mid = Point::new(r.x + r.w / 2, r.y + r.h / 2);
            let label = |s: &str, style: TextStyle| Span::new(s, TextStyle { grey: ink, ..style });
            let text = match action {
                Action::Char(' ') | Action::Gap => None,
                Action::Char(c) => {
                    let c = if s.shifted() { c.to_uppercase().next().unwrap_or(c) } else { c };
                    Some(label(&c.to_string(), TextStyle::new(crate::text::FontClass::Sans, theme::LARGE)))
                }
                Action::Ctrl => Some(label(if s.ctrl.0 == Shift::Locked { "CTRL" } else { "Ctrl" }, theme::body().bold())),
                Action::Alt => Some(label(if s.alt.0 == Shift::Locked { "ALT" } else { "Alt" }, theme::body().bold())),
                Action::Press(key) => Some(label(
                    match key {
                        Key::Escape => "Esc",
                        Key::Tab => "Tab",
                        Key::Left => "←",
                        Key::Right => "→",
                        Key::Up => "↑",
                        Key::Down => "↓",
                        _ => "",
                    },
                    TextStyle::new(crate::text::FontClass::Mono, theme::body().size).bold(),
                )),
                Action::Switch(Page::Symbols) => Some(label("?123", theme::body().bold())),
                Action::Switch(Page::Letters) => Some(label("ABC", theme::body().bold())),
                Action::Shift => {
                    icon_shift(p, mid, ink, s.shift == Shift::Locked);
                    None
                }
                Action::Backspace => {
                    icon_backspace(p, mid, ink);
                    None
                }
                Action::Enter => {
                    icon_enter(p, mid, ink);
                    None
                }
                Action::Hide => {
                    icon_hide(p, mid, ink);
                    None
                }
            };
            if let Some(span) = text {
                let l = cx.fonts.layout(&[span], None, Some(1));
                cx.fonts.draw(p, &l, Point::new(mid.x - l.width() / 2, mid.y - l.height() / 2));
            }
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<Typed>, event: &Event) -> Status {
        let bounds = Rect::new(0, 0, tree.size.w, tree.size.h);
        let s: &mut State = tree.state_mut();
        match *event {
            Event::Touch(Touch { finger, at, phase: TouchPhase::Down }) => {
                cx.capture(finger);
                let Some(k) = s.key_at(at) else { return Status::Handled };
                s.held.retain(|&(f, _)| f != finger);
                s.held.push((finger, k));
                cx.feedback(s.keys[k].0);
                if s.keys[k].1 == Action::Backspace {
                    s.repeat = Some((finger, cx.now() + REPEAT_AFTER, false));
                    cx.timer(REPEAT_AFTER);
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Move }) => {
                let Some(i) = s.held.iter().position(|&(f, _)| f == finger) else { return Status::Handled };
                let k = s.held[i].1;
                if s.key_at(at) != Some(k) {
                    s.held.remove(i);
                    cx.feedback(s.keys[k].0);
                    if s.repeat.is_some_and(|(f, ..)| f == finger) {
                        s.repeat = None;
                    }
                }
            }
            Event::Touch(Touch { finger, at, phase: TouchPhase::Up }) => {
                let Some(i) = s.held.iter().position(|&(f, _)| f == finger) else { return Status::Handled };
                let k = s.held.remove(i).1;
                cx.feedback(s.keys[k].0);
                let repeated = s.repeat.take_if(|(f, ..)| *f == finger).is_some_and(|(_, _, fired)| fired);
                if s.key_at(at) == Some(k) && !repeated {
                    let action = s.keys[k].1;
                    act(s, action, bounds, cx);
                }
            }
            Event::Cancel(finger) => {
                if let Some(i) = s.held.iter().position(|&(f, _)| f == finger) {
                    let k = s.held.remove(i).1;
                    cx.feedback(s.keys[k].0);
                }
                s.repeat = s.repeat.filter(|(f, ..)| *f != finger);
            }
            Event::Timer => {
                // Earlier presses' timers come too; only the due one counts.
                if let Some((finger, at, _)) = s.repeat
                    && cx.now() >= at
                {
                    s.repeat = Some((finger, cx.now() + REPEAT_EVERY, true));
                    cx.timer(REPEAT_EVERY);
                    cx.publish(Typed::Key(KeyEvent::press(Key::Backspace)));
                }
            }
            _ => return Status::Ignored,
        }
        Status::Handled
    }
}

/// Carries out the action of a tapped key.
fn act(s: &mut State, action: Action, bounds: Rect, cx: &mut EventCx<Typed>) {
    match action {
        Action::Char(c) => {
            let c = if s.shifted() { c.to_uppercase().next().unwrap_or(c) } else { c };
            let mut key = KeyEvent::char(c);
            key.modifiers.ctrl = s.ctrl.0 != Shift::Off;
            key.modifiers.alt = s.alt.0 != Shift::Off;
            cx.publish(Typed::Key(key));
            if s.shift == Shift::Once {
                s.shift = Shift::Off;
                cx.feedback(bounds);
            }
            release_once(s, bounds, cx);
        }
        Action::Press(k) => {
            let mut key = KeyEvent::press(k);
            key.modifiers.ctrl = s.ctrl.0 != Shift::Off;
            key.modifiers.alt = s.alt.0 != Shift::Off;
            key.modifiers.shift = s.shifted();
            cx.publish(Typed::Key(key));
            release_once(s, bounds, cx);
        }
        Action::Ctrl | Action::Alt => {
            let now = cx.now();
            let latch = if action == Action::Ctrl { &mut s.ctrl } else { &mut s.alt };
            let double = latch.1.is_some_and(|t| now.saturating_sub(t) < DOUBLE_TAP);
            latch.0 = match latch.0 {
                Shift::Off => Shift::Once,
                Shift::Once if double => Shift::Locked,
                Shift::Once | Shift::Locked => Shift::Off,
            };
            latch.1 = Some(now);
            cx.feedback(bounds);
        }
        Action::Shift => {
            let now = cx.now();
            let double = s.shift_at.is_some_and(|t| now.saturating_sub(t) < DOUBLE_TAP);
            s.shift = match s.shift {
                Shift::Off => Shift::Once,
                Shift::Once if double => Shift::Locked,
                Shift::Once | Shift::Locked => Shift::Off,
            };
            s.shift_at = Some(now);
            // Every letter changes.
            cx.feedback(bounds);
        }
        Action::Backspace => cx.publish(Typed::Key(KeyEvent::press(Key::Backspace))),
        Action::Enter => cx.publish(Typed::Key(KeyEvent::press(Key::Enter))),
        Action::Switch(layer) => {
            s.layer = layer;
            s.shift = Shift::Off;
            s.held.clear();
            cx.feedback(bounds);
        }
        Action::Hide => cx.publish(Typed::Hide),
        Action::Gap => {}
    }
}

/// Ctrl and Alt held for one key let go after it.
fn release_once(s: &mut State, bounds: Rect, cx: &mut EventCx<Typed>) {
    for latch in [&mut s.ctrl, &mut s.alt] {
        if latch.0 == Shift::Once {
            latch.0 = Shift::Off;
            cx.feedback(bounds);
        }
    }
}

const STROKE: i32 = 5;

fn icon_shift(p: &mut Painter, c: Point, ink: u8, locked: bool) {
    let tip = Point::new(c.x, c.y - 20);
    p.line(tip, Point::new(c.x - 18, c.y), STROKE, ink);
    p.line(tip, Point::new(c.x + 18, c.y), STROKE, ink);
    p.line(tip, Point::new(c.x, c.y + 16), STROKE, ink);
    if locked {
        p.line(Point::new(c.x - 16, c.y + 26), Point::new(c.x + 16, c.y + 26), STROKE, ink);
    }
}

fn icon_backspace(p: &mut Painter, c: Point, ink: u8) {
    let tip = Point::new(c.x - 20, c.y);
    p.line(tip, Point::new(c.x + 20, c.y), STROKE, ink);
    p.line(tip, Point::new(c.x - 6, c.y - 14), STROKE, ink);
    p.line(tip, Point::new(c.x - 6, c.y + 14), STROKE, ink);
}

fn icon_enter(p: &mut Painter, c: Point, ink: u8) {
    let corner = Point::new(c.x + 18, c.y + 8);
    let tip = Point::new(c.x - 18, c.y + 8);
    p.line(Point::new(c.x + 18, c.y - 16), corner, STROKE, ink);
    p.line(corner, tip, STROKE, ink);
    p.line(tip, Point::new(c.x - 6, c.y - 4), STROKE, ink);
    p.line(tip, Point::new(c.x - 6, c.y + 20), STROKE, ink);
}

fn icon_hide(p: &mut Painter, c: Point, ink: u8) {
    let bottom = Point::new(c.x, c.y + 10);
    p.line(Point::new(c.x - 18, c.y - 8), bottom, STROKE, ink);
    p.line(bottom, Point::new(c.x + 18, c.y - 8), STROKE, ink);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Ui;

    const W: i32 = 1072;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn kb(purpose: Purpose) -> Ui<Typed> {
        let mut ui = Ui::new(keyboard(purpose), W, HEIGHT);
        ui.render();
        ui
    }

    /// The middle of the key that types `c`, as laid out for `purpose`.
    fn at(purpose: Purpose, layer: Page, action: Action) -> Point {
        let keys = place(&rows(purpose, layer), Size::new(W, HEIGHT));
        let r = keys.iter().find(|(_, a)| *a == action).expect("no such key").0;
        Point::new(r.x + r.w / 2, r.y + r.h / 2)
    }

    fn tap(ui: &mut Ui<Typed>, p: Point, now: Duration) {
        ui.touch(Touch { finger: 0, at: p, phase: TouchPhase::Down }, now);
        ui.touch(Touch { finger: 0, at: p, phase: TouchPhase::Up }, now);
        ui.render();
    }

    fn typed(ui: &mut Ui<Typed>) -> String {
        ui.output()
            .into_iter()
            .map(|t| match t {
                Typed::Key(KeyEvent { text: Some(c), .. }) => c.to_string(),
                Typed::Key(KeyEvent { key, .. }) => format!("<{key:?}>"),
                Typed::Hide => "<hide>".into(),
            })
            .collect()
    }

    #[test]
    fn every_row_is_ten_keys_wide() {
        for purpose in [Purpose::Text, Purpose::Email, Purpose::Url] {
            for layer in [Page::Letters, Page::Symbols] {
                for row in rows(purpose, layer) {
                    assert_eq!(row.iter().map(|(_, w)| w).sum::<f32>(), 10.0, "{purpose:?} {layer:?}");
                }
            }
        }
        for purpose in [Purpose::Pin, Purpose::Number, Purpose::Address] {
            for row in rows(purpose, Page::Letters) {
                assert_eq!(row.iter().map(|(_, w)| w).sum::<f32>(), 10.0, "{purpose:?}");
            }
        }
    }

    #[test]
    fn an_address_keypad_has_what_an_address_and_its_prefix_take() {
        let keys: Vec<Action> = rows(Purpose::Address, Page::Letters).into_iter().flatten().map(|(a, _)| a).collect();
        for c in "0123456789./,".chars() {
            assert!(keys.contains(&Action::Char(c)), "{c}");
        }
        assert!(!keys.contains(&Action::Char('-')));
    }

    #[test]
    fn keys_type_on_release_and_sliding_off_cancels() {
        let mut ui = kb(Purpose::Text);
        let q = at(Purpose::Text, Page::Letters, Action::Char('q'));
        ui.touch(Touch { finger: 0, at: q, phase: TouchPhase::Down }, ms(0));
        assert_eq!(typed(&mut ui), "");
        ui.touch(Touch { finger: 0, at: q, phase: TouchPhase::Up }, ms(50));
        assert_eq!(typed(&mut ui), "q");
        ui.touch(Touch { finger: 0, at: q, phase: TouchPhase::Down }, ms(100));
        ui.touch(Touch { finger: 0, at: Point::new(q.x, q.y + 300), phase: TouchPhase::Move }, ms(120));
        ui.touch(Touch { finger: 0, at: q, phase: TouchPhase::Up }, ms(150));
        assert_eq!(typed(&mut ui), "");
    }

    #[test]
    fn shift_capitalizes_the_next_letter_and_a_double_tap_locks_it() {
        let mut ui = kb(Purpose::Text);
        let shift = at(Purpose::Text, Page::Letters, Action::Shift);
        let (a, b) = (at(Purpose::Text, Page::Letters, Action::Char('a')), at(Purpose::Text, Page::Letters, Action::Char('b')));
        tap(&mut ui, shift, ms(0));
        tap(&mut ui, a, ms(1000));
        tap(&mut ui, a, ms(1100));
        tap(&mut ui, shift, ms(2000));
        tap(&mut ui, shift, ms(2200));
        tap(&mut ui, a, ms(3000));
        tap(&mut ui, b, ms(3100));
        tap(&mut ui, shift, ms(4000));
        tap(&mut ui, a, ms(5000));
        assert_eq!(typed(&mut ui), "AaABa");
    }

    #[test]
    fn backspace_repeats_while_held_and_not_again_on_release() {
        let mut ui = kb(Purpose::Text);
        let bs = at(Purpose::Text, Page::Letters, Action::Backspace);
        ui.touch(Touch { finger: 0, at: bs, phase: TouchPhase::Down }, ms(0));
        for t in (0..=800).step_by(10) {
            ui.tick(ms(t));
        }
        // At 500, 580, 660 and 740.
        ui.touch(Touch { finger: 0, at: bs, phase: TouchPhase::Up }, ms(800));
        assert_eq!(typed(&mut ui), "<Backspace><Backspace><Backspace><Backspace>");
        tap(&mut ui, bs, ms(2000));
        assert_eq!(typed(&mut ui), "<Backspace>");
    }

    #[test]
    fn symbols_and_back_and_the_layout_follows_the_purpose() {
        let mut ui = kb(Purpose::Email);
        tap(&mut ui, at(Purpose::Email, Page::Letters, Action::Char('@')), ms(0));
        tap(&mut ui, at(Purpose::Email, Page::Letters, Action::Switch(Page::Symbols)), ms(100));
        tap(&mut ui, at(Purpose::Email, Page::Symbols, Action::Char('#')), ms(200));
        tap(&mut ui, at(Purpose::Email, Page::Symbols, Action::Switch(Page::Letters)), ms(300));
        tap(&mut ui, at(Purpose::Email, Page::Letters, Action::Char('z')), ms(400));
        tap(&mut ui, at(Purpose::Email, Page::Letters, Action::Hide), ms(500));
        assert_eq!(typed(&mut ui), "@#z<hide>");
        ui.set_root(keyboard(Purpose::Pin));
        ui.render();
        tap(&mut ui, at(Purpose::Pin, Page::Letters, Action::Char('7')), ms(600));
        tap(&mut ui, at(Purpose::Pin, Page::Letters, Action::Enter), ms(700));
        assert_eq!(typed(&mut ui), "7<Enter>");
    }

    #[test]
    fn a_key_press_shows_as_feedback_on_that_key_alone() {
        let mut ui = kb(Purpose::Text);
        let k = at(Purpose::Text, Page::Letters, Action::Char('k'));
        ui.touch(Touch { finger: 0, at: k, phase: TouchPhase::Down }, ms(0));
        let damage = ui.render();
        let key = place(&rows(Purpose::Text, Page::Letters), Size::new(W, HEIGHT)).into_iter().find(|(_, a)| *a == Action::Char('k')).unwrap().0;
        assert!(!damage.is_empty());
        for (r, kind) in damage {
            assert_eq!(kind, crate::compositor::Kind::Feedback);
            assert!(key.covers(&r), "{r:?} outside {key:?}");
        }
    }

    #[test]
    fn a_terminal_gets_ctrl_alt_and_arrows_for_the_next_key_or_until_unlocked() {
        let mut ui = kb(Purpose::Terminal);
        let key = |a| at(Purpose::Terminal, Page::Letters, a);
        let mods = |ui: &mut Ui<Typed>| -> Vec<(Key, bool, bool)> {
            ui.output().into_iter().filter_map(|t| match t { Typed::Key(k) => Some((k.key, k.modifiers.ctrl, k.modifiers.alt)), _ => None }).collect()
        };
        // Once: Ctrl with the next key only.
        tap(&mut ui, key(Action::Ctrl), ms(0));
        tap(&mut ui, key(Action::Char('c')), ms(500));
        tap(&mut ui, key(Action::Char('c')), ms(1000));
        assert_eq!(mods(&mut ui), [(Key::Char('c'), true, false), (Key::Char('c'), false, false)]);
        // Locked by a double tap: Alt with every key, the arrows too, until tapped again.
        tap(&mut ui, key(Action::Alt), ms(2000));
        tap(&mut ui, key(Action::Alt), ms(2100));
        tap(&mut ui, key(Action::Press(Key::Left)), ms(2500));
        tap(&mut ui, key(Action::Char('b')), ms(3000));
        tap(&mut ui, key(Action::Alt), ms(4000));
        tap(&mut ui, key(Action::Press(Key::Escape)), ms(4500));
        assert_eq!(mods(&mut ui), [(Key::Left, false, true), (Key::Char('b'), false, true), (Key::Escape, false, false)]);
        // Other fields have none of it.
        assert!(!rows(Purpose::Text, Page::Letters).iter().flatten().any(|(a, _)| *a == Action::Ctrl));
    }
}
