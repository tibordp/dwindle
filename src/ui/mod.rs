//! The screen: dwindle-ui's compositor on the panel, and the apps on it.
//!
//! One thread (this module's [`run`]) owns the panel and the compositor.
//! Each app is a tokio task running its component tree: it paints into its
//! layer and presents what changed, so a slow app can't hold up the
//! compositor or the others. Touches go to the layer under the finger,
//! keys to the app in front.
//!
//! The on-screen keyboard is a task with a layer of its own, along the
//! bottom. It shows while the app in front has a field focused that takes
//! text, laid out for the field's purpose; the app is told it's covered
//! and brings the field into view. What's typed goes to the app.
//!
//! The system sheet opens over all of them with a swipe down from the top
//! edge, and is the same kind of thing: see [`crate::apps::sheet`]. While
//! it's open, a tap elsewhere closes it and goes no further.
//!
//! Everything else talks to the compositor through the functions at the
//! bottom ([`switch`], [`redraw`], [`apps`], [`dump`]), and the power
//! controller through [`Screen`], the suspend sequence.

pub mod display;
pub mod touch;

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::task::{Wake, Waker};
use std::time::Duration;

use dwindle_ui::compositor::{Compositor, Kind, LayerId, Panel, PanelUpdate, SharedSurface, Waveform, merge};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::gesture::{TopEdge, Verdict};
use dwindle_ui::input::{KeyEvent, Purpose, Touch, TouchPhase};
use dwindle_ui::keyboard::{self, Typed};
use dwindle_ui::runtime::Ui;
use dwindle_ui::surface::Surface;
use dwindle_ui::text::{FontClass, Fonts, Span, TextStyle};
use dwindle_ui::widget::Element;
use tokio::sync::{Notify, mpsc as tmpsc, oneshot, watch};

use self::display::Framebuffer;
use self::touch::Touchscreen;
use crate::apps::sheet::{self, Action};
use crate::sys::control::{self, Mode};
use crate::sys::input::Device;
use crate::{log, power, sys::{self, clock}};

/// An app, as the screen knows it.
pub struct App {
    /// What `app NAME` calls it by.
    pub name: &'static str,
    pub root: fn() -> Element<()>,
    /// Shows "zzz" in a corner while the system sleeps.
    pub zzz: bool,
    /// Paints something else for while the system sleeps, going by
    /// [`sleeping`]: the panel waits for that before it's left alone, and on
    /// waking for the app's usual self.
    pub repaints_for_sleep: bool,
}

/// The corner the zzz sits in.
const ZZZ: Rect = Rect::new(1072 - 150, 16, 134, 64);
/// How long an app gets to paint for sleep.
const SLEEP_PAINT: Duration = Duration::from_millis(500);

/// An update waiting to be sent: its rectangle's pixels, as composed.
struct Queued {
    update: PanelUpdate,
    pixels: Vec<u8>,
}

#[derive(Default)]
struct Outbox {
    queued: Vec<Queued>,
    /// Told once everything sent so far has finished on the panel.
    idle: Vec<Sender<()>>,
}

type SharedOutbox = Arc<(Mutex<Outbox>, Condvar)>;

/// The EPDC as the compositor's panel. The compositor composes into a
/// copy; each update takes its rectangle's pixels along to the panel
/// thread, which sends them on.
struct Epdc {
    screen: Surface,
    outbox: SharedOutbox,
}

impl Panel for Epdc {
    fn framebuffer(&mut self) -> &mut Surface {
        &mut self.screen
    }

    fn update(&mut self, update: PanelUpdate) {
        let r = update.rect.intersect(&self.screen.bounds());
        let mut pixels = Vec::with_capacity((r.w * r.h) as usize);
        for y in r.y..r.bottom() {
            let at = (y * self.screen.width + r.x) as usize;
            pixels.extend_from_slice(&self.screen.pixels[at..at + r.w as usize]);
        }
        let (outbox, ready) = &*self.outbox;
        outbox.lock().unwrap().queued.push(Queued { update: PanelUpdate { rect: r, ..update }, pixels });
        ready.notify_one();
    }

