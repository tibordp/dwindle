//! The compositor's decisions, independent of the panel: which layer shows
//! where, which pixels to copy to the framebuffer, and how to refresh it.
//!
//! Layers are opaque and stacked by z; the topmost visible one owns each
//! pixel. Asking for a change sends nothing: layers present damage with an
//! update [`Kind`], and layers come and go, and [`Compositor::commit`] then
//! works out, with everything that changed in view, the updates to send the panel.
//! A change that depends on layers still painting [waits](Compositor::wait_for)
//! for them, so it all goes out together. Where updates overlap, the strongest
//! takes the area: Full, then Content, then the fast ones.
//!
//! The kinds become waveforms:
//!
//! - Content goes out at quality (GL16).
//! - Feedback and Motion go out fast in black and white (DU, A2) and are
//!   remembered as rough; once nothing has touched them for [`SETTLE`],
//!   they are redrawn at quality. Feedback that is all black and white
//!   already, which DU shows exactly, isn't: it counts towards the tiles'
//!   flash as a quality update does. Not while a finger is [down](Compositor::touching),
//!   though: the control it's holding would be cleaned up as it is, and its next change
//!   would wait for that.
//! - Quality updates are counted per [`TILE`], once per commit; a content
//!   update over a tile that has had [`GHOST_LIMIT`] of them flashes instead
//!   (GC16), which clears the ghosting. Fast updates don't count: their
//!   cleanup does.
//! - While [held](Compositor::hold) (the system asleep), nothing reaches the
//!   panel; layers keep painting, and [`Compositor::release`] shows them all
//!   with one flash.
//!
//! Time is passed in, so all of this runs on a fake clock in tests.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::geom::{Point, Rect, Scale};
use crate::surface::Surface;

/// How long rough regions wait for quiet before their cleanup.
pub const SETTLE: Duration = Duration::from_millis(400);
/// How much longer they wait under a finger that stays down: one that's only resting
/// there, a thumb holding the Kindle, mustn't keep them rough for good.
pub const HELD: Duration = Duration::from_millis(1600);
/// The side of the squares ghosting is counted in.
pub const TILE: i32 = 64;
/// Partial updates a tile takes before the next content update flashes.
pub const GHOST_LIMIT: u16 = 24;
/// How long a commit waits for layers still painting, so that a stuck one
/// can't freeze the screen.
pub const MAX_WAIT: Duration = Duration::from_secs(1);

/// The kind of change an update is; the compositor picks the waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Kind {
    /// Text and UI changing.
    Content,
    /// A press, a toggle, a keystroke: fast now, cleaned up later.
    Feedback,
    /// Dragging, smooth scrolling: fastest now, cleaned up later.
    Motion,
    /// A page turn, an app switch: flashes, and clears ghosting.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waveform {
    /// Black and white, fast.
    Du,
    /// Black and white, fastest; only for black and white content.
    A2,
    /// 16 greys, no flash on white.
    Gl16,
    /// 16 greys, flashes when full.
    Gc16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelUpdate {
    pub rect: Rect,
    pub waveform: Waveform,
    /// Drive every pixel, not only those whose value changed: with GC16
    /// that's a flash.
    pub full: bool,
}

/// The screen: a framebuffer, and a panel that shows parts of it.
pub trait Panel {
    fn framebuffer(&mut self) -> &mut Surface;
    /// Starts showing `update.rect` of the framebuffer. It's copied when the
    /// update starts, so the framebuffer may change right after.
    fn update(&mut self, update: PanelUpdate);
    /// Waits until every update has finished on the panel.
    fn wait_idle(&mut self) {}
}

pub type LayerId = u32;

/// The surface a layer draws into: shared between its owner, who paints, and the
/// compositor, who copies from it.
pub type SharedSurface = Arc<Mutex<Surface>>;

fn lock(s: &SharedSurface) -> MutexGuard<'_, Surface> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

struct Layer {
    id: LayerId,
    z: i32,
    /// On screen, in the panel's pixels.
    area: Rect,
    /// On screen, as laid out: see [`Compositor::with_scale`].
    laid_out: Rect,
    surface: SharedSurface,
    visible: bool,
    /// Painted sideways: see [`Compositor::add_landscape_layer`].
    landscape: bool,
}

/// A change not sent yet.
struct Pending {
    /// On screen.
    rect: Rect,
    kind: Kind,
    /// The layer whose painting it is; only the visible part of that goes out.
    layer: Option<LayerId>,
}

/// Commits waiting for layers to paint.
struct Waiting {
    layers: Vec<LayerId>,
    until: Duration,
}

pub struct Compositor<P: Panel> {
    panel: P,
    /// In the panel's pixels.
    screen: Rect,
    scale: Scale,
    /// Bottom first.
    layers: Vec<Layer>,
    next_id: LayerId,
    pending: Vec<Pending>,
    waiting: Option<Waiting>,
    /// Shown fast and not yet at quality.
    rough: Vec<Rect>,
    /// When the rough regions get cleaned up, unless touched again.
    settle_at: Option<Duration>,
    /// A finger is on the screen.
    touching: bool,
    /// Partial updates since the last flash, per tile.
    ghosts: Vec<u16>,
    tiles_x: i32,
    focused: Option<LayerId>,
    /// Nothing goes to the panel.
    held: bool,
}

