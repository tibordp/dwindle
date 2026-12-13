//! A window on the Mac that behaves like the Kindle's panel, at half size,
//! running a demo app. The mouse is a finger, and the Mac's keyboard types
//! too; the arrows, page keys and Return work as the arrow, middle and page buttons do. Ctrl-K says whether a hardware keyboard is attached: while it is,
//! the on-screen one stays away. Ctrl-D toggles outlines of each update,
//! coloured by waveform (DU red, A2 orange, GL16 green, GC16 blue).
//!
//! `dwindle-sim --script DIR` runs a fixed sequence of input on a fake
//! clock instead, saving the panel's picture at a few moments as PGM
//! files in DIR.
//!
//! `DWINDLE_SIM_APP=music` runs a mock-up of the Music app in place of the demo.
//!
//! `DWINDLE_SIM_PANEL=600x800` makes the panel that size, as the Kindle basic 10th generation's
//! is: everything's laid out as for 1072 wide, and scaled to it.

mod demo;
mod music;
mod panel;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use dwindle_ui::compositor::{Compositor, Kind, LayerId, SharedSurface};
use dwindle_ui::geom::{Point, Rect, Scale};
use dwindle_ui::input::{Key as UiKey, KeyEvent, KeyState, Modifiers, Purpose, Touch, TouchPhase};
use dwindle_ui::keyboard::{self, Typed};
use dwindle_ui::runtime::Ui;
use minifb::{InputCallback, Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};

use self::panel::{SimPanel, colour, halved};

const WIDTH: i32 = 1072;
const HEIGHT: i32 = 1448;

/// The panel's size, from `DWINDLE_SIM_PANEL`, or the Paperwhite 3's.
fn panel_size() -> (i32, i32) {
    std::env::var("DWINDLE_SIM_PANEL")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((WIDTH, HEIGHT))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--script") => script(args.get(2).map(String::as_str).unwrap_or(".")),
        _ => window(),
    }
}

/// A tree on its layer, showing its rendered frames.
struct Shown<O: 'static> {
    ui: Ui<O>,
    layer: LayerId,
    area: Rect,
    surface: SharedSurface,
}

impl<O: 'static> Shown<O> {
    fn new(c: &mut Compositor<SimPanel>, root: dwindle_ui::widget::Element<O>, area: Rect, z: i32) -> Shown<O> {
        let (layer, surface) = c.add_layer(area, z);
        let mut ui = Ui::new(root, area.w, area.h);
        if !c.scale().is_one() {
            let (w, h) = {
                let s = surface.lock().unwrap();
                (s.width, s.height)
            };
            ui.set_scale(c.scale(), w, h);
        }
        Shown { ui, layer, area, surface }
    }

    /// Renders the changed regions into the layer and presents them.
    fn present(&mut self, c: &mut Compositor<SimPanel>) {
        let damage = self.ui.render();
        let mut surface = self.surface.lock().unwrap();
        for (r, _) in &damage {
            surface.copy_from(self.ui.frame(), *r);
        }
        drop(surface);
        for kind in [Kind::Content, Kind::Full, Kind::Feedback, Kind::Motion] {
            let rects: Vec<Rect> = damage.iter().filter(|(_, k)| *k == kind).map(|(r, _)| *r).collect();
            if !rects.is_empty() {
                c.present(self.layer, &rects, kind);
            }
        }
    }
}

/// The app, and the on-screen keyboard over it while a field wants one.
struct Screen {
    c: Compositor<SimPanel>,
    app: Shown<()>,
    keyboard: Shown<Typed>,
    /// The kind of input the keyboard is up for.
    purpose: Option<Purpose>,
    /// A hardware keyboard is attached: no on-screen one.
    hardware: bool,
    /// The keyboard has the finger.
    on_keyboard: bool,
}

impl Screen {
    fn new() -> Screen {
        let (w, h) = panel_size();
        let mut c = Compositor::with_scale(SimPanel::new(w, h), Scale::for_width(w));
        let screen = c.screen();
        let root = match std::env::var("DWINDLE_SIM_APP").as_deref() {
            Ok("music") => music::app(),
            _ => demo::app(),
        };
        let mut app = Shown::new(&mut c, root, screen, 0);
        let area = Rect::new(0, screen.h - keyboard::HEIGHT, screen.w, keyboard::HEIGHT);
        let keyboard = Shown::new(&mut c, keyboard::keyboard(Purpose::Text), area, 50);
        app.present(&mut c);
        c.set_visible(app.layer, true, Kind::Full);
        c.commit(Duration::ZERO);
        Screen { c, app, keyboard, purpose: None, hardware: false, on_keyboard: false }
    }

