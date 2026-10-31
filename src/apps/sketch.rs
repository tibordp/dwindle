//! A blank page that fingers draw on, up to ten at once.

use crate::ui::display::Rect;
use crate::ui::touch::{Phase, Touch};
use crate::ui::{Event, Handle, Refresh};

const MARGIN: i32 = 64;
const HINT_PX: u32 = 40;
/// Half the width of a stroke.
const PEN: i32 = 4;

/// Where each finger was at its last report, while it is down.
type Pens = [Option<(i32, i32)>; 10];

type Segment = ((i32, i32), (i32, i32));

pub async fn run(mut ui: Handle) {
    let mut pens: Pens = [None; 10];
    while let Some(event) = ui.next().await {
        match event {
            Event::Shown => {
                pens = [None; 10];
                ui.draw(|frame| {
                    frame.paint(|canvas, font| {
                        canvas.fill(Rect { top: 0, left: 0, width: canvas.width, height: canvas.height }, 0xFF);
                        let y = MARGIN + font.ascent(HINT_PX);
                        font.draw(canvas, MARGIN, y, "draw with your fingers", HINT_PX, 0x00);
                    });
                    frame.refresh_all(Refresh::Full);
                })
                .await;
            }
            Event::Hidden => pens = [None; 10],
            Event::Touch(touches) => {
                let segments = strokes(&mut pens, &touches);
                ui.draw(move |frame| {
                    frame.paint(|canvas, _| {
                        for &(from, to) in &segments {
                            canvas.line(from, to, PEN, 0x00);
                        }
                    });
                    if let Some(region) = bounds(&segments, frame.width(), frame.height()) {
                        frame.refresh(region, Refresh::Fast);
                    }
                })
                .await;
            }
            // The banner put back what it covered; the drawing is intact.
            Event::Resumed => {}
        }
    }
}

/// The line each touch adds, from where its finger was (or a dot where it
/// lands), keeping track of the fingers in `pens`.
fn strokes(pens: &mut Pens, touches: &[Touch]) -> Vec<Segment> {
    touches
        .iter()
        .filter(|t| t.finger < 10)
        .map(|t| {
            let to = (t.x, t.y);
            let from = pens[t.finger].unwrap_or(to);
            pens[t.finger] = (t.phase != Phase::Up).then_some(to);
            (from, to)
        })
        .collect()
}

/// The screen area the segments' strokes cover, clipped to the screen.
fn bounds(segments: &[Segment], width: u32, height: u32) -> Option<Rect> {
    let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for &(from, to) in segments {
        left = left.min(from.0.min(to.0) - PEN);
        top = top.min(from.1.min(to.1) - PEN);
        right = right.max(from.0.max(to.0) + PEN + 1);
        bottom = bottom.max(from.1.max(to.1) + PEN + 1);
    }
    let (w, h) = (width as i32, height as i32);
    let (left, top, right, bottom) = (left.clamp(0, w), top.clamp(0, h), right.clamp(0, w), bottom.clamp(0, h));
    (left < right && top < bottom)
        .then(|| Rect { top: top as u32, left: left as u32, width: (right - left) as u32, height: (bottom - top) as u32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(finger: usize, x: i32, y: i32, phase: Phase) -> Touch {
        Touch { finger, x, y, phase }
    }

    #[test]
    fn fingers_draw_from_where_they_were() {
        let mut pens: Pens = [None; 10];
        let down = strokes(&mut pens, &[touch(0, 10, 10, Phase::Down), touch(3, 50, 50, Phase::Down)]);
        assert_eq!(down, [((10, 10), (10, 10)), ((50, 50), (50, 50))]);
        let moved = strokes(&mut pens, &[touch(0, 20, 15, Phase::Move)]);
        assert_eq!(moved, [((10, 10), (20, 15))]);
        let up = strokes(&mut pens, &[touch(0, 25, 15, Phase::Up)]);
        assert_eq!(up, [((20, 15), (25, 15))]);
        assert_eq!(pens[0], None);
        assert_eq!(pens[3], Some((50, 50)));
        // Lifted, the next touch starts fresh.
        assert_eq!(strokes(&mut pens, &[touch(0, 90, 90, Phase::Down)]), [((90, 90), (90, 90))]);
    }

    #[test]
    fn bounds_cover_the_pen_and_clip() {
        let r = bounds(&[((10, 10), (20, 15))], 100, 100).unwrap();
        assert_eq!((r.left, r.top, r.width, r.height), (6, 6, 19, 14));
        let r = bounds(&[((0, 0), (0, 0))], 100, 100).unwrap();
        assert_eq!((r.left, r.top, r.width, r.height), (0, 0, 5, 5));
        assert!(bounds(&[], 100, 100).is_none());
    }
}
