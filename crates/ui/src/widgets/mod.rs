//! The widgets apps build views from.

mod controls;
mod dialog;
mod icon;
mod icon_glyphs;
mod layout;
mod level;
mod sketchpad;

pub use self::controls::{
    Button, Checkbox, FitText, ListItem, PRESS_DELAY, Tail, Text, TextArea, TextInput, button, checkbox, fit_text, list_item, rich, tail, text, text_area, text_input,
};
pub use self::dialog::{Dialog, Modal, dialog, modal};
pub use self::icon::{AppTile, Icon, IconButton, app_tile, icon_button};
pub use self::layout::{
    Align, Corner, Expand, Flex, Grid, Page, Rule, SLOP, Scroll, Space, Track, column, corner, expand, grid, page, reveal, row, rule, scroll, space,
};
pub use self::level::{Meter, Slider, meter, slider};
pub use self::sketchpad::{Sketchpad, sketchpad};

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

into_element!(Any: Text, FitText, Space, Rule, Sketchpad, Checkbox<M>, Flex<M>, Expand<M>, Grid<M>, Scroll<M>, Modal<M>, Meter, Corner<M>, Tail);
/// What a widget holding a message to send needs of it.
pub trait Message: Clone + Send {}
impl<T: Clone + Send> Message for T {}

into_element!(Message: Button<M>, ListItem<M>, TextInput<M>, TextArea<M>, IconButton<M>, AppTile<M>, Slider<M>);
