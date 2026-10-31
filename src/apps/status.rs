//! The status page: time, battery, USB, Wi-Fi, frontlight and CPU, then
//! the tail of the log. Redraws every half minute, and as soon as what it
//! shows changes.

use std::time::Duration;

use crate::ui::display::{Canvas, Rect};
use crate::ui::text::Font;
use crate::ui::{Event, Handle, Refresh};
use crate::{changes, net::{self, wifi}, power::{self, backlight}, sys::clock};

const MARGIN: i32 = 64;
const TITLE_PX: u32 = 96;
const BODY_PX: u32 = 40;
const LOG_PX: u32 = 26;

/// Changes tend to come in bursts (USB coming up is a link, an address
/// and a charger change); wait this long for the rest before looking.
const SETTLE: Duration = Duration::from_millis(300);

pub async fn run(mut ui: Handle) {
    // Lazy: the page needn't be right while nobody can see it, and a
    // redraw is no reason to stay awake or keep the light up.
    let every = power::Timer::new("status");
    let mut tick = None;
    let mut changes = changes::subscribe();
    let mut shown = false;
    let mut drawn = String::new();
    loop {
        let changed = tokio::select! {
            event = ui.next() => match event {
                None => return,
                Some(Event::Shown | Event::Resumed) => {
                    shown = true;
                    false
                }
                Some(Event::Hidden) => {
                    shown = false;
                    tick = None;
                    continue;
                }
                Some(Event::Touch(_)) => continue,
            },
            _ = async { tick.as_mut().unwrap().await }, if tick.is_some() => false,
            _ = changes.recv(), if shown => true,
        };
        if changed {
            tokio::time::sleep(SETTLE).await;
            while changes.try_recv().is_ok() {}
            if watched() == drawn {
                continue;
            }
        }
        drawn = watched();
        let lines = lines();
        ui.draw(move |frame| {
            frame.paint(|canvas, font| paint(canvas, font, &lines));
            frame.refresh_all(Refresh::Partial);
        })
        .await;
        // Again on the next half minute, so the clock is never far off.
        let into = clock::now().rem_euclid(30) as u64;
        tick = Some(every.after(Duration::from_secs(30 - into)));
    }
}

/// What a change notice redraws for. The rest (battery voltage, CPU speed)
/// changes all the time and waits for the next half minute.
fn watched() -> String {
    let battery = power::battery().map(|b| (b.capacity, b.status));
    format!(
        "{} {} {:?} {:?} {:?}",
        net::usb_connected(),
        wifi::status(),
        power::usb_power().ok(),
        battery.ok(),
        backlight::get().ok()
    )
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
    for line in crate::sys::log::recent(rows) {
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
