//! The widgets apps build views from.

mod controls;
mod layout;

pub use self::controls::{
    Button, Checkbox, ListItem, PRESS_DELAY, Text, TextInput, button, checkbox, list_item, rich, text, text_input,
};
pub use self::layout::{Align, Expand, Flex, Grid, SLOP, Scroll, Space, Track, column, expand, grid, reveal, row, scroll, space};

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

into_element!(Any: Text, Space, Checkbox<M>, Flex<M>, Expand<M>, Grid<M>, Scroll<M>);
into_element!(Clone: Button<M>, ListItem<M>, TextInput<M>);
