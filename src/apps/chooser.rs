//! The system asking which of several apps should have a file.

use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{Dialog, dialog};

use crate::ui::Request;

const WIDTH: i32 = 860;
/// All of it but the buttons, with room for a long name to take a second line.
const BESIDES_BUTTONS: i32 = 300;
/// A button, and the gap to the next.
const PER_BUTTON: i32 = 112;

fn question(name: &str, labels: &[&'static str]) -> Dialog<Request> {
    let asked = dialog(name).title("Open with");
    let asked = labels.iter().enumerate().fold(asked, |asked, (i, label)| asked.button(*label, Request::Choose(i)));
    asked.primary("Cancel", Request::ChooseNone)
}

pub fn root(name: &str, labels: &[&'static str]) -> Element<Request> {
    question(name, labels).into()
}

/// How much room that takes, for this many apps.
pub fn size(apps: usize) -> (i32, i32) {
    (WIDTH, BESIDES_BUTTONS + (apps as i32 + 1) * PER_BUTTON)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;
    use dwindle_ui::theme;
    use dwindle_ui::widgets::{modal, space};

    use super::*;

    /// How tall it is, drawn with room to spare, and the margin around it.
    fn wants(name: &str, labels: &[&'static str]) -> i32 {
        let (w, h) = (1072, 1448);
        let mut ui: Ui<Request> = Ui::new(modal(space(0, 0), Some(question(name, labels))).into(), w, h);
        ui.render();
        let frame = ui.frame();
        let inked: Vec<i32> = (0..h).filter(|&y| (0..w).any(|x| frame.get(x, y) < 128)).collect();
        inked.last().unwrap() - inked.first().unwrap() + 1 + 2 * theme::SPACE_S
    }

    #[test]
    fn it_fits_its_layer_however_many_apps_there_are() {
        let long = "a name of a file that's long enough to want a second line of its own.txt";
        for labels in [&["Notes", "Widgets"][..], &["Notes", "Widgets", "Browser"][..], &["Notes", "Widgets", "Browser", "Files"][..]] {
            let (_, height) = size(labels.len());
            for name in ["short.txt", long] {
                let wants = wants(name, labels);
                assert!(wants <= height, "{} apps want {wants} of {height}", labels.len());
                assert!(height - wants < 2 * PER_BUTTON, "{} apps want only {wants} of {height}", labels.len());
            }
        }
    }
}
