//! The screen: dwindle-ui's compositor on the panel, and the apps on it.
//!
//! One thread (this module's [`run`]) owns the panel and the compositor.
//! Each app is a tokio task running its component tree: it paints into its
//! layer and presents what changed, so a slow app can't hold up the
//! compositor or the others. Touches go to the layer under the finger,
//! keys to the app in front.
//!
//! Everything else talks to the compositor through the functions at the
//! bottom ([`switch`], [`redraw`], [`apps`], [`dump`]), and the power
//! controller through [`Screen`], the suspend sequence.

pub mod display;
pub mod touch;

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Wake, Waker};
use std::time::Duration;

use dwindle_ui::compositor::{Compositor, Kind, LayerId, Panel, PanelUpdate, SharedSurface, Waveform, merge};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::input::{Touch, TouchPhase};
use dwindle_ui::runtime::Ui;
use dwindle_ui::surface::Surface;
use dwindle_ui::text::{FontClass, Fonts, Span, TextStyle};
use dwindle_ui::widget::Element;
use tokio::sync::{Notify, mpsc as tmpsc, oneshot, watch};

use self::display::Framebuffer;
use self::touch::Touchscreen;
use crate::sys::input::Device;
use crate::{log, power, sys::clock};

/// An app, as the screen knows it.
pub struct App {
    /// What `app NAME` calls it by.
    pub name: &'static str,
    pub root: fn() -> Element<()>,
    /// Shows "zzz" in a corner while the system sleeps.
    pub zzz: bool,
}

/// The corner the zzz sits in.
const ZZZ: Rect = Rect::new(1072 - 150, 16, 134, 64);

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

/// Sends updates to the controller. Sending blocks while the controller is
/// busy, and overlapping updates queue behind each other; whatever piles up
/// meanwhile goes out as one update per waveform.
fn panel_thread(mut fb: Framebuffer, outbox: SharedOutbox) {
    // Sent since the last wait; they may finish in any order.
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
            // One that has finished already is unknown to the driver by
            // now, which it says with EINVAL.
            for marker in sent.drain(..) {
                if let Err(e) = fb.wait(marker)
                    && e.raw_os_error() != Some(libc::EINVAL)
                {
                    log!("ui: waiting for the panel: {e}");
                }
            }
            for done in idle {
                let _ = done.send(());
            }
        }
    }
}

type Reply<T> = oneshot::Sender<io::Result<T>>;

