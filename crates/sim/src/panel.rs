//! A panel that behaves like the Kindle's: each update takes its waveform's
//! time to show, black-and-white waveforms show only black and white,
//! quality ones 16 greys, and full updates flash first.

use std::time::Duration;

use dwindle_ui::compositor::{Panel, PanelUpdate, Waveform};
use dwindle_ui::geom::Rect;
use dwindle_ui::surface::{Surface, quantize};

/// How long each waveform takes on the panel, as the Kindle's driver timed them at 20 °C.
fn latency(w: Waveform) -> Duration {
    Duration::from_millis(match w {
        Waveform::A2 => 185,
        Waveform::Du => 385,
        Waveform::Gl16 => 655,
        Waveform::Gc16 => 650,
    })
}

struct Pending {
    update: PanelUpdate,
    /// The framebuffer's pixels when the update started.
    pixels: Surface,
    started: Duration,
    flashed: bool,
}

/// An update, kept a little while for the debug overlay.
pub struct Shown {
    pub update: PanelUpdate,
    pub at: Duration,
}

pub struct SimPanel {
    fb: Surface,
    /// The panel's current picture.
    pub screen: Surface,
    pending: Vec<Pending>,
    pub recent: Vec<Shown>,
    now: Duration,
}

impl SimPanel {
    pub fn new(width: i32, height: i32) -> SimPanel {
        SimPanel {
            fb: Surface::new(width, height, 255),
            screen: Surface::new(width, height, 255),
            pending: Vec::new(),
            recent: Vec::new(),
            now: Duration::ZERO,
        }
    }

    /// Moves time on: updates whose time is up show their final pixels;
    /// full ones show black halfway through.
    pub fn advance(&mut self, now: Duration) {
        self.now = now;
        let screen = &mut self.screen;
        self.pending.retain_mut(|p| {
            let elapsed = now.saturating_sub(p.started);
            let total = latency(p.update.waveform);
            if p.update.full && p.update.waveform == Waveform::Gc16 && !p.flashed && elapsed >= total / 3 {
                screen.painter().fill_rect(p.update.rect, 0);
                p.flashed = true;
            }
            if elapsed < total {
                return true;
            }
            let r = p.update.rect;
            let bw = matches!(p.update.waveform, Waveform::Du | Waveform::A2);
            for y in 0..r.h {
                for x in 0..r.w {
                    let v = p.pixels.get(x, y);
                    let v = if bw { if v >= 128 { 255 } else { 0 } } else { quantize(v) };
                    screen.pixels[((r.y + y) * screen.width + r.x + x) as usize] = v;
                }
            }
            false
        });
        self.recent.retain(|s| now.saturating_sub(s.at) < Duration::from_millis(800));
    }
}

impl Panel for SimPanel {
    fn framebuffer(&mut self) -> &mut Surface {
        &mut self.fb
    }

    fn update(&mut self, update: PanelUpdate) {
        let r = update.rect;
        let mut pixels = Surface::new(r.w, r.h, 255);
        pixels.copy_rect(&self.fb, r, dwindle_ui::geom::Point::new(0, 0));
        // As the EPDC does, an update over pixels another is still changing waits for that one
        // to finish: otherwise a slow update that started first would finish last, and put
        // back the picture the slow update was showing.
        let started = (self.pending.iter())
            .filter(|p| p.update.rect.intersects(&r))
            .map(|p| p.started + latency(p.update.waveform))
            .fold(self.now, Duration::max);
        self.pending.push(Pending { update, pixels, started, flashed: false });
        self.recent.push(Shown { update, at: self.now });
    }
}

/// The outline colour for an update, by waveform.
pub fn colour(w: Waveform) -> u32 {
    match w {
        Waveform::Du => 0xd03030,
        Waveform::A2 => 0xe08020,
        Waveform::Gl16 => 0x30a040,
        Waveform::Gc16 => 0x3060d0,
    }
}

/// The rectangle at half size, as drawn in the window.
pub fn halved(r: Rect) -> Rect {
    Rect::new(r.x / 2, r.y / 2, (r.w + 1) / 2, (r.h + 1) / 2)
}
