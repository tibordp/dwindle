//! Notes: each is a text file, listed by its first line. The typed text is saved a
//! moment later, and when the app goes to the back.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Icon, button, column, dialog, expand, icon_button, list_item, modal, page, row, scroll, space, text, text_area};

use dwindle_api::clock;
use dwindle_api::files::write_atomic;
use std::io::Read;
use std::sync::Arc;

use dwindle_api::open;
use dwindle_api::system::{self, Request};
use dwindle_api::log;

const SAVE_AFTER: Duration = Duration::from_secs(1);
/// Tall enough to use, short enough to stay above the keyboard.
const EDITOR_HEIGHT: i32 = 740;

struct Notes;

#[derive(Default)]
struct State {
    list: Vec<PathBuf>,
    open: Option<PathBuf>,
    text: String,
    /// Counts edits, so that only the latest one's wait ends in a save.
    edits: u64,
    unsaved: bool,
    asking: bool,
    /// A file given by another app, to read and then go back from.
    given: Option<(String, Arc<String>)>,
}

#[derive(Clone)]
enum Msg {
    Open(PathBuf),
    New,
    Back,
    Edit(String),
    SaveIf(u64),
    Saved,
    AskDelete,
    Delete,
    Dismiss,
    Given(String, Arc<String>),
    DoneWithGiven,
}

/// The most of a file given by another app that's shown.
const GIVEN_MOST: u64 = 1 << 20;

/// The next file given by another app, read and let go of at once: the store may be wanted
/// by a computer, and this has no business keeping it from one.
fn given() -> Task<Msg> {
    Task::future(async {
        let opened = open::next().await;
        let text = tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::new();
            match opened.file.take(GIVEN_MOST).read_to_end(&mut bytes) {
                Ok(_) => String::from_utf8_lossy(&bytes).replace("\r\n", "\n"),
                Err(e) => format!("Couldn't read this file: {e}"),
            }
        })
        .await;
        Msg::Given(opened.name, Arc::new(text.unwrap_or_default()))
    })
}

/// Newest first; their names are when they were made.
fn notes_in(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "txt")).collect()).unwrap_or_default();
    found.sort();
    found.reverse();
    found
}

fn title_of(path: &Path) -> String {
    let body = std::fs::read_to_string(path).unwrap_or_default();
    let line = body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Empty note");
    line.to_owned()
}

impl State {
    fn read(&mut self) {
        self.list = notes_in(&system::data_dir());
    }

    /// Saves the open note, off the app's thread.
    fn save(&mut self) -> Task<Msg> {
        let Some(path) = self.open.clone().filter(|_| self.unsaved) else { return Task::none() };
        self.unsaved = false;
        let body = self.text.clone();
        Task::future(async move {
            let saved = tokio::task::spawn_blocking(move || {
                write_atomic(&path, body.as_bytes(), 0o644)
            })
            .await;
            match saved {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log!("notes: saving: {e}"),
                Err(e) => log!("notes: saving: {e}"),
            }
            Msg::Saved
        })
    }
}

impl Component for Notes {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        state.read();
        given()
    }

    fn phase(&self, state: &mut State, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Hidden | Phase::Sleeping => Update::task(state.save()),
            _ => Update::none(),
        }
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Given(name, text) => {
                state.given = Some((name, text));
                return Update::task(given());
            }
            Msg::DoneWithGiven => {
                state.given = None;
                return Update::emit(Request::Back);
            }
            Msg::Open(path) => {
                state.text = std::fs::read_to_string(&path).unwrap_or_default();
                state.open = Some(path);
            }
            Msg::New => {
                state.text = String::new();
                state.unsaved = false;
                state.open = Some(system::data_dir().join(format!("{}.txt", clock::now())));
            }
            Msg::Back => {
                let save = state.save();
                state.open = None;
                return Update::task(save);
            }
            Msg::Edit(text) => {
                state.text = text;
                state.unsaved = true;
                state.edits += 1;
                let edit = state.edits;
                return Update::task(Task::future(async move {
                    tokio::time::sleep(SAVE_AFTER).await;
                    Msg::SaveIf(edit)
                }));
            }
            Msg::SaveIf(edit) if edit == state.edits => return Update::task(state.save()),
            Msg::SaveIf(_) => {}
            Msg::Saved => state.read(),
            Msg::AskDelete => state.asking = true,
            Msg::Dismiss => state.asking = false,
            Msg::Delete => {
                state.asking = false;
                state.unsaved = false;
                if let Some(path) = state.open.take()
                    && let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    log!("notes: deleting: {e}");
                }
                state.read();
            }
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        if let Some((name, text_given)) = &state.given {
            let content = column([
                row([icon_button(Icon::Back).on_press(Msg::DoneWithGiven).into(), expand(text(name.clone()).style(theme::title())).into()]).spacing(theme::SPACE_M).into(),
                expand(scroll(column([text(text_given.as_str()).selectable().into()]))).into(),
            ])
            .spacing(theme::SPACE_M)
            .padding(theme::SPACE_M);
            return page(2, content).into();
        }
        let content: Element<Msg> = if state.open.is_some() {
            column([
                row([
                    icon_button(Icon::Back).on_press(Msg::Back).into(),
                    expand(space(0, 0)).into(),
                    icon_button(Icon::Trash).on_press(Msg::AskDelete).into(),
                ])
                .into(),
                text_area(&state.text).height(EDITOR_HEIGHT).placeholder("Type here").on_change(Msg::Edit).into(),
            ])
            .spacing(theme::SPACE_S)
            .padding(theme::SPACE_M)
            .into()
        } else {
            let items: Vec<Element<Msg>> =
                state.list.iter().map(|path| list_item(title_of(path)).icon(Icon::Notes).on_press(Msg::Open(path.clone())).key(path.as_os_str().to_string_lossy().as_ref())).collect();
            column([
                row([text("Notes").style(theme::title()).into(), expand(space(0, 0)).into(), button("New").on_press(Msg::New).into()]).into(),
                if items.is_empty() { text("No notes yet.").into() } else { expand(scroll(column(items))).into() },
            ])
            .spacing(theme::SPACE_M)
            .padding(theme::SPACE_M)
            .into()
        };
        let asking = state.asking.then(|| dialog("This can't be undone.").title("Delete this note?").button("Keep", Msg::Dismiss).primary("Delete", Msg::Delete));
        modal(page(u64::from(state.open.is_some()), content), asking).into()
    }
}

pub fn root() -> Element<Request> {
    component(Notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_called_by_its_first_line_with_anything_in_it() {
        let dir = std::env::temp_dir().join(format!("dwindle-notes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (older, newer) = (dir.join("100.txt"), dir.join("200.txt"));
        std::fs::write(&older, "\n  \nShopping\nmilk").unwrap();
        std::fs::write(&newer, "").unwrap();
        std::fs::write(dir.join("other"), "not a note").unwrap();
        assert_eq!(notes_in(&dir), [newer.clone(), older.clone()]);
        assert_eq!(title_of(&older), "Shopping");
        assert_eq!(title_of(&newer), "Empty note");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
