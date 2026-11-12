//! A calculator: the input is shown as an expression, and `=` works it out with
//! the usual precedence.

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Icon, Track, button, column, expand, fit_text, grid, icon_button, space};

use dwindle_api::system::Request;

const KEYS: [&str; 20] = ["C", "(", ")", "DEL", "7", "8", "9", "÷", "4", "5", "6", "×", "1", "2", "3", "−", "0", ".", "=", "+"];
const KEY_HEIGHT: i32 = 170;
/// The line being typed, or the answer, as big as fits, and down to here.
const LARGEST: f32 = 150.0;
const SMALLEST: f32 = 48.0;

struct Calculator;

#[derive(Default)]
struct State {
    expression: String,
    /// The result of `=`, until the next key.
    result: Option<Result<String, &'static str>>,
}

fn is_operator(c: char) -> bool {
    matches!(c, '+' | '−' | '×' | '÷')
}

impl State {
    fn press(&mut self, key: &str) {
        let shown = self.result.take();
        match key {
            "C" => self.expression.clear(),
            "DEL" => {
                self.expression.pop();
            }
            "=" => self.result = Some(evaluate(&self.expression).map(format_number)),
            _ => {
                // After a result, an operator carries on from it and anything else
                // starts afresh.
                if let Some(shown) = shown {
                    self.expression = match shown {
                        Ok(value) if key.chars().next().is_some_and(is_operator) => value,
                        _ => String::new(),
                    };
                }
                self.expression.push_str(key);
            }
        }
    }
}

/// Works out an expression of the four operations, brackets and unary minus.
fn evaluate(expression: &str) -> Result<f64, &'static str> {
    let chars: Vec<char> = expression.chars().collect();
    let mut parser = Parser { chars: &chars, at: 0 };
    let value = parser.sum()?;
    if parser.at != chars.len() {
        return Err("Can't read that");
    }
    if !value.is_finite() {
        return Err("Too big");
    }
    Ok(value)
}

struct Parser<'a> {
    chars: &'a [char],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn sum(&mut self) -> Result<f64, &'static str> {
        let mut value = self.product()?;
        while let Some(op @ ('+' | '−')) = self.peek() {
            self.at += 1;
            let right = self.product()?;
            value = if op == '+' { value + right } else { value - right };
        }
        Ok(value)
    }

    fn product(&mut self) -> Result<f64, &'static str> {
        let mut value = self.factor()?;
        while let Some(op @ ('×' | '÷')) = self.peek() {
            self.at += 1;
            let right = self.factor()?;
            if op == '÷' && right == 0.0 {
                return Err("Can't divide by zero");
            }
            value = if op == '×' { value * right } else { value / right };
        }
        Ok(value)
    }

    fn factor(&mut self) -> Result<f64, &'static str> {
        match self.peek() {
            Some('−') => {
                self.at += 1;
                Ok(-self.factor()?)
            }
            Some('(') => {
                self.at += 1;
                let value = self.sum()?;
                if self.peek() != Some(')') {
                    return Err("Missing a bracket");
                }
                self.at += 1;
                Ok(value)
            }
            _ => self.number(),
        }
    }

    fn number(&mut self) -> Result<f64, &'static str> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
            self.at += 1;
        }
        let digits: String = self.chars[start..self.at].iter().collect();
        digits.parse().map_err(|_| "Can't read that")
    }
}

/// As few digits as it takes, up to the digits a double can be trusted with.
fn format_number(value: f64) -> String {
    let size = value.abs();
    if size != 0.0 && !(1e-6..1e12).contains(&size) {
        return format!("{value:.6e}");
    }
    let places = (11 - size.max(1.0).log10().floor() as i32).max(0) as usize;
    let text = format!("{value:.places$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    if text == "-0" { "0".to_owned() } else { text.replace('-', "−") }
}

impl Component for Calculator {
    type State = State;
    type Msg = &'static str;
    type Out = Request;

    fn update(&self, state: &mut State, key: &'static str) -> Update<&'static str, Request> {
        state.press(key);
        Update::none()
    }

    fn view(&self, state: &State) -> Element<&'static str> {
        // The answer takes the big line, with its expression above; until then, the
        // expression being typed has it.
        let (above, big) = match &state.result {
            Some(Ok(value)) => (state.expression.as_str(), value.as_str()),
            Some(Err(why)) => (state.expression.as_str(), *why),
            None => ("", state.expression.as_str()),
        };
        let keys = KEYS.iter().map(|&key| {
            let icon = match key {
                "÷" => Icon::Divide,
                "×" => Icon::Times,
                "−" => Icon::Minus,
                "+" => Icon::Plus,
                "=" => Icon::Equals,
                "DEL" => Icon::Backspace,
                _ => return button(key).on_press(key).tall(KEY_HEIGHT).into(),
            };
            icon_button(icon).on_press(key).tall(KEY_HEIGHT).lit(key == "=").into()
        });
        column([
            expand(space(0, 0)).into(),
            fit_text(above, theme::LARGE, SMALLEST.min(theme::LARGE)).selectable().into(),
            fit_text(big, LARGEST, SMALLEST).selectable().into(),
            grid([Track::Fr(1); 4], keys).spacing(theme::SPACE_S).into(),
        ])
        .spacing(theme::SPACE_M)
        .padding(theme::SPACE_M)
        .into()
    }
}

pub fn root() -> Element<Request> {
    component(Calculator)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(s: &str) -> Result<String, &'static str> {
        evaluate(s).map(format_number)
    }

    #[test]
    fn it_works_things_out_in_the_right_order() {
        assert_eq!(value("1+2×3").unwrap(), "7");
        assert_eq!(value("(1+2)×3").unwrap(), "9");
        assert_eq!(value("10−2−3").unwrap(), "5");
        assert_eq!(value("−4+1").unwrap(), "−3");
        assert_eq!(value("2×−3").unwrap(), "−6");
        assert_eq!(value("7÷2").unwrap(), "3.5");
    }

    #[test]
    fn answers_are_tidy() {
        assert_eq!(value("0.1+0.2").unwrap(), "0.3");
        assert_eq!(value("1÷3").unwrap(), "0.33333333333");
        assert_eq!(value("1000000×1000000").unwrap(), "1.000000e12");
        assert_eq!(value("0×−1").unwrap(), "0");
    }

    #[test]
    fn what_cant_be_worked_out_says_so() {
        assert!(value("1÷0").is_err());
        assert!(value("(1+2").is_err());
        assert!(value("1+").is_err());
        assert!(value("1.2.3").is_err());
        assert!(value("").is_err());
    }

    #[test]
    fn after_an_answer_an_operator_carries_on_and_a_digit_starts_afresh() {
        let mut s = State::default();
        for key in ["2", "+", "3", "="] {
            s.press(key);
        }
        assert_eq!(s.result, Some(Ok("5".to_owned())));
        s.press("×");
        assert_eq!(s.expression, "5×");
        s.press("2");
        s.press("=");
        s.press("9");
        assert_eq!(s.expression, "9");
    }
}
