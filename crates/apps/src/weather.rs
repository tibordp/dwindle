//! The weather somewhere, from Open-Meteo, whose free API needs no key: now, the next
//! day by the hour and the week by the day. The place comes from searching their
//! place names and stays chosen, and the last forecast fetched is kept, so there's something
//! to show with no network. The layout stays the same whatever it's showing.
//!
//! While the system sleeps it stays up, without the controls, and wakes the system once
//! an hour to bring itself up to date.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Icon, Track, button, chart, column, expand, grid, icon, icon_button, list_item, page, row, rule, scroll, space, text, text_input};
use serde::{Deserialize, Serialize};

use dwindle_api::http;
use dwindle_api::settings::{self, Place};
use dwindle_api::clock;
use dwindle_api::files::write_atomic;
use dwindle_api::power::{self, Wake};
use dwindle_api::system::Request;
use dwindle_api::log;

/// The setting saying where to show the weather for.
const PLACE: &str = "/weather/place";

/// The last forecast, to show with no network.
fn saved_file() -> std::path::PathBuf {
    dwindle_api::system::data_dir().join("weather.json")
}

fn saved_place() -> Option<Place> {
    settings::get(PLACE).and_then(|text| Place::parse(&text).ok().flatten())
}
/// How long a fetched forecast is good for. Their current conditions change every 15 minutes.
const FRESH_FOR: Duration = Duration::from_secs(30 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often it wakes the system to fetch while asleep, and how late that may be, to
/// share a wake with anything else.
const HOURLY: Duration = Duration::from_secs(3600);
const HOURLY_SLACK: Duration = Duration::from_secs(60);
/// A degree or two shouldn't look like a mountain.
const LEAST_RANGE: f32 = 8.0;
const FOUND_MOST: usize = 10;

const NOW_ICON: f32 = 240.0;
const NOW: TextStyle = TextStyle::new(FontClass::Sans, 180.0).bold();
const CHART: i32 = 300;
const DAY_ICON: f32 = 68.0;

const FORECAST: &str = "https://api.open-meteo.com/v1/forecast";
const FIELDS: &str = "current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,is_day\
                      &hourly=temperature_2m,precipitation_probability&forecast_hours=24\
                      &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,sunrise,sunset&forecast_days=7\
                      &timezone=auto";
const SEARCH: &str = "https://geocoding-api.open-meteo.com/v1/search";

/// Open-Meteo's answer. Anything but `current` may have gaps, as null. Times are
/// the place's own, as text.
#[derive(Debug, Deserialize)]
struct Forecast {
    current: Current,
    hourly: Hourly,
    daily: Daily,
}

#[derive(Debug, Deserialize)]
struct Current {
    temperature_2m: f32,
    apparent_temperature: f32,
    relative_humidity_2m: f32,
    weather_code: u8,
    wind_speed_10m: f32,
    is_day: u8,
}

#[derive(Debug, Deserialize)]
struct Hourly {
    time: Vec<String>,
    temperature_2m: Vec<Option<f32>>,
    precipitation_probability: Vec<Option<f32>>,
}

#[derive(Debug, Deserialize)]
struct Daily {
    time: Vec<String>,
    weather_code: Vec<Option<u8>>,
    temperature_2m_max: Vec<Option<f32>>,
    temperature_2m_min: Vec<Option<f32>>,
    precipitation_sum: Vec<Option<f32>>,
    sunrise: Vec<Option<String>>,
    sunset: Vec<Option<String>>,
}

/// The kept forecast: the answer as it came, with its place and time.
#[derive(Serialize, Deserialize)]
struct Saved {
    latitude: f64,
    longitude: f64,
    fetched: i64,
    body: String,
}

impl Saved {
    fn read(path: &Path, place: &Place) -> Option<Fetched> {
        let saved: Saved = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        if saved.latitude != place.latitude || saved.longitude != place.longitude {
            return None;
        }
        Some(Fetched { forecast: Arc::new(serde_json::from_str(&saved.body).ok()?), at: saved.fetched })
    }
}

#[derive(Clone, Debug)]
struct Fetched {
    forecast: Arc<Forecast>,
    /// Unix time.
    at: i64,
}

#[derive(Clone, Debug, Deserialize)]
struct Found {
    name: String,
    latitude: f64,
    longitude: f64,
    admin1: Option<String>,
    country: Option<String>,
}

/// No results at all leaves the field out.
#[derive(Deserialize)]
struct Search {
    results: Option<Vec<Found>>,
}

impl Found {
    fn place(&self) -> Place {
        let name = match &self.country {
            Some(country) => format!("{}, {country}", self.name),
            None => self.name.clone(),
        };
        Place { latitude: self.latitude, longitude: self.longitude, name: name.replace(char::is_control, " ") }
    }

    /// The rest of where it is.
    fn region(&self) -> String {
        [&self.admin1, &self.country].into_iter().flatten().filter(|s| **s != self.name).cloned().collect::<Vec<_>>().join(", ")
    }
}

/// The meaning of a WMO weather code: a word and a picture.
fn described(code: u8, day: bool) -> (&'static str, Icon) {
    match code {
        0 => ("Clear", if day { Icon::Sun } else { Icon::Moon }),
        1 => ("Mainly clear", if day { Icon::Sun } else { Icon::Moon }),
        2 => ("Partly cloudy", Icon::PartlyCloudy { day }),
        3 => ("Overcast", Icon::Cloud),
        45 | 48 => ("Fog", Icon::Fog),
        51..=55 => ("Drizzle", Icon::Rain),
        56 | 57 => ("Freezing drizzle", Icon::Rain),
        61 => ("Light rain", Icon::Rain),
        63 => ("Rain", Icon::Rain),
        65 => ("Heavy rain", Icon::Rain),
        66 | 67 => ("Freezing rain", Icon::Rain),
        71 => ("Light snow", Icon::Snow),
        73 | 77 => ("Snow", Icon::Snow),
        75 => ("Heavy snow", Icon::Snow),
        80..=82 => ("Showers", Icon::Rain),
        85 | 86 => ("Snow showers", Icon::Snow),
        95 => ("Thunderstorm", Icon::Storm),
        96 | 99 => ("Thunderstorm, hail", Icon::Storm),
        _ => ("Unknown", Icon::Info),
    }
}

/// `9°`, with no such thing as `-0°`, and a dash for a gap.
fn degrees(value: Option<f32>) -> String {
    match value {
        Some(v) => format!("{}°", v.round() as i32),
        None => "–".to_owned(),
    }
}

/// `15:00` from `2026-11-03T15:00`.
fn time_of(when: &str) -> &str {
    when.get(11..16).unwrap_or("–")
}

/// `Tue` from `2026-11-03`.
fn weekday_of(date: &str) -> &'static str {
    let part = |range: std::ops::Range<usize>| date.get(range)?.parse().ok();
    let civil = (|| {
        let (year, month, day) = (part(0..4)? as i32, part(5..7)?, part(8..10)?);
        ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some(clock::Civil { year, month, day, hour: 0, minute: 0, second: 0 })
    })();
    civil.map_or("–", |c| c.weekday().get(..3).unwrap_or("–"))
}

