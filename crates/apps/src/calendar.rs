//! A month at a time, weeks starting on Monday, with today marked. It stays up
//! while the system sleeps, as this month without the controls, and wakes the system
//! at midnight to move the mark.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::surface::Painter;
use dwindle_ui::text::{Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Constraints, Element, LayoutCx, PaintCx, Size, Tree, Widget};
use dwindle_ui::widgets::{Align, Icon, button, column, expand, icon_button, row, space, text, turns};

use tokio::sync::broadcast::error::RecvError;

use dwindle_api::changes::{self, Change};
use dwindle_api::clock::{self, Civil};
use dwindle_api::power::{self, Wake};
use dwindle_api::system;

use dwindle_api::system::Request;

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const ROW: i32 = 150;
const LABELS: i32 = 80;
/// Midnight may come this late, to share a wake with anything else.
const MIDNIGHT_SLACK: Duration = Duration::from_secs(60);

struct Calendar;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Month {
    year: i32,
    month: u32,
}

impl Month {
    fn next(self) -> Month {
        if self.month == 12 { Month { year: self.year + 1, month: 1 } } else { Month { month: self.month + 1, ..self } }
    }

    fn previous(self) -> Month {
        if self.month == 1 { Month { year: self.year - 1, month: 12 } } else { Month { month: self.month - 1, ..self } }
    }

    /// How many days of the first week come before the 1st.
    fn leading_blanks(self) -> i32 {
        let first = Civil { year: self.year, month: self.month, day: 1, hour: 0, minute: 0, second: 0 };
        (first.weekday_number() as i32 + 6) % 7
    }

    fn title(self) -> String {
        let first = Civil { year: self.year, month: self.month, day: 1, hour: 0, minute: 0, second: 0 };
        format!("{} {}", first.month_name(), self.year)
    }
}

fn today() -> Civil {
    clock::local(clock::now()).civil
}

fn this_month() -> Month {
    let now = today();
    Month { year: now.year, month: now.month }
}

struct State {
    shown: Month,
    today: Civil,
    /// Just the month, with no controls.
    asleep: bool,
}

impl Default for State {
    fn default() -> State {
        State { shown: this_month(), today: today(), asleep: false }
    }
}

#[derive(Clone)]
enum Msg {
    Previous,
    Next,
    Today,
    /// The day may have changed, and this keeps the system up to show it.
    Midnight(Arc<Wake>),
    /// The clock or the time zone changed.
    ClockChanged,
    Shown,
}

/// How long until the next midnight here. Daylight saving can put that an hour off,
/// which is put right when it fires.
fn until_midnight(now: Civil) -> Duration {
    let elapsed = now.hour * 3600 + now.minute * 60 + now.second;
    Duration::from_secs(u64::from(86_400 - elapsed))
}

fn at_midnight() -> Task<Msg> {
    Task::future(async {
        let timer = power::Timer::new("calendar").wakes().within(MIDNIGHT_SLACK);
        let midnight = timer.after(until_midnight(today()));
        let mut notices = changes::subscribe();
        let clock_changed = async {
            loop {
                match notices.recv().await {
                    Ok(Change::Time | Change::Settings) | Err(RecvError::Lagged(_)) => break,
                    Ok(_) => {}
                    Err(RecvError::Closed) => std::future::pending::<()>().await,
                }
            }
        };
        tokio::select! {
            wake = midnight => Msg::Midnight(Arc::new(wake)),
            () = clock_changed => Msg::ClockChanged,
        }
    })
}