enum Msg {
    Touch(Vec<touch::Touch>),
    Present { app: usize, damage: Vec<(Rect, Kind)> },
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

/// Wakes an app's task when one of its component tasks can make progress.
struct Woken(Notify);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

/// Runs one app: its component tree, painted into its layer and presented
/// to the compositor whenever it changes. Hidden, it keeps running but
/// doesn't paint; shown again, it paints and presents, even if nothing
/// changed, so the compositor knows it's ready.
async fn app_task(
    index: usize,
    app: App,
    surface: SharedSurface,
    mut touches: tmpsc::UnboundedReceiver<Touch>,
    mut shown: watch::Receiver<bool>,
    tx: Sender<Msg>,
) {
    let (width, height) = {
        let s = surface.lock().unwrap();
        (s.width, s.height)
    };
    let mut ui = Ui::new((app.root)(), width, height);
    let woken = Arc::new(Woken(Notify::new()));
    ui.set_waker(Waker::from(woken.clone()));
    let mut announce = false;
    loop {
        let next = ui.tick(clock::since_boot());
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
            if (!damage.is_empty() || std::mem::take(&mut announce)) && tx.send(Msg::Present { app: index, damage }).is_err() {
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
            touch = touches.recv() => match touch {
                Some(t) => ui.touch(t, clock::since_boot()),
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
        while let Ok(t) = touches.try_recv() {
            ui.touch(t, clock::since_boot());
        }
    }
}

struct Layer {
    id: LayerId,
    touches: tmpsc::UnboundedSender<Touch>,
    shown: watch::Sender<bool>,
    zzz: bool,
}

struct Host {
    c: Compositor<Epdc>,
    apps: Vec<Layer>,
    front: usize,
    /// Coming to the front once it has presented a frame.
    coming: Option<usize>,
    zzz: (LayerId, SharedSurface),
    /// The layer each finger went down on.
    fingers: Vec<(usize, LayerId)>,
}

/// Runs the screen on the calling thread: opens the panel and the
/// touchscreen, starts the apps, the first in front. Returns only if the
/// panel can't be opened.
pub fn run(fb_path: &str, touch_path: &'static str, apps: Vec<App>, runtime: tokio::runtime::Handle) {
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
        let (touches, rx) = tmpsc::unbounded_channel();
        let (shown, shown_rx) = watch::channel(index == 0);
        let zzz = app.zzz;
        runtime.spawn(app_task(index, app, surface, rx, shown_rx, tx.clone()));
        layers.push(Layer { id, touches, shown, zzz });
    }
    let zzz = c.add_layer(ZZZ, 100);
    let mut host = Host { c, apps: layers, front: 0, coming: Some(0), zzz, fingers: Vec::new() };
    if let Some(first) = host.apps.first() {
        host.c.focus(Some(first.id));
    }
    host.run(rx);
}

impl Host {
    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let now = clock::since_boot();
            let msg = match self.c.tick(now) {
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
        }
    }

    fn handle(&mut self, msg: Msg, now: Duration) {
        match msg {
            Msg::Touch(touches) => {
                for t in touches {
                    self.touch(t);
                }
            }
            Msg::Present { app, damage } => {
                if self.coming == Some(app) {
                    // Its first frame since being asked to the front:
                    // shown whole, with a flash.
                    self.coming = None;
                    let new = self.apps[app].id;
                    // Held while the layers change, so it's one flash.
                    self.c.hold();
                    if app != self.front {
                        let old = self.apps[self.front].id;
                        let _ = self.apps[self.front].shown.send(false);
                        self.front = app;
                        self.c.set_visible(old, false, Kind::Full, now);
                    }
                    self.c.set_visible(new, true, Kind::Full, now);
                    self.c.release(now);
                    self.c.focus(Some(new));
                    return;
                }
                if app != self.front {
                    return;
                }
                let id = self.apps[app].id;
                for kind in [Kind::Content, Kind::Feedback, Kind::Motion] {
                    let rects: Vec<Rect> = damage.iter().filter(|(_, k)| *k == kind).map(|(r, _)| *r).collect();
                    if !rects.is_empty() {
                        self.c.present(id, &rects, kind, now);
                    }
                }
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
                self.c.full_refresh(now);
                let _ = reply.send(Ok(()));
            }
            Msg::Apps(reply) => {
                let names = NAMES.get().cloned().unwrap_or_default();
                let front = names.get(self.front).copied().unwrap_or("");
                let _ = reply.send(Ok((names, front)));
            }
            Msg::Dump(path, reply) => {
                let _ = reply.send(dump_pgm(&self.c.panel().screen, &path));
            }
            Msg::Suspend(done) => {
                self.suspend(now);
                let _ = done.send(());
            }
            Msg::Resume => {
                let id = self.zzz.0;
                self.c.set_visible(id, false, Kind::Content, now);
                self.c.release(now);
            }
        }
    }

    /// Brings app `i` to the front, with a flash, once it has painted.
    fn show(&mut self, i: usize, now: Duration) {
        if i == self.front {
            self.c.full_refresh(now);
            return;
        }
        self.coming = Some(i);
        let _ = self.apps[i].shown.send(true);
    }

    fn touch(&mut self, t: touch::Touch) {
        let at = Point::new(t.x, t.y);
        let phase = match t.phase {
            touch::Phase::Down => TouchPhase::Down,
            touch::Phase::Move => TouchPhase::Move,
            touch::Phase::Up => TouchPhase::Up,
        };
        let layer = match phase {
            TouchPhase::Down => {
                let Some((layer, _)) = self.c.route(at) else { return };
                self.fingers.retain(|(f, _)| *f != t.finger);
                self.fingers.push((t.finger, layer));
                layer
            }
            _ => match self.fingers.iter().find(|(f, _)| *f == t.finger) {
                Some((_, layer)) => *layer,
                None => return,
            },
        };
        if phase == TouchPhase::Up {
            self.fingers.retain(|(f, _)| *f != t.finger);
        }
        // App layers cover the screen, so screen and layer coordinates agree.
        if let Some(app) = self.apps.iter().find(|a| a.id == layer) {
            let _ = app.touches.send(Touch { finger: t.finger as u32, at, phase });
        }
    }

    /// Before the system sleeps: rough regions cleaned up, the zzz if the
    /// app asked for it, the panel finished, and then left alone until the
    /// wake, which shows everything again with a flash.
    fn suspend(&mut self, now: Duration) {
        self.c.flush();
        if self.apps.get(self.front).is_some_and(|a| a.zzz) {
            let (id, surface) = self.zzz.clone();
            paint_zzz(&mut surface.lock().unwrap());
            self.c.set_visible(id, true, Kind::Content, now);
        }
        self.c.panel().wait_idle();
        // Whatever apps paint from here on waits for the wake.
        self.c.hold();
    }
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