/// Merges rectangles whose union wastes little. Overlapping isn't enough:
/// a stroke's segments overlap at their joints, and their union would be
/// the whole stroke's bounds, slow on the panel and in everyone's way.
///
/// Each in turn takes in those kept so far that are worth merging with it, and is kept: no
/// two kept are then worth merging, and nothing's gone over again from the start, which with
/// thousands (a terminal's every row changing) would take seconds. The last kept are looked
/// at first, as rectangles that come one after another are usually close.
pub fn merge(rects: Vec<Rect>) -> Vec<Rect> {
    let worth = |a: &Rect, b: &Rect| a.union(b).area() * 3 <= (a.area() + b.area()) * 4;
    let mut kept: Vec<Rect> = Vec::new();
    for mut r in rects.into_iter().filter(|r| !r.is_empty()) {
        while let Some(i) = kept.iter().rposition(|k| worth(k, &r)) {
            r = r.union(&kept.remove(i));
        }
        kept.push(r);
    }
    kept
}

/// [`merge`], and if that leaves more than `most`, the box around them all. For updates that
/// go to the panel one after another, each blocking while the controller is busy: dozens of
/// small ones (a terminal's columns of characters changing) would keep it so for seconds,
/// and everything after them waiting, where one big partial update drives only the pixels
/// that changed, as they would have.
pub fn merge_at_most(rects: Vec<Rect>, most: usize) -> Vec<Rect> {
    let merged = merge(rects);
    if merged.len() <= most {
        return merged;
    }
    merged.into_iter().reduce(|a, b| a.union(&b)).into_iter().collect()
}

/// The parts of `rects` outside `cover`.
fn without(rects: Vec<Rect>, cover: &[Rect]) -> Vec<Rect> {
    cover.iter().fold(rects, |rects, c| rects.iter().flat_map(|r| r.subtract(c)).collect())
}

/// `rect` of a landscape layer, on a screen `height` tall.
fn from_landscape(rect: Rect, height: i32) -> Rect {
    Rect::new(rect.y, height - rect.right(), rect.h, rect.w)
}

impl<P: Panel> Compositor<P> {
    pub fn new(panel: P) -> Compositor<P> {
        Self::with_scale(panel, Scale::ONE)
    }

    /// One whose layers are laid out at a size other than the panel's, which `scale` takes
    /// to the panel's pixels. Everything the compositor's asked to do is as laid out (areas,
    /// heights, the points touches are at, [`Self::screen`]) but for damage, which is in the
    /// layers' surfaces' pixels, as the surfaces are the panel's size.
    pub fn with_scale(mut panel: P, scale: Scale) -> Compositor<P> {
        let screen = panel.framebuffer().bounds();
        let tiles_x = (screen.w + TILE - 1) / TILE;
        let tiles_y = (screen.h + TILE - 1) / TILE;
        Compositor {
            panel,
            screen,
            scale,
            layers: Vec::new(),
            next_id: 1,
            pending: Vec::new(),
            waiting: None,
            rough: Vec::new(),
            settle_at: None,
            touching: false,
            ghosts: vec![0; (tiles_x * tiles_y) as usize],
            tiles_x,
            focused: None,
            held: false,
        }
    }

    pub fn panel(&mut self) -> &mut P {
        &mut self.panel
    }