    fn wait_idle(&mut self) {
        let (done, wait) = mpsc::channel();
        let (outbox, ready) = &*self.outbox;
        outbox.lock().unwrap().idle.push(done);
        ready.notify_one();
        if wait.recv_timeout(Duration::from_secs(4)).is_err() {
            log!("ui: the panel didn't finish within 4s");
        }
    }
}

fn waveform(w: Waveform) -> u32 {
    match w {
        Waveform::Du => display::WAVEFORM_MODE_DU,
        Waveform::A2 => display::WAVEFORM_MODE_A2,
        Waveform::Gl16 => display::WAVEFORM_MODE_GL16,
        Waveform::Gc16 => display::WAVEFORM_MODE_GC16,
    }
}

/// Waits for everything sent to finish on the panel; they may finish in any order.
fn wait_for_panel(fb: &mut Framebuffer, sent: &mut Vec<u32>) {
    // One that has finished already is unknown to the driver by now, which it
    // says with EINVAL.
    for marker in sent.drain(..) {
        if let Err(e) = fb.wait(marker)
            && e.raw_os_error() != Some(libc::EINVAL)
        {
            log!("ui: waiting for the panel: {e}");
        }
    }
}

/// Sends updates to the controller. Sending blocks while the controller is
/// busy, and overlapping updates queue behind each other; whatever piles up
/// meanwhile goes out as one update per waveform. A full refresh waits for what's
/// running: the controller holds back the pixels a running update is changing,
/// and flashes them separately afterwards, so a press under way would flash twice.
fn panel_thread(mut fb: Framebuffer, outbox: SharedOutbox) {
    // Sent since the last wait.
    let mut sent: Vec<u32> = Vec::new();
    loop {
        let (batch, idle) = {
            let (lock, ready) = &*outbox;
            let mut o = lock.lock().unwrap();
            while o.queued.is_empty() && o.idle.is_empty() {
                o = ready.wait(o).unwrap();
            }
            (std::mem::take(&mut o.queued), std::mem::take(&mut o.idle))
        };
        // The newest pixels win: written in order, before anything is sent.
        let stride = fb.stride();
        let fbp = fb.visible();
        for q in &batch {
            let r = q.update.rect;
            for (row, y) in (r.y..r.bottom()).enumerate() {
                let dst = y as usize * stride + r.x as usize;
                fbp[dst..dst + r.w as usize].copy_from_slice(&q.pixels[row * r.w as usize..][..r.w as usize]);
            }
        }
        let mut groups: Vec<(Waveform, bool, Vec<Rect>)> = Vec::new();
        for q in &batch {
            let u = q.update;
            match groups.iter_mut().find(|(w, f, _)| *w == u.waveform && *f == u.full) {
                Some((_, _, rects)) => rects.push(u.rect),
                None => groups.push((u.waveform, u.full, vec![u.rect])),
            }
        }
        for (w, full, rects) in groups {
            if full {
                wait_for_panel(&mut fb, &mut sent);
            }
            let mode = if full { display::UPDATE_MODE_FULL } else { display::UPDATE_MODE_PARTIAL };
            for r in merge(rects) {
                let region = display::Rect { top: r.y as u32, left: r.x as u32, width: r.w as u32, height: r.h as u32 };
                match fb.update(region, waveform(w), mode) {
                    Ok(marker) => {
                        // Long finished by the time this many more were sent.
                        if sent.len() >= 64 {
                            sent.remove(0);
                        }
                        sent.push(marker);
                    }
                    Err(e) => log!("ui: update: {e}"),
                }
            }
        }
        if !idle.is_empty() {
            wait_for_panel(&mut fb, &mut sent);
            for done in idle {
                let _ = done.send(());
            }
        }
    }
}

type Reply<T> = oneshot::Sender<io::Result<T>>;

/// Who presented a frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    App(usize),
    Keyboard,
    Sheet,
    Power,
}

enum Msg {
    Touch(Vec<touch::Touch>),
    /// A frame, and what its focused widget wants from a keyboard.
    Present { who: Who, damage: Vec<(Rect, Kind)>, purpose: Option<Purpose> },
    Typed(Typed),
    System(Action),
    ToggleSheet(Reply<()>),
    Switch(String, Reply<()>),
    Redraw(Reply<()>),
    Apps(Reply<(Vec<&'static str>, &'static str)>),
    Dump(String, Reply<()>),
    /// The system is about to sleep; answered once the panel is idle.
    Suspend(Sender<()>),
    Resume,
}

