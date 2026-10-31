//! The status page: time, battery, USB, frontlight and CPU, then the tail
//! of the log. Redraws at the top of every minute.

use std::time::Duration;

use crate::display::{Canvas, Rect};
use crate::text::Font;
use crate::ui::{App, Refresh, Ui};
use crate::{backlight, clock, log, net, power, wifi};

const MARGIN: i32 = 64;
const TITLE_PX: u32 = 96;
const BODY_PX: u32 = 40;
const LOG_PX: u32 = 26;

#[derive(Default)]
pub struct Status;

impl App for Status {
    fn name(&self) -> &'static str {
        "status"
    }

    fn draw(&mut self, ui: &mut Ui) {
        let lines = lines();
        ui.paint(|canvas, font| paint(canvas, font, &lines));
        ui.refresh_all(Refresh::Partial);
        // Wake at the top of the next minute, so the clock is right.
        let into_minute = clock::now().rem_euclid(60) as u64;
        ui.set_timer(Duration::from_secs(60 - into_minute));
    }

    fn timer(&mut self, ui: &mut Ui) {
        self.draw(ui);
    }

    fn resumed(&mut self, ui: &mut Ui) {
        self.draw(ui);
    }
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

fn paint(canvas: &mut Canvas, font: &mut Font, lines: &[String]) {
    let (width, height) = (canvas.width as i32, canvas.height as i32);
    canvas.fill(Rect { top: 0, left: 0, width: canvas.width, height: canvas.height }, 0xFF);

    let mut y = MARGIN + font.ascent(TITLE_PX);
    font.draw(canvas, MARGIN, y, "dwindle", TITLE_PX, 0x00);
    y += font.line_height(TITLE_PX) / 2;
    for line in lines {
        y += font.line_height(BODY_PX);
        let line = font.fit(line, BODY_PX, width - 2 * MARGIN);
        font.draw(canvas, MARGIN, y, line, BODY_PX, 0x00);
    }

    y += font.line_height(BODY_PX) / 2;
    canvas.fill(Rect { top: y as u32, left: MARGIN as u32, width: (width - 2 * MARGIN) as u32, height: 3 }, 0x00);

    let log_line = font.line_height(LOG_PX);
    let rows = ((height - MARGIN - y - log_line / 2) / log_line).max(0) as usize;
    y += log_line / 2;
    for line in log::recent(rows) {
        y += log_line;
        // "[   12.345] text" -> "12.345 text": the padding costs a fifth of the width.
        let line = match line.strip_prefix('[').and_then(|l| l.split_once(']')) {
            Some((time, text)) => format!("{}{text}", time.trim()),
            None => line,
        };
        let line = font.fit(&line, LOG_PX, width - 2 * MARGIN);
        font.draw(canvas, MARGIN, y, line, LOG_PX, 0x40);
    }
}
