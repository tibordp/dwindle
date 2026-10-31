//! A blank page that fingers draw on, up to ten at once.

use crate::display::Rect;
use crate::touch::{Phase, Touch};
use crate::ui::{App, Refresh, Ui};

const MARGIN: i32 = 64;
const HINT_PX: u32 = 40;
/// Half the width of a stroke.
const PEN: i32 = 4;

#[derive(Default)]
pub struct Sketch {
    /// Where each finger was at its last report, while it is down.
    pens: [Option<(i32, i32)>; 10],
}

impl App for Sketch {
    fn name(&self) -> &'static str {
        "sketch"
    }

    fn draw(&mut self, ui: &mut Ui) {
        self.pens = [None; 10];
        ui.paint(|canvas, font| {
            canvas.fill(Rect { top: 0, left: 0, width: canvas.width, height: canvas.height }, 0xFF);
            let y = MARGIN + font.ascent(HINT_PX);
            font.draw(canvas, MARGIN, y, "draw with your fingers", HINT_PX, 0x00);
        });
        ui.refresh_all(Refresh::Full);
    }

    fn touch(&mut self, ui: &mut Ui, touches: &[Touch]) {
        let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        ui.paint(|canvas, _| {
            for t in touches {
                let to = (t.x, t.y);
                let from = self.pens[t.finger].unwrap_or(to);
                canvas.line(from, to, PEN, 0x00);
                self.pens[t.finger] = (t.phase != Phase::Up).then_some(to);
                left = left.min(from.0.min(to.0) - PEN);
                top = top.min(from.1.min(to.1) - PEN);
                right = right.max(from.0.max(to.0) + PEN + 1);
                bottom = bottom.max(from.1.max(to.1) + PEN + 1);
            }
        });
        let (w, h) = (ui.width() as i32, ui.height() as i32);
        let (left, top, right, bottom) = (left.clamp(0, w), top.clamp(0, h), right.clamp(0, w), bottom.clamp(0, h));
        if left < right && top < bottom {
            let region = Rect { top: top as u32, left: left as u32, width: (right - left) as u32, height: (bottom - top) as u32 };
            ui.refresh(region, Refresh::Fast);
        }
    }
}
