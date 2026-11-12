//! The touchscreen (cyttsp4, multitouch protocol B) as finger events in
//! screen coordinates.
//!
//! When one of two fingers lifts, the controller often reports the other
//! one twice for a few dozen milliseconds: a new contact appears in the
//! freed slot, a pixel or two from it. A new contact that close to a
//! finger already down is taken as that finger, so it neither goes down
//! nor lifts on its own.
//!
//! At times it reports only one contact: a second finger landing as the
//! first lifts shows up as the first jumping there. A contact that was
//! nearly still and jumps far in one report is taken as one finger lifting
//! and another going down.

use std::io;

use crate::sys::input::{self, AbsInfo, Device};

/// The controller tracks up to ten fingers.
const SLOTS: usize = 10;
/// The setting its firmware calls grip suppression, which is on whenever it starts and which
/// Amazon's driver leaves alone. With it on, a moving finger is reported far less often, so a
/// line drawn with it comes out in long straight pieces.
const GRIP_SUPPRESSION: &str = "/sys/devices/platform/imx-i2c.1/i2c-1/1-0024/main_ttsp_core.cyttsp4_i2c_adapter/enable_grip_suppression";

/// Turns grip suppression off until the controller next starts.
pub fn stop_grip_suppression() -> io::Result<()> {
    std::fs::write(GRIP_SUPPRESSION, "0")
}
/// A new contact this close (in screen pixels) to a finger already down is
/// that finger: two real fingertips are never this close.
const SAME_FINGER: i32 = 40;
/// A jump this far in one report, from a contact that moved much less in
/// the one before, is another finger. Fingers move a few pixels a report.
const JUMP: i32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// One finger's change in one report. `finger` is stable from `Down` to
/// `Up`, and not reused soon after.
#[derive(Clone, Copy, Debug)]
pub struct Touch {
    pub phase: Phase,
    pub finger: usize,
    pub x: i32,
    pub y: i32,
}

