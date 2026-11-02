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

use crate::ui::{App, Asleep, Hidden, Place, Shell, SystemLayer};

/// What the system sheet's gear opens.
const SETTINGS: &str = "settings";

/// What's on screen. Status and settings read everything afresh on opening, and
/// the sketch app's drawing is all it has.
pub fn shell() -> Shell {
    #[allow(unused_mut)]
    let mut apps = vec![
        App { name: "status", root: Box::new(status::root), asleep: Asleep::Zzz, hidden: Hidden::Stop },
        App { name: SETTINGS, root: Box::new(settings::root), asleep: Asleep::Zzz, hidden: Hidden::Stop },
        #[cfg(feature = "apps")]
        App { name: "sketch", root: Box::new(sketch::root), asleep: Asleep::Repaint, hidden: Hidden::Keep },
        #[cfg(feature = "apps")]
        App { name: "widgets", root: Box::new(widgets::root), asleep: Asleep::Leave, hidden: Hidden::Stop },
    ];
    #[cfg(feature = "apps")]
    {
        let names: Vec<&'static str> = apps.iter().map(|a| a.name).collect();
        let root = Box::new(move || launcher::root(names.clone()));
        apps.insert(0, App { name: launcher::NAME, root, asleep: Asleep::Zzz, hidden: Hidden::Keep });
    }
    Shell {
        apps,
        sheet: SystemLayer { root: sheet::root, place: Place::Top(sheet::HEIGHT) },
        power: SystemLayer { root: |_| sheet::power_menu(), place: Place::Middle(sheet::POWER_WIDTH, sheet::POWER_HEIGHT) },
    }
}
