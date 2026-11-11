//! The launcher: a clock over every other app, as tiles to open them with. The
//! sheet's home button comes back here.
//!
//! Some apps are in folders, which have a tile of their own, with an icon of their own, where
//! the first of their apps would be. A folder opens as a tray along the bottom of the screen with its apps in it, and
//! a tap anywhere else puts it away.

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Icon, Track, app_tile, column, expand, grid, scroll, text, tray};

use super::status::later;
use crate::sys::clock;
use crate::ui::Request;

/// What this app is called.
pub const NAME: &str = "launcher";
const COLUMNS: usize = 4;
const CLOCK: f32 = 140.0;

/// An app, as the launcher shows it: what it's called, what to show and what to show it as.
pub type Tile = (&'static str, &'static str, Icon);

/// A folder: what it's called, what to show it as, and the names of the apps in it.
pub type Folder = (&'static str, Icon, &'static [&'static str]);

/// What's on the launcher, in order.
enum Entry {
    App(Tile),
    Folder(&'static str, Icon, Vec<Tile>),
}

/// The apps and folders, in the apps' order, a folder where the first of its apps is. A
/// folder none of whose apps are here isn't either.
fn entries(apps: &[Tile], folders: &[Folder]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for &app in apps {
        match folders.iter().find(|(_, _, names)| names.contains(&app.0)) {
            None => entries.push(Entry::App(app)),
            Some(&(folder, icon, _)) => match entries.iter_mut().find(|e| matches!(e, Entry::Folder(name, ..) if *name == folder)) {
                Some(Entry::Folder(_, _, inside)) => inside.push(app),
                _ => entries.push(Entry::Folder(folder, icon, vec![app])),
            },
        }
    }
    entries
}

struct Launcher {
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Page {
    time: String,
    date: String,
    /// The folder that's open.
    folder: Option<&'static str>,
}

impl Page {
    fn read(&mut self) {
        let now = clock::local(clock::now()).civil;
        self.time = format!("{:02}:{:02}", now.hour, now.minute);
        self.date = format!("{} {} {}", now.weekday(), now.day, now.month_name());
    }
}

#[derive(Clone)]
enum Msg {
    Look,
    Open(&'static str),
    Folder(Option<&'static str>),
}

fn look() -> Task<Msg> {
    later("launcher", Msg::Look)
}

impl Component for Launcher {
    type State = Page;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, page: &mut Page) -> Task<Msg> {
        let next = look();
        page.read();
        next
    }

    fn phase(&self, page: &mut Page, phase: Phase) -> Update<Msg, Request> {
        if matches!(phase, Phase::Shown | Phase::Waking) {
            page.read();
        }
        Update::none()
    }

    fn update(&self, page: &mut Page, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                page.read();
                Update::task(next)
            }
            // Coming back here finds the folder put away.
            Msg::Open(name) => {
                page.folder = None;
                Update::emit(Request::Open(name))
            }
            Msg::Folder(folder) => {
                page.folder = folder;
                Update::none()
            }
        }
    }

    fn view(&self, page: &Page) -> Element<Msg> {
        let tiles = self.entries.iter().map(|entry| match entry {
            Entry::App(app) => tile(app),
            Entry::Folder(name, icon, _) => app_tile(*icon, *name).on_press(Msg::Folder(Some(*name))).into(),
        });
        let launcher = column([
            column([
                text(&page.time).style(TextStyle::new(FontClass::Sans, CLOCK).bold()).into(),
                text(&page.date).into(),
            ])
            .spacing(theme::SPACE_XS)
            .padding(theme::SPACE_L)
            .into(),
            expand(scroll(column([grid([Track::Fr(1); COLUMNS], tiles).spacing(theme::SPACE_S).into()]).padding(theme::SPACE_M))).into(),
        ]);
        let open = self.entries.iter().find_map(|entry| match entry {
            Entry::Folder(name, _, inside) if page.folder == Some(*name) => Some(folder(name, inside)),
            _ => None,
        });
        tray(launcher, open).on_dismiss(Msg::Folder(None)).into()
    }
}

fn tile(&(name, label, icon): &Tile) -> Element<Msg> {
    app_tile(icon, label).on_press(Msg::Open(name)).into()
}

/// A folder's name over its apps, as the tray shows them.
fn folder(name: &str, inside: &[Tile]) -> Element<Msg> {
    column([
        text(name).style(theme::body().bold()).into(),
        grid([Track::Fr(1); COLUMNS], inside.iter().map(tile)).spacing(theme::SPACE_S).into(),
    ])
    .spacing(theme::SPACE_S)
    .into()
}

pub fn root(apps: Vec<Tile>, folders: &[Folder]) -> Element<Request> {
    component(Launcher { entries: entries(&apps, folders) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::App((name, ..)) => name.to_string(),
                Entry::Folder(name, _, inside) => format!("{name}: {}", inside.iter().map(|a| a.0).collect::<Vec<_>>().join(" ")),
            })
            .collect()
    }

    #[test]
    fn a_folder_goes_where_its_first_app_is_and_holds_the_rest() {
        let app = |name| (name, name, Icon::Gear);
        let apps = [app("notes"), app("snake"), app("files"), app("chess"), app("qr")];
        let folders: &[Folder] = &[("Games", Icon::Gamepad, &["chess", "snake", "sudoku"]), ("Empty", Icon::Folder, &["nothing"])];
        assert_eq!(names(&entries(&apps, folders)), ["notes", "Games: snake chess", "files", "qr"]);
    }
}