async fn fetch(place: Place) -> io::Result<Fetched> {
    let url = format!("{FORECAST}?latitude={}&longitude={}&{}", place.latitude, place.longitude, FIELDS);
    let body = http::get(&url).await?.ok()?;
    let forecast = serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let at = clock::now();
    let saved = Saved { latitude: place.latitude, longitude: place.longitude, fetched: at, body: String::from_utf8_lossy(&body).into_owned() };
    let write = tokio::task::spawn_blocking(move || {
        let text = serde_json::to_string(&saved).map_err(io::Error::other)?;
        write_atomic(&saved_file(), text.as_bytes(), 0o644)
    });
    match write.await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => log!("weather: saving: {e}"),
        Err(e) => log!("weather: saving: {e}"),
    }
    Ok(Fetched { forecast: Arc::new(forecast), at })
}

async fn search(query: String) -> io::Result<Vec<Found>> {
    let url = format!("{SEARCH}?name={}&count={FOUND_MOST}&format=json", http::encode(query.trim()));
    let body = http::get(&url).await?.ok()?;
    let answer: Search = serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(answer.results.unwrap_or_default())
}

struct Weather;

#[derive(Default)]
struct State {
    /// Just the weather, with no controls.
    asleep: bool,
    /// Holds the system up, on an hourly wake, until there's something to show or not.
    wake: Option<Arc<Wake>>,
    place: Option<Place>,
    shown: Option<Fetched>,
    /// Counts fetches, so that only the latest one's answer or timer counts.
    fetches: u64,
    fetching: bool,
    problem: Option<String>,
    searching: bool,
    query: String,
    found: Vec<Found>,
    /// Counts searches, the same way.
    searches: u64,
    looking: bool,
    /// The outcome of the last search.
    note: Option<String>,
}

