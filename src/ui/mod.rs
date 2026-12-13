//! The screen: dwindle-ui's compositor on the panel, and the apps on it.
//!
//! One thread (this module's [`run`]) owns the panel and the compositor.
//! Each app is a tokio task running its component tree: it paints into its
//! layer and presents the changed parts, so a slow app can't hold up the
//! compositor or the others. Touches go to the layer under the finger,
//! keys to the app in front.
//!
//! The on-screen keyboard is a task with a layer of its own, along the
//! bottom. It shows while the app in front has a field focused that takes
//! text, laid out for the field's purpose; the app is told it's covered
//! and brings the field into view. Keystrokes go to the app.
//!
//! The system sheet opens over all of them with a swipe down from the top
//! edge, and is the same kind of thing. While it's open, a tap elsewhere closes
//! it and goes no further.
//!
//! The apps and system layers come from outside as a [`Shell`], and it asks for
//! the actions it can't take itself with [`Request`]s, so nothing here knows
//! about any app. Apps start when first opened, and may stop when they go to
//! the back ([`Hidden`]).
//!
//! Everything else talks to the compositor through the functions at the
//! bottom ([`switch`], [`redraw`], [`apps`], [`dump`]), and the power
//! controller through [`Screen`], the suspend sequence.
//!
//! An app may run in a process of its own ([`App::process`], and [`child`]). Here, that
//! looks like any other tree. If it ends by itself, its place is taken by what
//! [`Shell::stopped`] says to show.

pub mod buttons;
#[cfg(feature = "apps")]
pub mod child;
pub mod display;
pub mod touch;

use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::task::{Wake, Waker};
use std::time::Duration;

use dwindle_ui::compositor::{Compositor, Kind, LayerId, Panel, PanelUpdate, SharedSurface, Waveform, merge, merge_at_most};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::gesture::{TopEdge, Verdict};
use dwindle_ui::input::{Key, KeyEvent, KeyState, Purpose, Touch, TouchPhase};
use dwindle_ui::keyboard::{self, Typed};
use dwindle_ui::runtime::Ui;
use dwindle_ui::surface::Surface;
use dwindle_ui::text::{Fonts, Span};
use dwindle_ui::widget::{ClipboardOp, Element, NodeId, Phase};
use dwindle_ui::widgets::Icon;
use tokio::sync::{Notify, mpsc as tmpsc, oneshot};

use self::display::Framebuffer;
use self::touch::Touchscreen;
use crate::service::{self, Exit};
use crate::sys::input::Device;
use crate::{log, power, sys::{self, clock}};

pub use dwindle_api::system::Request;

/// An app's offer to others through an interface: for `dwindle:open`, files with
/// these extensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Export {
    pub interface: &'static str,
    pub kinds: &'static [&'static str],
}

/// The apps that take a file called `name`, in order, by their place among `exports`.
fn providers_of<'a>(exports: impl Iterator<Item = &'a [Export]>, name: &str) -> Vec<usize> {
    let Some((_, extension)) = name.rsplit_once('.') else { return Vec::new() };
    let extension = extension.to_lowercase();
    let takes = |exports: &[Export]| exports.iter().any(|e| e.interface == dwindle_api::open::NAME && e.kinds.contains(&extension.as_str()));
    exports.enumerate().filter(|(_, e)| takes(e)).map(|(i, _)| i).collect()
}

/// An app's screen while the system sleeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asleep {
    /// The system's sleep screen: for an app with nothing worth showing while the
    /// system sleeps, as its screen would soon be out of date.
    Screen,
    /// Something it paints when told [`Phase::Sleeping`]. The panel waits for that
    /// before it's left alone.
    Repaint,
}

/// The policy for an app that isn't in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hidden {
    /// It goes on running, told [`Phase::Hidden`], and comes back as it was.
    Keep,
    /// It's gone, along with its memory and its state, and starts afresh
    /// next time.
    Stop,
}

/// An app, as the screen knows it. It runs only from when it's first opened,
/// except the first of them, which is in front at start.
pub struct App {
    /// The name `app NAME` calls it by.
    pub name: &'static str,
    /// Its name in the launcher.
    pub label: &'static str,
    pub icon: Icon,
    pub root: Box<dyn Fn() -> Element<Request> + Send>,
    pub asleep: Asleep,
    pub hidden: Hidden,
    /// It's used with the device on its side, the screen's top edge on the right. The
    /// system's own layers stay upright, and it gets no on-screen keyboard.
    pub landscape: bool,
    /// It runs in a process of its own: it can fail without taking anything else along,
    /// and can't reach anything outside its messages. `root` runs there.
    pub process: bool,
    /// The interfaces it uses, of which an app in a process of its own gets no others.
    pub imports: &'static [&'static str],
    /// Its offers to others, for which it has to be in a process of its own.
    pub exports: &'static [Export],
}

/// Where a system layer goes.
#[derive(Clone, Copy)]
pub enum Place {
    /// Across the top, at most `most` tall, and as tall as `height` says for the apps
    /// that are open when it opens, or while it's open.
    Top { most: i32, height: fn(&[OpenApp]) -> i32 },
    /// In the middle, this big.
    Middle(i32, i32),
}

/// A layer of the system's over the apps.
pub struct SystemLayer {
    /// The tree it shows the given time it's opened, with the apps that are open then: a new
    /// count can start it afresh, and the same count with other apps changes only those.
    pub root: fn(u64, &[OpenApp]) -> Element<Request>,
    pub place: Place,
}

/// An app that's running, as the system sheet shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenApp {
    pub name: &'static str,
    pub label: &'static str,
    pub icon: Icon,
    pub front: bool,
    /// When it was last in front, in Unix time.
    pub used: i64,
    /// The app is in a process of its own, which can be killed.
    pub kills: bool,
}

/// Everything on screen but the compositor.
pub struct Shell {
    /// The first is in front at start, and the app [`Request::Home`] goes back to.
    pub apps: Vec<App>,
    /// The layer the top edge's swipe opens.
    pub sheet: SystemLayer,
    /// The layer holding the power button opens.
    pub power: SystemLayer,
    /// The screen shown in place of an app in front that stopped by itself, given the app's
    /// name.
    pub stopped: fn(&'static str, Option<String>, bool) -> Element<Request>,
    /// The chooser that asks which of these apps should have the file with this name.
    pub choosing: Chooser,
}

/// A question of the system's: asked with the name of a file and the apps' labels, as
/// [`Request::Choose`] and [`Request::ChooseNone`] answer, in this much room.
#[derive(Clone, Copy)]
pub struct Chooser {
    pub root: fn(&str, &[&'static str]) -> Element<Request>,
    pub size: fn(usize) -> (i32, i32),
}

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
    /// Told the pixels sent, for as long as anyone wants it.
    mirror: Weak<Mirror>,
}

/// A copy of the panel's pixels, for viewers elsewhere, kept up as long as this lives. It
/// holds the pixels sent to the panel, so it's the picture there to see, and goes quiet
/// while the system sleeps.
pub struct Mirror {
    screen: Mutex<Surface>,
    watchers: Mutex<Vec<Weak<Watcher>>>,
    /// The picture is meant to be seen with the device on its side.
    landscape: AtomicBool,
}

/// Someone's view of a [`Mirror`]: the parts changed since they last looked.
pub struct Watcher {
    damage: Mutex<Vec<Rect>>,
    pub changed: Notify,
}

impl Watcher {
    /// Says this has changed.
    pub fn mark(&self, rect: Rect) {
        self.damage.lock().unwrap_or_else(|e| e.into_inner()).push(rect);
        self.changed.notify_one();
    }

    /// The changed parts, in as few rectangles as make sense.
    pub fn take(&self) -> Vec<Rect> {
        merge(std::mem::take(&mut *self.damage.lock().unwrap_or_else(|e| e.into_inner())))
    }
}

impl Mirror {
    pub fn new(screen: Surface) -> Mirror {
        Mirror { screen: Mutex::new(screen), watchers: Mutex::new(Vec::new()), landscape: AtomicBool::new(false) }
    }

    pub fn size(&self) -> (i32, i32) {
        let screen = self.screen.lock().unwrap_or_else(|e| e.into_inner());
        (screen.width, screen.height)
    }

    /// A new view of it, starting out with all of it to see.
    pub fn watch(&self) -> Arc<Watcher> {
        let watcher = Arc::new(Watcher { damage: Mutex::new(Vec::new()), changed: Notify::new() });
        let (width, height) = self.size();
        watcher.mark(Rect::new(0, 0, width, height));
        let mut watchers = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        watchers.retain(|w| w.strong_count() > 0);
        watchers.push(Arc::downgrade(&watcher));
        watcher
    }

    /// The pixels of `rect`, which must be on the screen, row after row.
    pub fn pixels(&self, rect: Rect) -> Vec<u8> {
        let screen = self.screen.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity((rect.w * rect.h) as usize);
        for y in rect.y..rect.bottom() {
            let at = (y * screen.width + rect.x) as usize;
            out.extend_from_slice(&screen.pixels[at..at + rect.w as usize]);
        }
        out
    }

    /// The pixels of `rect` of the screen on its side, with its top edge on the right, row
    /// after row. It must be on the screen, turned.
    pub fn pixels_landscape(&self, rect: Rect) -> Vec<u8> {
        let screen = self.screen.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity((rect.w * rect.h) as usize);
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                out.push(screen.pixels[((screen.height - 1 - x) * screen.width + y) as usize]);
            }
        }
        out
    }

