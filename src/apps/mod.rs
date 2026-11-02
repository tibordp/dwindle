//! The screen apps: component trees, each run as a tokio task by
//! [`crate::ui`].

#[cfg(feature = "apps")]
mod launcher;
mod settings;
mod sheet;
#[cfg(feature = "apps")]
mod sketch;
mod status;
#[cfg(feature = "apps")]
mod widgets;

use dwindle_ui::widgets::Icon;

use crate::ui::{App, Asleep, Hidden, Place, Shell, SystemLayer};

/// What the system sheet's gear opens.
const SETTINGS: &str = "settings";

/// What's on screen. Status and settings read everything afresh on opening, and
/// the sketch app's drawing is all it has.
pub fn shell() -> Shell {
    #[allow(unused_mut)]
    let mut apps = vec![
        App { name: "status", icon: Icon::Pulse, root: Box::new(status::root), asleep: Asleep::Zzz, hidden: Hidden::Stop },
        App { name: SETTINGS, icon: Icon::Gear, root: Box::new(settings::root), asleep: Asleep::Zzz, hidden: Hidden::Stop },
        #[cfg(feature = "apps")]
        App { name: "sketch", icon: Icon::Pencil, root: Box::new(sketch::root), asleep: Asleep::Repaint, hidden: Hidden::Keep },
        #[cfg(feature = "apps")]
        App { name: "widgets", icon: Icon::Squares, root: Box::new(widgets::root), asleep: Asleep::Leave, hidden: Hidden::Stop },
    ];
    #[cfg(feature = "apps")]
    {
        let others: Vec<(&'static str, Icon)> = apps.iter().map(|a| (a.name, a.icon)).collect();
        let root = Box::new(move || launcher::root(others.clone()));
        apps.insert(0, App { name: launcher::NAME, icon: Icon::Home, root, asleep: Asleep::Zzz, hidden: Hidden::Keep });
    }
    Shell {
        apps,
        sheet: SystemLayer { root: sheet::root, place: Place::Top(sheet::HEIGHT) },
        power: SystemLayer { root: |_| sheet::power_menu(), place: Place::Middle(sheet::POWER_WIDTH, sheet::POWER_HEIGHT) },
    }
}