#[derive(Clone)]
enum Msg {
    Refresh,
    /// A fetch's answer.
    Fetched(u64, Result<Fetched, String>),
    /// Time for another, if it's still that fetch's turn.
    Due(u64),
    /// An hour went by, and this may be holding the system up.
    Hour(Arc<Wake>),
    /// The forecast fetched during an hourly wake is on the panel.
    ShownAsleep,
    OpenSearch,
    Back,
    Query(String),
    Search,
    Found(u64, Result<Vec<Found>, String>),
    Pick(Found),
}

impl State {
    fn fetch(&mut self) -> Task<Msg> {
        let Some(place) = self.place.clone() else { return Task::none() };
        self.fetches += 1;
        self.fetching = true;
        let turn = self.fetches;
        Task::future(async move { Msg::Fetched(turn, fetch(place).await.map_err(|e| e.to_string())) })
    }

    /// Another fetch after `wait`, on a lazy timer: nobody's looking while it sleeps,
    /// and on waking it's the first thing to do.
    fn again_after(&self, wait: Duration) -> Task<Msg> {
        let turn = self.fetches;
        Task::future(async move {
            let _ = power::Timer::new("weather").after(wait).await;
            Msg::Due(turn)
        })
    }
}

fn hourly() -> Task<Msg> {
    Task::future(async {
        let wake = power::Timer::new("weather hourly").wakes().within(HOURLY_SLACK).after(HOURLY).await;
        Msg::Hour(Arc::new(wake))
    })
}

