//! The screen apps: component trees, each run as a tokio task by
//! [`crate::ui`].

#[cfg(feature = "apps")]
mod calculator;
#[cfg(feature = "apps")]
mod calendar;
#[cfg(feature = "apps")]
mod files;
#[cfg(feature = "apps")]
mod launcher;
#[cfg(all(feature = "apps", feature = "persistence"))]
mod notes;
#[cfg(feature = "apps")]
mod paper;
#[cfg(feature = "apps")]
mod qr;
#[cfg(not(feature = "persistence"))]
mod recovery;
mod settings;
mod sheet;
#[cfg(feature = "apps")]
mod sketch;
#[cfg(feature = "apps")]
mod snake;
mod status;
mod stopped;
#[cfg(feature = "apps")]
mod trackpad;
#[cfg(all(feature = "apps", feature = "persistence"))]
mod weather;
#[cfg(feature = "apps")]
mod widgets;

use dwindle_ui::widgets::Icon;

use crate::ui::{App, Asleep, Hidden, Place, Shell, SystemLayer};

/// What the system sheet's gear opens.
const SETTINGS: &str = "settings";

/// A number of bytes, in the units that suit it.
pub(crate) fn size_text(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

/// What's on screen. Most apps start afresh on opening. Sketch's drawing, a note being
/// written and a game under way are worth keeping.
pub fn shell() -> Shell {
    #[allow(unused_mut)]
    let mut apps = vec![
        App { name: "status", label: "Status", icon: Icon::Pulse, root: Box::new(status::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false },
        App { name: SETTINGS, label: "Settings", icon: Icon::Gear, root: Box::new(settings::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(feature = "apps")]
        App { name: "sketch", label: "Sketch", icon: Icon::Pencil, root: Box::new(sketch::root), asleep: Asleep::Repaint, hidden: Hidden::Keep, landscape: false, process: true },
        #[cfg(feature = "apps")]
        App { name: "widgets", label: "Widgets", icon: Icon::Squares, root: Box::new(widgets::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: true },
        #[cfg(feature = "apps")]
        App { name: "calculator", label: "Calculator", icon: Icon::Calculator, root: Box::new(calculator::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: true },
        #[cfg(feature = "apps")]
        App { name: "calendar", label: "Calendar", icon: Icon::Calendar, root: Box::new(calendar::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(all(feature = "apps", feature = "persistence"))]
        App { name: "notes", label: "Notes", icon: Icon::Notes, root: Box::new(notes::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: false },
        #[cfg(all(feature = "apps", feature = "persistence"))]
        App { name: "weather", label: "Weather", icon: Icon::PartlyCloudy { day: true }, root: Box::new(weather::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(feature = "apps")]
        App { name: "files", label: "Files", icon: Icon::Folder, root: Box::new(files::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(feature = "apps")]
        App { name: crate::print::APP, label: "Paper", icon: Icon::Printer, root: Box::new(paper::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(feature = "apps")]
        App { name: "trackpad", label: "Trackpad", icon: Icon::Mouse, root: Box::new(trackpad::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: true, process: false },
        #[cfg(feature = "apps")]
        App { name: "qr", label: "QR code", icon: Icon::QrCode, root: Box::new(qr::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: false },
        #[cfg(feature = "apps")]
        App { name: "snake", label: "Snake", icon: Icon::Gamepad, root: Box::new(snake::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: false },
    ];
    #[cfg(feature = "apps")]
    {
        let others: Vec<(&'static str, &'static str, Icon)> = apps.iter().map(|a| (a.name, a.label, a.icon)).collect();
        let root = Box::new(move || launcher::root(others.clone()));
        apps.insert(0, App { name: launcher::NAME, label: "Apps", icon: Icon::Home, root, asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: false });
    }
    #[cfg(not(feature = "persistence"))]
    {
        apps.insert(0, App { name: "home", label: "Recovery", icon: Icon::Home, root: Box::new(recovery::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false });
        apps.push(App { name: recovery::WIFI, label: "Wi-Fi", icon: Icon::Wifi { on: true, connected: true }, root: Box::new(settings::wifi_root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false });
    }
    Shell {
        apps,
        sheet: SystemLayer { root: sheet::root, place: Place::Top(sheet::HEIGHT) },
        power: SystemLayer { root: |_| sheet::power_menu(), place: Place::Middle(sheet::POWER_WIDTH, sheet::POWER_HEIGHT) },
        stopped: stopped::root,
    }
}
