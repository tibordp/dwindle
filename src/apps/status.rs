//! The status page: time, battery, USB, Wi-Fi, frontlight and CPU, then
//! the tail of the log. Looks again every half minute, and as soon as what
//! it shows changes.

use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{column, rule, text};
use tokio::sync::broadcast::error::RecvError;

use crate::{changes, net::{self, wifi}, power::{self, backlight}, sys::clock};

/// Changes tend to come in bursts (USB coming up is a link, an address
/// and a charger change); wait this long for the rest before looking.
const SETTLE: Duration = Duration::from_millis(300);
/// Log lines shown under the status.
const LOG_LINES: usize = 22;

struct Status;

#[derive(Default)]
struct Page {
    lines: Vec<String>,
    log: Vec<String>,
}

impl Page {
    fn read(&mut self) {
        self.lines = lines();
        self.log = crate::sys::log::recent(LOG_LINES)
            .into_iter()
            // "[   12.345] text" -> "12.345 text": the padding costs a fifth of the width.
            .map(|line| match line.strip_prefix('[').and_then(|l| l.split_once(']')) {
                Some((time, text)) => format!("{}{text}", time.trim()),
                None => line,
            })
            .collect();
    }
}

/// The next half minute, or a change, whichever comes first.
fn later() -> Task<()> {
    Task::future(async {
        // Lazy: the page needn't be right while nobody can see it, and
        // looking again is no reason to stay awake or keep the light up.
        let into = clock::now().rem_euclid(30) as u64;
        let half_minute = power::Timer::new("status").after(Duration::from_secs(30 - into));
        let mut changes = changes::subscribe();
        let change = async {
            loop {
                match changes.recv().await {
                    Ok(_) | Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => std::future::pending::<()>().await,
                }
            }
            tokio::time::sleep(SETTLE).await;
        };
        tokio::select! {
            _ = half_minute => {}
            () = change => {}
        }
    })
}

impl Component for Status {
    type State = Page;
    type Msg = ();
    type Out = ();

    fn mount(&self, page: &mut Page) -> Task<()> {
        page.read();
        later()
    }

    fn update(&self, page: &mut Page, _: ()) -> Update<(), ()> {
        page.read();
        Update::task(later())
    }

    fn view(&self, page: &Page) -> Element<()> {
        let log = TextStyle { grey: theme::DARK, ..TextStyle::new(FontClass::Mono, 26.0) };
        column(
            [text("dwindle").style(theme::title()).into()]
                .into_iter()
                .chain(page.lines.iter().map(|l| text(l.clone()).lines(1).into()))
                .chain([rule().strong().into()])
                .chain(page.log.iter().map(|l| text(l.clone()).style(log).lines(1).into())),
        )
        .spacing(theme::SPACE_XS)
        .padding(theme::SPACE_L)
        .into()
    }
}

pub fn root() -> Element<()> {
    component(Status)
}

fn lines() -> Vec<String> {
    let mut lines = Vec::new();
    let now = clock::Civil::from_unix(clock::now());
    lines.push(format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        now.year, now.month, now.day, now.hour, now.minute
    ));
    lines.push(match power::battery() {
        Ok(b) => format!("battery {}% {} {:.2} V", b.capacity, b.status.to_lowercase(), b.voltage_mv as f32 / 1000.0),
        Err(e) => format!("battery: {e}"),
    });
    let link = if net::usb_connected() { "connected" } else { "not connected" };
    lines.push(format!("usb {} {link}", net::KINDLE_IP));
    lines.push(format!("wifi {}", wifi::status()));
    if let Ok(usb) = power::usb_power() {
        lines.push(if usb { "on usb power".into() } else { "on battery".into() });
    }
    lines.push(format!("power {}", power::report().summary()));
    if let (Ok(level), Ok(max)) = (backlight::get(), backlight::max()) {
        lines.push(if level == 0 { "light off".into() } else { format!("light {level} / {max}") });
    }
    if let Ok(cpu) = power::cpufreq() {
        lines.push(format!("cpu {} {} MHz", cpu.governor, cpu.current_khz / 1000));
    }
    let up = clock::since_boot().as_secs();
    lines.push(format!("up {}h {:02}m", up / 3600, up / 60 % 60));
    lines
}