static TX: OnceLock<Sender<Msg>> = OnceLock::new();
static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
/// Whether the system is going to sleep or asleep, for the apps.
static SLEEPING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

/// Wakes an app's task when one of its component tasks can make progress.
struct Woken(Notify);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

/// What a tree's task is told.
enum Input<O: 'static> {
    Touch(Touch),
    Key(KeyEvent),
    /// Drop focus: the keyboard was put away.
    Blur,
    /// How much of the bottom of the screen is covered.
    Insets(i32),
    /// New props for the root: the keyboard for another purpose.
    Root(Element<O>),
}

/// Runs one tree, an app's or the keyboard's: painted into its layer and
/// presented to the compositor whenever it changes, with what it
/// publishes passed on through `output`. Hidden, it keeps running but
/// doesn't paint; shown again, or told something the compositor waits on,
/// it paints and presents even if nothing changed, so the compositor knows
/// it's ready.
#[allow(clippy::too_many_arguments)]
async fn ui_task<O: Send + 'static>(
    who: Who,
    root: Element<O>,
    surface: SharedSurface,
    mut input: tmpsc::UnboundedReceiver<Input<O>>,
    mut shown: watch::Receiver<bool>,
    tx: Sender<Msg>,
    output: fn(O) -> Option<Msg>,
) {
    let (width, height) = {
        let s = surface.lock().unwrap();
        (s.width, s.height)
    };
    let mut ui = Ui::new(root, width, height);
    let woken = Arc::new(Woken(Notify::new()));
    ui.set_waker(Waker::from(woken.clone()));
    let mut announce = false;
    let mut purpose = None;
    loop {
        let next = ui.tick(clock::since_boot());
        for msg in ui.output().into_iter().filter_map(output) {
            if tx.send(msg).is_err() {
                return;
            }
        }
        if *shown.borrow_and_update() {
            // Painting a frame takes a moment; let the runtime move other
            // tasks off this worker meanwhile.
            let damage = tokio::task::block_in_place(|| ui.render());
            if !damage.is_empty() {
                let mut s = surface.lock().unwrap();
                for (r, _) in &damage {
                    s.copy_from(ui.frame(), *r);
                }
            }
            let wants = ui.purpose();
            let changed = std::mem::replace(&mut purpose, wants) != wants;
            if (!damage.is_empty() || changed || std::mem::take(&mut announce))
                && tx.send(Msg::Present { who, damage, purpose: wants }).is_err()
            {
                return;
            }
        }
        let timer = async {
            match next {
                Some(at) => tokio::time::sleep(at.saturating_sub(clock::since_boot())).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            got = input.recv() => match got {
                Some(i) => announce |= take(&mut ui, i),
                None => return,
            },
            changed = shown.changed() => {
                if changed.is_err() {
                    return;
                }
                announce = *shown.borrow();
            }
            () = woken.0.notified() => {}
            () = timer => {}
        }
        // Everything else waiting, before painting again.
        while let Ok(i) = input.try_recv() {
            announce |= take(&mut ui, i);
        }
    }
}

/// Hands `input` to the tree; returns whether the compositor waits to
/// hear back.
fn take<O: 'static>(ui: &mut Ui<O>, input: Input<O>) -> bool {
    let now = clock::since_boot();
    match input {
        Input::Touch(t) => ui.touch(t, now),
        Input::Key(k) => ui.key(k, now),
        Input::Blur => ui.blur(now),
        Input::Insets(covered) => {
            ui.set_insets(covered);
            return true;
        }
        Input::Root(root) => {
            ui.set_root(root);
            return true;
        }
    }
    false
}

struct Layer {
    id: LayerId,
    input: tmpsc::UnboundedSender<Input<()>>,
    shown: watch::Sender<bool>,
    zzz: bool,
    repaints_for_sleep: bool,
}

struct Keyboard {
    id: LayerId,
    area: Rect,
    input: tmpsc::UnboundedSender<Input<Typed>>,
    shown: watch::Sender<bool>,
    /// What it's laid out for, while it's up.
    purpose: Option<Purpose>,
}