    /// The screen, as laid out.
    pub fn screen(&self) -> Rect {
        let (w, h) = self.scale.logical_size(self.screen.w, self.screen.h);
        Rect::new(0, 0, w, h)
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// A hidden layer covering `area`, stacked by `z` (higher is on top),
    /// and the surface its owner paints into, in the panel's pixels.
    pub fn add_layer(&mut self, area: Rect, z: i32) -> (LayerId, SharedSurface) {
        let id = self.next_id;
        self.next_id += 1;
        let on_panel = self.scale.rect(area);
        let surface = Arc::new(Mutex::new(Surface::new(on_panel.w, on_panel.h, 255)));
        let at = self.layers.partition_point(|l| l.z <= z);
        self.layers.insert(at, Layer { id, z, area: on_panel, laid_out: area, surface: surface.clone(), visible: false, landscape: false });
        (id, surface)
    }

    /// A hidden layer covering the screen that's painted as if the device were on its
    /// side, with the screen's top edge on the right: its surface is as wide as the
    /// screen is tall, and its painting and touches are turned on the way
    /// through.
    pub fn add_landscape_layer(&mut self, z: i32) -> (LayerId, SharedSurface) {
        let (id, _) = self.add_layer(self.screen(), z);
        let surface = Arc::new(Mutex::new(Surface::new(self.screen.h, self.screen.w, 255)));
        let layer = self.layers.iter_mut().find(|l| l.id == id).expect("just added");
        layer.surface = surface.clone();
        layer.landscape = true;
        (id, surface)
    }

    pub fn remove_layer(&mut self, id: LayerId, kind: Kind) {
        let Some(at) = self.layers.iter().position(|l| l.id == id) else { return };
        let layer = self.layers.remove(at);
        self.arrived(id);
        if self.focused == Some(id) {
            self.focused = None;
        }
        if layer.visible {
            self.record(layer.area, kind, None);
        }
    }

    /// Shows or hides a layer; the area it covers or uncovers is refreshed.
    pub fn set_visible(&mut self, id: LayerId, visible: bool, kind: Kind) {
        let Some(layer) = self.layers.iter_mut().find(|l| l.id == id) else { return };
        if layer.visible == visible {
            return;
        }
        layer.visible = visible;
        let area = layer.area;
        self.record(area, kind, None);
    }

    /// Shows only the top `height` rows of a layer, at most as many as its surface has: for
    /// one whose tree is shorter at some times than others. The area the change uncovers or
    /// covers is refreshed.
    pub fn set_height(&mut self, id: LayerId, height: i32, kind: Kind) {
        let scale = self.scale;
        let Some(layer) = self.layers.iter_mut().find(|l| l.id == id && !l.landscape) else { return };
        layer.laid_out.h = height.max(0);
        let height = (scale.to_device(layer.laid_out.bottom()) - layer.area.y).clamp(0, lock(&layer.surface).height);
        if layer.area.h == height {
            return;
        }
        let changed = Rect::new(layer.area.x, layer.area.y + height.min(layer.area.h), layer.area.w, (height - layer.area.h).abs());
        layer.area.h = height;
        if layer.visible {
            self.record(changed, kind, None);
        }
    }

    /// The layer that keys go to.
    pub fn focus(&mut self, id: Option<LayerId>) {
        self.focused = id;
    }

    pub fn focused(&self) -> Option<LayerId> {
        self.focused
    }

    /// The topmost visible layer under `p`, and `p` in its coordinates, as laid out.
    pub fn route(&self, p: Point) -> Option<(LayerId, Point)> {
        self.layers.iter().rev().find(|l| l.visible && l.laid_out.contains(p)).map(|l| (l.id, self.in_layer(l, p)))
    }

    /// `p` in a layer's coordinates, if there's such a layer.
    pub fn local(&self, id: LayerId, p: Point) -> Option<Point> {
        self.layers.iter().find(|l| l.id == id).map(|l| self.in_layer(l, p))
    }

    fn in_layer(&self, layer: &Layer, p: Point) -> Point {
        if layer.landscape {
            Point::new(self.screen().h - 1 - p.y, p.x)
        } else {
            Point::new(p.x - layer.laid_out.x, p.y - layer.laid_out.y)
        }
    }

    /// A layer painted `damage` (in its surface's pixels): the visible part goes to the panel
    /// at the next commit.
    pub fn present(&mut self, id: LayerId, damage: &[Rect], kind: Kind) {
        let Some(layer) = self.layers.iter().find(|l| l.id == id) else { return };
        let (area, landscape) = (layer.area, layer.landscape);
        let height = self.screen.h;
        for d in damage {
            let rect = if landscape { from_landscape(*d, height) } else { d.offset(area.x, area.y) };
            self.record(rect, kind, Some(id));
        }
    }

    /// Shows everything again with a flash: to clear the panel's ghosting.
    pub fn full_refresh(&mut self) {
        self.record(self.screen, Kind::Full, None);
    }

    fn record(&mut self, rect: Rect, kind: Kind, layer: Option<LayerId>) {
        if !self.held {
            self.pending.push(Pending { rect, kind, layer });
        }
    }

    /// Commits wait until these layers have painted (see [`Self::arrived`]),
    /// or for [`MAX_WAIT`].
    pub fn wait_for(&mut self, layers: &[LayerId], now: Duration) {
        let waiting = self.waiting.get_or_insert_with(|| Waiting { layers: Vec::new(), until: now });
        waiting.layers.extend_from_slice(layers);
        waiting.until = now + MAX_WAIT;
    }

    /// A layer has painted the frame being waited for.
    pub fn arrived(&mut self, id: LayerId) {
        if let Some(waiting) = &mut self.waiting {
            waiting.layers.retain(|l| *l != id);
            if waiting.layers.is_empty() {
                self.waiting = None;
            }
        }
    }

    /// Sends nothing to the panel until [`Self::release`]: for while the
    /// system sleeps, when the panel must be left alone.
    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn hold(&mut self) {
        self.held = true;
        self.pending.clear();
        self.waiting = None;
        self.rough.clear();
        self.settle_at = None;
    }

    /// Shows everything again, with a flash: whatever the panel went
    /// through while held, it's right afterwards.
    pub fn release(&mut self, now: Duration) {
        self.held = false;
        self.full_refresh();
        self.commit(now);
    }

    /// Whether a finger is on the screen. While one is, rough regions aren't cleaned up,
    /// for [`HELD`] longer at most; once the last lifts, they wait for [`SETTLE`] again.
    /// The panel takes longer over a cleanup than a press is usually held: under a finger
    /// it would show the held control at quality, only for the release to wait until that's
    /// done before it can change it back.
    pub fn touching(&mut self, touching: bool, now: Duration) {
        if std::mem::replace(&mut self.touching, touching) && !touching {
            self.settle_at = self.settle_at.map(|at| at.max(now + SETTLE));
        }
    }

    /// When the rough regions are cleaned up, as things stand.
    fn clean_up_at(&self) -> Option<Duration> {
        self.settle_at.map(|at| if self.touching { at + HELD } else { at })
    }

    /// Stops waiting if that's gone on too long, cleans up rough regions that
    /// have settled, and sends the remaining updates. Returns when to call it
    /// again, if anything is waiting.
    pub fn tick(&mut self, now: Duration) -> Option<Duration> {
        if self.waiting.as_ref().is_some_and(|w| now >= w.until) {
            self.waiting = None;
        }
        if self.waiting.is_none() && self.clean_up_at().is_some_and(|at| now >= at) {
            self.clean_up();
        }
        self.commit(now);
        self.waiting.as_ref().map(|w| w.until).or(self.clean_up_at())
    }

    /// Sends everything now, rough regions cleaned up, without waiting for
    /// anyone: before the screen is left alone for a while (a suspend).
    pub fn flush(&mut self, now: Duration) {
        self.waiting = None;
        self.clean_up();
        self.commit(now);
    }

    fn clean_up(&mut self) {
        self.settle_at = None;
        for rect in std::mem::take(&mut self.rough) {
            self.record(rect, Kind::Content, None);
        }
    }

    /// Whether a layer is showing.
    pub fn is_visible(&self, id: LayerId) -> bool {
        self.layers.iter().any(|l| l.id == id && l.visible)
    }

    /// Whether anything shown fast still waits for its cleanup.
    pub fn is_rough(&self) -> bool {
        !self.rough.is_empty()
    }

    /// The visible parts of a change.
    fn showing(&self, p: &Pending) -> Vec<Rect> {
        let Some(id) = p.layer else { return vec![p.rect.intersect(&self.screen)] };
        let Some(at) = self.layers.iter().position(|l| l.id == id && l.visible) else { return Vec::new() };
        let mut shown = vec![p.rect.intersect(&self.layers[at].area)];
        for above in self.layers[at + 1..].iter().filter(|l| l.visible) {
            shown = shown.iter().flat_map(|r| r.subtract(&above.area)).collect();
        }
        shown
    }

    /// Sends the changes since the last commit, as few updates as it
    /// takes, unless something it depends on is still painting.
    pub fn commit(&mut self, now: Duration) {
        if self.waiting.is_some() || self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        let of_kind = |kind: Kind| -> Vec<Rect> { pending.iter().filter(|p| p.kind == kind).flat_map(|p| self.showing(p)).collect() };
        let (mut full, mut content, feedback, motion) = (of_kind(Kind::Full), of_kind(Kind::Content), of_kind(Kind::Feedback), of_kind(Kind::Motion));
        full = merge(full);
        content = merge(without(content, &full));
        // A worn tile flashes, out to whole tiles so that it clears every one
        // that asked for it.
        let worn: Vec<Rect> = content.iter().filter(|r| self.tiles(**r).any(|(t, _)| self.ghosts[t] >= GHOST_LIMIT)).map(|r| self.whole_tiles(*r)).collect();
        if !worn.is_empty() {
            full = merge([full, worn].concat());
            content = merge(without(content, &full));
        }
        let quality = [full.as_slice(), content.as_slice()].concat();
        let feedback = merge(without(feedback, &quality));
        let covered = [quality.as_slice(), feedback.as_slice()].concat();
        let motion = merge(without(motion, &covered));

        // A quality update leaves nothing rough under it.
        self.rough = without(std::mem::take(&mut self.rough), &quality);
        if self.rough.is_empty() {
            self.settle_at = None;
        }
        for rect in full {
            self.send(rect, Kind::Full);
        }
        let mut touched = vec![false; self.ghosts.len()];
        for rect in content {
            for (t, _) in self.tiles(rect) {
                touched[t] = true;
            }
            self.send(rect, Kind::Content);
        }
        for (ghosts, touched) in self.ghosts.iter_mut().zip(touched) {
            *ghosts = ghosts.saturating_add(touched as u16);
        }
        for (rects, kind) in [(feedback, Kind::Feedback), (motion, Kind::Motion)] {
            for rect in rects {
                let exact = self.send(rect, kind);
                if kind == Kind::Feedback && exact {
                    for (t, _) in self.tiles(rect).collect::<Vec<_>>() {
                        self.ghosts[t] = self.ghosts[t].saturating_add(1);
                    }
                    continue;
                }
                self.rough.push(rect);
                self.settle_at = Some(now + SETTLE);
            }
        }
    }

    /// Composes `rect` and sends it to the panel. Says whether a fast update showed it exactly,
    /// being all black and white already.
    fn send(&mut self, rect: Rect, kind: Kind) -> bool {
        self.compose(rect);
        let (waveform, full) = match kind {
            Kind::Feedback => (Waveform::Du, false),
            Kind::Motion => (Waveform::A2, false),
            Kind::Content => (Waveform::Gl16, false),
            Kind::Full => (Waveform::Gc16, true),
        };
        let mut exact = false;
        if matches!(kind, Kind::Feedback | Kind::Motion) {
            // Sent as the black and white it can show. The controller
            // takes the pixels last sent as the panel's contents; were it
            // sent greys, the cleanup would find them unchanged and
            // skip them, leaving the black-and-white approximation up.
            let fb = self.panel.framebuffer();
            exact = true;
            for y in rect.y..rect.bottom() {
                let at = (y * fb.width + rect.x) as usize;
                for p in &mut fb.pixels[at..at + rect.w as usize] {
                    exact &= *p == 0 || *p == 255;
                    *p = if *p >= 128 { 255 } else { 0 };
                }
            }
        }
        if kind == Kind::Full {
            let cleared: Vec<usize> = self.tiles(rect).filter(|(_, covered)| *covered).map(|(t, _)| t).collect();
            for t in cleared {
                self.ghosts[t] = 0;
            }
        }
        self.panel.update(PanelUpdate { rect, waveform, full });
        exact
    }

    /// `rect`, out to whole tiles.
    fn whole_tiles(&self, rect: Rect) -> Rect {
        let (x0, y0) = (rect.x / TILE * TILE, rect.y / TILE * TILE);
        let (x1, y1) = ((rect.right() + TILE - 1) / TILE * TILE, (rect.bottom() + TILE - 1) / TILE * TILE);
        Rect::from_corners(x0, y0, x1, y1).intersect(&self.screen)
    }

    fn compose(&mut self, rect: Rect) {
        let mut left = vec![rect];
        let fb = self.panel.framebuffer();
        for layer in self.layers.iter().rev().filter(|l| l.visible) {
            let surface = lock(&layer.surface);
            let mut rest = Vec::new();
            for piece in left {
                let part = piece.intersect(&layer.area);
                if !part.is_empty() {
                    if layer.landscape {
                        fb.copy_landscape(&surface, part);
                    } else {
                        fb.copy_rect(&surface, part.offset(-layer.area.x, -layer.area.y), Point::new(part.x, part.y));
                    }
                }
                rest.extend(piece.subtract(&layer.area));
            }
            left = rest;
        }
        // Paper where no layer covers the screen.
        let mut painter = fb.painter();
        for piece in left {
            painter.fill_rect(piece, 255);
        }
    }

    fn tiles(&self, rect: Rect) -> impl Iterator<Item = (usize, bool)> + '_ {
        let (x0, y0) = (rect.x / TILE, rect.y / TILE);
        let (x1, y1) = ((rect.right() - 1) / TILE, (rect.bottom() - 1) / TILE);
        (y0..=y1).flat_map(move |ty| (x0..=x1).map(move |tx| (tx, ty))).map(move |(tx, ty)| {
            let tile = Rect::new(tx * TILE, ty * TILE, TILE, TILE).intersect(&self.screen);
            ((ty * self.tiles_x + tx) as usize, rect.covers(&tile))
        })
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        fb: Surface,
        updates: Vec<PanelUpdate>,
    }

