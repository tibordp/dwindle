//! The status screen: time, battery, USB, frontlight and CPU, then the tail
//! of the log. It redraws every minute, and whenever [`refresh`] is called.

use std::io;
use std::sync::Mutex;
use std::time::Duration;

use crate::display::{self, Canvas, Framebuffer, Rect};
use crate::text::Font;
use crate::{backlight, clock, log, net, power};

const MARGIN: i32 = 64;
const TITLE_PX: u32 = 96;
const BODY_PX: u32 = 40;
const LOG_PX: u32 = 26;
/// Partial updates leave ghosts behind; every this many, flash the panel.
const FULL_EVERY: u32 = 20;

struct Screen {
    fb: Framebuffer,
    font: Font,
    updates: u32,
}

static SCREEN: Mutex<Option<Screen>> = Mutex::new(None);

/// Opens the framebuffer, draws the first screen and keeps it current.
/// Runs on its own thread; returns only if the framebuffer cannot be used.
pub fn run(fb_path: &str, dump: Option<&str>) {
    match Framebuffer::open(fb_path) {
        Ok(fb) => {
            log!(
                "fb: {}x{} virtual {}x{} {} bpp, stride {}, rotate {}",
                fb.var.xres,
                fb.var.yres,
                fb.var.xres_virtual,
                fb.var.yres_virtual,
                fb.var.bits_per_pixel,
                fb.fix.line_length,
                fb.var.rotate
            );
            *lock() = Some(Screen { fb, font: Font::mono(), updates: 0 });
        }
        Err(e) => {
            log!("fb: cannot open {fb_path}: {e}");
            return;
        }
    }
    if let Err(e) = refresh(None) {
        log!("screen: {e}");
    }
    if let Some(path) = dump {
        match self::dump(path) {
            Ok(()) => log!("screen: dumped to {path}"),
            Err(e) => log!("screen: dump failed: {e}"),
        }
    }
    loop {
        // Wake at the top of the next minute, so the clock is right.
        let into_minute = clock::now().rem_euclid(60) as u64;
        std::thread::sleep(Duration::from_secs(60 - into_minute));
        if let Err(e) = refresh(None) {
            log!("screen: {e}");
        }
    }
}

fn lock() -> std::sync::MutexGuard<'static, Option<Screen>> {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Redraws the status screen, with `note` along the bottom, and waits until
/// the panel has finished updating.
pub fn refresh(note: Option<&str>) -> io::Result<()> {
    let mut guard = lock();
    let Some(screen) = guard.as_mut() else {
        return Err(io::Error::other("no display"));
    };
    let lines = status_lines();
    {
        let Screen { fb, font, .. } = screen;
        let mut canvas = fb.canvas();
        draw(&mut canvas, font, &lines, note);
    }
    let mode = if screen.updates % FULL_EVERY == 0 { display::UPDATE_MODE_FULL } else { display::UPDATE_MODE_PARTIAL };
    screen.updates += 1;
    let full = screen.fb.full_rect();
    let marker = screen.fb.update(full, display::WAVEFORM_MODE_GC16, mode)?;
    screen.fb.wait(marker)
}

/// Saves what is on the panel as a PGM image.
pub fn dump(path: &str) -> io::Result<()> {
    let mut guard = lock();
    let screen = guard.as_mut().ok_or_else(|| io::Error::other("no display"))?;
    display::dump_pgm(&mut screen.fb, path)
}

fn status_lines() -> Vec<String> {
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

fn draw(canvas: &mut Canvas, font: &mut Font, lines: &[String], note: Option<&str>) {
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

    let footer = match note {
        Some(_) => font.line_height(BODY_PX) * 2,
        None => 0,
    };
    let log_line = font.line_height(LOG_PX);
    let rows = ((height - MARGIN - footer - y - log_line / 2) / log_line).max(0) as usize;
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

    if let Some(note) = note {
        let note = font.fit(note, BODY_PX, width - 2 * MARGIN);
        font.draw(canvas, MARGIN, height - MARGIN, note, BODY_PX, 0x00);
    }
}