/// A layer of the system's over the apps: the sheet, or the power menu.
struct Overlay {
    id: LayerId,
    input: tmpsc::UnboundedSender<Input<Action>>,
    shown: watch::Sender<bool>,
}

impl Overlay {
    fn start(c: &mut Compositor<Epdc>, runtime: &tokio::runtime::Handle, who: Who, root: Element<Action>, area: Rect, tx: &Sender<Msg>) -> Overlay {
        let (id, surface) = c.add_layer(area, 60);
        let (input, rx) = tmpsc::unbounded_channel();
        let (shown, shown_rx) = watch::channel(false);
        runtime.spawn(ui_task(who, root, surface, rx, shown_rx, tx.clone(), |a| Some(Msg::System(a))));
        Overlay { id, input, shown }
    }
}

struct Host {
    c: Compositor<Epdc>,
    mode: Mode,
    apps: Vec<Layer>,
    front: usize,
    zzz: (LayerId, SharedSurface),
    keyboard: Keyboard,
    sheet: Overlay,
    /// How many times the sheet has opened; it starts afresh each time.
    opened: u64,
    power: Overlay,
    edge: TopEdge,
    /// The system is about to sleep, once the app in front has painted for
    /// it, or by this time: who to tell when the panel is ready.
    going_down: Option<(Sender<()>, Duration)>,
    /// The layer each finger went down on, and where that layer is.
    fingers: Vec<(u32, LayerId, Point)>,
}

/// Runs the screen on the calling thread: opens the panel and the
/// touchscreen, starts the apps, the first in front. Returns only if the
/// panel can't be opened.
pub fn run(fb_path: &str, touch_path: &'static str, apps: Vec<App>, runtime: tokio::runtime::Handle, mode: Mode) {
    let fb = match Framebuffer::open(fb_path) {
        Ok(fb) => fb,
        Err(e) => {
            log!("ui: cannot open {fb_path}: {e}");
            return;
        }
    };
    let (w, h) = (fb.width() as i32, fb.height() as i32);
    let names: Vec<&'static str> = apps.iter().map(|a| a.name).collect();
    log!("ui: {w}x{h} (rotate {}), apps: {}", fb.var.rotate, names.join(", "));
    let _ = NAMES.set(names);
    let (tx, rx) = mpsc::channel();
    spawn_touch(touch_path, w as u32, h as u32, tx.clone());
    let _ = TX.set(tx.clone());

    let outbox = SharedOutbox::default();
    let panel = outbox.clone();
    std::thread::Builder::new().name("panel".into()).spawn(move || panel_thread(fb, panel)).expect("spawn panel");
    let mut c = Compositor::new(Epdc { screen: Surface::new(w, h, 255), outbox });
    let screen = c.screen();
    let mut layers = Vec::new();
    for (index, app) in apps.into_iter().enumerate() {
        let (id, surface) = c.add_layer(screen, 0);
        let (input, rx) = tmpsc::unbounded_channel();
        let (shown, shown_rx) = watch::channel(index == 0);
        runtime.spawn(ui_task(Who::App(index), (app.root)(), surface, rx, shown_rx, tx.clone(), |()| None));
        layers.push(Layer { id, input, shown, zzz: app.zzz, repaints_for_sleep: app.repaints_for_sleep });
    }
    let area = Rect::new(0, h - keyboard::HEIGHT, w, keyboard::HEIGHT);
    let (id, surface) = c.add_layer(area, 50);
    let (input, keys) = tmpsc::unbounded_channel();
    let (shown, shown_rx) = watch::channel(false);
    runtime.spawn(ui_task(Who::Keyboard, keyboard::keyboard(Purpose::Text), surface, keys, shown_rx, tx.clone(), |t| Some(Msg::Typed(t))));
    let keyboard = Keyboard { id, area, input, shown, purpose: None };
    let sheet = Overlay::start(&mut c, &runtime, Who::Sheet, sheet::root(0), Rect::new(0, 0, w, sheet::HEIGHT), &tx);
    let (pw, ph) = (sheet::POWER_WIDTH, sheet::POWER_HEIGHT);
    let power = Overlay::start(&mut c, &runtime, Who::Power, sheet::power_menu(), Rect::new((w - pw) / 2, (h - ph) / 2, pw, ph), &tx);
    let zzz = c.add_layer(ZZZ, 100);
    let edge = TopEdge::default();
    let mut host = Host { c, mode, apps: layers, front: 0, zzz, keyboard, sheet, opened: 0, power, edge, going_down: None, fingers: Vec::new() };
    if let Some(first) = host.apps.first().map(|a| a.id) {
        host.c.set_visible(first, true, Kind::Full);
        host.c.wait_for(&[first], clock::since_boot());
        host.c.focus(Some(first));
    }
    host.run(rx);
}

