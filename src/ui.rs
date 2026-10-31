//! The UI framework. One thread owns the panel and the touchscreen and runs
//! the foreground [`App`]; everything else talks to it through the
//! functions at the bottom of this module ([`switch`], [`redraw`],
//! [`banner`], ...), which pass messages to that thread.
//!
//! Apps draw through a [`Ui`] handle and say how they want the panel
//! refreshed ([`Refresh`]); the framework picks waveforms and clears the
//! ghosting that partial refreshes leave behind.

use std::io;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::display::{self, Canvas, Framebuffer, Rect};
use crate::input::Device;
use crate::log;
use crate::text::Font;
use crate::touch::{Touch, Touchscreen};

/// Partial refreshes leave ghosts behind; every this many, flash instead.
const FLASH_EVERY: u32 = 20;
const BANNER_PX: u32 = 40;
const BANNER_MARGIN: i32 = 64;

/// A screen app: it owns the panel while it is in the foreground.
pub trait App: Send {
    /// What [`switch`] calls it by.
    fn name(&self) -> &'static str;

    /// Paints the whole screen. Called when the app comes to the
    /// foreground and on [`redraw`].
    fn draw(&mut self, ui: &mut Ui);

    /// Fingers went down, moved or lifted.
    fn touch(&mut self, _ui: &mut Ui, _touches: &[Touch]) {}

    /// The timer set with [`Ui::set_timer`] fired.
    fn timer(&mut self, _ui: &mut Ui) {}

    /// The system woke from suspend. Timers count awake time only, so
    /// anything showing the time should redraw here.
    fn resumed(&mut self, _ui: &mut Ui) {}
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

/// What an app draws with. Valid only during the call it is passed to.
pub struct Ui<'a> {
    fb: &'a mut Framebuffer,
    font: &'a mut Font,
    partials: &'a mut u32,
    timer: &'a mut Option<Instant>,
}

impl Ui<'_> {
    pub fn width(&self) -> u32 {
        self.fb.width()
    }

    pub fn height(&self) -> u32 {
        self.fb.height()
    }

    pub fn full_rect(&self) -> Rect {
        self.fb.full_rect()
    }

    /// Draws on the off-panel pixels; nothing shows until [`Ui::refresh`].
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

    /// Calls [`App::timer`] after `after` of awake time, replacing any
    /// earlier timer. Switching apps cancels it.
    pub fn set_timer(&mut self, after: Duration) {
        *self.timer = Some(Instant::now() + after);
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

type Reply<T> = Sender<io::Result<T>>;

enum Msg {
    Touch(Vec<Touch>),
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
    apps: Vec<Box<dyn App>>,
    current: usize,
    timer: Option<Instant>,
    banner: Option<Covered>,
}

/// Runs the UI on the calling thread: opens the panel and the touchscreen,
/// shows the first of `apps`, and dispatches from then on. Returns only if
/// the panel cannot be opened.
pub fn run(fb_path: &str, touch_path: &'static str, apps: Vec<Box<dyn App>>) {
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
        apps.iter().map(|a| a.name()).collect::<Vec<_>>().join(", ")
    );
    let (tx, rx) = mpsc::channel();
    spawn_touch(touch_path, fb.width(), fb.height(), tx.clone());
    let _ = TX.set(tx);
    let mut host = Host { fb, font: Font::mono(), partials: 0, apps, current: 0, timer: None, banner: None };
    host.with_app(|app, ui| app.draw(ui));
    host.run(rx);
}

impl Host {
    fn with_app<R>(&mut self, f: impl FnOnce(&mut dyn App, &mut Ui) -> R) -> R {
        let mut ui = Ui { fb: &mut self.fb, font: &mut self.font, partials: &mut self.partials, timer: &mut self.timer };
        f(self.apps[self.current].as_mut(), &mut ui)
    }

    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let msg = match self.timer {
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(msg) => msg,
                    Err(RecvTimeoutError::Timeout) => {
                        self.timer = None;
                        self.with_app(|app, ui| app.timer(ui));
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => return,
                },
            };
            self.handle(msg);
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            // Touches under a banner (or while asleep) are dropped.
            Msg::Touch(touches) if self.banner.is_none() => self.with_app(|app, ui| app.touch(ui, &touches)),
            Msg::Touch(_) => {}
            Msg::Switch(name, reply) => {
                let result = match self.apps.iter().position(|a| a.name() == name) {
                    Some(i) => {
                        self.current = i;
                        self.timer = None;
                        self.banner = None;
                        self.with_app(|app, ui| app.draw(ui));
                        Ok(())
                    }
                    None => Err(io::Error::new(io::ErrorKind::NotFound, format!("no app {name:?}"))),
                };
                let _ = reply.send(result);
            }
            Msg::Redraw(reply) => {
                self.banner = None;
                self.with_app(|app, ui| app.draw(ui));
                let _ = reply.send(Ok(()));
            }
            Msg::Banner(text, reply) => {
                let _ = reply.send(self.set_banner(text.as_deref()));
            }
            Msg::Resumed => self.with_app(|app, ui| app.resumed(ui)),
            Msg::Apps(reply) => {
                let names = self.apps.iter().map(|a| a.name()).collect();
                let _ = reply.send(Ok((names, self.apps[self.current].name())));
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
            if !touches.is_empty() && tx.send(Msg::Touch(touches)).is_err() {
                return Ok(());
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

fn request<T>(msg: impl FnOnce(Reply<T>) -> Msg) -> io::Result<T> {
    let tx = TX.get().ok_or_else(|| io::Error::other("no display"))?;
    let (reply, result) = mpsc::channel();
    tx.send(msg(reply)).map_err(|_| io::Error::other("ui stopped"))?;
    result.recv().map_err(|_| io::Error::other("ui stopped"))?
}

/// Brings the app called `name` to the foreground.
pub fn switch(name: &str) -> io::Result<()> {
    request(|r| Msg::Switch(name.to_owned(), r))
}

/// Has the foreground app paint the whole screen again.
pub fn redraw() -> io::Result<()> {
    request(Msg::Redraw)
}

/// Shows `text` along the bottom of the screen, over the foreground app,
/// and waits until it is on the panel; `None` removes it.
pub fn banner(text: Option<&str>) -> io::Result<()> {
    request(|r| Msg::Banner(text.map(str::to_owned), r))
}

/// Tells the foreground app the system woke from suspend.
pub fn resumed() {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Msg::Resumed);
    }
}

/// The apps' names, and which one is in the foreground.
pub fn apps() -> io::Result<(Vec<&'static str>, &'static str)> {
    request(Msg::Apps)
}

/// Saves what is on the panel as a PGM image.
pub fn dump(path: &str) -> io::Result<()> {
    request(|r| Msg::Dump(path.to_owned(), r))
}