    pub fn is_landscape(&self) -> bool {
        self.landscape.load(Ordering::SeqCst)
    }

    /// Whether the picture is meant to be seen on its side. All of it's to be looked at
    /// again when that changes.
    pub fn set_landscape(&self, landscape: bool) {
        if self.landscape.swap(landscape, Ordering::SeqCst) == landscape {
            return;
        }
        let (width, height) = self.size();
        for watcher in self.watchers.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade) {
            watcher.mark(Rect::new(0, 0, width, height));
        }
    }

    /// These pixels are now the contents of `rect`.
    pub fn updated(&self, rect: Rect, pixels: &[u8]) {
        {
            let mut screen = self.screen.lock().unwrap_or_else(|e| e.into_inner());
            let width = screen.width;
            for (row, y) in (rect.y..rect.bottom()).enumerate() {
                let at = (y * width + rect.x) as usize;
                screen.pixels[at..at + rect.w as usize].copy_from_slice(&pixels[row * rect.w as usize..][..rect.w as usize]);
            }
        }
        for watcher in self.watchers.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade) {
            watcher.mark(rect);
        }
    }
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
        if let Some(mirror) = self.mirror.upgrade() {
            mirror.updated(r, &pixels);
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

/// The most updates of one waveform sent one after another; more go as their box.
const CROWDED: usize = 6;

/// Sends updates to the controller. Sending blocks while the controller is
/// busy, and overlapping updates queue behind each other; updates piling up
/// meanwhile go out as one per waveform. A full refresh waits for running updates:
/// the controller holds back the pixels a running update is changing,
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
        let (stride, inverted) = (fb.stride(), fb.inverted());
        let fbp = fb.visible();
        for q in &batch {
            let r = q.update.rect;
            for (row, y) in (r.y..r.bottom()).enumerate() {
                let dst = y as usize * stride + r.x as usize;
                let (to, from) = (&mut fbp[dst..dst + r.w as usize], &q.pixels[row * r.w as usize..][..r.w as usize]);
                if inverted {
                    to.iter_mut().zip(from).for_each(|(to, from)| *to = 255 - from);
                } else {
                    to.copy_from_slice(from);
                }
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
            // Strokes stay as they are: their box would be in the way of the next stroke.
            let rects = if full || w == Waveform::A2 { merge(rects) } else { merge_at_most(rects, CROWDED) };
            for r in rects {
                let region = display::Rect { top: r.y as u32, left: r.x as u32, width: r.w as u32, height: r.h as u32 };
                match fb.update(region, w, full) {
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
    App(LayerId),
    Keyboard,
    Sheet,
    Power,
}

enum Msg {
    Touch(Vec<touch::Touch>),
    /// A frame, and the purpose its focused widget wants a keyboard for.
    Present { who: Who, damage: Vec<(Rect, Kind)>, purpose: Option<Purpose> },
    Typed(Typed),
    /// A key from elsewhere, for whatever's on top: the power menu, the sheet or the app.
    Key(KeyEvent),
    /// A button of the board's.
    Button(buttons::Action),
    /// A tree had no use for a Back key: the system's Back, for an app; for the sheet or the
    /// power menu, closing that layer.
    Back(Who),
    System(Request),
    ToggleSheet(Reply<()>),
    Switch(String, Reply<()>),
    Redraw(Reply<()>),
    Apps(Reply<Vec<AppInfo>>),
    Dump(Reply<Vec<u8>>),
    /// A copy of the panel, kept up for as long as the answer's held.
    Mirror(Reply<Arc<Mirror>>),
    /// A tree copied this.
    Copy(String),
    /// A tree's widget asks to paste.
    Paste(Who, NodeId),
    /// The shell looks at the clipboard, or sets it. Answered with its text.
    Clipboard(Option<String>, Reply<String>),
    /// The system is about to sleep; answered once the panel is idle.
    Suspend(Sender<()>),
    /// The screen's locked with the system running on, or in use again.
    Lock(bool),
    /// The app in front has something new to show, even if the system is asleep;
    /// answered once it's on the panel.
    ShowAsleep(Reply<()>),
    /// The system is going down, for this reason; answered once that's on the panel.
    GoingDown(Exit, Sender<()>),
    Resume,
    /// An app in front wants this file opened by whichever app takes it.
    #[cfg_attr(not(feature = "apps"), allow(dead_code))]
    OpenFile { from: &'static str, name: String, file: OwnedFd, reply: Reply<()> },
    /// The process of the app on this layer has ended, and this is how.
    #[cfg_attr(not(feature = "apps"), allow(dead_code))]
    /// An app in a process of its own has gone, or `started` never got going, and `why`.
    Ended { layer: LayerId, why: String, started: bool },
    /// Kiosk mode: its state, after `Some` sets it, to an app or off.
    Kiosk(Option<Option<String>>, Reply<Option<&'static str>>),
}

/// One app kept in front for the rest of this boot, with no way to another from the screen, and
/// started again whenever it stops, sooner the longer it ran. Only the shell sets it or ends it,
/// which says there's a way back in that isn't the screen.
struct Kiosk {
    app: usize,
    /// Stops in a row, each soon after the last start.
    failures: u32,
    /// When it last started.
    since: Duration,
    /// When it's to start again, after stopping.
    restart_at: Option<Duration>,
}

/// Having run this long, an app that stops starts again at once.
const KIOSK_SETTLED: Duration = Duration::from_secs(60);
const KIOSK_MOST_WAIT: Duration = Duration::from_secs(60);

/// How long to wait before starting again after `failures` quick stops: 1, 2, 4… up to a minute,
/// so that one that can't run doesn't refresh the panel all day.
fn kiosk_wait(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.min(6)).min(KIOSK_MOST_WAIT)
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

/// Input to a tree's task.
enum Input<O: 'static> {
    Touch(Touch),
    Key(KeyEvent),
    /// Drop focus: the keyboard was put away.
    Blur,
    /// Start typing into the focused field, or stop and keep focus there: see
    /// [`Ui::set_typing`].
    Typing(bool),
    /// How much of the bottom of the screen is covered.
    Insets(i32),
    /// New props for the root: the keyboard for another purpose.
    Root(Element<O>),
    Phase(Phase),
    /// The clipboard's text, for a widget that asked to paste.
    Pasted(NodeId, String),
    /// The last frame presented has been taken, for an app in a process of its own.
    #[cfg_attr(not(feature = "apps"), allow(dead_code))]
    Taken,
}

/// A tree's link to its host. Each of these says whether anyone's still
/// there.
trait Link<O>: Send {
    /// Whether a painted frame can be presented now, or has to wait for [`Input::Taken`].
    fn ready(&self) -> bool {
        true
    }

    fn taken(&mut self) {}

    /// These parts of `frame` have changed, and its focused widget wants a keyboard
    /// for this purpose.
    fn present(&mut self, frame: &Surface, damage: Vec<(Rect, Kind)>, purpose: Option<Purpose>) -> bool;

    fn output(&mut self, out: O) -> bool;

    fn clipboard(&mut self, op: ClipboardOp) -> bool;

    /// The tree had no use for a Back key, which is the host's.
    fn back(&mut self) -> bool;
}

/// A tree in this process.
struct Here<O> {
    who: Who,
    surface: SharedSurface,
    tx: Sender<Msg>,
    output: fn(O) -> Option<Msg>,
}

impl<O: Send + 'static> Link<O> for Here<O> {
    fn present(&mut self, frame: &Surface, damage: Vec<(Rect, Kind)>, purpose: Option<Purpose>) -> bool {
        if !damage.is_empty() {
            let mut s = self.surface.lock().unwrap();
            for (r, _) in &damage {
                s.copy_from(frame, *r);
            }
        }
        self.tx.send(Msg::Present { who: self.who, damage, purpose }).is_ok()
    }

    fn output(&mut self, out: O) -> bool {
        (self.output)(out).is_none_or(|msg| self.tx.send(msg).is_ok())
    }

    fn clipboard(&mut self, op: ClipboardOp) -> bool {
        let msg = match op {
            ClipboardOp::Copy(text) => Msg::Copy(text),
            ClipboardOp::Paste(node) => Msg::Paste(self.who, node),
        };
        self.tx.send(msg).is_ok()
    }

    fn back(&mut self) -> bool {
        self.tx.send(Msg::Back(self.who)).is_ok()
    }
}

/// A tree in this process, on a task of its own.
#[allow(clippy::too_many_arguments)]
fn run_here<O: Send + 'static>(runtime: &tokio::runtime::Handle, who: Who, root: Element<O>, surface: SharedSurface, input: tmpsc::UnboundedReceiver<Input<O>>, shown: bool, tx: Sender<Msg>, output: fn(O) -> Option<Msg>) {
    let (width, height) = {
        let s = surface.lock().unwrap();
        (s.width, s.height)
    };
    runtime.spawn(ui_task(root, Here { who, surface, tx, output }, width, height, input, shown));
}

/// Runs one tree, an app's or the keyboard's, painted and presented whenever it changes,
/// with the messages it publishes passed on. It ends when `input` closes. Hidden, it keeps
/// running but doesn't paint; shown again, or told something the compositor waits on, it
/// paints and presents even if nothing changed, so the compositor knows it's ready.
///
/// Everything between it and the host is a plain message but the pixels, and
/// [`Input::Root`], which only the system's own layers get.
async fn ui_task<O: Send + 'static>(root: Element<O>, mut link: impl Link<O>, width: i32, height: i32, mut input: tmpsc::UnboundedReceiver<Input<O>>, mut shown: bool) {
    // Laid out at the 300-ppi size, and painted at the surface's, `width` by `height`.
    let (laid_w, laid_h) = scale().logical_size(width, height);
    let mut ui = Ui::new(root, laid_w, laid_h);
    if !scale().is_one() {
        ui.set_scale(scale(), width, height);
    }
    let woken = Arc::new(Woken(Notify::new()));
    ui.set_waker(Waker::from(woken.clone()));
    let mut announce = false;
    let mut purpose = None;
    // Painted, and not presented yet.
    let mut owed: Vec<(Rect, Kind)> = Vec::new();
    loop {
        let next = ui.tick(clock::since_boot());
        for out in ui.output() {
            if !link.output(out) {
                return;
            }
        }
        for op in ui.clipboard_ops() {
            if !link.clipboard(op) {
                return;
            }
        }
        if shown {
            // Painting a frame takes a moment; let the runtime move other
            // tasks off this worker meanwhile.
            owed.extend(tokio::task::block_in_place(|| ui.render()));
            let wants = ui.purpose();
            announce |= std::mem::replace(&mut purpose, wants) != wants;
            if link.ready() && (!owed.is_empty() || announce) {
                announce = false;
                if !link.present(ui.frame(), std::mem::take(&mut owed), wants) {
                    return;
                }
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
                Some(i) => announce |= take(&mut ui, &mut link, i, &mut shown),
                None => return,
            },
            () = woken.0.notified() => {}
            () = timer => {}
        }
        // Everything else waiting, before painting again.
        while let Ok(i) = input.try_recv() {
            announce |= take(&mut ui, &mut link, i, &mut shown);
        }
    }
}

/// Hands `input` to the tree; returns whether the compositor waits to
/// hear back.
fn take<O: 'static>(ui: &mut Ui<O>, link: &mut impl Link<O>, input: Input<O>, shown: &mut bool) -> bool {
    let now = clock::since_boot();
    match input {
        Input::Taken => link.taken(),
        Input::Touch(t) => ui.touch(t, now),
        Input::Key(k) => {
            if !ui.key(k, now) && k.key == Key::Escape && k.state == KeyState::Pressed {
                link.back();
            }
        }
        Input::Blur => ui.blur(now),
        Input::Typing(typing) => ui.set_typing(typing, now),
        Input::Pasted(node, text) => ui.pasted(node, text, now),
        Input::Insets(covered) => {
            ui.set_insets(covered);
            return true;
        }
        Input::Root(root) => {
            ui.set_root(root);
            return true;
        }
        Input::Phase(phase) => {
            *shown = match phase {
                Phase::Shown => true,
                Phase::Hidden => false,
                _ => *shown,
            };
            ui.phase(phase, now);
            return *shown;
        }
    }
    false
}

/// An app that's running.
struct Layer {
    id: LayerId,
    input: tmpsc::UnboundedSender<Input<Request>>,
    /// The process it's in, while there is one, or 0.
    #[cfg_attr(not(feature = "apps"), allow(dead_code))]
    pid: Arc<AtomicU32>,
}

struct Slot {
    app: App,
    layer: Option<Layer>,
    /// It stopped by itself: its layer is showing that, and not the app.
    stopped: bool,
    /// When it was last in front, in Unix time.
    used: i64,
}

/// An app, as the shell lists it.
pub struct AppInfo {
    pub name: &'static str,
    pub running: bool,
    pub front: bool,
    /// The process it's in, if not this one.
    pub pid: Option<u32>,
}

/// A question being asked, of who should have a file.
struct Choosing {
    id: LayerId,
    input: tmpsc::UnboundedSender<Input<Request>>,
    providers: Vec<usize>,
    name: String,
    file: OwnedFd,
    reply: Reply<()>,
}

struct Keyboard {
    id: LayerId,
    area: Rect,
    input: tmpsc::UnboundedSender<Input<Typed>>,
    /// The purpose it's laid out for, while it's up.
    purpose: Option<Purpose>,
}

/// A [`SystemLayer`], running.
struct Overlay {
    id: LayerId,
    input: tmpsc::UnboundedSender<Input<Request>>,
    root: fn(u64, &[OpenApp]) -> Element<Request>,
    place: Place,
    /// How many times it has opened.
    opened: u64,
}

impl Overlay {
    fn start(c: &mut Compositor<Epdc>, runtime: &tokio::runtime::Handle, who: Who, layer: SystemLayer, tx: &Sender<Msg>) -> Overlay {
        let screen = c.screen();
        let area = match layer.place {
            Place::Top { most, .. } => Rect::new(0, 0, screen.w, most),
            Place::Middle(w, h) => Rect::new((screen.w - w) / 2, (screen.h - h) / 2, w, h),
        };
        let (id, surface) = c.add_layer(area, 60);
        let (input, rx) = tmpsc::unbounded_channel();
        run_here(runtime, who, (layer.root)(0, &[]), surface, rx, false, tx.clone(), |r| Some(Msg::System(r)));
        Overlay { id, input, root: layer.root, place: layer.place, opened: 0 }
    }

    fn open(&mut self, c: &mut Compositor<Epdc>, apps: &[OpenApp], now: Duration) {
        self.opened += 1;
        let _ = self.input.send(Input::Root((self.root)(self.opened, apps)));
        self.fit(c, apps);
        let _ = self.input.send(Input::Phase(Phase::Shown));
        c.set_visible(self.id, true, Kind::Full);
        c.wait_for(&[self.id], now);
    }

    fn close(&self, c: &mut Compositor<Epdc>) {
        let _ = self.input.send(Input::Phase(Phase::Hidden));
        c.set_visible(self.id, false, Kind::Full);
    }

    /// While the layer is open, shows these apps instead.
    fn apps_changed(&self, c: &mut Compositor<Epdc>, apps: &[OpenApp]) {
        if c.is_visible(self.id) {
            let _ = self.input.send(Input::Root((self.root)(self.opened, apps)));
            self.fit(c, apps);
        }
    }

    /// A layer across the top made as tall as `height` says for these apps.
    fn fit(&self, c: &mut Compositor<Epdc>, apps: &[OpenApp]) {
        if let Place::Top { height, .. } = self.place {
            c.set_height(self.id, height(apps), Kind::Full);
        }
    }
}

struct Host {
    c: Compositor<Epdc>,
    runtime: tokio::runtime::Handle,
    tx: Sender<Msg>,
    apps: Vec<Slot>,
    front: usize,
    sleep_screen: (LayerId, SharedSurface),
    /// Under the sleep screen, so that a sleep from a lock covers it.
    lock_screen: (LayerId, SharedSurface),
    /// The screen's locked: it takes no touches, and shows the lock screen, or the app in
    /// front's own picture for while it's away.
    locked: bool,
    /// The lock shows the app in front's own picture, as an app with [`Asleep::Repaint`] paints
    /// for a sleep.
    lock_shows_app: bool,
    /// The app in front is painting its picture for the lock: held once it has, or by this
    /// time.
    locking: Option<Duration>,
    /// The system is asleep, or quietly awake: the panel shows what it showed as it went to
    /// sleep until the wake.
    asleep: bool,
    keyboard: Keyboard,
    sheet: Overlay,
    power: Overlay,
    edge: TopEdge,
    stopped: fn(&'static str, Option<String>, bool) -> Element<Request>,
    chooser: Chooser,
    choosing: Option<Choosing>,
    /// The apps to go back to, the last being the app that opened the app in front. They
    /// keep running while they're here, even those that usually wouldn't.
    back: Vec<usize>,
    /// The system is about to sleep, once the app in front has painted for
    /// it, or by this time: who to tell when the panel is ready.
    going_down: Option<(Sender<()>, Duration)>,
    /// A quiet wake's refresh, once the app in front has painted for it, or by this
    /// time: who to tell when it's on the panel.
    showing_asleep: Option<(Reply<()>, Duration)>,
    /// A layer of the system's is open over the app in front, or the screen's locked.
    covered: bool,
    /// The text last copied, by any tree or the shell. It's gone at reboot.
    clipboard: String,
    /// The layer each finger went down on.
    fingers: Vec<(u32, LayerId)>,
    /// Every finger on the screen, wherever it is and whoever gets it: the compositor
    /// cleans nothing up under one.
    down: Vec<usize>,
    kiosk: Option<Kiosk>,
}

/// Runs the screen on the calling thread: opens the panel and the
/// touchscreen, starts the apps, the first in front. Returns only if the
/// panel can't be opened.
pub fn run(shell: Shell, runtime: tokio::runtime::Handle) -> io::Result<()> {
    let board = crate::board::get();
    let fb_path = board.panel.framebuffer;
    let fb = Framebuffer::open(fb_path, board.panel.driver).map_err(|e| io::Error::other(format!("cannot open {fb_path}: {e}")))?;
    let (panel_w, panel_h) = (fb.width() as i32, fb.height() as i32);
    if panel_w != board.panel.width {
        log!("ui: the panel is {panel_w} wide, not {} as the {} has it", board.panel.width, board.name);
    }
    // Everything's laid out at 300 ppi, and the compositor scales it to the panel.
    let (w, h) = scale().logical_size(panel_w, panel_h);
    let names: Vec<&'static str> = shell.apps.iter().map(|a| a.name).collect();
    log!("ui: {panel_w}x{panel_h} (rotate {}), laid out at {w}x{h}, apps: {}", fb.var.rotate, names.join(", "));
    let _ = NAMES.set(names);
    let (tx, rx) = mpsc::channel();
    match &board.touch {
        Some(touch) => spawn_touch(touch, w as u32, h as u32, tx.clone()),
        None => log!("ui: no touchscreen"),
    }
    dwindle_ui::input::set_buttons_only(board.touch.is_none());
    buttons::spawn(board.buttons, tx.clone());
    let _ = TX.set(tx.clone());

    let outbox = SharedOutbox::default();
    let panel = outbox.clone();
    std::thread::Builder::new().name("panel".into()).spawn(move || panel_thread(fb, panel)).expect("spawn panel");
    let mut c = Compositor::with_scale(Epdc { screen: Surface::new(panel_w, panel_h, 255), outbox, mirror: Weak::new() }, scale());
    let area = Rect::new(0, h - keyboard::HEIGHT, w, keyboard::HEIGHT);
    let (id, surface) = c.add_layer(area, 50);
    let (input, keys) = tmpsc::unbounded_channel();
    run_here(&runtime, Who::Keyboard, keyboard::keyboard(Purpose::Text), surface, keys, false, tx.clone(), |t| Some(Msg::Typed(t)));
    let keyboard = Keyboard { id, area, input, purpose: None };
    let sheet = Overlay::start(&mut c, &runtime, Who::Sheet, shell.sheet, &tx);
    let power = Overlay::start(&mut c, &runtime, Who::Power, shell.power, &tx);
    let screen = c.screen();
    let sleep_screen = c.add_layer(screen, 100);
    let lock_screen = c.add_layer(screen, 99);
    let edge = TopEdge::default();
    let apps = shell.apps.into_iter().map(|app| Slot { app, layer: None, stopped: false, used: 0 }).collect();
    let mut host = Host { c, runtime, tx, apps, front: 0, sleep_screen, lock_screen, locked: false, lock_shows_app: false, locking: None, asleep: false, keyboard, sheet, power, edge, stopped: shell.stopped, chooser: shell.choosing, choosing: None, back: Vec::new(), going_down: None, showing_asleep: None, covered: false, clipboard: String::new(), fingers: Vec::new(), down: Vec::new(), kiosk: None };
    if !host.apps.is_empty() {
        host.bring_to_front(0, clock::since_boot());
    }
    host.run(rx);
    Ok(())
}

impl Host {
    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let now = clock::since_boot();
            if self.going_down.as_ref().is_some_and(|(_, by)| now >= *by) {
                self.ready_for_sleep(now);
            }
            if self.showing_asleep.as_ref().is_some_and(|(_, by)| now >= *by) {
                self.shown_asleep(now);
            }
            if self.locking.is_some_and(|by| now >= by) {
                self.locked_painted(now);
            }
            if self.kiosk.as_ref().and_then(|k| k.restart_at).is_some_and(|at| now >= at) {
                self.restart_kiosk(now);
            }
            // A finger at the top edge that has stayed put is the app's.
            if let Verdict::Replay(touches) = self.edge.tick(now) {
                touches.into_iter().for_each(|t| self.deliver(t));
                self.c.commit(now);
            }
            let next = self.c.tick(now);
            let restart = self.kiosk.as_ref().and_then(|k| k.restart_at);
            let next = [next, self.going_down.as_ref().map(|(_, by)| *by), self.showing_asleep.as_ref().map(|(_, by)| *by), self.locking, restart, self.edge.deadline()].into_iter().flatten().min();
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
            // Every message waiting, so their changes go out together.
            while let Ok(msg) = rx.try_recv() {
                self.handle(msg, clock::since_boot());
            }
            self.tell_mirror();
            self.c.commit(clock::since_boot());
        }
    }

    fn handle(&mut self, msg: Msg, now: Duration) {
        match msg {
            // Nobody's using a locked screen: a finger on it is in a pocket.
            Msg::Touch(_) if self.locked => {}
            // Nor a button, but the power button, which isn't one of these.
            Msg::Key(_) | Msg::Button(_) if self.locked => {}
            Msg::Key(k) => self.tell_top(k, false),
            Msg::Button(buttons::Action::Key(k)) => self.tell_top(k, true),
            // The sheet and the power menu have no fields, and the app under them isn't to
            // change.
            Msg::Button(buttons::Action::Keyboard) if self.c.is_visible(self.sheet.id) || self.c.is_visible(self.power.id) => {}
            Msg::Button(buttons::Action::Keyboard) => self.tell_front(Input::Typing(self.keyboard.purpose.is_none())),
            Msg::Button(buttons::Action::Home) => self.system(Request::Home, now),
            Msg::Button(buttons::Action::Menu) if self.kiosk.is_some() => {}
            Msg::Button(buttons::Action::Menu) => {
                if self.c.is_visible(self.sheet.id) {
                    self.close_sheet();
                } else {
                    self.open_sheet(now);
                }
            }
            Msg::Back(Who::App(id)) if self.front_id() == Some(id) => self.system(Request::Back, now),
            Msg::Back(Who::Sheet) => self.close_sheet(),
            Msg::Back(Who::Power) => self.close_power(),
            // The keyboard goes, and the field keeps focus.
            Msg::Back(Who::Keyboard) => self.tell_front(Input::Typing(false)),
            Msg::Back(_) => {}
            Msg::Touch(touches) => {
                for t in touches {
                    self.touch(t, now);
                }
            }
            Msg::Lock(true) => self.lock(now),
            Msg::Lock(false) => self.unlock(now),
            Msg::Present { who, damage, purpose } => {
                let id = match who {
                    Who::App(id) => id,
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
                if self.front_id() == Some(id) {
                    self.keyboard_for(purpose, now);
                    if self.going_down.is_some() {
                        self.ready_for_sleep(now);
                    }
                    if self.showing_asleep.is_some() {
                        self.shown_asleep(now);
                    }
                    if self.locking.is_some() {
                        self.locked_painted(now);
                    }
                }
            }
            Msg::System(action) => self.system(action, now),
            Msg::ToggleSheet(reply) if self.kiosk.is_some() => drop(reply.send(Err(io::Error::other("there's no sheet in kiosk mode")))),
            Msg::Switch(_, reply) if self.kiosk.is_some() => drop(reply.send(Err(io::Error::other("kiosk mode is on: turn kiosk mode off first")))),
            Msg::Kiosk(change, reply) => {
                let result = match change {
                    None => Ok(()),
                    Some(None) => {
                        self.leave_kiosk(now);
                        Ok(())
                    }
                    Some(Some(name)) => self.enter_kiosk(&name, now),
                };
                let _ = reply.send(result.map(|()| self.kiosk.as_ref().map(|k| self.apps[k.app].app.name)));
            }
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
                self.tell_front(input);
            }
            Msg::Switch(name, reply) => {
                let names = NAMES.get().map(Vec::as_slice).unwrap_or(&[]);
                let result = match names.iter().position(|n| *n == name) {
                    Some(i) => {
                        self.forget_back();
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
                let list = self.apps.iter().enumerate().map(|(i, s)| AppInfo {
                    name: s.app.name,
                    running: s.layer.is_some(),
                    front: i == self.front,
                    pid: s.layer.as_ref().map(|l| l.pid.load(Ordering::SeqCst)).filter(|pid| *pid != 0),
                }).collect();
                let _ = reply.send(Ok(list));
            }
            Msg::Dump(reply) => {
                self.c.commit(now);
                let _ = reply.send(Ok(pgm(&self.c.panel().screen)));
            }
            Msg::Mirror(reply) => {
                self.c.commit(now);
                let panel = self.c.panel();
                let mirror = panel.mirror.upgrade().unwrap_or_else(|| {
                    let mut copy = Surface::new(panel.screen.width, panel.screen.height, 255);
                    copy.pixels.copy_from_slice(&panel.screen.pixels);
                    let mirror = Arc::new(Mirror::new(copy));
                    panel.mirror = Arc::downgrade(&mirror);
                    mirror
                });
                let _ = reply.send(Ok(mirror));
            }
            Msg::Suspend(done) => {
                self.close_sheet();
                self.going_down = Some((done, now));
                if self.locked {
                    // The lock's picture stays: the app's own, finished first if it isn't yet,
                    // or the lock screen, which the sleep screen goes over.
                    if self.lock_shows_app {
                        self.locked_painted(now);
                    } else {
                        self.tell_front(Input::Phase(Phase::Sleeping));
                    }
                    self.ready_for_sleep(now);
                } else if self.front_asleep() == Some(Asleep::Repaint) {
                    // It stays on the panel, without a keyboard over it.
                    self.tell_front(Input::Blur);
                    self.tell_front(Input::Phase(Phase::Sleeping));
                    self.going_down = self.going_down.take().map(|(done, _)| (done, now + SLEEP_PAINT));
                } else {
                    self.tell_front(Input::Phase(Phase::Sleeping));
                    self.ready_for_sleep(now);
                }
            }
            Msg::Copy(text) => self.clipboard = text,
            Msg::Paste(who, node) => {
                let text = self.clipboard.clone();
                match who {
                    Who::App(id) => {
                        if let Some(layer) = self.apps.iter().filter_map(|s| s.layer.as_ref()).find(|l| l.id == id) {
                            let _ = layer.input.send(Input::Pasted(node, text));
                        }
                    }
                    Who::Sheet => {
                        let _ = self.sheet.input.send(Input::Pasted(node, text));
                    }
                    Who::Power => {
                        let _ = self.power.input.send(Input::Pasted(node, text));
                    }
                    Who::Keyboard => {}
                }
            }
            Msg::Clipboard(text, reply) => {
                if let Some(text) = text {
                    self.clipboard = text;
                }
                let _ = reply.send(Ok(self.clipboard.clone()));
            }
            Msg::ShowAsleep(reply) => {
                // Over the sleep screen or the lock screen, the app's picture wouldn't show.
                if self.c.is_held() && !self.c.is_visible(self.sleep_screen.0) && !self.c.is_visible(self.lock_screen.0) {
                    self.showing_asleep = Some((reply, now + SLEEP_PAINT));
                } else {
                    let _ = reply.send(Ok(()));
                }
            }
            Msg::GoingDown(exit, done) => {
                self.going_down(exit, now);
                let _ = done.send(());
            }
            Msg::Resume => {
                if let Some((reply, _)) = self.showing_asleep.take() {
                    let _ = reply.send(Ok(()));
                }
                self.asleep = false;
                // A finger that was down as it went to sleep may never be seen lifting.
                self.down.clear();
                self.c.touching(false, now);
                self.c.set_visible(self.sleep_screen.0, false, Kind::Content);
                if self.locked {
                    // Back to the lock, as it was before the sleep, and held again.
                    self.c.release(now);
                    self.c.flush(now);
                    self.c.panel().wait_idle();
                    self.c.hold();
                } else {
                    self.tell_front(Input::Phase(Phase::Waking));
                    if let Some(id) = self.front_id() {
                        self.c.wait_for(&[id], now);
                    }
                    self.c.release(now);
                }
            }
            Msg::OpenFile { from, name, file, reply } => self.open_file(from, name, file, reply, now),
            Msg::Ended { layer: id, why, started } => {
                // One that was stopped is gone from here already.
                if let Some(i) = self.apps.iter().position(|s| s.layer.as_ref().is_some_and(|l| l.id == id)) {
                    let how = if started { "stopped by itself" } else { "couldn't start" };
                    log!("ui: {} {how}: {why}", self.apps[i].app.name);
                    self.apps[i].layer = None;
                    // It won't be painting the frame being waited on.
                    self.c.arrived(id);
                    self.c.remove_layer(id, Kind::Full);
                    if i == self.front {
                        self.hide_keyboard();
                        self.show_stopped((!started).then_some(why), now);
                    }
                    let apps = self.open_apps();
                    self.sheet.apps_changed(&mut self.c, &apps);
                    if let Some(kiosk) = self.kiosk.as_mut().filter(|k| k.app == i) {
                        if now.saturating_sub(kiosk.since) >= KIOSK_SETTLED {
                            kiosk.failures = 0;
                        }
                        let wait = kiosk_wait(kiosk.failures);
                        kiosk.failures += 1;
                        kiosk.restart_at = Some(now + wait);
                        log!("ui: kiosk: starting {} again in {}s", self.apps[i].app.name, wait.as_secs());
                    }
                }
            }
        }
    }

    /// Puts the notice that the app in front stopped where the app was.
    /// `not_started` is why, for one that never got going.
    fn show_stopped(&mut self, not_started: Option<String>, now: Duration) {
        let screen = self.c.screen();
        let (id, surface) = self.c.add_layer(screen, 0);
        let (input, rx) = tmpsc::unbounded_channel();
        let kiosk = self.kiosk.as_ref().is_some_and(|k| k.app == self.front);
        let slot = &mut self.apps[self.front];
        run_here(&self.runtime, Who::App(id), (self.stopped)(slot.app.label, not_started, kiosk), surface, rx, true, self.tx.clone(), |r| Some(Msg::System(r)));
        slot.layer = Some(Layer { id, input, pid: Arc::default() });
        slot.stopped = true;
        self.c.set_visible(id, true, Kind::Full);
        self.c.wait_for(&[id], now);
        self.c.focus(Some(id));
    }

    /// Puts app `name` in front for the rest of this boot, with no way to another from the
    /// screen: no sheet, the top edge the app's, and its own asking to go elsewhere ignored.
    fn enter_kiosk(&mut self, name: &str, now: Duration) -> io::Result<()> {
        let i = self.apps.iter().position(|s| s.app.name == name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no app {name:?}")))?;
        self.close_sheet();
        if self.choosing.is_some() {
            self.not_chosen();
        }
        self.forget_back();
        self.show(i, now);
        self.kiosk = Some(Kiosk { app: i, failures: 0, since: now, restart_at: None });
        log!("ui: kiosk: {name}, until the next boot");
        Ok(())
    }

    fn leave_kiosk(&mut self, now: Duration) {
        let Some(kiosk) = self.kiosk.take() else { return };
        // The notice that it'll start again by itself would be wrong now.
        self.stop_showing_stopped(kiosk.app);
        log!("ui: kiosk: off");
        self.system(Request::Home, now);
        if self.front == kiosk.app && self.apps[kiosk.app].layer.is_none() {
            self.bring_to_front(kiosk.app, now);
        }
    }

    fn restart_kiosk(&mut self, now: Duration) {
        let Some(kiosk) = self.kiosk.as_mut() else { return };
        kiosk.restart_at = None;
        kiosk.since = now;
        let i = kiosk.app;
        self.stop_showing_stopped(i);
        self.bring_to_front(i, now);
    }

    fn front_id(&self) -> Option<LayerId> {
        self.apps.get(self.front)?.layer.as_ref().map(|l| l.id)
    }

    fn front_asleep(&self) -> Option<Asleep> {
        self.apps.get(self.front).map(|s| s.app.asleep)
    }

    fn tell_front(&self, input: Input<Request>) {
        if let Some(layer) = self.apps.get(self.front).and_then(|s| s.layer.as_ref()) {
            let _ = layer.input.send(input);
        }
    }

    /// A key for the power menu if the menu is open, or else the sheet if the sheet is, or else
    /// the app in front. A button's key goes to the on-screen keyboard while that's up, to
    /// move over its keys; a key typed elsewhere, as over VNC, still goes to the app.
    fn tell_top(&self, key: KeyEvent, button: bool) {
        let input = Input::Key(key);
        if self.c.is_visible(self.power.id) {
            let _ = self.power.input.send(input);
        } else if self.c.is_visible(self.sheet.id) {
            let _ = self.sheet.input.send(input);
        } else if button && self.c.is_visible(self.keyboard.id) {
            let _ = self.keyboard.input.send(Input::Key(key));
        } else {
            self.tell_front(input);
        }
    }

    fn open_sheet(&mut self, now: Duration) {
        let apps = self.open_apps();
        self.sheet.open(&mut self.c, &apps, now);
        self.tell_if_covered();
    }

    /// The apps running, as the system sheet shows them: the one in front first, then the
    /// rest by when they were last in front. The first app, which [`Request::Home`] goes to,
    /// isn't one of them, as the sheet has a button of its own for it.
    fn open_apps(&self) -> Vec<OpenApp> {
        let mut apps: Vec<OpenApp> = (self.apps.iter().enumerate())
            .filter(|(i, s)| *i != 0 && s.layer.is_some())
            .map(|(i, s)| OpenApp {
                name: s.app.name,
                label: s.app.label,
                icon: s.app.icon,
                front: i == self.front,
                used: s.used,
                kills: s.layer.as_ref().is_some_and(|l| l.pid.load(Ordering::SeqCst) != 0),
            })
            .collect();
        apps.sort_by_key(|a| (!a.front, std::cmp::Reverse(a.used)));
        apps
    }

    /// Ends app `i`, asking first unless `kill`. Afterwards app `i` isn't in front, nor
    /// anything to go back to.
    fn end(&mut self, i: usize, kill: bool, now: Duration) {
        if i == 0 {
            return;
        }
        let name = self.apps[i].app.name;
        if kill {
            #[cfg(feature = "apps")]
            if let Some(pid) = self.apps[i].layer.as_ref().map(|l| l.pid.load(Ordering::SeqCst)).filter(|pid| *pid != 0) {
                log!("ui: killing {name}, pid {pid}");
                sys::process::signal(pid, libc::SIGKILL);
            }
        } else {
            log!("ui: closing {name}");
        }
        self.back.retain(|b| *b != i);
        if i == self.front {
            self.show(0, now);
            // The sheet that asked is over the app that's in front now.
            if self.covered {
                self.tell_front(Input::Phase(Phase::Covered));
            }
        }
        self.stop_showing_stopped(i);
        self.stop(i);
        let apps = self.open_apps();
        self.sheet.apps_changed(&mut self.c, &apps);
    }

    fn close_sheet(&mut self) {
        self.close_power();
        self.sheet.close(&mut self.c);
        self.tell_if_covered();
    }

    fn open_power(&mut self, now: Duration) {
        self.power.open(&mut self.c, &[], now);
        self.tell_if_covered();
    }

    fn close_power(&mut self) {
        self.power.close(&mut self.c);
        self.tell_if_covered();
    }

    /// Tells the app in front if a layer of the system's has just opened over it, or
    /// the last has closed.
    fn tell_if_covered(&mut self) {
        let covered = self.locked || self.c.is_visible(self.sheet.id) || self.c.is_visible(self.power.id);
        if covered != std::mem::replace(&mut self.covered, covered) {
            self.tell_front(Input::Phase(if covered { Phase::Covered } else { Phase::Uncovered }));
        }
    }

    /// Says which way up the picture is, which is the way the app in front is meant to be
    /// seen. It's only said once everything waiting has been handled: going home closes the
    /// sheet and then changes app, and the moment in between isn't worth anyone turning for.
    fn tell_mirror(&mut self) {
        let landscape = self.apps.get(self.front).is_some_and(|s| s.app.landscape);
        if let Some(mirror) = self.c.panel().mirror.upgrade() {
            mirror.set_landscape(landscape);
        }
    }

    fn system(&mut self, request: Request, now: Duration) {
        // In kiosk mode, nothing on the screen goes anywhere else.
        if self.kiosk.is_some() && matches!(request, Request::Home | Request::Back | Request::Open(_)) {
            return log!("ui: kiosk: {request:?} ignored");
        }
        match request {
            Request::Home => {
                self.close_sheet();
                self.forget_back();
                if self.front != 0 {
                    self.show(0, now);
                }
            }
            Request::Back => {
                self.close_sheet();
                let to = self.back.pop().unwrap_or(0);
                if to != self.front {
                    self.show(to, now);
                }
            }
            Request::Choose(which) => self.chosen(which, now),
            Request::ChooseNone => self.not_chosen(),
            Request::Open(name) => {
                self.close_sheet();
                self.forget_back();
                if let Some(i) = self.apps.iter().position(|s| s.app.name == name)
                    && i != self.front
                {
                    self.show(i, now);
                }
            }
            Request::Reopen => {
                if let Some(kiosk) = self.kiosk.as_mut() {
                    kiosk.restart_at = None;
                    kiosk.since = now;
                }
                let front = self.front;
                self.stop_showing_stopped(front);
                self.bring_to_front(front, now);
            }
            Request::PowerMenu => self.open_power(now),
            Request::CancelPower => self.close_power(),
            // Locked here at once, the menu going with it in the one refresh; the controller
            // says so a moment later, which finds it done.
            Request::Lock => {
                self.lock(now);
                power::lock();
            }
            Request::Reboot => self.leave(Exit::Reboot, true, "reboot from the system sheet"),
            Request::PowerOff => self.leave(Exit::PowerOff, true, "power off from the system sheet"),
            Request::Recovery => self.leave(Exit::Reboot, false, "recovery from the system sheet"),
            Request::Close(name) | Request::Kill(name) => {
                if let Some(i) = self.apps.iter().position(|s| s.app.name == name) {
                    self.end(i, matches!(request, Request::Kill(_)), now);
                }
            }
        }
    }

    /// Announces the shutdown or reboot on the whole screen, which stays
    /// up until the end, and does it. `arm` boots dwindle next time; if
    /// that fails, it stays put rather than coming back up in recovery.
    fn leave(&mut self, exit: Exit, arm: bool, why: &'static str) {
        if arm
            && let Err(e) = sys::arm(sys::MAIN_SLOT)
        {
            log!("ui: arming: {e}");
            return self.close_power();
        }
        // It waits on this thread to show that it's going.
        if let Err(e) = std::thread::Builder::new().name("shutdown".into()).spawn(move || service::shutdown(exit, why)) {
            log!("ui: {why}: {e}");
            self.close_power();
        }
    }

    /// The last thing on the panel, which nothing gets past.
    fn going_down(&mut self, exit: Exit, now: Duration) {
        let screen = self.c.screen();
        let (id, surface) = self.c.add_layer(screen, 200);
        match exit {
            Exit::BatteryEmpty => paint_empty_battery(&mut surface.lock().unwrap()),
            _ => paint_message(&mut surface.lock().unwrap(), exit.message()),
        }
        self.c.set_visible(id, true, Kind::Full);
        if self.c.is_held() {
            // Locked or asleep: it goes over the lock screen or the sleep screen.
            self.c.release(now);
        }
        self.c.flush(now);
        self.c.panel().wait_idle();
        self.c.hold();
    }

    /// The app in front has a field focused for `purpose`, or none: the
    /// keyboard is laid out for it and comes up as the app makes room for it,
    /// or goes as the app takes the room back.
    fn keyboard_for(&mut self, purpose: Option<Purpose>, now: Duration) {
        let purpose = purpose.filter(|_| !self.apps.get(self.front).is_some_and(|s| s.app.landscape));
        if purpose == self.keyboard.purpose {
            return;
        }
        self.keyboard.purpose = purpose;
        let (id, height) = (self.keyboard.id, self.keyboard.area.h);
        let Some(app) = self.front_id() else { return };
        if let Some(p) = purpose {
            let _ = self.keyboard.input.send(Input::Root(keyboard::keyboard(p)));
            let _ = self.keyboard.input.send(Input::Phase(Phase::Shown));
        } else {
            let _ = self.keyboard.input.send(Input::Phase(Phase::Hidden));
        }
        if purpose.is_some() == self.c.is_visible(id) {
            return;
        }
        self.c.set_visible(id, purpose.is_some(), Kind::Content);
        self.tell_front(Input::Insets(if purpose.is_some() { height } else { 0 }));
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
        self.send_to_back(self.front);
        // The keyboard was the other app's.
        self.hide_keyboard();
        self.bring_to_front(i, now);
    }

    /// Puts the keyboard away with the app it was for.
    fn hide_keyboard(&mut self) {
        self.keyboard.purpose = None;
        let _ = self.keyboard.input.send(Input::Phase(Phase::Hidden));
        self.c.set_visible(self.keyboard.id, false, Kind::Full);
    }

    /// A file for whichever app takes it.
    fn open_file(&mut self, from: &str, name: String, file: OwnedFd, reply: Reply<()>, now: Duration) {
        if self.kiosk.is_some() {
            let _ = reply.send(Err(io::Error::other("kiosk mode runs only one app")));
            return;
        }
        // An app behind others doesn't get to take over the screen.
        if self.apps.get(self.front).is_none_or(|s| s.app.name != from) {
            let _ = reply.send(Err(io::Error::other("the app isn't in front")));
            return;
        }
        let providers = providers_of(self.apps.iter().map(|s| s.app.exports), &name);
        match providers.as_slice() {
            [] => drop(reply.send(Err(io::ErrorKind::NotFound.into()))),
            [one] => {
                self.give_file(*one, name, file, now);
                let _ = reply.send(Ok(()));
            }
            _ if self.choosing.is_some() => drop(reply.send(Err(io::Error::other("already choosing an app for another file")))),
            _ => {
                let labels: Vec<&'static str> = providers.iter().map(|i| self.apps[*i].app.label).collect();
                let (w, h) = (self.chooser.size)(labels.len());
                let screen = self.c.screen();
                let (id, surface) = self.c.add_layer(Rect::new((screen.w - w) / 2, (screen.h - h) / 2, w, h), 70);
                let (input, rx) = tmpsc::unbounded_channel();
                run_here(&self.runtime, Who::App(id), (self.chooser.root)(&name, &labels), surface, rx, true, self.tx.clone(), |r| Some(Msg::System(r)));
                self.c.set_visible(id, true, Kind::Content);
                self.c.wait_for(&[id], now);
                self.choosing = Some(Choosing { id, input, providers, name, file, reply });
            }
        }
    }

    /// Hands it over and brings that app to the front, to come back here from.
    fn give_file(&mut self, app: usize, name: String, file: OwnedFd, now: Duration) {
        let slot = &self.apps[app];
        log!("ui: opening {name} with {}", slot.app.name);
        #[cfg(feature = "apps")]
        crate::api::deliver(slot.app.name, name, file);
        #[cfg(not(feature = "apps"))]
        drop((name, file));
        if app != self.front {
            self.back.push(self.front);
            self.show(app, now);
        }
    }

    fn chosen(&mut self, which: usize, now: Duration) {
        let Some(choosing) = self.choosing.take() else { return };
        self.c.remove_layer(choosing.id, Kind::Content);
        match choosing.providers.get(which) {
            Some(app) => {
                self.give_file(*app, choosing.name, choosing.file, now);
                let _ = choosing.reply.send(Ok(()));
            }
            None => drop(choosing.reply.send(Err(io::ErrorKind::Interrupted.into()))),
        }
    }

    fn not_chosen(&mut self) {
        if let Some(choosing) = self.choosing.take() {
            self.c.remove_layer(choosing.id, Kind::Content);
            let _ = choosing.reply.send(Err(io::ErrorKind::Interrupted.into()));
        }
    }

    /// Going somewhere else altogether: nothing's coming back to those being kept for it.
    fn forget_back(&mut self) {
        for i in std::mem::take(&mut self.back) {
            if i != self.front && self.apps[i].app.hidden == Hidden::Stop {
                self.stop(i);
            }
        }
    }

    fn stop(&mut self, i: usize) {
        let slot = &mut self.apps[i];
        if let Some(layer) = slot.layer.take() {
            self.c.remove_layer(layer.id, Kind::Full);
            log!("ui: {} stopped", slot.app.name);
        }
    }

    /// Takes away the notice that app `i` stopped, if that notice is up.
    fn stop_showing_stopped(&mut self, i: usize) {
        let slot = &mut self.apps[i];
        if std::mem::take(&mut slot.stopped)
            && let Some(layer) = slot.layer.take()
        {
            self.c.remove_layer(layer.id, Kind::Full);
        }
    }

    fn send_to_back(&mut self, i: usize) {
        self.stop_showing_stopped(i);
        let slot = &mut self.apps[i];
        slot.used = clock::now();
        let Some(layer) = &slot.layer else { return };
        let id = layer.id;
        self.c.set_visible(id, false, Kind::Full);
        if slot.app.hidden == Hidden::Keep || self.back.contains(&i) {
            let _ = layer.input.send(Input::Phase(Phase::Hidden));
            let _ = layer.input.send(Input::Insets(0));
        } else {
            // Closing its input ends it.
            self.stop(i);
        }
    }

    fn bring_to_front(&mut self, i: usize, now: Duration) {
        self.front = i;
        power::set_front(Some(self.apps[i].app.name));
        let screen = self.c.screen();
        let slot = &mut self.apps[i];
        slot.used = clock::now();
        let id = match &slot.layer {
            Some(layer) => {
                let _ = layer.input.send(Input::Phase(Phase::Shown));
                layer.id
            }
            None => {
                let (id, surface) = if slot.app.landscape { self.c.add_landscape_layer(0) } else { self.c.add_layer(screen, 0) };
                let (input, rx) = tmpsc::unbounded_channel();
                let pid = Arc::<AtomicU32>::default();
                #[cfg(feature = "apps")]
                if slot.app.process {
                    self.runtime.spawn(child::relay(Who::App(id), slot.app.name, slot.app.imports, surface, pid.clone(), rx, self.tx.clone()));
                } else {
                    run_here(&self.runtime, Who::App(id), (slot.app.root)(), surface, rx, true, self.tx.clone(), |r| Some(Msg::System(r)));
                }
                #[cfg(not(feature = "apps"))]
                run_here(&self.runtime, Who::App(id), (slot.app.root)(), surface, rx, true, self.tx.clone(), |r| Some(Msg::System(r)));
                slot.layer = Some(Layer { id, input, pid });
                log!("ui: {} started", slot.app.name);
                id
            }
        };
        self.c.set_visible(id, true, Kind::Full);
        self.c.wait_for(&[id], now);
        self.c.focus(Some(id));
    }

    fn touch(&mut self, t: touch::Touch, now: Duration) {
        let phase = match t.phase {
            touch::Phase::Down => TouchPhase::Down,
            touch::Phase::Move => TouchPhase::Move,
            touch::Phase::Up => TouchPhase::Up,
        };
        match t.phase {
            touch::Phase::Down if !self.down.contains(&t.finger) => self.down.push(t.finger),
            touch::Phase::Up => self.down.retain(|f| *f != t.finger),
            _ => {}
        }
        self.c.touching(!self.down.is_empty(), now);
        let touch = Touch { finger: t.finger as u32, at: Point::new(t.x, t.y), phase };
        // In kiosk mode the top edge is the app's like the rest.
        if self.c.is_visible(self.sheet.id) || self.c.is_visible(self.power.id) || self.kiosk.is_some() {
            return self.deliver(touch);
        }
        match self.edge.touch(touch, now) {
            Verdict::Pass => self.deliver(touch),
            Verdict::Hold => {}
            Verdict::Open => self.open_sheet(now),
            Verdict::Replay(touches) => touches.into_iter().for_each(|t| self.deliver(t)),
        }
    }

    /// Hands a touch to the layer under the finger.
    fn deliver(&mut self, t: Touch) {
        let at = t.at;
        let layer = match t.phase {
            TouchPhase::Down => {
                let Some((layer, _)) = self.c.route(at) else { return };
                // The power menu, over the rest, takes all of the screen's attention.
                let power = self.c.is_visible(self.power.id);
                if power && layer != self.power.id {
                    return;
                }
                // Tapping anywhere else is saying none of them.
                if self.choosing.as_ref().is_some_and(|c| c.id != layer) {
                    return self.not_chosen();
                }
                if !power && self.c.is_visible(self.sheet.id) && layer != self.sheet.id {
                    return self.close_sheet();
                }
                self.fingers.retain(|(f, _)| *f != t.finger);
                self.fingers.push((t.finger, layer));
                layer
            }
            _ => match self.fingers.iter().find(|(f, _)| *f == t.finger) {
                Some(&(_, layer)) => layer,
                None => return,
            },
        };
        if t.phase == TouchPhase::Up {
            self.fingers.retain(|(f, _)| *f != t.finger);
        }
        let Some(local) = self.c.local(layer, at) else { return };
        let touch = Touch { at: local, ..t };
        if let Some(choosing) = self.choosing.as_ref().filter(|c| c.id == layer) {
            let _ = choosing.input.send(Input::Touch(touch));
        } else if layer == self.keyboard.id {
            let _ = self.keyboard.input.send(Input::Touch(touch));
        } else if layer == self.sheet.id {
            let _ = self.sheet.input.send(Input::Touch(touch));
        } else if layer == self.power.id {
            let _ = self.power.input.send(Input::Touch(touch));
        } else if let Some(app) = self.apps.iter().filter_map(|s| s.layer.as_ref()).find(|l| l.id == layer) {
            let _ = app.input.send(Input::Touch(touch));
        }
    }

    /// Before the system sleeps: the sleep screen unless the app has something to
    /// show, rough regions cleaned up, the panel finished, and then left alone until the
    /// wake, which shows everything again with a flash.
    fn ready_for_sleep(&mut self, now: Duration) {
        let Some((done, _)) = self.going_down.take() else { return };
        let screen = if self.locked { !self.lock_shows_app } else { self.front_asleep() == Some(Asleep::Screen) };
        if screen {
            let (id, surface) = self.sleep_screen.clone();
            paint_sleep_screen(&mut surface.lock().unwrap(), &crate::net::hostname());
            self.c.set_visible(id, true, Kind::Full);
            if self.c.is_held() {
                // Locked: the sleep screen goes over the lock screen in the one refresh.
                self.c.release(now);
            }
        }
        // Held already by a lock that shows the app's own picture: that stays as it is.
        if !self.c.is_held() {
            self.c.flush(now);
            self.c.panel().wait_idle();
            // Every frame apps paint from here on waits for the wake.
            self.c.hold();
        }
        self.asleep = true;
        let _ = done.send(());
    }

    /// Locks the screen as a sleep would leave it: an app with [`Asleep::Repaint`] in front
    /// is told [`Phase::Sleeping`] and its own picture goes on the panel, as it does for a
    /// sleep; otherwise the lock screen does. Either is left alone until the screen's
    /// unlocked, and a sleep from the lock keeps the app's. Asleep, it's what the wake shows.
    fn lock(&mut self, now: Duration) {
        if std::mem::replace(&mut self.locked, true) {
            return;
        }
        self.close_sheet();
        self.down.clear();
        self.c.touching(false, now);
        self.tell_if_covered();
        self.lock_shows_app = self.front_asleep() == Some(Asleep::Repaint);
        if self.lock_shows_app {
            // It stays on the panel, without a keyboard over it.
            self.tell_front(Input::Blur);
            if !self.asleep {
                // The menu's going and the app's picture coming in the one refresh.
                if let Some(id) = self.front_id() {
                    self.c.wait_for(&[id], now);
                }
                self.tell_front(Input::Phase(Phase::Sleeping));
                self.locking = Some(now + SLEEP_PAINT);
            }
            return;
        }
        let (id, surface) = self.lock_screen.clone();
        paint_lock_screen(&mut surface.lock().unwrap(), &crate::net::hostname());
        self.c.set_visible(id, true, Kind::Full);
        if !self.asleep {
            self.c.flush(now);
            self.c.panel().wait_idle();
            // Every frame apps paint from here on waits for the unlocking.
            self.c.hold();
        }
    }

    /// The app in front has painted its picture for the lock, or had its time: on to the
    /// panel, and held.
    fn locked_painted(&mut self, now: Duration) {
        if self.locking.take().is_none() {
            return;
        }
        self.c.flush(now);
        self.c.panel().wait_idle();
        // Every frame apps paint from here on waits for the unlocking.
        self.c.hold();
    }

    /// Back to the app in front, in one refresh, once it's painted. Asleep, the wake does
    /// that.
    fn unlock(&mut self, now: Duration) {
        if !std::mem::replace(&mut self.locked, false) {
            return;
        }
        let shown = std::mem::take(&mut self.lock_shows_app);
        self.locking = None;
        self.c.set_visible(self.lock_screen.0, false, Kind::Full);
        self.down.clear();
        self.c.touching(false, now);
        self.tell_if_covered();
        if !self.asleep {
            if shown {
                self.tell_front(Input::Phase(Phase::Waking));
            }
            if let Some(id) = self.front_id() {
                self.c.wait_for(&[id], now);
            }
            if self.c.is_held() {
                self.c.release(now);
            }
        }
    }

    /// The app in front has painted its picture for a quiet wake: on to
    /// the panel, with a full refresh as it may be hours since the last, then left
    /// alone again.
    fn shown_asleep(&mut self, now: Duration) {
        let Some((reply, _)) = self.showing_asleep.take() else { return };
        log!("ui: showing something new during a quiet wake");
        self.c.release(now);
        self.c.flush(now);
        self.c.panel().wait_idle();
        self.c.hold();
        let _ = reply.send(Ok(()));
    }
}

/// From the size things are laid out at to the panel's pixels, for this board's panel.
pub fn scale() -> dwindle_ui::geom::Scale {
    dwindle_ui::geom::Scale::for_width(crate::board::get().panel.width)
}

/// `message`, alone in the middle of the screen.
fn paint_message(s: &mut Surface, message: &str) {
    let mut fonts = Fonts::new();
    let text = fonts.layout(&[Span::new(message, dwindle_ui::theme::title())], None, Some(1));
    let (width, height) = scale().logical_size(s.width, s.height);
    let at = Point::new((width - text.width()) / 2, (height - text.height()) / 2);
    let mut p = s.painter_scaled(scale());
    p.fill(dwindle_ui::theme::PAPER);
    fonts.draw(&mut p, &text, at);
}

/// An empty battery in the middle of the screen, which stays there while it's off: why it is,
/// in any language.
fn paint_empty_battery(s: &mut Surface) {
    let (screen_w, screen_h) = scale().logical_size(s.width, s.height);
    let width = screen_w.min(screen_h) * 2 / 5;
    let (height, line) = (width / 2, width / 18);
    let at = Point::new((screen_w - width) / 2, (screen_h - height) / 2);
    let mut p = s.painter_scaled(scale());
    p.fill(dwindle_ui::theme::PAPER);
    p.fill_rect(Rect::new(at.x, at.y, width, height), dwindle_ui::theme::INK);
    p.fill_rect(Rect::new(at.x + line, at.y + line, width - 2 * line, height - 2 * line), dwindle_ui::theme::PAPER);
    let nub = height * 2 / 5;
    p.fill_rect(Rect::new(at.x + width, at.y + (height - nub) / 2, line * 2, nub), dwindle_ui::theme::INK);
}

/// The panel's picture while the screen's locked, with the system running on: as the sleep
/// screen, but for the lock, and nothing that could go out of date either.
fn paint_lock_screen(s: &mut Surface, name: &str) {
    paint_away(s, Icon::Lock, name, "Press the power button to unlock");
}

/// The panel's picture while the system sleeps: nothing that could go out of date.
fn paint_sleep_screen(s: &mut Surface, name: &str) {
    paint_away(s, Icon::Moon, name, "Press the power button to wake");
}

/// `icon` over the Dwindle's `name` and `how` to get back, in the middle of the screen.
fn paint_away(s: &mut Surface, icon: Icon, name: &str, how: &str) {
    let mut fonts = Fonts::new();
    let (width, height) = scale().logical_size(s.width, s.height);
    let middle = Point::new(width / 2, height / 2);
    let mut p = s.painter_scaled(scale());
    p.fill(dwindle_ui::theme::PAPER);
    icon.draw(&mut fonts, &mut p, Point::new(middle.x, middle.y - 200), 240.0, dwindle_ui::theme::INK);
    let lines = [(name, dwindle_ui::theme::title(), 0), (how, dwindle_ui::theme::small(), 100)];
    for (line, style, y) in lines {
        let text = fonts.layout(&[Span::new(line, style)], None, Some(1));
        fonts.draw(&mut p, &text, Point::new(middle.x - text.width() / 2, middle.y + y));
    }
}

/// A surface as a binary PGM.
fn pgm(s: &Surface) -> Vec<u8> {
    let mut out = format!("P5\n{} {}\n255\n", s.width, s.height).into_bytes();
    out.extend_from_slice(&s.pixels);
    out
}

fn spawn_touch(touch: &'static crate::board::Touch, width: u32, height: u32, tx: Sender<Msg>) {
    let read = move || -> io::Result<()> {
        let device = Device::open_waiting(touch.device, Duration::from_secs(30))?;
        let mut touchscreen = Touchscreen::open(device, touch.protocol, width, height)?;
        if let Err(e) = touch::stop_grip_suppression() {
            log!("ui: touch: grip suppression: {e}");
        }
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

/// For the app called `from`, in front: opens this file with whichever app takes it, and
/// that app comes to the front. `NotFound` says none does, and `Interrupted` that someone
/// asked which should said none.
#[cfg(feature = "apps")]
pub async fn open_file(from: &'static str, name: String, file: OwnedFd) -> io::Result<()> {
    request(|reply| Msg::OpenFile { from, name, file, reply }).await
}

/// Brings the app called `name` to the front.
pub async fn switch(name: &str) -> io::Result<()> {
    request(|r| Msg::Switch(name.to_owned(), r)).await
}

/// Kiosk mode's app, after `change` sets it to one, or turns it off with `Some(None)`.
pub async fn kiosk(change: Option<Option<String>>) -> io::Result<Option<&'static str>> {
    request(|r| Msg::Kiosk(change, r)).await
}

/// Shows the whole screen again, with a flash.
pub async fn redraw() -> io::Result<()> {
    request(Msg::Redraw).await
}

/// The apps, in order.
pub async fn apps() -> io::Result<Vec<AppInfo>> {
    request(Msg::Apps).await
}

/// The apps' names.
pub fn names() -> Vec<&'static str> {
    NAMES.get().cloned().unwrap_or_default()
}

/// Offers the power menu, over the screen: the power button held.
pub fn power_menu() {
    power::wake_up();
    power::activity();
    if let Err(e) = send(Msg::System(Request::PowerMenu)) {
        log!("ui: power menu: {e}");
    }
}

/// Opens the system sheet, or closes it.
pub async fn toggle_sheet() -> io::Result<()> {
    request(Msg::ToggleSheet).await
}

/// A copy of the panel, kept up for as long as this is held.
pub async fn mirror() -> io::Result<Arc<Mirror>> {
    // The panel takes its time coming up, and until it has there's nothing to mirror.
    while TX.get().is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    request(Msg::Mirror).await
}

/// A finger that isn't on the touchscreen, as far as anything can tell, for touches made
/// from elsewhere. It's a number the touchscreen's own won't reach.
const REMOTE_FINGER: usize = 0x7fff_fff0;

/// A touch from elsewhere, as if on the screen, at `x` and `y` in the panel's pixels.
pub fn remote_touch(phase: touch::Phase, x: i32, y: i32) {
    power::activity();
    let (x, y) = (scale().to_logical(x), scale().to_logical(y));
    if let Err(e) = send(Msg::Touch(vec![touch::Touch { phase, finger: REMOTE_FINGER, x, y }])) {
        log!("ui: remote touch: {e}");
    }
}

/// A key from elsewhere, for whatever's on top.
pub fn remote_key(key: KeyEvent) {
    power::activity();
    if let Err(e) = send(Msg::Key(key)) {
        log!("ui: remote key: {e}");
    }
}

/// The panel's picture, as a PGM image.
pub async fn dump() -> io::Result<Vec<u8>> {
    request(Msg::Dump).await
}

/// The clipboard's text, after setting it to `text` if given.
pub async fn clipboard(text: Option<String>) -> io::Result<String> {
    request(|r| Msg::Clipboard(text, r)).await
}

/// Gets the frame the app in front has just painted on to the panel, even if the system is
/// asleep, for an app that keeps itself current through a quiet wake. Keep the wake
/// until this returns.
pub async fn show_asleep() -> io::Result<()> {
    request(Msg::ShowAsleep).await
}

/// Shows the lock screen, or takes it away: the power controller says.
pub fn set_locked(locked: bool) {
    let _ = send(Msg::Lock(locked));
}

/// Shows that the system is going down, and that it's on the panel before it does.
pub fn going_down(exit: Exit) {
    let (done, wait) = mpsc::channel();
    if send(Msg::GoingDown(exit, done)).is_ok() {
        let _ = wait.recv();
    }
}

/// The screen's side of sleeping: the sleep screen unless the app in front has
/// something to show, rough regions cleaned up, and the panel finished before the
/// system goes down. Quiet wakes leave it all as it is.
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

#[cfg(test)]
mod tests {

    #[test]
    fn a_kiosk_waits_longer_each_time_up_to_a_minute() {
        let waits: Vec<u64> = (0..9).map(|n| kiosk_wait(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn an_empty_battery_is_drawn_in_the_middle_and_empty() {
        let mut s = Surface::new(1072, 1448, 0);
        paint_empty_battery(&mut s);
        let (mid_x, mid_y) = (s.width / 2, s.height / 2);
        assert_eq!(s.get(mid_x, mid_y), dwindle_ui::theme::PAPER, "empty inside");
        assert_eq!(s.get(10, 10), dwindle_ui::theme::PAPER, "nothing else on the screen");
        let width = 1072 * 2 / 5;
        let left = (1072 - width) / 2;
        assert_eq!(s.get(left + 2, mid_y), dwindle_ui::theme::INK, "its outline");
        assert_eq!(s.get(left + width + 10, mid_y), dwindle_ui::theme::INK, "its terminal");
        assert_eq!(s.get(left + width + 10, mid_y - width / 4 + 5), dwindle_ui::theme::PAPER, "narrower than the battery");
    }

    use super::*;

    const TEXT: &[Export] = &[Export { interface: dwindle_api::open::NAME, kinds: &["txt", "md"] }];
    const BOTH: &[Export] = &[Export { interface: dwindle_api::open::NAME, kinds: &["md"] }];
    const ELSE: &[Export] = &[Export { interface: "dwindle:something@0.1", kinds: &["txt"] }];

    #[test]
    fn a_file_goes_to_those_that_take_its_kind() {
        let apps: [&[Export]; 4] = [&[], TEXT, BOTH, ELSE];
        let providers = |name| providers_of(apps.iter().copied(), name);
        assert_eq!(providers("a.txt"), [1]);
        assert_eq!(providers("a.TXT"), [1], "whatever case it's in");
        assert_eq!(providers("a.b.md"), [1, 2]);
        assert_eq!(providers("a.pdf"), [] as [usize; 0]);
        assert_eq!(providers("txt"), [] as [usize; 0], "that's a name with no kind");
    }
}
