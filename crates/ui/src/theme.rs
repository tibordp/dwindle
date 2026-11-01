//! The look: grey tokens, sizes and borders. Widgets use these, never raw
//! values, so the whole system looks the same and changes in one place.

use crate::surface::Grey;
use crate::text::{FontClass, TextStyle};

/// Text, borders, filled buttons.
pub const INK: Grey = 0x00;
/// Strong secondary marks; rarely.
pub const DARK: Grey = 0x44;
/// Disabled text and borders, placeholders, hints.
pub const MID: Grey = 0x88;
/// Separators, quiet backgrounds.
pub const LIGHT: Grey = 0xcc;
/// Backgrounds.
pub const PAPER: Grey = 0xff;

/// Spacing, in pixels at 300 ppi.
pub const SPACE_XS: i32 = 8;
pub const SPACE_S: i32 = 16;
pub const SPACE_M: i32 = 24;
pub const SPACE_L: i32 = 48;

/// The smallest a touch target is drawn or hit: about 7 mm.
pub const TOUCH: i32 = 80;
/// The height of a list row: about 8 mm.
pub const ROW: i32 = 96;

/// Borders: hairlines and separators, controls, and the focus ring.
pub const HAIRLINE: i32 = 2;
pub const BORDER: i32 = 3;
pub const FOCUS: i32 = 6;

/// The corner radius, everywhere.
pub const RADIUS: i32 = 12;

/// Type sizes, in pixels per em.
pub const SMALL: f32 = 32.0;
pub const BODY: f32 = 42.0;
pub const LARGE: f32 = 50.0;
pub const TITLE: f32 = 66.0;

pub const fn body() -> TextStyle {
    TextStyle::new(FontClass::Sans, BODY)
}

pub const fn title() -> TextStyle {
    TextStyle::new(FontClass::Sans, TITLE).bold()
}

pub const fn small() -> TextStyle {
    TextStyle::new(FontClass::Sans, SMALL)
}