impl Host {
    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let now = clock::since_boot();
            if self.going_down.as_ref().is_some_and(|(_, by)| now >= *by) {
                self.ready_for_sleep(now);
            }
            let next = self.c.tick(now);
            let next = [next, self.going_down.as_ref().map(|(_, by)| *by)].into_iter().flatten().min();
            let msg = match next {
                Some(at) => match rx.recv_timeout(at.saturating_sub(now)) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => return,
                },
            };
            self.handle(msg, clock::since_boot());
            // All that's waiting, so what it changes goes out together.
            while let Ok(msg) = rx.try_recv() {
                self.handle(msg, clock::since_boot());
            }
            self.c.commit(clock::since_boot());
        }
    }

    fn handle(&mut self, msg: Msg, now: Duration) {
        match msg {
            Msg::Touch(touches) => {
                for t in touches {
                    self.touch(t, now);
                }
            }
            Msg::Present { who, damage, purpose } => {
                let id = match who {
                    Who::App(app) => self.apps[app].id,
                    Who::Keyboard => self.keyboard.id,
                    Who::Sheet => self.sheet.id,
                    Who::Power => self.power.id,
                };
                self.c.arrived(id);
                for kind in [Kind::Content, Kind::Full, Kind::Feedback, Kind::Motion] {
                    let rects: Vec<Rect> = damage.iter().filter(|(_, k)| *k == kind).map(|(r, _)| *r).collect();
                    if !rects.is_empty() {
                        self.c.present(id, &rects, kind);
                    }
                }
                if who == Who::App(self.front) {
                    self.keyboard_for(purpose, now);
                    if self.going_down.is_some() {
                        self.ready_for_sleep(now);
                    }
                }
            }
            Msg::System(action) => self.system(action, now),
            Msg::ToggleSheet(reply) => {
                if self.c.is_visible(self.sheet.id) {
                    self.close_sheet();
                } else {
                    self.open_sheet(now);
                }
                let _ = reply.send(Ok(()));
            }
            Msg::Typed(typed) => {
                let input = match typed {
                    Typed::Key(k) => Input::Key(k),
                    Typed::Hide => Input::Blur,
                };
                let _ = self.apps[self.front].input.send(input);
            }
            Msg::Switch(name, reply) => {
                let names = NAMES.get().map(Vec::as_slice).unwrap_or(&[]);
                let result = match names.iter().position(|n| *n == name) {
                    Some(i) => {
                        self.show(i, now);
                        Ok(())
                    }
                    None => Err(io::Error::new(io::ErrorKind::NotFound, format!("no app {name:?}"))),
                };
                let _ = reply.send(result);
            }
            Msg::Redraw(reply) => {
                self.c.full_refresh();
                let _ = reply.send(Ok(()));
            }
            Msg::Apps(reply) => {
                let names = NAMES.get().cloned().unwrap_or_default();
                let front = names.get(self.front).copied().unwrap_or("");
                let _ = reply.send(Ok((names, front)));
            }
            Msg::Dump(path, reply) => {
                self.c.commit(now);
                let _ = reply.send(dump_pgm(&self.c.panel().screen, &path));
            }
            Msg::Suspend(done) => {
                self.close_sheet();
                self.going_down = Some((done, now));
                if self.apps[self.front].repaints_for_sleep {
                    self.going_down = self.going_down.take().map(|(done, _)| (done, now + SLEEP_PAINT));
                    SLEEPING.send_replace(true);
                } else {
                    self.ready_for_sleep(now);
                }
            }
            Msg::Resume => {
                self.c.set_visible(self.zzz.0, false, Kind::Content);
                SLEEPING.send_replace(false);
                let front = &self.apps[self.front];
                if front.repaints_for_sleep {
                    self.c.wait_for(&[front.id], now);
                }
                self.c.release(now);
            }
        }
    }

    fn open_sheet(&mut self, now: Duration) {
        self.opened += 1;
        let _ = self.sheet.input.send(Input::Root(sheet::root(self.opened)));
        let _ = self.sheet.shown.send(true);
        self.c.set_visible(self.sheet.id, true, Kind::Full);
        self.c.wait_for(&[self.sheet.id], now);
    }

    fn close_sheet(&mut self) {
        self.close_power();
        let _ = self.sheet.shown.send(false);
        self.c.set_visible(self.sheet.id, false, Kind::Full);
    }

    fn open_power(&mut self, now: Duration) {
        let _ = self.power.input.send(Input::Root(sheet::power_menu()));
        let _ = self.power.shown.send(true);
        self.c.set_visible(self.power.id, true, Kind::Full);
        self.c.wait_for(&[self.power.id], now);
    }

    fn close_power(&mut self) {
        let _ = self.power.shown.send(false);
        self.c.set_visible(self.power.id, false, Kind::Full);
    }

    fn system(&mut self, action: Action, now: Duration) {
        match action {
            Action::Home => {
                self.close_sheet();
                if self.front != 0 {
                    self.show(0, now);
                }
            }
            Action::Settings => {
                self.close_sheet();
                let names = NAMES.get().map(Vec::as_slice).unwrap_or(&[]);
                if let Some(i) = names.iter().position(|n| *n == crate::apps::SETTINGS)
                    && i != self.front
                {
                    self.show(i, now);
                }
            }
            Action::PowerMenu => self.open_power(now),
            Action::CancelPower => self.close_power(),
            Action::Reboot => self.leave("Restarting", true, |mode| control::bail(mode, "reboot from the system sheet"), now),
            Action::PowerOff => self.leave("Powered off", true, |mode| control::power_off(mode, "power off from the system sheet"), now),
            Action::Recovery => self.leave("Restarting into stock", false, |mode| control::bail(mode, "recovery from the system sheet"), now),
        }
    }

    /// Says what's happening on the whole screen, which stays up through
    /// whatever comes next, and does it. `arm` boots dwindle next time; if
    /// that fails, it stays put rather than coming back up in stock.
    fn leave(&mut self, message: &str, arm: bool, then: fn(Mode) -> !, now: Duration) {
        if arm
            && self.mode == Mode::Pid1
            && let Err(e) = sys::arm()
        {
            log!("ui: arming: {e}");
            return self.close_power();
        }
        let screen = self.c.screen();
        let (id, surface) = self.c.add_layer(screen, 200);
        paint_message(&mut surface.lock().unwrap(), message);
        self.c.set_visible(id, true, Kind::Full);
        self.c.flush(now);
        self.c.panel().wait_idle();
        then(self.mode)
    }

    /// The app in front has a field focused for `purpose`, or none: the
    /// keyboard is laid out for it and comes up as the app makes room for it,
    /// or goes as the app takes the room back.
    fn keyboard_for(&mut self, purpose: Option<Purpose>, now: Duration) {
        if purpose == self.keyboard.purpose {
            return;
        }
        self.keyboard.purpose = purpose;
        let (id, height, app) = (self.keyboard.id, self.keyboard.area.h, self.apps[self.front].id);
        if let Some(p) = purpose {
            let _ = self.keyboard.input.send(Input::Root(keyboard::keyboard(p)));
            let _ = self.keyboard.shown.send(true);
        } else {
            let _ = self.keyboard.shown.send(false);
        }
        if purpose.is_some() == self.c.is_visible(id) {
            return;
        }
        self.c.set_visible(id, purpose.is_some(), Kind::Content);
        let _ = self.apps[self.front].input.send(Input::Insets(if purpose.is_some() { height } else { 0 }));
        if purpose.is_some() {
            self.c.wait_for(&[id, app], now);
        } else {
            self.c.wait_for(&[app], now);
        }
    }

    /// Brings app `i` to the front, as one flash once it has painted.
    fn show(&mut self, i: usize, now: Duration) {
        if i == self.front {
            self.c.full_refresh();
            return;
        }
        let old = &self.apps[self.front];
        let _ = old.shown.send(false);
        let _ = old.input.send(Input::Insets(0));
        let old = old.id;
        self.c.set_visible(old, false, Kind::Full);
        // The keyboard was the other app's.
        self.keyboard.purpose = None;
        let _ = self.keyboard.shown.send(false);
        self.c.set_visible(self.keyboard.id, false, Kind::Full);
        self.front = i;
        let new = self.apps[i].id;
        let _ = self.apps[i].shown.send(true);
        self.c.set_visible(new, true, Kind::Full);
        self.c.wait_for(&[new], now);
        self.c.focus(Some(new));
    }

    fn touch(&mut self, t: touch::Touch, now: Duration) {
        let phase = match t.phase {
            touch::Phase::Down => TouchPhase::Down,
            touch::Phase::Move => TouchPhase::Move,
            touch::Phase::Up => TouchPhase::Up,
        };
        let touch = Touch { finger: t.finger as u32, at: Point::new(t.x, t.y), phase };
        if self.c.is_visible(self.sheet.id) || self.c.is_visible(self.power.id) {
            return self.deliver(touch);
        }
        match self.edge.touch(touch) {
            Verdict::Pass => self.deliver(touch),
            Verdict::Hold => {}
            Verdict::Open => self.open_sheet(now),
            Verdict::Replay(touches) => touches.into_iter().for_each(|t| self.deliver(t)),
        }
    }

    /// Hands a touch to the layer under the finger.
    fn deliver(&mut self, t: Touch) {
        let at = t.at;
        let (layer, origin) = match t.phase {
            TouchPhase::Down => {
                let Some((layer, local)) = self.c.route(at) else { return };
                // What's over the rest takes all of the screen's attention.
                let power = self.c.is_visible(self.power.id);
                if power && layer != self.power.id {
                    return;
                }
                if !power && self.c.is_visible(self.sheet.id) && layer != self.sheet.id {
                    return self.close_sheet();
                }
                let origin = Point::new(at.x - local.x, at.y - local.y);
                self.fingers.retain(|(f, ..)| *f != t.finger);
                self.fingers.push((t.finger, layer, origin));
                (layer, origin)
            }
            _ => match self.fingers.iter().find(|(f, ..)| *f == t.finger) {
                Some(&(_, layer, origin)) => (layer, origin),
                None => return,
            },
        };
        if t.phase == TouchPhase::Up {
            self.fingers.retain(|(f, ..)| *f != t.finger);
        }
        let touch = Touch { at: Point::new(at.x - origin.x, at.y - origin.y), ..t };
        if layer == self.keyboard.id {
            let _ = self.keyboard.input.send(Input::Touch(touch));
        } else if layer == self.sheet.id {
            let _ = self.sheet.input.send(Input::Touch(touch));
        } else if layer == self.power.id {
            let _ = self.power.input.send(Input::Touch(touch));
        } else if let Some(app) = self.apps.iter().find(|a| a.id == layer) {
            let _ = app.input.send(Input::Touch(touch));
        }
    }

    /// Before the system sleeps: rough regions cleaned up, the zzz if the
    /// app asked for it, the panel finished, and then left alone until the
    /// wake, which shows everything again with a flash.
    fn ready_for_sleep(&mut self, now: Duration) {
        let Some((done, _)) = self.going_down.take() else { return };
        if self.apps.get(self.front).is_some_and(|a| a.zzz) {
            let (id, surface) = self.zzz.clone();
            paint_zzz(&mut surface.lock().unwrap());
            self.c.set_visible(id, true, Kind::Content);
        }
        self.c.flush(now);
        self.c.panel().wait_idle();
        // Whatever apps paint from here on waits for the wake.
        self.c.hold();
        let _ = done.send(());
    }
}

