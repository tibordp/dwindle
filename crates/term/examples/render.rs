//! Renders a terminal with some of what programs write to one, through the toolkit, and
//! saves the frame as a PGM: `cargo run -p dwindle-term --example render -- out.pgm [mono]`.

use std::sync::{Arc, Mutex};

use dwindle_term::{Term, grid};
use dwindle_ui::runtime::Ui;
use dwindle_ui::widget::Element;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = args.get(1).map_or("render.pgm", String::as_str);
    let mono = args.get(2).is_some_and(|a| a == "mono");
    let term = Arc::new(Mutex::new(Term::new(80, 24)));
    let mut ui: Ui<Vec<u8>> = Ui::new(Element::new(grid(term.clone(), |bytes| bytes).monochrome(mono)), 1072, 1300);
    ui.render();
    let sample = concat!(
        "\x1b]2;me@alpine: ~\x07",
        "\x1b[1;32mme@alpine\x1b[0m:\x1b[1;34m~\x1b[0m$ ls --color\r\n",
        "\x1b[1;34mbin\x1b[0m  \x1b[1;34metc\x1b[0m  \x1b[1;32mrun.sh\x1b[0m  \x1b[1;36mlink\x1b[0m  notes.txt  \x1b[41;37m danger \x1b[0m\r\n",
        "\x1b[1;32mme@alpine\x1b[0m:\x1b[1;34m~\x1b[0m$ cat /etc/os-release | head -3\r\n",
        "NAME=\"Alpine Linux\"\r\nID=alpine\r\nVERSION_ID=3.24.4\r\n",
        "\x1b(0lqqqqqqqqqqqqqqqqqqqqk\x1b(B\r\n",
        "\x1b(0x\x1b(B  boxes and lines  \x1b(0x\x1b(B\r\n",
        "\x1b(0mqqqqqqqqqqqqqqqqqqqqj\x1b(B\r\n",
        "\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[4munderline\x1b[0m \x1b[9mstrike\x1b[0m \x1b[2mdim\x1b[0m \x1b[7minverse\x1b[0m\r\n",
        "\x1b[38;5;196mred256\x1b[0m \x1b[38;2;0;128;255mtruecolour\x1b[0m \x1b[48;5;250m light bg \x1b[0m \x1b[44;97m white on blue \x1b[0m\r\n",
        "Ünïcödé, ελληνικά, кириллица → ← ↑ ↓ ✓ ✗ … “quotes”\r\n",
        "\x1b[24;1H\x1b[7m htop-ish status line, inverse, all the way across               \x1b[0m",
        "\x1b[12;1H\x1b[1;32mme@alpine\x1b[0m:\x1b[1;34m~\x1b[0m$ ",
    );
    term.lock().unwrap().feed(sample.as_bytes());
    // As a message would, after output: new props, and the whole frame again.
    ui.set_root(Element::new(grid(term.clone(), |bytes| bytes).monochrome(mono)));
    let damage = ui.render();
    let t = term.lock().unwrap();
    eprintln!("{}x{} cells, title {:?}, {} damaged areas: {:?}", t.screen.cols, t.screen.rows, t.screen.title, damage.len(), damage.iter().map(|(_, k)| format!("{k:?}")).collect::<std::collections::BTreeSet<_>>());
    let frame = ui.frame();
    let mut pgm = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
    for y in 0..frame.height {
        for x in 0..frame.width {
            pgm.push(frame.get(x, y));
        }
    }
    std::fs::write(out, pgm).unwrap();
}