    /// Runs timers and tasks, shows the changes, and moves the panel on.
    fn step(&mut self, now: Duration) {
        self.app.ui.tick(now);
        self.keyboard.ui.tick(now);
        for typed in self.keyboard.ui.output() {
            match typed {
                Typed::Key(k) => {
                    self.app.ui.key(k, now);
                }
                Typed::Hide => self.app.ui.blur(now),
            }
        }
        let wants = if self.hardware { None } else { self.app.ui.purpose() };
        if wants != self.purpose {
            self.purpose = wants;
            self.c.set_visible(self.keyboard.layer, wants.is_some(), Kind::Content);
            self.app.ui.set_insets(if wants.is_some() { keyboard::HEIGHT } else { 0 });
            if let Some(p) = wants {
                self.keyboard.ui.set_root(keyboard::keyboard(p));
            }
        }
        self.app.present(&mut self.c);
        self.keyboard.present(&mut self.c);
        self.c.tick(now);
        self.c.commit(now);
        self.c.panel().advance(now);
    }

    fn touch(&mut self, phase: TouchPhase, at: Point, now: Duration) {
        if phase == TouchPhase::Down {
            self.on_keyboard = self.c.route(at).is_some_and(|(l, _)| l == self.keyboard.layer);
        }
        if self.on_keyboard {
            let a = self.keyboard.area;
            self.keyboard.ui.touch(Touch { finger: 0, at: Point::new(at.x - a.x, at.y - a.y), phase }, now);
        } else {
            self.app.ui.touch(Touch { finger: 0, at, phase }, now);
        }
    }
}

/// Characters typed, from the window's text input.
struct Chars(Rc<RefCell<Vec<char>>>);

impl InputCallback for Chars {
    fn add_char(&mut self, c: u32) {
        if let Some(c) = char::from_u32(c).filter(|c| !c.is_control()) {
            self.0.borrow_mut().push(c);
        }
    }
}

fn special(key: Key) -> Option<UiKey> {
    Some(match key {
        Key::Backspace => UiKey::Backspace,
        Key::Delete => UiKey::Delete,
        Key::Enter => UiKey::Enter,
        Key::Tab => UiKey::Tab,
        Key::Escape => UiKey::Escape,
        Key::Left => UiKey::Left,
        Key::Right => UiKey::Right,
        Key::Up => UiKey::Up,
        Key::Down => UiKey::Down,
        Key::Home => UiKey::Home,
        Key::End => UiKey::End,
        Key::PageUp => UiKey::PageUp,
        Key::PageDown => UiKey::PageDown,
        _ => return None,
    })
}

fn window() {
    let (w, h) = ((WIDTH / 2) as usize, (HEIGHT / 2) as usize);
    let mut window = Window::new("dwindle", w, h, WindowOptions::default()).expect("window");
    window.set_target_fps(60);
    let typed = Rc::new(RefCell::new(Vec::new()));
    window.set_input_callback(Box::new(Chars(typed.clone())));
    let start = Instant::now();
    let mut screen = Screen::new();
    let mut buffer = vec![0u32; w * h];
    let mut outlines = false;
    let mut down = false;
    let mut last = Point::default();
    while window.is_open() {
        let now = start.elapsed();
        let shift = window.is_key_down(Key::LeftShift) || window.is_key_down(Key::RightShift);
        let alt = window.is_key_down(Key::LeftAlt) || window.is_key_down(Key::RightAlt);
        for key in window.get_keys_pressed(KeyRepeat::Yes) {
            let ctrl = window.is_key_down(Key::LeftCtrl);
            if key == Key::D && ctrl {
                outlines = !outlines;
            } else if key == Key::K && ctrl {
                screen.hardware = !screen.hardware;
            } else if let Some(k) = special(key) {
                let mut e = KeyEvent::press(k);
                e.modifiers = Modifiers { shift, alt, ..Modifiers::default() };
                screen.app.ui.key(e, now);
            }
        }
        for c in typed.borrow_mut().drain(..) {
            screen.app.ui.key(KeyEvent::char(c), now);
        }
        let pressed = window.get_mouse_down(MouseButton::Left);
        if let Some((x, y)) = window.get_mouse_pos(MouseMode::Clamp) {
            let p = Point::new(x as i32 * 2, y as i32 * 2);
            match (down, pressed) {
                (false, true) => screen.touch(TouchPhase::Down, p, now),
                (true, true) if p != last => screen.touch(TouchPhase::Move, p, now),
                (true, false) => screen.touch(TouchPhase::Up, p, now),
                _ => {}
            }
            last = p;
        }
        down = pressed;
        screen.step(now);
        render(&screen.c.panel().screen, &mut buffer, w);
        if outlines {
            for shown in &screen.c.panel().recent {
                outline(&mut buffer, w, h, halved(shown.update.rect), colour(shown.update.waveform));
            }
        }
        window.update_with_buffer(&buffer, w, h).expect("update");
    }
}

/// The panel at half size, each pixel the average of four.
fn render(screen: &dwindle_ui::surface::Surface, out: &mut [u32], w: usize) {
    for (i, px) in out.iter_mut().enumerate() {
        let (x, y) = ((i % w) as i32 * 2, (i / w) as i32 * 2);
        let sum = screen.get(x, y) as u32 + screen.get(x + 1, y) as u32 + screen.get(x, y + 1) as u32 + screen.get(x + 1, y + 1) as u32;
        let v = sum / 4;
        *px = v << 16 | v << 8 | v;
    }
}