/// `message`, alone in the middle of the screen.
fn paint_message(s: &mut Surface, message: &str) {
    let mut fonts = Fonts::new();
    let text = fonts.layout(&[Span::new(message, dwindle_ui::theme::title())], None, Some(1));
    let at = Point::new((s.width - text.width()) / 2, (s.height - text.height()) / 2);
    let mut p = s.painter();
    p.fill(dwindle_ui::theme::PAPER);
    fonts.draw(&mut p, &text, at);
}

fn paint_zzz(s: &mut Surface) {
    let mut fonts = Fonts::new();
    let text = fonts.layout(&[Span::new("zzz", TextStyle::new(FontClass::Sans, 48.0).bold())], None, Some(1));
    let at = Point::new(s.width - text.width() - 8, (s.height - text.height()) / 2);
    let mut p = s.painter();
    p.fill(dwindle_ui::theme::PAPER);
    fonts.draw(&mut p, &text, at);
}

/// Writes a surface as a binary PGM.
fn dump_pgm(s: &Surface, path: &str) -> io::Result<()> {
    let mut out = format!("P5\n{} {}\n255\n", s.width, s.height).into_bytes();
    out.extend_from_slice(&s.pixels);
    std::fs::write(path, out)
}

fn spawn_touch(path: &'static str, width: u32, height: u32, tx: Sender<Msg>) {
    let read = move || -> io::Result<()> {
        let device = Device::open_waiting(path, Duration::from_secs(30))?;
        let mut touchscreen = Touchscreen::open(device, width, height)?;
        let m = touchscreen.mapping;
        log!(
            "ui: touch x {}..{} y {}..{}{}",
            m.x.minimum,
            m.x.maximum,
            m.y.minimum,
            m.y.maximum,
            if m.swap { ", axes swapped" } else { "" }
        );
        loop {
            let touches = touchscreen.read()?;
            if !touches.is_empty() {
                power::activity();
                if tx.send(Msg::Touch(touches)).is_err() {
                    return Ok(());
                }
            }
        }
    };
    std::thread::Builder::new()
        .name("touch".into())
        .spawn(move || {
            if let Err(e) = read() {
                log!("ui: touch: {e}");
            }
        })
        .expect("spawn touch");
}

