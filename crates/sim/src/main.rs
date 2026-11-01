//! A window on the Mac that behaves like the Kindle's panel, at half size.
//! The mouse is a finger; D toggles outlines of each update, coloured by
//! waveform (DU red, A2 orange, GL16 green, GC16 blue).
//!
//! `dwindle-sim --script DIR` runs a fixed sequence of touches on a fake
//! clock instead, saving what the panel shows at a few moments as PGM
//! files in DIR.

mod demo;
mod panel;

use std::time::{Duration, Instant};

use dwindle_ui::compositor::Compositor;
use dwindle_ui::geom::Point;
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};

use self::demo::{Demo, Touch};
use self::panel::{SimPanel, colour, halved};

const WIDTH: i32 = 1072;
const HEIGHT: i32 = 1448;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--script") => script(args.get(2).map(String::as_str).unwrap_or(".")),
        _ => window(),
    }
}

fn window() {
    let (w, h) = ((WIDTH / 2) as usize, (HEIGHT / 2) as usize);
    let mut window = Window::new("dwindle", w, h, WindowOptions::default()).expect("window");
    window.set_target_fps(60);
    let start = Instant::now();
    let mut c = Compositor::new(SimPanel::new(WIDTH, HEIGHT));
    let mut demo = Demo::new(&mut c, Duration::ZERO);
    let mut buffer = vec![0u32; w * h];
    let mut outlines = false;
    let mut down = false;
    let mut last = Point::default();
    while window.is_open() && !window.is_key_down(Key::Escape) {
        let now = start.elapsed();
        if window.is_key_pressed(Key::D, KeyRepeat::No) {
            outlines = !outlines;
        }
        let pressed = window.get_mouse_down(MouseButton::Left);
        if let Some((x, y)) = window.get_mouse_pos(MouseMode::Clamp) {
            let p = Point::new(x as i32 * 2, y as i32 * 2);
            match (down, pressed) {
                (false, true) => demo.touch(&mut c, Touch::Down(p), now),
                (true, true) if p != last => demo.touch(&mut c, Touch::Move(p), now),
                (true, false) => demo.touch(&mut c, Touch::Up(p), now),
                _ => {}
            }
            last = p;
        }
        down = pressed;
        c.tick(now);
        c.panel().advance(now);
        render(&c.panel().screen, &mut buffer, w);
        if outlines {
            for shown in &c.panel().recent {
                outline(&mut buffer, w, h, halved(shown.update.rect), colour(shown.update.waveform));
            }
        }
        window.update_with_buffer(&buffer, w, h).expect("update");
    }
}

/// The panel at half size, each pixel the average of four.
fn render(screen: &dwindle_ui::surface::Surface, out: &mut [u32], w: usize) {
    for (i, px) in out.iter_mut().enumerate() {
        let (x, y) = ((i % w) as i32 * 2, (i / w) as i32 * 2);
        let sum = screen.get(x, y) as u32 + screen.get(x + 1, y) as u32 + screen.get(x, y + 1) as u32 + screen.get(x + 1, y + 1) as u32;
        let v = sum / 4;
        *px = v << 16 | v << 8 | v;
    }
}

fn outline(out: &mut [u32], w: usize, h: usize, r: dwindle_ui::geom::Rect, c: u32) {
    let mut set = |x: i32, y: i32| {
        if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
            out[y as usize * w + x as usize] = c;
        }
    };
    for x in r.x..r.right() {
        set(x, r.y);
        set(x, r.bottom() - 1);
    }
    for y in r.y..r.bottom() {
        set(r.x, y);
        set(r.right() - 1, y);
    }
}

/// Touches on a fake clock, saving the panel at moments worth seeing.
fn script(dir: &str) {
    let mut c = Compositor::new(SimPanel::new(WIDTH, HEIGHT));
    let ms = Duration::from_millis;
    let mut demo = Demo::new(&mut c, ms(0));
    let button = Point::new(200, 575);
    let events: Vec<(u64, Touch)> = vec![
        (1000, Touch::Down(button)),
        (1400, Touch::Up(button)),
        (2500, Touch::Down(Point::new(200, 1000))),
        (2550, Touch::Move(Point::new(400, 1100))),
        (2600, Touch::Move(Point::new(700, 1000))),
        (2650, Touch::Up(Point::new(700, 1000))),
    ];
    let saves = [(900, "1-start"), (1200, "2-pressed"), (1500, "3-released-rough"), (2200, "4-cleaned"), (2750, "5-drawn-rough"), (3500, "6-drawn-clean")];
    let mut events = events.into_iter().peekable();
    for t in (0..=3600).step_by(10) {
        let now = ms(t);
        while let Some((_, e)) = events.next_if(|(at, _)| *at <= t) {
            demo.touch(&mut c, e, now);
        }
        c.tick(now);
        c.panel().advance(now);
        if let Some((_, name)) = saves.iter().find(|(at, _)| *at == t) {
            let s = &c.panel().screen;
            let mut out = format!("P5\n{} {}\n255\n", s.width, s.height).into_bytes();
            out.extend_from_slice(&s.pixels);
            std::fs::write(format!("{dir}/{name}.pgm"), out).expect("write");
        }
    }
    println!("saved {} frames to {dir}", saves.len());
}