fn outline(out: &mut [u32], w: usize, h: usize, r: Rect, c: u32) {
    let mut set = |x: i32, y: i32| {
        if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
            out[y as usize * w + x as usize] = c;
        }
    };
    for x in r.x..r.right() {
        set(x, r.y);
        set(x, r.bottom() - 1);
    }
    for y in r.y..r.bottom() {
        set(r.x, y);
        set(r.right() - 1, y);
    }
}

enum Input {
    Touch(TouchPhase, Point),
    Type(&'static str),
    /// Whether a hardware keyboard is attached.
    Hardware(bool),
    /// A key pressed and let go, as from a button.
    Key(UiKey),
}

/// Input on a fake clock, saving the panel at moments worth seeing.
fn script(dir: &str) {
    let mut screen = Screen::new();
    let ms = Duration::from_millis;
    let press = Point::new(180, 356);
    let field = Point::new(500, 636);
    let list = Point::new(500, 1300);
    // On the keyboard: h, i, and the key that puts it away.
    let (h, i, hide) = (Point::new(642, 1184), Point::new(802, 1080), Point::new(216, 1392));
    let (reset, confirm) = (Point::new(440, 356), Point::new(731, 800));
    let events: Vec<(u64, Input)> = vec![
        (0, Input::Hardware(true)),
        (500, Input::Touch(TouchPhase::Down, press)),
        (700, Input::Touch(TouchPhase::Up, press)),
        (1500, Input::Touch(TouchPhase::Down, field)),
        (1500, Input::Touch(TouchPhase::Up, field)),
        (1600, Input::Type("Ana")),
        (2500, Input::Touch(TouchPhase::Down, list)),
        (2550, Input::Touch(TouchPhase::Move, Point::new(500, 1150))),
        (2600, Input::Touch(TouchPhase::Move, Point::new(500, 1000))),
        (2650, Input::Touch(TouchPhase::Up, Point::new(500, 1000))),
        (3700, Input::Hardware(false)),
        (3700, Input::Touch(TouchPhase::Down, field)),
        (3700, Input::Touch(TouchPhase::Up, field)),
        (4400, Input::Touch(TouchPhase::Down, h)),
        (4450, Input::Touch(TouchPhase::Up, h)),
        (4500, Input::Touch(TouchPhase::Down, i)),
        (4550, Input::Touch(TouchPhase::Up, i)),
        (5300, Input::Touch(TouchPhase::Down, hide)),
        (5300, Input::Touch(TouchPhase::Up, hide)),
        // A dialog over the app, answered.
        (6100, Input::Touch(TouchPhase::Down, reset)),
        (6100, Input::Touch(TouchPhase::Up, reset)),
        (7000, Input::Touch(TouchPhase::Down, confirm)),
        (7000, Input::Touch(TouchPhase::Up, confirm)),
        // Keys alone, as on a Dwindle with buttons only: down to the first button, the checkbox
        // ticked, then down into the list and a page on.
        (8000, Input::Key(UiKey::Down)),
        (8800, Input::Key(UiKey::Down)),
        (8900, Input::Key(UiKey::Enter)),
        (9700, Input::Key(UiKey::Down)),
        (9750, Input::Key(UiKey::Down)),
        (9800, Input::Key(UiKey::Down)),
        (9850, Input::Key(UiKey::Down)),
        (10600, Input::Key(UiKey::PageDown)),
    ];
    let saves = [
        (490, "1-start"),
        (650, "2-pressed"),
        (1400, "3-clean"),
        (1750, "4-typed-rough"),
        (2620, "5-dragging"),
        (3600, "6-paged"),
        (4300, "7-keyboard"),
        (4420, "8-key-pressed"),
        (5200, "9-typed"),
        (6000, "10-hidden"),
        (6900, "11-dialog"),
        (7900, "12-answered"),
        (8700, "13-focused"),
        (9600, "14-ticked"),
        (10500, "15-in-the-list"),
        (11400, "16-paged"),
        (13000, "17-settled"),
    ];
    let mut events = events.into_iter().peekable();
    for t in (0..=13000).step_by(10) {
        let now = ms(t);
        while let Some((_, e)) = events.next_if(|(at, _)| *at <= t) {
            match e {
                Input::Touch(phase, at) => screen.touch(phase, at, now),
                Input::Type(s) => s.chars().for_each(|c| {
                    screen.app.ui.key(KeyEvent::char(c), now);
                }),
                Input::Hardware(attached) => screen.hardware = attached,
                Input::Key(k) => {
                    screen.app.ui.key(KeyEvent::press(k), now);
                    screen.app.ui.key(KeyEvent { state: KeyState::Released, ..KeyEvent::press(k) }, now);
                }
            }
        }
        // Let the scan's thread finish before the list is dragged.
        if t == 2000 {
            std::thread::sleep(ms(1600));
        }
        screen.step(now);
        if let Some((_, name)) = saves.iter().find(|(at, _)| *at == t) {
            let s = &screen.c.panel().screen;
            let mut out = format!("P5\n{} {}\n255\n", s.width, s.height).into_bytes();
            out.extend_from_slice(&s.pixels);
            std::fs::write(format!("{dir}/{name}.pgm"), out).expect("write");
        }
    }
    println!("saved {} frames to {dir}", saves.len());
}