fn send(msg: Msg) -> io::Result<()> {
    let tx = TX.get().ok_or_else(|| io::Error::other("no display"))?;
    tx.send(msg).map_err(|_| io::Error::other("ui stopped"))
}

async fn request<T>(msg: impl FnOnce(Reply<T>) -> Msg) -> io::Result<T> {
    let (reply, result) = oneshot::channel();
    send(msg(reply))?;
    result.await.map_err(|_| io::Error::other("ui stopped"))?
}

/// Brings the app called `name` to the front.
pub async fn switch(name: &str) -> io::Result<()> {
    request(|r| Msg::Switch(name.to_owned(), r)).await
}

/// Shows the whole screen again, with a flash.
pub async fn redraw() -> io::Result<()> {
    request(Msg::Redraw).await
}

/// The apps' names, and which one is in front.
pub async fn apps() -> io::Result<(Vec<&'static str>, &'static str)> {
    request(Msg::Apps).await
}

/// The apps' names.
pub fn names() -> Vec<&'static str> {
    NAMES.get().cloned().unwrap_or_default()
}

/// Whether the system is going to sleep or asleep. An app with
/// [`App::repaints_for_sleep`] paints for it as this changes.
pub fn sleeping() -> watch::Receiver<bool> {
    SLEEPING.subscribe()
}

