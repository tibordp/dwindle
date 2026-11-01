//! The compositor's decisions, independent of the panel: which layer shows
//! where, what to copy to the framebuffer, and how to refresh it.
//!
//! Layers are opaque and stacked by z; the topmost visible one owns each
//! pixel. Layers present damage with an update [`Kind`], and the compositor
//! picks the waveform:
//!
//! - Content goes out at quality (GL16).
//! - Feedback and Motion go out fast in black and white (DU, A2) and are
//!   remembered as rough; once nothing has touched them for [`SETTLE`],
//!   they are redrawn at quality.
//! - Quality updates are counted per [`TILE`]; a content update over a tile
//!   that has had [`GHOST_LIMIT`] of them flashes instead (GC16), which
//!   clears the ghosting. Fast updates don't count: their cleanup does.
//! - While [held](Compositor::hold) (the system asleep), nothing reaches the
//!   panel; layers keep painting, and [`Compositor::release`] shows them all
//!   with one flash.
//!
//! Time is passed in, so all of this runs on a fake clock in tests.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::geom::{Point, Rect};
use crate::surface::Surface;

/// How long rough regions wait for quiet before their cleanup.
pub const SETTLE: Duration = Duration::from_millis(400);
/// The side of the squares ghosting is counted in.
pub const TILE: i32 = 64;
/// Partial updates a tile takes before the next content update flashes.
pub const GHOST_LIMIT: u16 = 24;

/// What kind of change an update is; the compositor picks the waveform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// What a layer draws into: shared between its owner, who paints, and the
/// compositor, who copies from it.
pub type SharedSurface = Arc<Mutex<Surface>>;

fn lock(s: &SharedSurface) -> MutexGuard<'_, Surface> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

struct Layer {
    id: LayerId,
    z: i32,
    /// On screen.
    area: Rect,
    surface: SharedSurface,
    visible: bool,
}

