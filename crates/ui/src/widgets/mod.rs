//! The widgets apps build views from.

mod chart;
mod context_menu;
mod controls;
pub(crate) use self::controls::focus_inside;
mod dialog;
mod facts;
mod icon;
mod icon_glyphs;
mod image;
pub(crate) mod layout;
mod level;
mod linked;
mod picture;
mod select;
mod sketchpad;
mod tabs;
mod trackpad;
mod tray;
mod turns;

pub use self::chart::{Chart, chart};
pub use self::context_menu::{ContextMenu, context_menu, is_context_menu, on_long_press};
pub(crate) use self::select::LONG_PRESS;
pub use self::controls::{
    Button, Checkbox, FitText, ListItem, PRESS_DELAY, Tail, Text, TextArea, TextInput, button, checkbox, fit_text, list_item, rich, tail, text, text_area, text_input,
};
pub use self::dialog::{Dialog, Modal, dialog, modal};
pub use self::facts::{Facts, facts};
pub use self::icon::{AppTile, Icon, IconButton, ChessPiece, IconView, app_tile, icon, icon_button};
pub use self::image::{ImageView, image_view};
pub use self::layout::{
    Align, Card, Corner, Expand, Flex, Grid, Page, Panel, Rule, SLOP, Scroll, Space, Track, card, column, corner, expand, grid, is_scroll, page, panel, reveal, row, rule, scroll, space,
};
pub use self::level::{Meter, ProgressBar, Slider, meter, progress_bar, slider};
pub use self::linked::{Linked, Piece, linked};
pub use self::picture::{Picture, PictureGesture, Touches, picture};
pub use self::sketchpad::{Sketchpad, sketchpad};
pub use self::tabs::{Tabs, tabs};
pub use self::trackpad::{Gesture, PadButton, Trackpad, trackpad};
pub use self::tray::{Tray, tray};
pub use self::turns::{Turns, is_turns, turns};

use crate::widget::Element;

macro_rules! into_element {
    ($bound:path: $($t:ty),*) => {$(
        impl<M: $bound + 'static> From<$t> for Element<M> {
            fn from(w: $t) -> Element<M> {
                Element::new(w)
            }
        }
    )*};
}

/// Bounds nothing: for widgets that work with any message.
pub trait Any {}
impl<T> Any for T {}

into_element!(Any: Text, FitText, Space, Rule, Sketchpad, Chart, IconView, ImageView, Checkbox<M>, Flex<M>, Expand<M>, Grid<M>, Scroll<M>, Modal<M>, Meter, Corner<M>, Panel<M>, Card<M>, Trackpad<M>, Tail, Facts<M>);
/// The bounds a widget holding a message to send needs of it.
pub trait Message: Clone + Send {}
impl<T: Clone + Send> Message for T {}

into_element!(Message: Tray<M>, Turns<M>, ContextMenu<M>, Button<M>, ListItem<M>, TextInput<M>, TextArea<M>, IconButton<M>, AppTile<M>, Slider<M>, ProgressBar<M>, Tabs<M>, Linked<M>);
