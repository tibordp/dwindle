//! The UI framework. One thread owns the panel and the touchscreen; each
//! app is a tokio task with a [`Handle`] (from [`register`]): it waits for
//! [`Event`]s and draws by handing the UI thread a closure ([`Handle::draw`]).
//! Only the app in front gets touches and may draw.
//!
//! Everything else talks to the UI thread through the functions at the
//! bottom of this module ([`switch`], [`redraw`], [`banner`], ...).
//!
//! Apps draw on a [`Frame`] and say how they want the panel refreshed
//! ([`Refresh`]); the framework picks waveforms and clears the ghosting
//! that partial refreshes leave behind.

pub mod display;
pub mod text;
pub mod touch;

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc as tmpsc, oneshot};

use self::display::{Canvas, Framebuffer, Rect};
use self::text::Font;
use self::touch::{Touch, Touchscreen};
use crate::sys::input::Device;
use crate::{log, power, sys::clock};

/// Partial refreshes leave ghosts behind; every this many, flash instead.
const FLASH_EVERY: u32 = 20;
const BANNER_PX: u32 = 40;
const BANNER_MARGIN: i32 = 64;

/// What happens to an app.
#[derive(Debug)]
pub enum Event {
    /// It is in front now, or has to paint the whole screen again.
    Shown,
    /// Another app is in front; draws are refused until it is shown again.
    Hidden,
    /// Fingers went down, moved or lifted.
    Touch(Vec<Touch>),
    /// The system woke from sleep and took the sleep banner away; anything
    /// showing the time should draw again.
    Resumed,
}

/// How to bring drawn pixels onto the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    /// Every pixel, with a flash: clean, slow. Waits until done.
    Full,
    /// Only changed pixels, 16 greys. Waits until done; now and then the
    /// framework turns one into a `Full` to clear ghosting.
    Partial,
    /// Black and white only, as fast as the panel goes, for following a
    /// finger. Does not wait.
    Fast,
}

/// What an app draws on, inside [`Handle::draw`].
pub struct Frame<'a> {
    fb: &'a mut Framebuffer,
    font: &'a mut Font,
    partials: &'a mut u32,
}

impl Frame<'_> {
    pub fn width(&self) -> u32 {
        self.fb.width()
    }

    pub fn height(&self) -> u32 {
        self.fb.height()
    }

    pub fn full_rect(&self) -> Rect {
        self.fb.full_rect()
    }

    /// Draws on the off-panel pixels; nothing shows until [`Frame::refresh`].
    pub fn paint<R>(&mut self, f: impl FnOnce(&mut Canvas, &mut Font) -> R) -> R {
        let mut canvas = self.fb.canvas();
        f(&mut canvas, self.font)
    }

    pub fn refresh(&mut self, region: Rect, how: Refresh) {
        if let Err(e) = refresh(self.fb, self.partials, region, how) {
            log!("ui: refresh: {e}");
        }
    }

    pub fn refresh_all(&mut self, how: Refresh) {
        let full = self.fb.full_rect();
        self.refresh(full, how);
    }
}

fn refresh(fb: &mut Framebuffer, partials: &mut u32, region: Rect, how: Refresh) -> io::Result<()> {
    let (waveform, mode, wait) = match how {
        Refresh::Fast => (display::WAVEFORM_MODE_DU, display::UPDATE_MODE_PARTIAL, false),
        Refresh::Full => (display::WAVEFORM_MODE_GC16, display::UPDATE_MODE_FULL, true),
        Refresh::Partial => {
            *partials += 1;
            let mode = if *partials % FLASH_EVERY == 0 { display::UPDATE_MODE_FULL } else { display::UPDATE_MODE_PARTIAL };
            (display::WAVEFORM_MODE_GC16, mode, true)
        }
    };
    let marker = fb.update(region, waveform, mode)?;
    if wait { fb.wait(marker) } else { Ok(()) }
}

type Job = Box<dyn FnOnce(&mut Frame) + Send>;

/// An app's side of the UI.
pub struct Handle {
    name: &'static str,
    events: tmpsc::UnboundedReceiver<Event>,
}