pub struct Compositor<P: Panel> {
    panel: P,
    screen: Rect,
    /// Bottom first.
    layers: Vec<Layer>,
    next_id: LayerId,
    /// Shown fast and not yet at quality.
    rough: Vec<Rect>,
    /// When the rough regions get cleaned up, unless touched again.
    settle_at: Option<Duration>,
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
pub fn merge(mut rects: Vec<Rect>) -> Vec<Rect> {
    rects.retain(|r| !r.is_empty());
    let mut merged = true;
    while merged {
        merged = false;
        'outer: for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let (a, b) = (rects[i], rects[j]);
                let u = a.union(&b);
                if u.area() * 3 <= (a.area() + b.area()) * 4 {
                    rects[i] = u;
                    rects.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
    }
    rects
}

impl<P: Panel> Compositor<P> {
    pub fn new(mut panel: P) -> Compositor<P> {
        let screen = panel.framebuffer().bounds();
        let tiles_x = (screen.w + TILE - 1) / TILE;
        let tiles_y = (screen.h + TILE - 1) / TILE;
        Compositor {
            panel,
            screen,
            layers: Vec::new(),
            next_id: 1,
            rough: Vec::new(),
            settle_at: None,
            ghosts: vec![0; (tiles_x * tiles_y) as usize],
            tiles_x,
            focused: None,
            held: false,
        }
    }

    pub fn panel(&mut self) -> &mut P {
        &mut self.panel
    }

    pub fn screen(&self) -> Rect {
        self.screen
    }

    /// A hidden layer covering `area`, stacked by `z` (higher is on top),
    /// and the surface its owner paints into.
    pub fn add_layer(&mut self, area: Rect, z: i32) -> (LayerId, SharedSurface) {
        let id = self.next_id;
        self.next_id += 1;
        let surface = Arc::new(Mutex::new(Surface::new(area.w, area.h, 255)));
        let at = self.layers.partition_point(|l| l.z <= z);
        self.layers.insert(at, Layer { id, z, area, surface: surface.clone(), visible: false });
        (id, surface)
    }

    pub fn remove_layer(&mut self, id: LayerId, kind: Kind, now: Duration) {
        let Some(at) = self.layers.iter().position(|l| l.id == id) else { return };
        let layer = self.layers.remove(at);
        if self.focused == Some(id) {
            self.focused = None;
        }
        if layer.visible {
            self.refresh(layer.area, kind, now);
        }
    }

    /// Shows or hides a layer; what it covers or uncovers is refreshed.
    pub fn set_visible(&mut self, id: LayerId, visible: bool, kind: Kind, now: Duration) {
        let Some(layer) = self.layers.iter_mut().find(|l| l.id == id) else { return };
        if layer.visible == visible {
            return;
        }
        layer.visible = visible;
        let area = layer.area;
        self.refresh(area, kind, now);
    }

    /// The layer that keys go to.
    pub fn focus(&mut self, id: Option<LayerId>) {
        self.focused = id;
    }

    pub fn focused(&self) -> Option<LayerId> {
        self.focused
    }

    /// The topmost visible layer under `p`, and `p` in its coordinates.
    pub fn route(&self, p: Point) -> Option<(LayerId, Point)> {
        self.layers.iter().rev().find(|l| l.visible && l.area.contains(p)).map(|l| (l.id, Point::new(p.x - l.area.x, p.y - l.area.y)))
    }

    /// A layer painted `damage` (in its own coordinates): what of it shows
    /// goes to the panel.
    pub fn present(&mut self, id: LayerId, damage: &[Rect], kind: Kind, now: Duration) {
        let Some(at) = self.layers.iter().position(|l| l.id == id) else { return };
        let layer = &self.layers[at];
        if !layer.visible {
            return;
        }
        let area = layer.area;
        let mut shown: Vec<Rect> = damage.iter().map(|d| d.offset(area.x, area.y).intersect(&area)).filter(|r| !r.is_empty()).collect();
        for above in self.layers[at + 1..].iter().filter(|l| l.visible) {
            shown = shown.iter().flat_map(|r| r.subtract(&above.area)).collect();
        }
        // However many pieces a frame is in, each pixel changes once: a
        // tile counts one update towards its flash, not one per piece.
        let before = self.ghosts.clone();
        let mut touched = vec![false; before.len()];
        for rect in merge(shown) {
            self.refresh(rect, kind, now);
            for ((ghosts, was), touched) in self.ghosts.iter_mut().zip(&before).zip(&mut touched) {
                *touched |= *ghosts > *was;
                *ghosts = (*ghosts).min(*was);
            }
        }
        for (ghosts, touched) in self.ghosts.iter_mut().zip(touched) {
            *ghosts = ghosts.saturating_add(touched as u16);
        }
    }

    /// Shows everything again with a flash: after an app switch, or to
    /// clear the panel's ghosting.
    pub fn full_refresh(&mut self, now: Duration) {
        self.refresh(self.screen, Kind::Full, now);
    }

    /// Sends nothing to the panel until [`Self::release`]: for while the
    /// system sleeps, when the panel must be left alone.
    pub fn hold(&mut self) {
        self.held = true;
        self.rough.clear();
        self.settle_at = None;
    }

    /// Shows everything again, with a flash: whatever the panel went
    /// through while held, it's right afterwards.
    pub fn release(&mut self, now: Duration) {
        self.held = false;
        self.full_refresh(now);
    }

    /// Cleans up rough regions that have settled. Returns when to call it
    /// again, if anything is waiting.
    pub fn tick(&mut self, now: Duration) -> Option<Duration> {
        let at = self.settle_at?;
        if now < at {
            return Some(at);
        }
        self.settle_at = None;
        for rect in merge(std::mem::take(&mut self.rough)) {
            self.compose(rect);
            self.issue(rect, Kind::Content);
        }
        None
    }

    /// Cleans up every rough region now, without waiting for quiet: before
    /// the screen is left alone for a while (a suspend).
    pub fn flush(&mut self) {
        self.settle_at = None;
        for rect in merge(std::mem::take(&mut self.rough)) {
            self.compose(rect);
            self.issue(rect, Kind::Content);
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

    /// Copies what shows of `rect` from the layers into the framebuffer,
    /// and updates the panel.
    fn refresh(&mut self, rect: Rect, kind: Kind, now: Duration) {
        let rect = rect.intersect(&self.screen);
        if rect.is_empty() || self.held {
            return;
        }
        self.compose(rect);
        match kind {
            Kind::Feedback | Kind::Motion => {
                // Sent as the black and white it can show. The controller
                // takes what was last sent as what the panel shows; were it
                // sent greys, the cleanup would find them unchanged and
                // skip them, leaving the black-and-white approximation up.
                let fb = self.panel.framebuffer();
                for y in rect.y..rect.bottom() {
                    let at = (y * fb.width + rect.x) as usize;
                    for p in &mut fb.pixels[at..at + rect.w as usize] {
                        *p = if *p >= 128 { 255 } else { 0 };
                    }
                }
                self.rough.push(rect);
                self.settle_at = Some(now + SETTLE);
            }
            Kind::Content | Kind::Full => {
                // A quality update leaves nothing rough under it.
                self.rough = self.rough.iter().flat_map(|r| r.subtract(&rect)).collect();
                if self.rough.is_empty() {
                    self.settle_at = None;
                }
            }
        }
        self.issue(rect, kind);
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
                    fb.copy_rect(&surface, part.offset(-layer.area.x, -layer.area.y), Point::new(part.x, part.y));
                }
                rest.extend(piece.subtract(&layer.area));
            }
            left = rest;
        }
        // Whatever no layer covers is paper.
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

    /// Sends `rect` of the framebuffer to the panel.
    fn issue(&mut self, rect: Rect, kind: Kind) {
        let worn = self.tiles(rect).any(|(t, _)| self.ghosts[t] >= GHOST_LIMIT);
        let (rect, waveform, full) = match kind {
            Kind::Feedback => (rect, Waveform::Du, false),
            Kind::Motion => (rect, Waveform::A2, false),
            Kind::Content if worn => {
                // Out to whole tiles, so the flash clears every tile that
                // asked for it.
                let tiles = self.whole_tiles(rect);
                self.compose(tiles);
                (tiles, Waveform::Gc16, true)
            }
            Kind::Content => (rect, Waveform::Gl16, false),
            Kind::Full => (rect, Waveform::Gc16, true),
        };
        let tiles: Vec<(usize, bool)> = self.tiles(rect).collect();
        for (t, covered) in tiles {
            if waveform == Waveform::Gc16 && covered {
                self.ghosts[t] = 0;
            } else if kind == Kind::Content {
                self.ghosts[t] = self.ghosts[t].saturating_add(1);
            }
        }
        self.panel.update(PanelUpdate { rect, waveform, full });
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

    fn take(c: &mut Compositor<Fake>) -> Vec<PanelUpdate> {
        std::mem::take(&mut c.panel().updates)
    }

    fn app(c: &mut Compositor<Fake>) -> (LayerId, SharedSurface) {
        let (id, s) = c.add_layer(c.screen(), 0);
        c.set_visible(id, true, Kind::Full, ms(0));
        take(c);
        (id, s)
    }

    #[test]
    fn content_goes_out_at_quality_where_it_was_painted() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        lock(&s).painter().fill_rect(Rect::new(10, 10, 20, 20), 0);
        c.present(id, &[Rect::new(10, 10, 20, 20)], Kind::Content, ms(0));
        assert_eq!(take(&mut c), [PanelUpdate { rect: Rect::new(10, 10, 20, 20), waveform: Waveform::Gl16, full: false }]);
        assert_eq!(c.panel().fb.get(15, 15), 0);
    }

    #[test]
    fn what_an_overlay_covers_is_not_refreshed() {
        let mut c = compositor();
        let (app, _) = app(&mut c);
        let (keys, ks) = c.add_layer(Rect::new(0, 600, 640, 360), 10);
        lock(&ks).painter().fill(0x88);
        c.set_visible(keys, true, Kind::Content, ms(0));
        assert_eq!(take(&mut c)[0].rect, Rect::new(0, 600, 640, 360));
        assert_eq!(c.panel().fb.get(5, 700), 0x88);
        c.present(app, &[Rect::new(0, 500, 100, 200)], Kind::Content, ms(0));
        assert_eq!(take(&mut c)[0].rect, Rect::new(0, 500, 100, 100));
        assert_eq!(c.route(Point::new(5, 700)), Some((keys, Point::new(5, 100))));
        assert_eq!(c.route(Point::new(5, 5)), Some((app, Point::new(5, 5))));
        // Hidden again, the app shows through.
        c.set_visible(keys, false, Kind::Content, ms(0));
        assert_eq!(c.panel().fb.get(5, 700), 255);
    }

    #[test]
    fn fast_updates_are_cleaned_up_once_quiet() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback, ms(0));
        assert_eq!(take(&mut c)[0].waveform, Waveform::Du);
        assert_eq!(c.tick(ms(100)), Some(ms(400)));
        // Touched again: the cleanup waits for quiet.
        c.present(id, &[Rect::new(100, 0, 50, 50)], Kind::Motion, ms(300));
        assert_eq!(take(&mut c)[0].waveform, Waveform::A2);
        assert_eq!(c.tick(ms(500)), Some(ms(700)));
        assert!(take(&mut c).is_empty());
        assert_eq!(c.tick(ms(700)), None);
        let cleanup = take(&mut c);
        assert_eq!(cleanup.len(), 2, "{cleanup:?}");
        assert!(cleanup.iter().all(|u| u.waveform == Waveform::Gl16 && !u.full));
        assert!(!c.is_rough());
    }