/// Offers the power menu, over whatever is on screen: the power button held.
pub fn power_menu() {
    power::wake_up();
    power::activity();
    if let Err(e) = send(Msg::System(Action::PowerMenu)) {
        log!("ui: power menu: {e}");
    }
}

/// Opens the system sheet, or closes it.
pub async fn toggle_sheet() -> io::Result<()> {
    request(Msg::ToggleSheet).await
}

/// Saves what is on the panel as a PGM image.
pub async fn dump(path: &str) -> io::Result<()> {
    request(|r| Msg::Dump(path.to_owned(), r)).await
}

/// The screen's side of sleeping: rough regions cleaned up, the zzz if the
/// app in front asked for it, and the panel finished before the system
/// goes down. Quiet wakes leave it all as it is.
pub struct Screen;

/// How long the screen may take to get ready for sleep.
const SUSPEND_LIMIT: Duration = Duration::from_secs(5);

impl power::Step for Screen {
    fn sleep(&self) {
        let (done, wait) = mpsc::channel();
        if send(Msg::Suspend(done)).is_ok() && wait.recv_timeout(SUSPEND_LIMIT).is_err() {
            log!("ui: the screen wasn't ready for sleep within {}s", SUSPEND_LIMIT.as_secs());
        }
    }

    fn wake(&self) {
        let _ = send(Msg::Resume);
    }
}