impl Component for Weather {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, s: &mut State) -> Task<Msg> {
        s.place = saved_place();
        let Some(place) = &s.place else {
            s.searching = true;
            return hourly();
        };
        s.shown = Saved::read(&saved_file(), place);
        let age = s.shown.as_ref().map(|f| Duration::from_secs((clock::now() - f.at).max(0) as u64));
        let first = match age.filter(|a| *a < FRESH_FOR) {
            Some(age) => s.again_after(FRESH_FOR - age),
            None => s.fetch(),
        };
        Task::batch([first, hourly()])
    }

    fn phase(&self, s: &mut State, phase: Phase) -> Update<Msg, Request> {
        match phase {
            Phase::Sleeping => s.asleep = true,
            Phase::Waking => s.asleep = false,
            _ => {}
        }
        Update::none()
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Refresh => return Update::task(s.fetch()),
            Msg::Fetched(turn, _) if turn != s.fetches => {}
            Msg::Fetched(_, result) => {
                s.fetching = false;
                let wake = s.wake.take();
                let again = s.again_after(if result.is_ok() { FRESH_FOR } else { RETRY_AFTER });
                match result {
                    Ok(fetched) => {
                        s.shown = Some(fetched);
                        s.problem = None;
                        // The panel is left alone until it's asked, which takes a full
                        // refresh; a failed fetch isn't worth one.
                        if let Some(wake) = wake.filter(|_| s.asleep) {
                            let show = Task::future(async move {
                                if let Err(e) = dwindle_api::system::show_asleep().await {
                                    log!("weather: {e}");
                                }
                                drop(wake);
                                Msg::ShownAsleep
                            });
                            return Update::task(Task::batch([again, show]));
                        }
                    }
                    Err(e) => {
                        log!("weather: {e}");
                        s.problem = Some(e);
                    }
                }
                return Update::task(again);
            }
            Msg::Due(turn) if turn == s.fetches && !s.fetching => return Update::task(s.fetch()),
            Msg::Due(_) => {}
            Msg::Hour(wake) => {
                // Awake, the half-hourly fetch sees to it, and this holds nothing.
                if !s.asleep || s.place.is_none() {
                    return Update::task(hourly());
                }
                s.wake = Some(wake);
                let fetch = if s.fetching { Task::none() } else { s.fetch() };
                return Update::task(Task::batch([fetch, hourly()]));
            }
            Msg::ShownAsleep => {}
            Msg::OpenSearch => s.searching = true,
            Msg::Back => s.searching = false,
            Msg::Query(query) => s.query = query,
            Msg::Search if s.query.trim().is_empty() => {}
            Msg::Search => {
                s.searches += 1;
                s.looking = true;
                let (turn, query) = (s.searches, s.query.clone());
                return Update::task(Task::future(async move { Msg::Found(turn, search(query).await.map_err(|e| e.to_string())) }));
            }
            Msg::Found(turn, _) if turn != s.searches => {}
            Msg::Found(_, result) => {
                s.looking = false;
                match result {
                    Ok(found) => {
                        s.note = found.is_empty().then(|| format!("No places called {}.", s.query.trim()));
                        s.found = found;
                    }
                    Err(e) => {
                        log!("weather: searching: {e}");
                        s.note = Some(format!("Couldn't search: {e}"));
                    }
                }
            }
            Msg::Pick(found) => {
                let place = found.place();
                if let Err(e) = settings::set(PLACE, &Place::format(Some(&place))) {
                    log!("weather: keeping the place: {e}");
                }
                s.place = Some(place);
                s.shown = None;
                s.problem = None;
                s.searching = false;
                return Update::task(s.fetch());
            }
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        if s.searching && !s.asleep { page(1, search_page(s)) } else { page(0, forecast_page(s)) }
    }
}

fn small() -> TextStyle {
    TextStyle::new(FontClass::Sans, theme::SMALL)
}

fn quiet() -> TextStyle {
    TextStyle { grey: theme::DARK, ..small() }
}

fn search_page(s: &State) -> Element<Msg> {
    let status = match (&s.note, s.found.is_empty()) {
        _ if s.looking => "Searching…".to_owned(),
        (Some(note), _) => note.clone(),
        (None, true) => "Search for a place by name.".to_owned(),
        (None, false) => "Which one?".to_owned(),
    };
    let items: Vec<Element<Msg>> = s
        .found
        .iter()
        .enumerate()
        .map(|(i, found)| list_item(found.name.clone()).detail(found.region()).on_press(Msg::Pick(found.clone())).key(&i.to_string()))
        .collect();
    column([
        row([
            icon_button(Icon::Back).small().on_press(Msg::Back).enabled(s.place.is_some()).into(),
            expand(text_input(&s.query).placeholder("Place").on_change(Msg::Query).on_submit(Msg::Search)).into(),
            button("Search").on_press(Msg::Search).enabled(!s.looking && !s.query.trim().is_empty()).into(),
        ])
        .spacing(theme::SPACE_S)
        .align(Align::Center)
        .into(),
        text(status).lines(1).style(small()).into(),
        expand(scroll(column(items))).into(),
    ])
    .spacing(theme::SPACE_M)
    .padding(theme::SPACE_M)
    .into()
}