    #[test]
    fn fast_updates_send_black_and_white_and_the_cleanup_the_greys() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0x44);
        lock(&s).painter().fill_rect(Rect::new(10, 0, 10, 10), 0xcc);
        c.present(id, &[Rect::new(0, 0, 20, 10)], Kind::Feedback, ms(0));
        assert_eq!((c.panel().fb.get(5, 5), c.panel().fb.get(15, 5)), (0, 255));
        c.tick(ms(1000));
        assert_eq!((c.panel().fb.get(5, 5), c.panel().fb.get(15, 5)), (0x44, 0xcc));
    }

    #[test]
    fn content_over_a_rough_region_cleans_it() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback, ms(0));
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Content, ms(10));
        assert_eq!(take(&mut c)[1], PanelUpdate { rect: Rect::new(0, 0, 50, 50), waveform: Waveform::Gl16, full: false });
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
            c.present(id, &[r], Kind::Content, ms(0));
        }
        assert!(take(&mut c).iter().all(|u| !u.full));
        c.present(id, &[r], Kind::Content, ms(0));
        assert_eq!(take(&mut c), [PanelUpdate { rect: r, waveform: Waveform::Gc16, full: true }]);
        // The flash cleared it.
        c.present(id, &[r], Kind::Content, ms(0));
        assert!(!take(&mut c)[0].full);
        // Fast updates neither flash nor wear: their cleanup does, once.
        for _ in 0..GHOST_LIMIT * 2 {
            c.present(id, &[r], Kind::Motion, ms(0));
        }
        assert!(take(&mut c).iter().all(|u| u.waveform == Waveform::A2));
        c.tick(ms(1000));
        assert_eq!(take(&mut c), [PanelUpdate { rect: r, waveform: Waveform::Gl16, full: false }]);
    }

    #[test]
    fn nothing_reaches_a_held_panel_and_release_shows_it_all() {
        let mut c = compositor();
        let (id, s) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 50)], Kind::Feedback, ms(0));
        take(&mut c);
        c.hold();
        lock(&s).painter().fill_rect(Rect::new(0, 0, 10, 10), 0);
        c.present(id, &[Rect::new(0, 0, 10, 10)], Kind::Content, ms(10));
        assert_eq!(c.tick(ms(1000)), None, "no cleanup while held");
        assert!(take(&mut c).is_empty());
        c.release(ms(2000));
        assert_eq!(take(&mut c), [PanelUpdate { rect: c.screen(), waveform: Waveform::Gc16, full: true }]);
        assert_eq!(c.panel().fb.get(5, 5), 0);
    }

    #[test]
    fn a_frame_in_pieces_counts_once_towards_a_flash() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        take(&mut c);
        let pieces = [Rect::new(0, 0, 10, 10), Rect::new(40, 0, 10, 10), Rect::new(0, 40, 10, 10), Rect::new(40, 40, 10, 10)];
        for _ in 0..GHOST_LIMIT {
            c.present(id, &pieces, Kind::Content, ms(0));
        }
        assert!(take(&mut c).iter().all(|u| u.waveform == Waveform::Gl16), "not worn yet");
        c.present(id, &pieces, Kind::Content, ms(0));
        assert!(take(&mut c).iter().any(|u| u.waveform == Waveform::Gc16), "worn now");
    }

    #[test]
    fn a_flash_covers_whole_tiles_so_it_clears_them() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        // Not aligned to tiles, like a button.
        let r = Rect::new(10, 10, 100, 40);
        for _ in 0..GHOST_LIMIT {
            c.present(id, &[r], Kind::Content, ms(0));
        }
        take(&mut c);
        c.present(id, &[r], Kind::Content, ms(0));
        assert_eq!(take(&mut c), [PanelUpdate { rect: Rect::new(0, 0, 128, 64), waveform: Waveform::Gc16, full: true }]);
        // Cleared: the next ones don't flash.
        c.present(id, &[r], Kind::Content, ms(0));
        assert_eq!(take(&mut c)[0].waveform, Waveform::Gl16);
    }

    #[test]
    fn nearby_damage_is_merged() {
        let mut c = compositor();
        let (id, _) = app(&mut c);
        c.present(id, &[Rect::new(0, 0, 50, 20), Rect::new(0, 20, 50, 20), Rect::new(500, 900, 10, 10)], Kind::Content, ms(0));
        let rects: Vec<Rect> = take(&mut c).iter().map(|u| u.rect).collect();
        assert_eq!(rects.len(), 2, "{rects:?}");
        assert!(rects.contains(&Rect::new(0, 0, 50, 40)));
    }
}