    impl Panel for Fake {
        fn framebuffer(&mut self) -> &mut Surface {
            &mut self.fb
        }

        fn update(&mut self, update: PanelUpdate) {
            self.updates.push(update);
        }
    }

    fn compositor() -> Compositor<Fake> {
        Compositor::new(Fake { fb: Surface::new(640, 960, 255), updates: Vec::new() })
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The updates a commit at `now` sends.
    fn sent(c: &mut Compositor<Fake>, now: Duration) -> Vec<PanelUpdate> {
        c.commit(now);
        std::mem::take(&mut c.panel().updates)
    }

    fn take(c: &mut Compositor<Fake>) -> Vec<PanelUpdate> {
        sent(c, ms(0))
    }

    #[test]
    fn a_landscape_layer_is_turned_on_the_way_to_the_panel_and_back() {
        let mut c = compositor();
        let (id, surface) = c.add_landscape_layer(0);
        assert_eq!(surface.lock().unwrap().bounds(), Rect::new(0, 0, 960, 640));
        // Its top left corner is the screen's bottom left, and its top right the screen's top left.
        surface.lock().unwrap().painter().fill_rect(Rect::new(0, 0, 20, 10), 0);
        c.set_visible(id, true, Kind::Full);
        c.commit(ms(0));
        c.panel().updates.clear();
        assert_eq!(c.panel().framebuffer().get(0, 959), 0);
        assert_eq!(c.panel().framebuffer().get(9, 940), 0);
        assert_eq!(c.panel().framebuffer().get(10, 959), 255);
        assert_eq!(c.panel().framebuffer().get(0, 939), 255);
        assert_eq!(c.panel().framebuffer().get(639, 0), 255);

        c.present(id, &[Rect::new(100, 30, 40, 20)], Kind::Content);
        c.commit(ms(1));
        assert_eq!(c.panel().updates[0].rect, Rect::new(30, 820, 20, 40));

        assert_eq!(c.route(Point::new(0, 959)), Some((id, Point::new(0, 0))));
        assert_eq!(c.route(Point::new(0, 0)), Some((id, Point::new(959, 0))));
        assert_eq!(c.local(id, Point::new(639, 0)), Some(Point::new(959, 639)));
    }

    fn app(c: &mut Compositor<Fake>) -> (LayerId, SharedSurface) {
        let (id, s) = c.add_layer(c.screen(), 0);
        c.set_visible(id, true, Kind::Full);
        take(c);
        (id, s)
    }

    fn full(rect: Rect) -> PanelUpdate {
        PanelUpdate { rect, waveform: Waveform::Gc16, full: true }
    }

    fn quality(rect: Rect) -> PanelUpdate {
        PanelUpdate { rect, waveform: Waveform::Gl16, full: false }
    }

    #[test]
    fn a_shorter_layer_shows_whats_under_the_rest_of_it() {
        let mut c = compositor();
        let (_, app_surface) = app(&mut c);
        lock(&app_surface).painter().fill(0x44);
        let (sheet, s) = c.add_layer(Rect::new(0, 0, 640, 300), 60);
        lock(&s).painter().fill(0);
        c.set_height(sheet, 200, Kind::Full);
        c.set_visible(sheet, true, Kind::Full);
        assert_eq!(take(&mut c), [full(Rect::new(0, 0, 640, 200))]);
        assert_eq!((c.panel().fb.get(5, 199), c.panel().fb.get(5, 200)), (0, 255));
        assert_eq!(c.route(Point::new(5, 250)).map(|(id, _)| id == sheet), Some(false));
        // Taller again, as tall as its surface at most: only the changed rows go out.
        c.set_height(sheet, 900, Kind::Full);
        assert_eq!(take(&mut c), [full(Rect::new(0, 200, 640, 100))]);
        assert_eq!(c.panel().fb.get(5, 299), 0);
        c.set_height(sheet, 250, Kind::Full);
        assert_eq!(take(&mut c), [full(Rect::new(0, 250, 640, 50))]);
        assert_eq!(c.panel().fb.get(5, 260), 0x44);
    }

    #[test]
    fn nothing_goes_out_until_the_commit() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        lock(&s).painter().fill_rect(Rect::new(10, 10, 20, 20), 0);
        c.present(id, &[Rect::new(10, 10, 20, 20)], Kind::Content);
        assert!(c.panel().updates.is_empty());
        assert_eq!(c.panel().fb.get(15, 15), 255);
        assert_eq!(take(&mut c), [quality(Rect::new(10, 10, 20, 20))]);
        assert_eq!(c.panel().fb.get(15, 15), 0);
    }