fn forecast_page(s: &State) -> Element<Msg> {
    let title = s.place.as_ref().map_or("Weather", |p| p.name.as_str());
    let title: Element<Msg> = expand(text(title).lines(1).style(TextStyle::new(FontClass::Sans, theme::LARGE).bold())).into();
    let header = if s.asleep {
        // As tall as with the buttons, so that nothing else moves.
        row([title, space(0, theme::ROW).into()])
    } else {
        row([title, icon_button(Icon::Restart).on_press(Msg::Refresh).enabled(!s.fetching).into(), icon_button(Icon::Search).on_press(Msg::OpenSearch).into()])
    }
    .spacing(theme::SPACE_S)
    .align(Align::Center);
    let content: Element<Msg> = match &s.shown {
        Some(fetched) => forecast(&fetched.forecast),
        None => expand(space(0, 0)).into(),
    };
    let footer = row([
        expand(text(status(s)).lines(1).style(small())).into(),
        text("Weather data by Open-Meteo").lines(1).style(quiet()).into(),
    ])
    .spacing(theme::SPACE_M);
    column([header.into(), content, footer.into()]).spacing(theme::SPACE_M).padding(theme::SPACE_M).into()
}

fn status(s: &State) -> String {
    // Asleep, this may stay up for hours: the forecast's age matters most.
    if !s.asleep {
        if s.fetching {
            return "Updating…".to_owned();
        }
        if let Some(problem) = &s.problem {
            return format!("Couldn't update: {problem}");
        }
    }
    match &s.shown {
        Some(fetched) => {
            let (then, today) = (clock::local(fetched.at).civil, clock::local(clock::now()).civil);
            if (then.year, then.month, then.day) == (today.year, today.month, today.day) {
                format!("Updated {:02}:{:02}", then.hour, then.minute)
            } else {
                format!("Updated {} {}, {:02}:{:02}", then.month_name().get(..3).unwrap_or(""), then.day, then.hour, then.minute)
            }
        }
        None => "No forecast yet.".to_owned(),
    }
}

/// Everything between the header and the footer: as tall as the remaining space, with the
/// days taking up the slack.
fn forecast(f: &Forecast) -> Element<Msg> {
    expand(column([now(&f.current, &f.daily), rule().into(), hours(&f.hourly), rule().into(), expand(days(&f.daily)).into()]).spacing(theme::SPACE_S)).into()
}

fn now(c: &Current, d: &Daily) -> Element<Msg> {
    let (words, picture) = described(c.weather_code, c.is_day != 0);
    let sun = |picture: Icon, when: Option<&Option<String>>| -> [Element<Msg>; 2] {
        let when = when.and_then(Option::as_deref).map_or("–", time_of).to_owned();
        [icon(picture).size(52.0).into(), text(when).into()]
    };
    let side = column([
        text(words).lines(1).style(TextStyle::new(FontClass::Sans, theme::LARGE).bold()).into(),
        text(format!("Feels like {}", degrees(Some(c.apparent_temperature)))).lines(1).into(),
        row([
            icon(Icon::Wind).size(52.0).into(),
            text(format!("{} km/h", c.wind_speed_10m.round() as i32)).lines(1).into(),
            space(theme::SPACE_S, 0).into(),
            icon(Icon::Droplet).size(52.0).into(),
            text(format!("{}%", c.relative_humidity_2m.round() as i32)).lines(1).into(),
        ])
        .spacing(theme::SPACE_XS)
        .align(Align::Center)
        .into(),
        row(sun(Icon::Sunrise, d.sunrise.first()).into_iter().chain([space(theme::SPACE_S, 0).into()]).chain(sun(Icon::Sunset, d.sunset.first())))
            .spacing(theme::SPACE_XS)
            .align(Align::Center)
            .into(),
    ])
    .spacing(theme::SPACE_XS);
    row([icon(picture).size(NOW_ICON).into(), text(degrees(Some(c.temperature_2m))).lines(1).style(NOW).into(), expand(side).into()])
        .spacing(theme::SPACE_S)
        .align(Align::Center)
        .into()
}

