//! A page that fingers draw on, up to ten at once, all the way to its edges.
//! A toolbar in the corner picks a pen or the eraser and starts again. It goes
//! away while the system sleeps, which leaves just the drawing on the panel,
//! like a picture in a frame.

use dwindle_ui::component::{Component, Phase, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Icon, corner, icon_button, row, sketchpad, space};

use crate::ui::Request;

/// The pens' widths, in pixels.
const PENS: [i32; 3] = [4, 8, 18];
const ERASER: i32 = 48;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Pen(i32),
    Eraser,
}

struct Sketch;

struct Page {
    /// How many times it has been cleared: a new count is a new sketchpad.
    cleared: u32,
    tool: Tool,
    sleeping: bool,
}

impl Default for Page {
    fn default() -> Page {
        Page { cleared: 0, tool: Tool::Pen(PENS[1]), sleeping: false }
    }
}

#[derive(Clone)]
enum Msg {
    Tool(Tool),
    Clear,
}

impl Component for Sketch {
    type State = Page;
    type Msg = Msg;
    type Out = Request;

    fn phase(&self, page: &mut Page, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Sleeping => page.sleeping = true,
            Phase::Waking => page.sleeping = false,
            Phase::Shown | Phase::Hidden => {}
        }
        Update::none()
    }

    fn update(&self, page: &mut Page, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Tool(tool) => page.tool = tool,
            Msg::Clear => page.cleared += 1,
        }
        Update::none()
    }

    fn view(&self, page: &Page) -> Element<Msg> {
        let pad = match page.tool {
            Tool::Pen(width) => sketchpad().pen(width),
            Tool::Eraser => sketchpad().eraser(ERASER),
        };
        let pad = Element::from(pad).key(page.cleared);
        if page.sleeping {
            return corner(pad, space(0, 0)).into();
        }
        let choose = |icon, tool| icon_button(icon).small().lit(page.tool == tool).on_press(Msg::Tool(tool)).into();
        let tools = PENS
            .iter()
            .map(|&width| choose(Icon::Pen(width), Tool::Pen(width)))
            .chain([choose(Icon::Eraser, Tool::Eraser), icon_button(Icon::Trash).small().on_press(Msg::Clear).into()]);
        corner(pad, row(tools).spacing(theme::SPACE_S)).into()
    }
}

pub fn root() -> Element<Request> {
    component(Sketch)
}
