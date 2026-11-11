//! Minesweeper: to be written.

use dwindle_api::system::Request;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::text;

pub fn root() -> Element<Request> {
    text("Minesweeper").into()
}
