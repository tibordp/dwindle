//! Turns text into a QR code, as big as the screen allows. It starts off with how to
//! reach this device. While the system sleeps it stays up, as just the code.

use std::any::Any;
use std::sync::Arc;

use dwindle_ui::component::{Component, Phase, Update, component};
use dwindle_ui::geom::Rect;
use dwindle_ui::surface::Painter;
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, LayoutCx, PaintCx, Size, Tree, Widget};
use dwindle_ui::widgets::{button, column, expand, row, space, text, text_input};
use qrcodegen::{QrCode, QrCodeEcc};

use dwindle_api::system::Request;

/// Modules of blank paper the standard asks for around the code.
const QUIET: i32 = 4;

struct Qr;

struct State {
    typed: String,
    code: Option<Code>,
    /// Just the code, with no controls.
    asleep: bool,
}

impl Default for State {
    fn default() -> State {
        let typed = format!("ssh root@{}.local", dwindle_api::system::hostname());
        let code = encode(&typed);
        State { typed, code, asleep: false }
    }
}

#[derive(Clone)]
enum Msg {
    Typed(String),
    Show,
}

/// A code's modules, row by row, black where true.
#[derive(Clone)]
struct Code {
    side: i32,
    modules: Arc<Vec<bool>>,
}

/// Nothing if it's too long to fit in a code.
fn encode(text: &str) -> Option<Code> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let side = code.size();
    let modules = (0..side).flat_map(|y| (0..side).map(move |x| (x, y))).map(|(x, y)| code.get_module(x, y)).collect();
    Some(Code { side, modules: Arc::new(modules) })
}

impl Component for Qr {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Sleeping => state.asleep = true,
            Phase::Waking => state.asleep = false,
            _ => {}
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Typed(typed) => state.typed = typed,
            Msg::Show => state.code = encode(&state.typed),
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let shown: Element<Msg> = match &state.code {
            Some(code) => Element::new(code.clone()),
            None => text("Too long for a QR code.").into(),
        };
        if state.asleep {
            return column([expand(space(0, 0)).into(), shown, expand(space(0, 0)).into()]).padding(theme::SPACE_M).into();
        }
        column([
            row([
                expand(text_input(&state.typed).placeholder("Text or a link").on_change(Msg::Typed).on_submit(Msg::Show)).into(),
                button("Show").on_press(Msg::Show).into(),
            ])
            .spacing(theme::SPACE_S)
            .into(),
            shown,
        ])
        .spacing(theme::SPACE_L)
        .padding(theme::SPACE_M)
        .into()
    }
}

impl<M: 'static> Widget<M> for Code {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(())
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.max.w, c.max.w))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        // A whole number of pixels per module, for crisp edges.
        let scale = tree.size.w / (self.side + 2 * QUIET);
        let origin = (tree.size.w - scale * self.side) / 2;
        for y in 0..self.side {
            for x in 0..self.side {
                if self.modules[(y * self.side + x) as usize] {
                    p.fill_rect(Rect::new(origin + x * scale, origin + y * scale, scale, scale), theme::INK);
                }
            }
        }
        // Black on white in dark mode too, quiet zone and all: not every scanner reads a code
        // the other way round.
        if cx.inverted {
            p.invert_rect(Rect::new(0, 0, tree.size.w, tree.size.h));
        }
    }
}

pub fn root() -> Element<Request> {
    component(Qr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_has_its_finder_pattern_and_too_much_text_makes_none() {
        let code = encode("ssh root@dwindle.local").unwrap();
        assert_eq!(code.modules.len() as i32, code.side * code.side);
        assert!(code.modules[0], "the top left corner of a finder pattern is black");
        assert!(encode(&"x".repeat(5000)).is_none());
    }
}