/// Temperature as a line over the chance of rain as bars.
fn hours(h: &Hourly) -> Element<Msg> {
    let temperatures = || h.temperature_2m.iter().enumerate().filter_map(|(i, t)| Some((i, (*t)?)));
    let mut plot = chart(CHART).line(h.temperature_2m.iter().copied(), LEAST_RANGE).bars(h.precipitation_probability.iter().copied(), 100.0);
    for (at, when) in h.time.iter().enumerate().step_by(4) {
        plot = plot.label(at, time_of(when));
    }
    let highest = temperatures().max_by(|a, b| a.1.total_cmp(&b.1));
    let lowest = temperatures().min_by(|a, b| a.1.total_cmp(&b.1));
    for (at, value) in highest.into_iter().chain(lowest.filter(|l| Some(l.0) != highest.map(|h| h.0))) {
        plot = plot.mark(at, degrees(Some(value)));
    }
    let rain = h.precipitation_probability.iter().flatten().copied().fold(0.0, f32::max);
    let caption = format!("Temperature and chance of rain (up to {}%)", rain.round() as i32);
    column([text(caption).lines(1).style(quiet()).into(), plot.into()]).spacing(theme::SPACE_XS).into()
}

/// A row a day: the name, a picture, the rain, the high and the low.
fn days(d: &Daily) -> Element<Msg> {
    let right = |t: String, style: TextStyle| -> Element<Msg> { row([expand(space(0, 0)).into(), text(t).lines(1).style(style).into()]).into() };
    let mut cells: Vec<Element<Msg>> = Vec::new();
    for (i, date) in d.time.iter().enumerate() {
        let code = d.weather_code.get(i).copied().flatten();
        let (words, picture) = code.map_or(("–", Icon::Info), |c| described(c, true));
        let rain = d.precipitation_sum.get(i).copied().flatten().filter(|mm| *mm >= 0.1);
        cells.extend([
            text(weekday_of(date)).style(theme::body().bold()).into(),
            icon(picture).size(DAY_ICON).into(),
            text(words).lines(1).style(small()).into(),
            right(rain.map_or(String::new(), |mm| format!("{mm:.1} mm")), small()),
            right(degrees(d.temperature_2m_max.get(i).copied().flatten()), theme::body().bold()),
            right(degrees(d.temperature_2m_min.get(i).copied().flatten()), TextStyle { grey: theme::DARK, ..theme::body() }),
        ]);
    }
    grid([Track::Fixed(110), Track::Fixed(84), Track::Fr(1), Track::Fixed(130), Track::Fixed(90), Track::Fixed(90)], cells).spacing(theme::SPACE_XS).centred().into()
}