impl Handle {
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The next event; `None` if the UI is gone.
    pub async fn next(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Runs `f` on the UI thread with the panel, and returns what it
    /// returned. `None` (and `f` never runs) if this app isn't in front,
    /// the sleep banner is up, or there is no display.
    pub async fn draw<R: Send + 'static>(&self, f: impl FnOnce(&mut Frame) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |frame| {
            let _ = tx.send(f(frame));
        });
        send(Msg::Draw(self.name, job)).ok()?;
        rx.await.ok()
    }
}

/// The apps, in the order they registered: the first is in front at start.
static APPS: Mutex<Vec<(&'static str, tmpsc::UnboundedSender<Event>)>> = Mutex::new(Vec::new());

/// Adds an app called `name` (what [`switch`] calls it by) and returns its
/// handle. Register before [`run`]; the first app is shown first.
pub fn register(name: &'static str) -> Handle {
    let (tx, events) = tmpsc::unbounded_channel();
    APPS.lock().unwrap().push((name, tx));
    Handle { name, events }
}

fn tell(app: usize, event: Event) {
    if let Some((_, tx)) = APPS.lock().unwrap().get(app) {
        let _ = tx.send(event);
    }
}

/// The apps' names, in the order they registered.
pub fn names() -> Vec<&'static str> {
    APPS.lock().unwrap().iter().map(|(n, _)| *n).collect()
}

type Reply<T> = oneshot::Sender<io::Result<T>>;

enum Msg {
    Touch(Vec<Touch>),
    Draw(&'static str, Job),
    Switch(String, Reply<()>),
    Redraw(Reply<()>),
    Banner(Option<String>, Reply<()>),
    Resumed,
    Apps(Reply<(Vec<&'static str>, &'static str)>),
    Dump(String, Reply<()>),
}

static TX: OnceLock<Sender<Msg>> = OnceLock::new();

/// Pixels a banner covers, kept to put back when it goes.
struct Covered {
    rect: Rect,
    pixels: Vec<u8>,
}

struct Host {
    fb: Framebuffer,
    font: Font,
    partials: u32,
    current: usize,
    banner: Option<Covered>,
}

/// Runs the UI on the calling thread: opens the panel and the touchscreen,
/// shows the first registered app, and dispatches from then on. Returns
/// only if the panel cannot be opened.
pub fn run(fb_path: &str, touch_path: &'static str) {
    let fb = match Framebuffer::open(fb_path) {
        Ok(fb) => fb,
        Err(e) => {
            log!("ui: cannot open {fb_path}: {e}");
            return;
        }
    };
    log!(
        "ui: {}x{} (virtual {}x{}, rotate {}), apps: {}",
        fb.var.xres,
        fb.var.yres,
        fb.var.xres_virtual,
        fb.var.yres_virtual,
        fb.var.rotate,
        names().join(", ")
    );
    let (tx, rx) = mpsc::channel();
    spawn_touch(touch_path, fb.width(), fb.height(), tx.clone());
    let _ = TX.set(tx);
    let mut host = Host { fb, font: Font::mono(), partials: 0, current: 0, banner: None };
    tell(0, Event::Shown);
    host.run(rx);
}

impl Host {
    fn run(&mut self, rx: Receiver<Msg>) {
        while let Ok(msg) = rx.recv() {
            self.handle(msg);
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            // Touches under a banner (or while asleep) are dropped.
            Msg::Touch(touches) if self.banner.is_none() => tell(self.current, Event::Touch(touches)),
            Msg::Touch(_) => {}
            Msg::Draw(app, job) => {
                // Dropping the job tells the app it didn't run.
                if self.banner.is_none() && names().get(self.current) == Some(&app) {
                    let mut frame = Frame { fb: &mut self.fb, font: &mut self.font, partials: &mut self.partials };
                    job(&mut frame);
                }
            }
            Msg::Switch(name, reply) => {
                let result = match names().iter().position(|n| *n == name) {
                    Some(i) => {
                        if i != self.current {
                            tell(self.current, Event::Hidden);
                            self.current = i;
                        }
                        self.banner = None;
                        tell(i, Event::Shown);
                        Ok(())
                    }
                    None => Err(io::Error::new(io::ErrorKind::NotFound, format!("no app {name:?}"))),
                };
                let _ = reply.send(result);
            }
            Msg::Redraw(reply) => {
                self.banner = None;
                tell(self.current, Event::Shown);
                let _ = reply.send(Ok(()));
            }
            Msg::Banner(text, reply) => {
                let _ = reply.send(self.set_banner(text.as_deref()));
            }
            Msg::Resumed => tell(self.current, Event::Resumed),
            Msg::Apps(reply) => {
                let names = names();
                let front = names.get(self.current).copied().unwrap_or("");
                let _ = reply.send(Ok((names, front)));
            }
            Msg::Dump(path, reply) => {
                let _ = reply.send(display::dump_pgm(&mut self.fb, &path));
            }
        }
    }