/// How raw controller coordinates map to the screen.
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    pub x: AbsInfo,
    pub y: AbsInfo,
    pub width: u32,
    pub height: u32,
    /// Raw X runs along the screen's vertical axis.
    pub swap: bool,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Mapping {
    fn scale(value: i32, axis: &AbsInfo, size: u32, flip: bool) -> i32 {
        let span = (axis.maximum - axis.minimum).max(1) as i64;
        let pos = ((value - axis.minimum) as i64 * (size as i64 - 1) / span) as i32;
        let pos = pos.clamp(0, size as i32 - 1);
        if flip { size as i32 - 1 - pos } else { pos }
    }

    pub fn map(&self, raw_x: i32, raw_y: i32) -> (i32, i32) {
        if self.swap {
            (
                Self::scale(raw_y, &self.y, self.width, self.flip_x),
                Self::scale(raw_x, &self.x, self.height, self.flip_y),
            )
        } else {
            (
                Self::scale(raw_x, &self.x, self.width, self.flip_x),
                Self::scale(raw_y, &self.y, self.height, self.flip_y),
            )
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    active: bool,
    tracking_id: i32,
    x: i32,
    y: i32,
    changed: bool,
    /// The finger this contact is, while active.
    finger: usize,
    /// Where it was last reported, on screen.
    at: (i32, i32),
    /// How far it moved in the last report.
    step: i32,
}

pub struct Touchscreen {
    device: Device,
    pub mapping: Mapping,
    slots: [Slot; SLOTS],
    slot: usize,
    next_finger: usize,
}

impl Touchscreen {
    /// Opens the touchscreen for a `width` x `height` screen. The axes are
    /// swapped when the controller's longer axis is the screen's shorter
    /// one; flips have to be set by hand if the panel needs them.
    pub fn open(device: Device, width: u32, height: u32) -> io::Result<Touchscreen> {
        let x = device.abs_info(input::ABS_MT_POSITION_X)?;
        let y = device.abs_info(input::ABS_MT_POSITION_Y)?;
        let slot = device.abs_info(input::ABS_MT_SLOT)?.value.clamp(0, SLOTS as i32 - 1) as usize;
        let swap = (x.maximum - x.minimum > y.maximum - y.minimum) != (width > height);
        let mapping = Mapping { x, y, width, height, swap, flip_x: false, flip_y: false };
        Ok(Touchscreen { device, mapping, slots: [Slot { tracking_id: -1, ..Slot::default() }; SLOTS], slot, next_finger: 0 })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Blocks until the controller reports, and returns the fingers that
    /// went down, moved or lifted.
    pub fn read(&mut self) -> io::Result<Vec<Touch>> {
        let mut touches = Vec::new();
        for ev in self.device.read()? {
            match (ev.kind, ev.code) {
                (input::EV_ABS, input::ABS_MT_SLOT) => {
                    self.slot = (ev.value.max(0) as usize).min(SLOTS - 1);
                }
                (input::EV_ABS, input::ABS_MT_TRACKING_ID) => {
                    let slot = &mut self.slots[self.slot];
                    slot.tracking_id = ev.value;
                    slot.changed = true;
                }
                (input::EV_ABS, input::ABS_MT_POSITION_X) => {
                    let slot = &mut self.slots[self.slot];
                    slot.x = ev.value;
                    slot.changed = true;
                }
                (input::EV_ABS, input::ABS_MT_POSITION_Y) => {
                    let slot = &mut self.slots[self.slot];
                    slot.y = ev.value;
                    slot.changed = true;
                }
                (input::EV_SYN, input::SYN_REPORT) => self.report(&mut touches),
                _ => {}
            }
        }
        Ok(touches)
    }

    fn report(&mut self, touches: &mut Vec<Touch>) {
        let mapping = self.mapping;
        report(&mut self.slots, &mut self.next_finger, |x, y| mapping.map(x, y), touches);
    }
}

/// Turns the slots changed since the last report into finger events.
fn report(slots: &mut [Slot; SLOTS], next_finger: &mut usize, map: impl Fn(i32, i32) -> (i32, i32), touches: &mut Vec<Touch>) {
    for i in 0..SLOTS {
        if !slots[i].changed {
            continue;
        }
        let slot = slots[i];
        slots[i].changed = false;
        let (x, y) = map(slot.x, slot.y);
        let near = |o: &Slot| (o.at.0 - x).abs() < SAME_FINGER && (o.at.1 - y).abs() < SAME_FINGER;
        let (phase, finger) = match (slot.active, slot.tracking_id >= 0) {
            (false, true) => match slots.iter().enumerate().find(|&(j, o)| j != i && o.active && near(o)) {
                // A finger already down, reported again.
                Some((_, o)) => (None, o.finger),
                None => {
                    *next_finger = next_finger.wrapping_add(1);
                    (Some(Phase::Down), *next_finger)
                }
            },
            (true, true) => {
                let step = (x - slot.at.0).abs().max((y - slot.at.1).abs());
                slots[i].step = step;
                if step > JUMP && step > 4 * slot.step {
                    // One finger lifted where it was, another went down.
                    touches.push(Touch { phase: Phase::Up, finger: slot.finger, x: slot.at.0, y: slot.at.1 });
                    *next_finger = next_finger.wrapping_add(1);
                    slots[i].step = 0;
                    (Some(Phase::Down), *next_finger)
                } else {
                    (Some(Phase::Move), slot.finger)
                }
            }
            // It lifts once none of its contacts is left.
            (true, false) => {
                let more = slots.iter().enumerate().any(|(j, o)| j != i && o.active && o.finger == slot.finger);
                (if more { None } else { Some(Phase::Up) }, slot.finger)
            }
            (false, false) => continue,
        };
        let s = &mut slots[i];
        if !s.active {
            s.step = 0;
        }
        s.active = s.tracking_id >= 0;
        s.finger = finger;
        s.at = (x, y);
        if let Some(phase) = phase {
            touches.push(Touch { phase, finger, x, y });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(slots: &mut [Slot; SLOTS], next: &mut usize, changes: &[(usize, i32, i32, i32)]) -> Vec<(Phase, usize, i32)> {
        for &(i, id, x, y) in changes {
            slots[i] = Slot { tracking_id: id, x, y, changed: true, ..slots[i] };
        }
        let mut out = Vec::new();
        report(slots, next, |x, y| (x, y), &mut out);
        out.into_iter().map(|t| (t.phase, t.finger, t.x)).collect()
    }

    #[test]
    fn a_finger_reported_twice_as_another_lifts_types_once() {
        let mut slots = [Slot { tracking_id: -1, ..Slot::default() }; SLOTS];
        let mut n = 0;
        use Phase::*;
        // As the controller reported it: a down, then b, then a lifts and
        // b shows up again in a's slot, then lifts from both.
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 84, 1165)]), [(Down, 1, 84)]);
        assert_eq!(feed(&mut slots, &mut n, &[(1, 1, 646, 1301)]), [(Down, 2, 646)]);
        assert_eq!(feed(&mut slots, &mut n, &[(0, -1, 89, 1167)]), [(Up, 1, 89)]);
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 646, 1299)]), []);
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 648, 1300)]), [(Move, 2, 648)]);
        assert_eq!(feed(&mut slots, &mut n, &[(1, -1, 646, 1299)]), []);
        assert_eq!(feed(&mut slots, &mut n, &[(0, -1, 651, 1302)]), [(Up, 2, 651)]);
        // A new finger in a slot that was the other one's is new.
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 87, 1181)]), [(Down, 3, 87)]);
    }

    #[test]
    fn a_contact_jumping_far_is_one_finger_lifting_and_another_landing() {
        let mut slots = [Slot { tracking_id: -1, ..Slot::default() }; SLOTS];
        let mut n = 0;
        use Phase::*;
        // As the controller reported it: no second contact, the first
        // jumps to where the next finger landed.
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 867, 1286)]), [(Down, 1, 867)]);
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 272, 1069)]), [(Up, 1, 867), (Down, 2, 272)]);
        assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 273, 1069)]), [(Move, 2, 273)]);
        assert_eq!(feed(&mut slots, &mut n, &[(0, -1, 275, 1069)]), [(Up, 2, 275)]);
        // A fast drag picks up speed on the way: one finger throughout.
        feed(&mut slots, &mut n, &[(0, 0, 500, 1000)]);
        for (i, y) in [970, 900, 780, 620, 450].into_iter().enumerate() {
            assert_eq!(feed(&mut slots, &mut n, &[(0, 0, 500, y)]), [(Move, 3, 500)], "step {i}");
        }
    }
}