pub fn root() -> Element<Request> {
    component(Weather)
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;

    use super::*;

    const SAMPLE: &str = include_str!("weather_sample.json");

    fn sample() -> Forecast {
        serde_json::from_str(SAMPLE).unwrap()
    }

    #[test]
    fn a_real_answer_reads() {
        let f = sample();
        assert_eq!(f.hourly.time.len(), 24);
        assert_eq!(f.daily.time.len(), 7);
        assert_eq!(f.daily.sunrise.len(), 7);
    }

    #[test]
    fn gaps_and_short_lists_are_no_trouble() {
        let f: Forecast = serde_json::from_str(
            r#"{"current":{"temperature_2m":-0.4,"apparent_temperature":-3,"relative_humidity_2m":80,"weather_code":200,"wind_speed_10m":1,"is_day":0},
                "hourly":{"time":["bad"],"temperature_2m":[null,null],"precipitation_probability":[]},
                "daily":{"time":["2026-13-40","2026"],"weather_code":[null],"temperature_2m_max":[],"temperature_2m_min":[null],"precipitation_sum":[],"sunrise":[null],"sunset":[]}}"#,
        )
        .unwrap();
        let mut ui = Ui::new(forecast(&f), 1072, 1448);
        ui.render();
        assert_eq!(degrees(Some(f.current.temperature_2m)), "0°");
        assert_eq!(weekday_of("2026-13-40"), "–");
        assert_eq!(time_of("bad"), "–");
    }

    #[test]
    fn a_non_answer_is_an_error() {
        assert!(serde_json::from_str::<Forecast>("{\"error\":true,\"reason\":\"no\"}").is_err());
        assert!(serde_json::from_str::<Forecast>("<html>").is_err());
    }

    #[test]
    fn weekdays_and_times_come_out_of_their_text() {
        assert_eq!(weekday_of("2026-11-03"), "Tue");
        assert_eq!(time_of("2026-11-03T15:15"), "15:15");
        assert_eq!(degrees(Some(-7.6)), "-8°");
        assert_eq!(degrees(None), "–");
    }

    #[test]
    fn nothing_found_has_no_results_field() {
        let answer: Search = serde_json::from_str(r#"{"generationtime_ms":0.1}"#).unwrap();
        assert!(answer.results.is_none());
    }

    #[test]
    fn a_place_is_called_by_its_name_and_country() {
        let found: Vec<Found> =
            serde_json::from_str(r#"[{"name":"Monaco","latitude":43.7,"longitude":7.4,"country":"Monaco","admin1":"Commune de Monaco"},{"name":"Nowhere\nat all","latitude":1,"longitude":2}]"#).unwrap();
        assert_eq!(found[0].place().name, "Monaco, Monaco");
        assert_eq!(found[0].region(), "Commune de Monaco");
        assert_eq!(found[1].place().name, "Nowhere at all");
        assert_eq!(found[1].region(), "");
    }

    #[test]
    fn saved_weather_is_for_one_place() {
        let path = std::env::temp_dir().join(format!("dwindle-weather-{}", std::process::id()));
        let saved = Saved { latitude: 46.0, longitude: 14.0, fetched: 1000, body: SAMPLE.to_owned() };
        std::fs::write(&path, serde_json::to_string(&saved).unwrap()).unwrap();
        let here = Place { latitude: 46.0, longitude: 14.0, name: "Here".into() };
        let there = Place { latitude: 47.0, ..here.clone() };
        assert_eq!(Saved::read(&path, &here).unwrap().at, 1000);
        assert!(Saved::read(&path, &there).is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(Saved::read(&path, &here).is_none());
    }

    #[test]
    fn asleep_it_says_only_how_old_it_is() {
        dwindle_api::testing::install();
        let fetched = Fetched { forecast: Arc::new(sample()), at: clock::now() };
        let s = State { asleep: true, fetching: true, problem: Some("no network".into()), shown: Some(fetched.clone()), ..State::default() };
        assert!(status(&s).starts_with("Updated "), "{}", status(&s));
        let s = State { fetching: true, shown: Some(fetched.clone()), ..State::default() };
        assert_eq!(status(&s), "Updating…");
        let s = State { problem: Some("no network".into()), shown: Some(fetched), ..State::default() };
        assert_eq!(status(&s), "Couldn't update: no network");
    }

    /// Writes the screens as PGM files where `WEATHER_SCREENS` says,
    /// to look at: `cargo test --lib -- --ignored weather_screens`.
    #[test]
    #[ignore]
    fn weather_screens() {
        dwindle_api::testing::install();
        let dir = std::env::var("WEATHER_SCREENS").unwrap();
        let save = |name: &str, root: Element<Msg>| {
            let mut ui = Ui::new(root, 1072, 1448);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        let place = Place { latitude: 46.05, longitude: 14.5, name: "Škofja Loka, Slovenia".into() };
        let fetched = Fetched { forecast: Arc::new(sample()), at: 1_793_750_000 };
        let shown = || State { place: Some(place.clone()), shown: Some(fetched.clone()), ..State::default() };
        save("forecast", forecast_page(&shown()));
        save("asleep", forecast_page(&State { asleep: true, fetching: true, problem: Some("no network".into()), ..shown() }));
        save("updating", forecast_page(&State { fetching: true, ..shown() }));
        save("failed", forecast_page(&State { problem: Some("no network".into()), ..shown() }));
        save("empty", forecast_page(&State { place: Some(place.clone()), fetching: true, ..State::default() }));
        let found: Vec<Found> = serde_json::from_str(
            r#"[{"name":"Škofja Loka","latitude":46.17,"longitude":14.31,"country":"Slovenia","admin1":"Škofja Loka"},
                {"name":"Ljubljana","latitude":46.05,"longitude":14.51,"country":"Slovenia","admin1":"Ljubljana"},
                {"name":"Omsk","latitude":54.99,"longitude":73.37,"country":"Russia","admin1":"Omsk Oblast"}]"#,
        )
        .unwrap();
        save("search", search_page(&State { query: "loka".into(), found, ..shown() }));
    }
}