    #[test]
    fn a_commit_shows_the_latest_pixels() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 10, 10)], Kind::Content);
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0x44);
        take(&mut c);
        assert_eq!(c.panel().fb.get(5, 5), 0x44);
    }

    #[test]
    fn what_an_overlay_covers_is_not_refreshed() {
        let mut c = compositor();
        let (app, _) = app(&mut c);
        let (keys, ks) = c.add_layer(Rect::new(0, 600, 640, 360), 10);
        lock(&ks).painter().fill(0x88);
        c.set_visible(keys, true, Kind::Content);
        assert_eq!(take(&mut c), [quality(Rect::new(0, 600, 640, 360))]);
        assert_eq!(c.panel().fb.get(5, 700), 0x88);
        c.present(app, &[Rect::new(0, 500, 100, 200)], Kind::Content);
        assert_eq!(take(&mut c), [quality(Rect::new(0, 500, 100, 100))]);
        assert_eq!(c.route(Point::new(5, 700)), Some((keys, Point::new(5, 100))));
        assert_eq!(c.route(Point::new(5, 5)), Some((app, Point::new(5, 5))));
        // Hidden again, the app shows through.
        c.set_visible(keys, false, Kind::Content);
        take(&mut c);
        assert_eq!(c.panel().fb.get(5, 700), 255);
    }

    #[test]
    fn a_full_update_takes_the_area_of_everything_under_it() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        let area = Rect::new(0, 0, 200, 200);
        c.present(id, &[area], Kind::Full);
        c.present(id, &[Rect::new(10, 10, 20, 20), Rect::new(100, 100, 50, 50)], Kind::Content);
        c.present(id, &[Rect::new(50, 50, 20, 20)], Kind::Feedback);
        c.present(id, &[Rect::new(300, 300, 20, 20)], Kind::Feedback);
        let out = take(&mut c);
        assert_eq!(out, [full(area), PanelUpdate { rect: Rect::new(300, 300, 20, 20), waveform: Waveform::Du, full: false }]);
    }

    #[test]
    fn content_takes_the_area_of_a_press_under_it() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 100, 100)], Kind::Content);
        c.present(id, &[Rect::new(0, 0, 100, 100)], Kind::Feedback);
        assert_eq!(take(&mut c), [quality(Rect::new(0, 0, 100, 100))]);
        assert!(!c.is_rough());
    }

    #[test]
    fn a_commit_waits_for_the_layers_still_painting() {
        let mut c = compositor();
        let (a, _) = app(&mut c);
        let (b, _) = c.add_layer(c.screen(), 0);
        c.wait_for(&[b], ms(0));
        c.present(a, &[Rect::new(0, 0, 10, 10)], Kind::Content);
        assert!(sent(&mut c, ms(10)).is_empty());
        assert_eq!(c.tick(ms(20)), Some(MAX_WAIT));
        assert!(sent(&mut c, ms(30)).is_empty());
        c.arrived(b);
        assert_eq!(sent(&mut c, ms(40)), [quality(Rect::new(0, 0, 10, 10))]);
    }

    #[test]
    fn a_commit_stops_waiting_for_a_layer_that_never_paints() {
        let mut c = compositor();
        let (a, _) = app(&mut c);
        let (stuck, _) = c.add_layer(c.screen(), 0);
        c.wait_for(&[stuck], ms(0));
        c.present(a, &[Rect::new(0, 0, 10, 10)], Kind::Content);
        assert_eq!(c.tick(MAX_WAIT - ms(1)), Some(MAX_WAIT));
        assert!(c.panel().updates.is_empty());
        assert_eq!(c.tick(MAX_WAIT), None);
        assert_eq!(std::mem::take(&mut c.panel().updates), [quality(Rect::new(0, 0, 10, 10))]);
    }

    /// Pressing home on a sheet over an app: the press, then one refresh.
    #[test]
    fn going_home_from_the_sheet_is_one_refresh() {
        let mut c = compositor();
        let (status, _) = app(&mut c);
        let (launcher, _) = c.add_layer(c.screen(), 0);
        let (sheet, _) = c.add_layer(Rect::new(0, 0, 640, 300), 60);
        c.set_visible(sheet, true, Kind::Full);
        assert_eq!(take(&mut c), [full(Rect::new(0, 0, 640, 300))]);
        c.present(sheet, &[Rect::new(10, 200, 100, 80)], Kind::Feedback);
        assert_eq!(take(&mut c).len(), 1, "the press shows at once");
        // Home: the sheet goes, and the launcher comes once it has painted.
        c.set_visible(sheet, false, Kind::Full);
        c.present(sheet, &[Rect::new(10, 200, 100, 80)], Kind::Feedback);
        c.set_visible(status, false, Kind::Full);
        c.set_visible(launcher, true, Kind::Full);
        c.wait_for(&[launcher], ms(10));
        assert!(sent(&mut c, ms(10)).is_empty());
        c.arrived(launcher);
        c.present(launcher, &[c.screen()], Kind::Content);
        assert_eq!(sent(&mut c, ms(40)), [full(c.screen())]);
        assert_eq!(c.tick(ms(5000)), None, "no cleanup after it");
        assert!(c.panel().updates.is_empty());
    }

    /// The keyboard comes up as the app shifts: one update.
    #[test]
    fn a_keyboard_and_the_app_making_room_go_out_together() {
        let mut c = compositor();
        let (a, _) = app(&mut c);
        let (keys, _) = c.add_layer(Rect::new(0, 600, 640, 360), 50);
        c.set_visible(keys, true, Kind::Content);
        c.wait_for(&[keys, a], ms(0));
        assert!(sent(&mut c, ms(0)).is_empty());
        c.arrived(keys);
        c.present(keys, &[Rect::new(0, 0, 640, 360)], Kind::Content);
        assert!(sent(&mut c, ms(10)).is_empty());
        c.arrived(a);
        c.present(a, &[Rect::new(0, 0, 640, 960)], Kind::Content);
        assert_eq!(sent(&mut c, ms(20)), [quality(c.screen())]);
    }

    #[test]
    fn fast_updates_are_cleaned_up_once_quiet() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        // Greys, which a fast update can't show.
        lock(&s).painter().fill(0xcc);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        assert_eq!(sent(&mut c, ms(0))[0].waveform, Waveform::Du);
        assert_eq!(c.tick(ms(100)), Some(ms(400)));
        // Touched again: the cleanup waits for quiet.
        c.present(id, &[Rect::new(100, 0, 50, 50)], Kind::Motion);
        assert_eq!(sent(&mut c, ms(300))[0].waveform, Waveform::A2);
        assert_eq!(c.tick(ms(500)), Some(ms(700)));
        assert!(take(&mut c).is_empty());
        assert_eq!(c.tick(ms(700)), None);
        let cleanup = take(&mut c);
        assert_eq!(cleanup.len(), 2, "{cleanup:?}");
        assert!(cleanup.iter().all(|u| u.waveform == Waveform::Gl16 && !u.full));
        assert!(!c.is_rough());
    }

    #[test]
    fn nothing_is_cleaned_up_under_a_finger() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        // Greys, which a fast update can't show.
        lock(&s).painter().fill(0xcc);
        // A press, held.
        c.touching(true, ms(0));
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        assert_eq!(sent(&mut c, ms(0))[0].waveform, Waveform::Du);
        assert_eq!(c.tick(ms(500)), Some(SETTLE + HELD));
        assert!(take(&mut c).is_empty(), "still held");
        // Let go: the release goes out fast, and the cleanup waits for quiet after it.
        c.touching(false, ms(900));
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        assert_eq!(sent(&mut c, ms(900))[0].waveform, Waveform::Du);
        assert_eq!(c.tick(ms(1000)), Some(ms(1300)));
        assert!(take(&mut c).is_empty());
        assert_eq!(c.tick(ms(1300)), None);
        assert_eq!(std::mem::take(&mut c.panel().updates), [quality(Rect::new(0, 0, 50, 50))]);
    }

    #[test]
    fn a_finger_lifting_gives_what_it_left_rough_the_same_quiet() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        // Greys, which a fast update can't show.
        lock(&s).painter().fill(0xcc);
        c.touching(true, ms(0));
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        take(&mut c);
        // Nothing fast since, and it lifts long after: not at once, with the lift's own
        // update on its way.
        c.touching(false, ms(1500));
        assert_eq!(c.tick(ms(1500)), Some(ms(1900)));
        assert!(take(&mut c).is_empty());
        // Another finger down before that holds it back again.
        c.touching(true, ms(1800));
        assert_eq!(c.tick(ms(1900)), Some(ms(1900) + HELD));
        assert!(take(&mut c).is_empty());
    }

    #[test]
    fn a_finger_that_only_rests_there_doesnt_keep_it_rough_for_good() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        // Greys, which a fast update can't show.
        lock(&s).painter().fill(0xcc);
        c.touching(true, ms(0));
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        take(&mut c);
        assert_eq!(c.tick(SETTLE + HELD - ms(1)), Some(SETTLE + HELD));
        assert!(take(&mut c).is_empty());
        assert_eq!(c.tick(SETTLE + HELD), None);
        assert_eq!(std::mem::take(&mut c.panel().updates), [quality(Rect::new(0, 0, 50, 50))]);
        // And with nothing rough, a finger changes nothing.
        c.touching(false, ms(5000));
        assert_eq!(c.tick(ms(5000)), None);
    }

    #[test]
    fn fast_updates_send_black_and_white_and_the_cleanup_the_greys() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0x44);
        lock(&s).painter().fill_rect(Rect::new(10, 0, 10, 10), 0xcc);
        c.present(id, &[Rect::new(0, 0, 20, 10)], Kind::Feedback);
        take(&mut c);
        assert_eq!((c.panel().fb.get(5, 5), c.panel().fb.get(15, 5)), (0, 255));
        c.tick(ms(1000));
        assert_eq!((c.panel().fb.get(5, 5), c.panel().fb.get(15, 5)), (0x44, 0xcc));
    }

    #[test]
    fn feedback_already_black_and_white_needs_no_cleanup() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0);
        c.present(id, &[Rect::new(0, 0, 20, 10)], Kind::Feedback);
        assert_eq!(sent(&mut c, ms(0))[0].waveform, Waveform::Du);
        assert!(!c.is_rough());
        assert_eq!(c.tick(ms(1000)), None);
        assert!(take(&mut c).is_empty());
    }

    #[test]
    fn content_over_a_rough_region_cleans_it() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        take(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Content);
        assert_eq!(sent(&mut c, ms(10)), [quality(Rect::new(0, 0, 50, 50))]);
        assert!(!c.is_rough());
        assert_eq!(c.tick(ms(1000)), None);
        assert!(take(&mut c).is_empty());
    }

    #[test]
    fn worn_tiles_flash_on_the_next_content_update() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        let r = Rect::new(0, 0, 64, 64);
        for _ in 0..GHOST_LIMIT {
            c.present(id, &[r], Kind::Content);
            assert!(!take(&mut c)[0].full);
        }
        c.present(id, &[r], Kind::Content);
        assert_eq!(take(&mut c), [full(r)]);
        // The flash cleared it.
        c.present(id, &[r], Kind::Content);
        assert!(!take(&mut c)[0].full);
        // Fast updates neither flash nor wear: their cleanup does, once.
        for _ in 0..GHOST_LIMIT * 2 {
            c.present(id, &[r], Kind::Motion);
            assert_eq!(take(&mut c)[0].waveform, Waveform::A2);
        }
        c.tick(ms(1000));
        assert_eq!(std::mem::take(&mut c.panel().updates), [quality(r)]);
    }

    #[test]
    fn nothing_reaches_a_held_panel_and_release_shows_it_all() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        take(&mut c);
        c.hold();
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0);
        c.present(id, &[Rect::new(0, 0, 10, 10)], Kind::Content);
        assert_eq!(c.tick(ms(1000)), None, "no cleanup while held");
        assert!(take(&mut c).is_empty());
        c.release(ms(2000));
        assert_eq!(std::mem::take(&mut c.panel().updates), [full(c.screen())]);
        assert_eq!(c.panel().fb.get(5, 5), 0);
    }

    #[test]
    fn a_flush_sends_everything_without_waiting() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        // Greys, which a fast update can't show.
        lock(&s).painter().fill(0xcc);
        let (other, _) = c.add_layer(c.screen(), 0);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback);
        take(&mut c);
        c.wait_for(&[other], ms(0));
        c.present(id, &[Rect::new(100, 100, 50, 50)], Kind::Content);
        c.flush(ms(10));
        let out = std::mem::take(&mut c.panel().updates);
        assert_eq!(out.len(), 2, "the cleanup and the change: {out:?}");
        assert!(!c.is_rough());
    }

    #[test]
    fn a_commit_in_pieces_counts_once_towards_a_flash() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        let pieces = [Rect::new(0, 0, 10, 10), Rect::new(40, 0, 10, 10), Rect::new(0, 40, 10, 10), Rect::new(40, 40, 10, 10)];
        for _ in 0..GHOST_LIMIT {
            c.present(id, &pieces, Kind::Content);
            assert!(take(&mut c).iter().all(|u| u.waveform == Waveform::Gl16), "not worn yet");
        }
        c.present(id, &pieces, Kind::Content);
        assert!(take(&mut c).iter().any(|u| u.waveform == Waveform::Gc16), "worn now");
    }

    #[test]
    fn a_flash_covers_whole_tiles_so_it_clears_them() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        // Not aligned to tiles, like a button.
        let r = Rect::new(10, 10, 100, 40);
        for _ in 0..GHOST_LIMIT {
            c.present(id, &[r], Kind::Content);
            take(&mut c);
        }
        c.present(id, &[r], Kind::Content);
        assert_eq!(take(&mut c), [full(Rect::new(0, 0, 128, 64))]);
        // Cleared: the next ones don't flash.
        c.present(id, &[r], Kind::Content);
        assert_eq!(take(&mut c)[0].waveform, Waveform::Gl16);
    }

    #[test]
    fn nearby_damage_is_merged() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 20), Rect::new(0, 20, 50, 20), Rect::new(500, 900, 10, 10)], Kind::Content);
        let rects: Vec<Rect> = take(&mut c).iter().map(|u| u.rect).collect();
        assert_eq!(rects.len(), 2, "{rects:?}");
        assert!(rects.contains(&Rect::new(0, 0, 50, 40)));
    }
    #[test]
    fn a_screen_of_changed_tiles_merges_at_once() {
        // A terminal's rows all changing, every other column of 16 px tiles of them: once
        // that took seconds on the Kindle, with every merge starting over.
        let mut tiles = Vec::new();
        for y in (0..1088).step_by(16) {
            for x in (0..1072).step_by(32) {
                tiles.push(Rect::new(x, y, 16, 16));
            }
        }
        let started = std::time::Instant::now();
        let merged = merge(tiles.clone());
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "{:?}", started.elapsed());
        for t in &tiles {
            assert!(merged.iter().any(|m| m.intersect(t) == *t), "{t:?} is lost");
        }
        assert!(merged.len() <= 34, "{}", merged.len());
        // No two of the merged rectangles are worth merging.
        for (i, a) in merged.iter().enumerate() {
            for b in &merged[i + 1..] {
                assert!(a.union(b).area() * 3 > (a.area() + b.area()) * 4, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn too_many_to_send_one_by_one_go_as_their_box() {
        let columns: Vec<Rect> = (0..30).map(|i| Rect::new(i * 32, 100 + i * 7, 15, 600)).collect();
        assert_eq!(merge_at_most(columns, 6), [Rect::new(0, 100, 29 * 32 + 15, 29 * 7 + 600)]);
        // A few, as typing makes, stay as they are.
        let few = vec![Rect::new(0, 1000, 100, 80), Rect::new(16, 200, 300, 30)];
        assert_eq!(merge_at_most(few.clone(), 6), merge(few));
    }
}