    /// Shows `text` in a strip along the bottom, over whatever the app
    /// drew, or with `None` puts back what the strip covered.
    fn set_banner(&mut self, text: Option<&str>) -> io::Result<()> {
        let stride = self.fb.stride();
        if let Some(covered) = self.banner.take() {
            let pixels = self.fb.visible();
            let rows = covered.pixels.chunks_exact(stride);
            for (y, row) in (covered.rect.top as usize..).zip(rows) {
                pixels[y * stride..][..stride].copy_from_slice(row);
            }
            refresh(&mut self.fb, &mut self.partials, covered.rect, Refresh::Partial)?;
        }
        let Some(text) = text else { return Ok(()) };
        let line = self.font.line_height(BANNER_PX);
        let height = (line * 2) as u32;
        let rect = Rect { top: self.fb.height() - height, left: 0, width: self.fb.width(), height };
        let start = rect.top as usize * stride;
        let pixels = self.fb.visible()[start..start + height as usize * stride].to_vec();
        self.banner = Some(Covered { rect, pixels });
        let Host { fb, font, .. } = self;
        let mut canvas = fb.canvas();
        canvas.fill(rect, 0xFF);
        canvas.fill(Rect { height: 3, ..rect }, 0x00);
        let text = font.fit(text, BANNER_PX, canvas.width as i32 - 2 * BANNER_MARGIN);
        let baseline = rect.top as i32 + line / 2 + font.ascent(BANNER_PX);
        font.draw(&mut canvas, BANNER_MARGIN, baseline, text, BANNER_PX, 0x00);
        refresh(&mut self.fb, &mut self.partials, rect, Refresh::Partial)
    }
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

/// [`request`], for threads outside the runtime.
fn request_blocking<T>(msg: impl FnOnce(Reply<T>) -> Msg) -> io::Result<T> {
    let (reply, result) = oneshot::channel();
    send(msg(reply))?;
    result.blocking_recv().map_err(|_| io::Error::other("ui stopped"))?
}

/// Brings the app called `name` to the foreground.
pub async fn switch(name: &str) -> io::Result<()> {
    request(|r| Msg::Switch(name.to_owned(), r)).await
}

/// Has the foreground app paint the whole screen again.
pub async fn redraw() -> io::Result<()> {
    request(Msg::Redraw).await
}

/// Shows `text` along the bottom of the screen, over the foreground app,
/// and waits until it is on the panel; `None` removes it. While it is up,
/// apps can't draw and touches are dropped. For threads outside the
/// runtime (sleep steps).
pub fn banner(text: Option<&str>) -> io::Result<()> {
    request_blocking(|r| Msg::Banner(text.map(str::to_owned), r))
}

/// The apps' names, and which one is in the foreground.
pub async fn apps() -> io::Result<(Vec<&'static str>, &'static str)> {
    request(Msg::Apps).await
}

/// Saves what is on the panel as a PGM image.
pub async fn dump(path: &str) -> io::Result<()> {
    request(|r| Msg::Dump(path.to_owned(), r)).await
}

/// The screen's side of sleeping: a banner saying so, which stays through
/// quiet wakes, and the front app told when the user is back.
pub struct SleepBanner;

impl power::Step for SleepBanner {
    fn sleep(&self) {
        let since = clock::Civil::from_unix(clock::now());
        let note = format!("asleep since {:02}:{:02} UTC; press power to wake", since.hour, since.minute);
        if let Err(e) = banner(Some(&note)) {
            log!("ui: banner: {e}");
        }
    }

    fn wake(&self) {
        if let Err(e) = banner(None) {
            log!("ui: banner: {e}");
        }
        let _ = send(Msg::Resumed);
    }
}
