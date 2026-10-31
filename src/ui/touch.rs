//! The touchscreen (cyttsp4, multitouch protocol B) as finger events in
//! screen coordinates.

use std::io;

use crate::sys::input::{self, AbsInfo, Device};

/// The controller tracks up to ten fingers.
const SLOTS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

/// One finger's change in one report. `finger` is the slot the controller
/// tracks it in, stable from `Down` to `Up`.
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
}

pub struct Touchscreen {
    device: Device,
    pub mapping: Mapping,
    slots: [Slot; SLOTS],
    slot: usize,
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
        Ok(Touchscreen { device, mapping, slots: [Slot { tracking_id: -1, ..Slot::default() }; SLOTS], slot })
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
        for (finger, slot) in self.slots.iter_mut().enumerate() {
            if !slot.changed {
                continue;
            }
            slot.changed = false;
            let (x, y) = self.mapping.map(slot.x, slot.y);
            let phase = match (slot.active, slot.tracking_id >= 0) {
                (false, true) => Phase::Down,
                (true, true) => Phase::Move,
                (true, false) => Phase::Up,
                (false, false) => continue,
            };
            slot.active = slot.tracking_id >= 0;
            touches.push(Touch { phase, finger, x, y });
        }
    }
}