impl Component for Calendar {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, _: &mut State) -> Task<Msg> {
        at_midnight()
    }

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Sleeping => {
                state.asleep = true;
                state.today = today();
                state.shown = this_month();
            }
            Phase::Waking => {
                state.asleep = false;
                state.today = today();
            }
            Phase::Shown => state.today = today(),
            _ => {}
        }
        Update::none()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        state.today = today();
        match msg {
            Msg::Previous => state.shown = state.shown.previous(),
            Msg::Next => state.shown = state.shown.next(),
            Msg::Today => state.shown = this_month(),
            Msg::ClockChanged => return Update::task(at_midnight()),
            Msg::Shown => {}
            Msg::Midnight(wake) => {
                if state.asleep {
                    state.shown = this_month();
                }
                let shown = Task::future(async move {
                    if let Err(e) = system::show_asleep().await {
                        dwindle_api::log!("calendar: {e}");
                    }
                    drop(wake);
                    Msg::Shown
                });
                return Update::task(Task::batch([shown, at_midnight()]));
            }
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let current = state.shown == Month { year: state.today.year, month: state.today.month };
        let today = current.then_some(state.today.day);
        let title = expand(row([expand(space(0, 0)).into(), text(state.shown.title()).style(theme::title()).into(), expand(space(0, 0)).into()]));
        let header = if state.asleep {
            row([title.into()])
        } else {
            row([icon_button(Icon::Back).previous().on_press(Msg::Previous).into(), title.into(), icon_button(Icon::Forward).on_press(Msg::Next).into()])
        };
        let mut parts: Vec<Element<Msg>> = vec![header.into(), Element::new(Grid { month: state.shown, today })];
        if !current && !state.asleep {
            parts.push(row([button("Today").on_press(Msg::Today).into()]).align(Align::Center).into());
        }
        // The page buttons turn the month too.
        turns(column(parts).spacing(theme::SPACE_L).padding(theme::SPACE_M), Msg::Previous, Msg::Next).into()
    }
}

/// The days of a month.
struct Grid {
    month: Month,
    today: Option<u32>,
}

impl<M: 'static> Widget<M> for Grid {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(())
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        c.constrain(Size::new(c.max.w, LABELS + 6 * ROW))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let width = tree.size.w;
        let column_at = |i: i32| i * width / 7;
        let mut centred = |p: &mut Painter, label: &str, cell: Rect, style: TextStyle| {
            let layout = cx.fonts.layout(&[Span::new(label, style)], None, Some(1));
            cx.fonts.draw(p, &layout, Point::new(cell.x + (cell.w - layout.width()) / 2, cell.y + (cell.h - layout.height()) / 2));
        };
        for (i, day) in DAYS.iter().enumerate() {
            let i = i as i32;
            let cell = Rect::new(column_at(i), 0, column_at(i + 1) - column_at(i), LABELS);
            centred(p, day, cell, TextStyle { grey: theme::DARK, ..theme::small() });
        }
        p.fill_rect(Rect::new(0, LABELS - theme::HAIRLINE, width, theme::HAIRLINE), theme::LIGHT);
        let blanks = self.month.leading_blanks();
        for day in 1..=clock::days_in_month(self.month.year, self.month.month) {
            let at = blanks + day as i32 - 1;
            let (col, line) = (at % 7, at / 7);
            let cell = Rect::new(column_at(col), LABELS + line * ROW, column_at(col + 1) - column_at(col), ROW);
            let mut style = theme::body();
            if self.today == Some(day) {
                let side = (ROW - 2 * theme::SPACE_M).min(cell.w - theme::SPACE_S);
                let mark = Rect::new(cell.x + (cell.w - side) / 2, cell.y + (cell.h - side) / 2, side, side);
                p.fill_rounded(mark, theme::RADIUS, theme::INK);
                style = TextStyle { grey: theme::PAPER, ..style.bold() };
            }
            centred(p, &day.to_string(), cell, style);
        }
    }
}

pub fn root() -> Element<Request> {
    component(Calendar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midnight_is_as_far_off_as_the_day_has_left() {
        let at = |hour, minute, second| Civil { year: 2026, month: 11, day: 2, hour, minute, second };
        assert_eq!(until_midnight(at(23, 59, 30)), Duration::from_secs(30));
        assert_eq!(until_midnight(at(0, 0, 0)), Duration::from_secs(86_400));
    }

    #[test]
    fn months_wrap_around_the_year() {
        let december = Month { year: 2026, month: 12 };
        assert_eq!(december.next().year, 2027);
        assert_eq!(december.next().month, 1);
        assert_eq!(december.next().previous().month, 12);
    }

    #[test]
    fn the_first_week_starts_on_monday() {
        // November 2026 starts on a Sunday, and June 2026 on a Monday.
        assert_eq!(Month { year: 2026, month: 11 }.leading_blanks(), 6);
        assert_eq!(Month { year: 2026, month: 6 }.leading_blanks(), 0);
    }
}
