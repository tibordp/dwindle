//! `dwindle:settings`: settings kept across boots. An app only gets at its own, those under
//! `/NAME/`, where NAME is the app's name.

use crate::client::client;
use crate::wire::Error;

pub const NAME: &str = "dwindle:settings@0.1";
/// `(path) -> Option<String>`, at once: as set, or else its default.
pub const GET: u16 = 0;
/// `(path, text) -> ()`, at once, checked against the setting's kind.
pub const SET: u16 = 1;

/// A setting's text, if there's such a setting.
pub fn get(path: &str) -> Option<String> {
    client().call_now(NAME, GET, &path).unwrap_or_else(|e| panic!("the setting {path}: {e}"))
}

/// Changes a setting, given as text as typed. It's kept soon after.
pub fn set(path: &str, text: &str) -> Result<(), Error> {
    client().call_now(NAME, SET, &(path, text))
}

/// A place on the map, by name.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub latitude: f64,
    pub longitude: f64,
    pub name: String,
}

impl Place {
    /// As a setting has it: `nowhere`, or latitude and longitude in degrees, then the name.
    pub fn parse(text: &str) -> Result<Option<Place>, String> {
        if text == "nowhere" {
            return Ok(None);
        }
        let usage = || format!("{text:?} isn't a latitude, a longitude and a name");
        let mut words = text.splitn(3, ' ');
        let mut degrees = |most: f64| words.next().and_then(|w| w.parse().ok()).filter(|d: &f64| d.abs() <= most).ok_or_else(usage);
        let (latitude, longitude) = (degrees(90.0)?, degrees(180.0)?);
        let name = words.next().filter(|n| !n.trim().is_empty() && !n.contains(char::is_control)).ok_or_else(usage)?;
        Ok(Some(Place { latitude, longitude, name: name.trim().to_owned() }))
    }

    /// The other way round.
    pub fn format(place: Option<&Place>) -> String {
        place.map_or("nowhere".into(), |p| format!("{} {} {}", p.latitude, p.longitude, p.name))
    }
}
