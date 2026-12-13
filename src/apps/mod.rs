//! The screen apps: the list of them and how each runs, and those that stay in PID 1, as
//! tokio tasks. The rest are in `dwindle-apps`, each in a process of its own: see
//! [`crate::ui`].

#[cfg(feature = "apps")]
mod launcher;
#[cfg(feature = "apps")]
mod licences;
mod chooser;
#[cfg(not(feature = "persistence"))]
mod recovery;
mod settings;
mod sheet;
mod status;
mod stopped;
#[cfg(feature = "touch")]
mod trackpad;

#[cfg(feature = "apps")]
use dwindle_api::{changes, clock, net, open, power, print, services, settings as settings_api, store, system};
#[cfg(feature = "apps")]
use dwindle_apps::{browser, calculator, calendar, chess, files, minesweeper, music, notes, paper, qr, sketch, snake, sudoku, twenty48, weather, widgets};
use dwindle_ui::widgets::Icon;
#[cfg(feature = "apps")]
use dwindle_ui::widgets::ChessPiece;

use crate::ui::{App, Asleep, Chooser, Hidden, Place, Shell, SystemLayer};
#[cfg(feature = "apps")]
use crate::ui::Export;

/// The app the system sheet's gear opens.
const SETTINGS: &str = dwindle_api::system::SETTINGS_APP;

/// The launcher's folders, and the apps in each, by name.
#[cfg(feature = "apps")]
const FOLDERS: &[launcher::Folder] = &[("Games", Icon::Gamepad, &["snake", "minesweeper", "2048", "sudoku", "chess"])];

pub(crate) use dwindle_api::files::size_text;

/// The apps and system layers. Most apps start afresh on opening. Sketch's drawing, a note being
/// written and a game under way are worth keeping.
pub fn shell() -> Shell {
    #[allow(unused_mut)]
    let mut apps = vec![
        App { name: "status", label: "Status", icon: Icon::Pulse, root: Box::new(status::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false, exports: &[], imports: &[] },
        App { name: SETTINGS, label: "Settings", icon: Icon::Gear, root: Box::new(settings::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "sketch", label: "Sketch", icon: Icon::Pencil, root: Box::new(sketch::root), asleep: Asleep::Repaint, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "widgets", label: "Widgets", icon: Icon::Squares, root: Box::new(widgets::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: true, exports: &[Export { interface: open::NAME, kinds: &["demo"] }], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "calculator", label: "Calculator", icon: Icon::Calculator, root: Box::new(calculator::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "calendar", label: "Calendar", icon: Icon::Calendar, root: Box::new(calendar::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[changes::NAME, clock::NAME, power::NAME, system::NAME] },
        #[cfg(all(feature = "apps", feature = "persistence"))]
        App { name: "notes", label: "Notes", icon: Icon::Notes, root: Box::new(notes::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[Export { interface: open::NAME, kinds: &["txt", "md", "log", "demo"] }], imports: &[] },
        #[cfg(all(feature = "apps", feature = "persistence"))]
        App { name: "weather", label: "Weather", icon: Icon::PartlyCloudy { day: true }, root: Box::new(weather::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[clock::NAME, net::NAME, power::NAME, settings_api::NAME, system::NAME] },
        #[cfg(feature = "apps")]
        App { name: "browser", label: "Browser", icon: Icon::World, root: Box::new(browser::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[Export { interface: open::NAME, kinds: &["html", "htm", "xhtml"] }], imports: &[net::NAME, power::NAME] },
        #[cfg(feature = "apps")]
        App { name: "files", label: "Files", icon: Icon::Folder, root: Box::new(files::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[changes::NAME, clock::NAME, open::NAME, power::NAME, store::NAME] },
        // Music needs the sound output, which is Bluetooth's: on a board without it, it goes below.
        #[cfg(all(feature = "apps", feature = "bluetooth"))]
        App { name: "music", label: "Music", icon: Icon::Music, root: Box::new(music::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[changes::NAME, power::NAME, dwindle_api::sound::NAME, store::NAME] },
        #[cfg(feature = "apps")]
        App { name: crate::print::APP, label: "Paper", icon: Icon::Printer, root: Box::new(paper::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[changes::NAME, clock::NAME, power::NAME, print::NAME, store::NAME, system::NAME] },
        #[cfg(feature = "touch")]
        App { name: "trackpad", label: "Trackpad", icon: Icon::Mouse, root: Box::new(trackpad::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: true, process: false, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "qr", label: "QR code", icon: Icon::QrCode, root: Box::new(qr::root), asleep: Asleep::Repaint, hidden: Hidden::Stop, landscape: false, process: true, exports: &[], imports: &[system::NAME] },
        #[cfg(feature = "apps")]
        App { name: "snake", label: "Snake", icon: Icon::Snail, root: Box::new(snake::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[power::NAME] },
        #[cfg(feature = "apps")]
        App { name: "minesweeper", label: "Minesweeper", icon: Icon::Bomb, root: Box::new(minesweeper::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "2048", label: "2048", icon: Icon::SquareTwo, root: Box::new(twenty48::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "sudoku", label: "Sudoku", icon: Icon::Grid3x3, root: Box::new(sudoku::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[] },
        #[cfg(feature = "apps")]
        App { name: "chess", label: "Chess", icon: Icon::Chess { piece: ChessPiece::Knight, filled: false }, root: Box::new(chess::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[power::NAME, services::NAME, system::NAME] },
        // Anything run in a chroot is as good as root: nothing else imports dwindle:chroot.
        #[cfg(feature = "chroots")]
        App { name: "terminal", label: "Terminal", icon: Icon::Terminal, root: Box::new(dwindle_apps::terminal::root), asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: true, exports: &[], imports: &[dwindle_api::chroot::NAME, dwindle_api::changes::NAME, dwindle_api::settings::NAME] },
    ];
    #[cfg(feature = "bluetooth")]
    if crate::board::get().bluetooth.is_none() {
        apps.retain(|a| a.name != "music");
    }
    #[cfg(feature = "apps")]
    {
        let others: Vec<launcher::Tile> = apps.iter().map(|a| (a.name, a.label, a.icon)).collect();
        let root = Box::new(move || launcher::root(others.clone(), FOLDERS));
        apps.insert(0, App { name: launcher::NAME, label: "Apps", icon: Icon::Home, root, asleep: Asleep::Screen, hidden: Hidden::Keep, landscape: false, process: false, exports: &[], imports: &[] });
    }
    #[cfg(not(feature = "persistence"))]
    {
        apps.insert(0, App { name: "home", label: "Recovery", icon: Icon::Home, root: Box::new(recovery::root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false, exports: &[], imports: &[] });
        apps.push(App { name: recovery::WIFI, label: "Wi-Fi", icon: Icon::Wifi { on: true, connected: true }, root: Box::new(settings::wifi_root), asleep: Asleep::Screen, hidden: Hidden::Stop, landscape: false, process: false, exports: &[], imports: &[] });
    }
    Shell {
        apps,
        sheet: SystemLayer { root: sheet::root, place: Place::Top { most: sheet::HEIGHT, height: sheet::height } },
        power: SystemLayer { root: |_, _| sheet::power_menu(), place: Place::Middle(sheet::POWER_WIDTH, sheet::POWER_HEIGHT) },
        stopped: stopped::root,
        choosing: Chooser { root: chooser::root, size: chooser::size },
    }
}
