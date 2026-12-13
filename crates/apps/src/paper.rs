//! Paper: the pages printed to this Dwindle, a page at a time, all the jobs one after
//! another. It opens on the newest job, and jumps to it when one arrives. Tap the left of
//! the page to go back, the right to go on, and the middle for controls, which say where
//! the page is from. Pinch to zoom by a step, and drag to look around once zoomed. Each
//! change is one refresh, once the new picture is ready, and the screen stays as it is
//! until then. A page wider than it's tall comes on its side, with the screen's top edge
//! to the right. It stays up while the system sleeps, which is rather the point.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dwindle_ui::component::{Component, Phase, Task, Update, component};
use dwindle_ui::geom::{Point, Rect};
use dwindle_ui::surface::Surface;
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::input::buttons_only;
use dwindle_ui::widgets::{Icon, PictureGesture, column, expand, icon_button, page, picture, row, rule, text, turns};

use crate::later;
use dwindle_api::clock;
use dwindle_api::system::Request;
use dwindle_api::{print, store, system};

/// The screen, which pages are made to fit. Pages are printed for this screen, so its size
/// needn't be asked.
const SCREEN: (i32, i32) = (1072, 1448);
/// How much bigger than fitting the screen each step of zooming is.
const LEVELS: [f32; 4] = [1.0, 1.5, 2.0, 3.0];

struct Paper;

/// A printed page, turned the way it goes.
#[derive(Clone)]
struct Sheet {
    source: Arc<Surface>,
    job: Option<String>,
    when: Option<i64>,
}

#[derive(Default)]
struct State {
    pages: Vec<PathBuf>,
    at: usize,
    sheet: Option<Sheet>,
    /// As it goes on the screen, and the part of the sheet it shows.
    shown: Option<(Arc<Surface>, Rect)>,
    /// Which step of [`LEVELS`].
    level: usize,
    /// The page and zoom step on the screen, which the controls show. They
    /// change with it, as one refresh: anything sent ahead of that is something for the
    /// refresh to wait for.
    showing: (usize, usize),
    /// The point of the sheet in the middle of the screen, as a share of its width and height.
    centre: (f32, f32),
    /// Which piece of work is the one wanted.
    loading: u64,
    /// Goes up each time a new picture is ready, and each change means a refresh.
    turned: u64,
    controls: bool,
    problem: Option<String>,
    there: bool,
}

#[derive(Clone)]
enum Msg {
    Look,
    Listed(Vec<PathBuf>),
    Loaded(u64, Result<(Sheet, Arc<Surface>, Rect), String>),
    Viewed(u64, Arc<Surface>, Rect),
    Gesture(PictureGesture),
    Go(isize),
    Zoom(bool),
    Ready,
}

/// The part of a sheet that shows at this level around this centre, and its size on screen.
fn viewport(size: (i32, i32), level: f32, centre: (f32, f32)) -> (Rect, (i32, i32)) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let fit = (SCREEN.0 as f32 / w).min(SCREEN.1 as f32 / h).min(1.0);
    let scale = fit * level;
    let (show_w, show_h) = (((SCREEN.0 as f32 / scale).min(w)).max(1.0), ((SCREEN.1 as f32 / scale).min(h)).max(1.0));
    let left = (centre.0 * w - show_w / 2.0).clamp(0.0, w - show_w);
    let top = (centre.1 * h - show_h / 2.0).clamp(0.0, h - show_h);
    let rect = Rect::new(left as i32, top as i32, show_w as i32, show_h as i32);
    (rect, (((show_w * scale) as i32).clamp(1, SCREEN.0), ((show_h * scale) as i32).clamp(1, SCREEN.1)))
}

fn view(source: &Surface, level: usize, centre: (f32, f32)) -> (Surface, Rect) {
    let (rect, (w, h)) = viewport((source.width, source.height), LEVELS[level], centre);
    (source.scaled(rect, w, h), rect)
}

/// Keeps the point in the screen's middle within the sheet, going by how much of the sheet
/// shows, so that looking around starts from the part really on the screen.
fn settled(size: (i32, i32), rect: Rect) -> (f32, f32) {
    ((rect.x as f32 + rect.w as f32 / 2.0) / size.0 as f32, (rect.y as f32 + rect.h as f32 / 2.0) / size.1 as f32)
}

/// A page, turned the way it goes.
fn read_sheet(path: &Path) -> io::Result<Sheet> {
    let (width, height, pixels) = print::read_page(path)?;
    let page = Surface { width: width as i32, height: height as i32, pixels };
    let source = if page.width <= page.height {
        page
    } else {
        let mut turned = Surface::new(page.height, page.width, theme::PAPER);
        let all = turned.bounds();
        turned.copy_landscape(&page, all);
        turned
    };
    let (job, when) = print::job_of(path);
    Ok(Sheet { source: Arc::new(source), job, when })
}

fn list() -> Task<Msg> {
    Task::future(async {
        let listed = tokio::task::spawn_blocking(|| store::path().map(|root| print::pages(&root)).unwrap_or_default()).await;
        Msg::Listed(listed.unwrap_or_default())
    })
}

fn look() -> Task<Msg> {
    later("paper", Msg::Look)
}

/// Where the newest job starts.
fn newest_job(pages: &[PathBuf]) -> usize {
    let Some(last) = pages.last().and_then(|p| p.parent()) else { return 0 };
    pages.iter().position(|p| p.parent() == Some(last)).unwrap_or(0)
}

/// Which page of its job this is, and how many it has.
fn place_in_job(pages: &[PathBuf], at: usize) -> Option<(usize, usize)> {
    let job = pages.get(at)?.parent();
    let of_job = |p: &&PathBuf| p.parent() == job;
    Some((pages[..at].iter().filter(of_job).count() + 1, pages.iter().filter(of_job).count()))
}

/// The screen's position, as the point under it on a sheet, in shares of the sheet.
fn under(point: Point, picture: (i32, i32), rect: Rect, size: (i32, i32)) -> (f32, f32) {
    let (left, top) = ((SCREEN.0 - picture.0) / 2, (SCREEN.1 - picture.1) / 2);
    let x = rect.x as f32 + (point.x - left) as f32 * rect.w as f32 / picture.0.max(1) as f32;
    let y = rect.y as f32 + (point.y - top) as f32 * rect.h as f32 / picture.1.max(1) as f32;
    (x / size.0 as f32, y / size.1 as f32)
}

impl State {
    /// Reads the page at `at` and keeps showing the current picture until that's done.
    fn load(&mut self) -> Task<Msg> {
        self.loading += 1;
        let Some(path) = self.pages.get(self.at).cloned() else { return Task::none() };
        let (turn, level, centre) = (self.loading, self.level, self.centre);
        Task::future(async move {
            let loaded = tokio::task::spawn_blocking(move || {
                let sheet = read_sheet(&path)?;
                let (shown, rect) = view(&sheet.source, level, centre);
                Ok::<_, io::Error>((sheet, Arc::new(shown), rect))
            })
            .await;
            Msg::Loaded(
                turn,
                match loaded {
                    Ok(Ok(done)) => Ok(done),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(e) => Err(e.to_string()),
                },
            )
        })
    }

    /// Works out the sheet's picture at the level and centre now.
    fn reframe(&mut self) -> Task<Msg> {
        let Some(sheet) = &self.sheet else { return Task::none() };
        self.loading += 1;
        let (turn, source, level, centre) = (self.loading, sheet.source.clone(), self.level, self.centre);
        Task::future(async move {
            match tokio::task::spawn_blocking(move || view(&source, level, centre)).await {
                Ok((shown, rect)) => Msg::Viewed(turn, Arc::new(shown), rect),
                // The current picture stays.
                Err(_) => Msg::Look,
            }
        })
    }

    /// Has the kernel read the next page, as that's most of the wait for a page that isn't
    /// in its cache, and going on is the likely next step. The kernel drops the read page if it
    /// needs the room.
    fn warm_next(&self) -> Task<Msg> {
        let Some(next) = self.pages.get(self.at + 1).cloned() else { return Task::none() };
        Task::future(async move {
            let _ = tokio::task::spawn_blocking(move || std::fs::read(next)).await;
            Msg::Ready
        })
    }

    /// To another page, which starts out whole.
    fn go(&mut self, by: isize) -> Task<Msg> {
        let Some(at) = self.at.checked_add_signed(by).filter(|at| *at < self.pages.len()) else { return Task::none() };
        self.at = at;
        self.level = 0;
        self.centre = (0.5, 0.5);
        self.load()
    }

    fn zoom(&mut self, closer: bool, at: Option<Point>) -> Task<Msg> {
        let level = if closer { (self.level + 1).min(LEVELS.len() - 1) } else { self.level.saturating_sub(1) };
        if level == self.level {
            return Task::none();
        }
        // The point under the fingers stays there, as far as it can.
        if let (Some(at), Some(sheet), Some((shown, rect))) = (at, &self.sheet, &self.shown) {
            let size = (sheet.source.width, sheet.source.height);
            let point = under(at, (shown.width, shown.height), *rect, size);
            let ratio = LEVELS[self.level] / LEVELS[level];
            self.centre = (point.0 + (self.centre.0 - point.0) * ratio, point.1 + (self.centre.1 - point.1) * ratio);
        }
        self.level = level;
        self.reframe()
    }

    fn gesture(&mut self, gesture: PictureGesture) -> Task<Msg> {
        match gesture {
            PictureGesture::Tap(at) if at.x * 3 < SCREEN.0 => return self.go(-1),
            PictureGesture::Tap(at) if at.x * 3 >= SCREEN.0 * 2 => return self.go(1),
            PictureGesture::Tap(_) => self.controls = !self.controls,
            PictureGesture::Pinch { apart, at } => return self.zoom(apart, Some(at)),
            PictureGesture::Drag { x, y } if self.level > 0 => {
                let (Some(sheet), Some((shown, rect))) = (&self.sheet, &self.shown) else { return Task::none() };
                let (w, h) = (sheet.source.width as f32, sheet.source.height as f32);
                self.centre.0 -= x as f32 * rect.w as f32 / shown.width.max(1) as f32 / w;
                self.centre.1 -= y as f32 * rect.h as f32 / shown.height.max(1) as f32 / h;
                return self.reframe();
            }
            PictureGesture::Drag { .. } => {}
        }
        Task::none()
    }
}

impl Component for Paper {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    /// The first picture is ready before anything shows, so that opening is one refresh.
    fn mount(&self, s: &mut State) -> Task<Msg> {
        let next = look();
        // With buttons, there's no tap to bring the controls up, so they stay up.
        s.controls = buttons_only();
        s.there = store::path().is_some();
        s.pages = store::path().map(|root| print::pages(&root)).unwrap_or_default();
        s.at = newest_job(&s.pages);
        if let Some(path) = s.pages.get(s.at).cloned() {
            let read = tokio::task::block_in_place(|| {
                let sheet = read_sheet(&path)?;
                let (shown, rect) = view(&sheet.source, 0, (0.5, 0.0));
                Ok::<_, io::Error>((sheet, shown, rect))
            });
            match read {
                Ok((sheet, shown, rect)) => {
                    s.centre = settled((sheet.source.width, sheet.source.height), rect);
                    s.sheet = Some(sheet);
                    s.shown = Some((Arc::new(shown), rect));
                    s.showing = (s.at, 0);
                }
                Err(e) => s.problem = Some(e.to_string()),
            }
        }
        Task::batch([s.warm_next(), next])
    }

    fn phase(&self, s: &mut State, phase: Phase) -> Update<Msg, Request> {
        // Only the page stays up while it sleeps.
        if phase == Phase::Sleeping {
            s.controls = false;
        }
        if phase == Phase::Waking && buttons_only() {
            s.controls = true;
        }
        Update::none()
    }

    fn update(&self, s: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                s.there = store::path().is_some();
                return Update::task(Task::batch([list(), next]));
            }
            Msg::Listed(pages) => {
                if pages == s.pages {
                    return Update::none();
                }
                let newer = pages.last() != s.pages.last();
                s.pages = pages;
                if newer || s.at >= s.pages.len() {
                    s.at = newest_job(&s.pages);
                    s.level = 0;
                    s.centre = (0.5, 0.0);
                }
                if s.pages.is_empty() {
                    s.sheet = None;
                    s.shown = None;
                    s.turned += 1;
                    return Update::none();
                }
                return Update::task(s.load());
            }
            Msg::Loaded(turn, _) if turn != s.loading => {}
            Msg::Loaded(_, Ok((sheet, shown, rect))) => {
                s.centre = settled((sheet.source.width, sheet.source.height), rect);
                s.sheet = Some(sheet);
                s.shown = Some((shown, rect));
                s.showing = (s.at, s.level);
                s.problem = None;
                s.turned += 1;
                return Update::task(s.warm_next());
            }
            Msg::Loaded(_, Err(e)) => {
                s.sheet = None;
                s.shown = None;
                s.problem = Some(e);
                s.turned += 1;
            }
            Msg::Viewed(turn, ..) if turn != s.loading => {}
            Msg::Viewed(_, shown, rect) => {
                if let Some(sheet) = &s.sheet {
                    s.centre = settled((sheet.source.width, sheet.source.height), rect);
                }
                s.shown = Some((shown, rect));
                s.showing = (s.at, s.level);
                s.turned += 1;
            }
            Msg::Gesture(gesture) => return Update::task(s.gesture(gesture)),
            Msg::Go(by) => return Update::task(s.go(by)),
            Msg::Zoom(closer) => return Update::task(s.zoom(closer, None)),
            Msg::Ready => {}
        }
        Update::none()
    }

    fn view(&self, s: &State) -> Element<Msg> {
        if let Some((shown, _)) = &s.shown {
            let over = s.controls.then(|| controls(s));
            // The page buttons turn the pages.
            return page(s.turned, turns(picture(shown.clone()).on_gesture(Msg::Gesture).over(over), Msg::Go(-1), Msg::Go(1))).into();
        }
        let said = if let Some(problem) = &s.problem {
            format!("Couldn't show that page: {problem}")
        } else if !s.there {
            "Printed pages are on the user store, which a computer is using over USB.".to_owned()
        } else if !print::enabled() {
            "Nothing has been printed yet. Turn on Printer in Settings to print here.".to_owned()
        } else {
            format!("Nothing has been printed yet. Print to {} from a device on this network.", system::hostname())
        };
        page(s.turned, column([text("Paper").style(theme::title()).into(), text(said).into()]).spacing(theme::SPACE_M).padding(theme::SPACE_L))
    }
}

/// When the job was, as a person would say it.
fn when_text(seconds: i64) -> String {
    let c = clock::local(seconds).civil;
    format!("{}-{:02}-{:02} {:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute)
}

/// The controls: the job and date of this page, and buttons to turn pages and zoom.
fn controls(s: &State) -> Element<Msg> {
    let (at, level) = s.showing;
    let (of_job, job_pages) = place_in_job(&s.pages, at).unwrap_or((1, 1));
    let name = s.sheet.as_ref().and_then(|sheet| sheet.job.clone()).unwrap_or_else(|| "Printed".to_owned());
    let when = s.sheet.as_ref().and_then(|sheet| sheet.when).map(when_text);
    let mut detail = format!("Page {of_job} of {job_pages}");
    if let Some(when) = when {
        detail = format!("{detail} · {when}");
    }
    let step = |icon, msg, enabled| {
        let button = icon_button(icon).instant().on_press(msg).enabled(enabled);
        // The page before, not the way out.
        if icon == Icon::Back { button.previous() } else { button }.into()
    };
    let about = column([text(name).lines(1).into(), text(detail).style(theme::small()).lines(1).into()]);
    let bar = row([
        step(Icon::Back, Msg::Go(-1), at > 0),
        step(Icon::Forward, Msg::Go(1), at + 1 < s.pages.len()),
        expand(about).into(),
        step(Icon::Minus, Msg::Zoom(false), level > 0),
        step(Icon::Plus, Msg::Zoom(true), level + 1 < LEVELS.len()),
    ])
    .spacing(theme::SPACE_M);
    dwindle_ui::widgets::panel(column([rule().strong().into(), column([bar.into()]).padding(theme::SPACE_M).into()])).fill(theme::PAPER).into()
}

pub fn root() -> Element<Request> {
    component(Paper)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn the_newest_job_starts_at_its_first_page() {
        assert_eq!(newest_job(&pages(&["a/1", "a/2", "b/1", "b/2", "b/3"])), 2);
        assert_eq!(newest_job(&[]), 0);
    }

    #[test]
    fn a_page_knows_its_place_in_its_job_among_all_the_others() {
        let all = pages(&["a/1", "a/2", "b/1", "b/2", "b/3"]);
        assert_eq!(place_in_job(&all, 1), Some((2, 2)));
        assert_eq!(place_in_job(&all, 2), Some((1, 3)));
        assert_eq!(place_in_job(&all, 4), Some((3, 3)));
        assert_eq!(place_in_job(&all, 9), None);
    }

    #[test]
    fn a_page_made_for_the_screen_shows_whole_and_pixel_for_pixel() {
        let (rect, size) = viewport(SCREEN, 1.0, (0.5, 0.0));
        assert_eq!(rect, Rect::new(0, 0, SCREEN.0, SCREEN.1));
        assert_eq!(size, SCREEN);
    }

    #[test]
    fn a_big_page_fits_at_first_and_shows_less_as_it_zooms() {
        let a4 = (2480, 3508);
        let (whole, size) = viewport(a4, 1.0, (0.5, 0.5));
        assert_eq!((whole.w, whole.h), a4);
        assert!(size.0 <= SCREEN.0 && size.1 <= SCREEN.1);
        let (half, zoomed) = viewport(a4, 2.0, (0.5, 0.5));
        // It's the height that limits this one, so the height halves.
        assert!((half.h - a4.1 / 2).abs() <= 2, "{half:?}");
        assert!(half.w < a4.0);
        assert!(zoomed.0 <= SCREEN.0 && zoomed.1 <= SCREEN.1);
    }

    #[test]
    fn looking_around_stops_at_the_edges() {
        let (left, _) = viewport(SCREEN, 2.0, (-5.0, -5.0));
        assert_eq!((left.x, left.y), (0, 0));
        let (right, _) = viewport(SCREEN, 2.0, (5.0, 5.0));
        assert_eq!((right.x + right.w, right.y + right.h), SCREEN);
    }

    #[test]
    fn a_tiny_page_or_an_odd_one_doesnt_upset_it() {
        for size in [(1, 1), (1, 8000), (8000, 1), (3, 2)] {
            for level in LEVELS {
                let (rect, out) = viewport(size, level, (0.5, 0.5));
                assert!(rect.w >= 1 && rect.h >= 1 && rect.x >= 0 && rect.y >= 0, "{size:?} {rect:?}");
                assert!(rect.x + rect.w <= size.0 && rect.y + rect.h <= size.1, "{size:?} {rect:?}");
                assert!(out.0 >= 1 && out.1 >= 1 && out.0 <= SCREEN.0 && out.1 <= SCREEN.1, "{out:?}");
            }
        }
    }

    fn with_a_sheet() -> State {
        let source = Arc::new(Surface::new(SCREEN.0, SCREEN.1, 255));
        let (shown, rect) = view(&source, 0, (0.5, 0.5));
        State {
            pages: pages(&["a/1", "a/2", "b/1"]),
            sheet: Some(Sheet { source, job: Some("A letter".into()), when: Some(1_793_750_000) }),
            shown: Some((Arc::new(shown), rect)),
            centre: (0.5, 0.5),
            there: true,
            ..State::default()
        }
    }

    #[test]
    fn taps_go_back_on_or_bring_up_the_controls() {
        let mut s = with_a_sheet();
        s.at = 1;
        let _ = s.gesture(PictureGesture::Tap(Point::new(100, 700)));
        assert_eq!(s.at, 0);
        let _ = s.gesture(PictureGesture::Tap(Point::new(1000, 700)));
        assert_eq!(s.at, 1);
        let _ = s.gesture(PictureGesture::Tap(Point::new(500, 700)));
        assert!(s.controls);
        let _ = s.gesture(PictureGesture::Tap(Point::new(500, 700)));
        assert!(!s.controls);
    }

    #[test]
    fn it_doesnt_go_past_either_end() {
        let mut s = with_a_sheet();
        let _ = s.go(-1);
        assert_eq!(s.at, 0);
        s.at = 2;
        let _ = s.go(1);
        assert_eq!(s.at, 2);
    }

    #[test]
    fn nothing_refreshes_until_the_new_picture_is_there() {
        let mut s = with_a_sheet();
        let before = s.turned;
        let _ = s.go(1);
        assert_eq!(s.turned, before, "still showing the current page");
        let _ = s.zoom(true, None);
        assert_eq!(s.turned, before);
        let (shown, rect) = view(s.sheet.as_ref().unwrap().source.as_ref(), s.level, s.centre);
        let turn = s.loading;
        Paper.update(&mut s, Msg::Viewed(turn, Arc::new(shown), rect));
        assert_eq!(s.turned, before + 1, "once");
    }

    #[test]
    fn with_the_controls_up_nothing_changes_on_the_screen_until_the_new_picture_is_there() {
        dwindle_api::testing::install();
        use dwindle_ui::runtime::Ui;
        let frame = |s: &State| {
            let mut ui = Ui::new(Paper.view(s), SCREEN.0, SCREEN.1);
            ui.render();
            ui.frame().pixels.clone()
        };
        let mut s = State { controls: true, at: 1, showing: (1, 1), level: 1, ..with_a_sheet() };
        let before = frame(&s);
        let _ = s.go(1);
        assert_eq!(s.at, 2);
        assert!(frame(&s) == before, "going on");
        let mut s = State { controls: true, at: 1, showing: (1, 1), level: 1, ..with_a_sheet() };
        let _ = s.zoom(true, None);
        assert_eq!(s.level, 2);
        assert!(frame(&s) == before, "zooming");
    }

    #[test]
    fn the_controls_catch_up_with_the_picture() {
        let mut s = with_a_sheet();
        let _ = s.zoom(true, None);
        assert_eq!(s.showing, (0, 0));
        let (shown, rect) = view(s.sheet.as_ref().unwrap().source.as_ref(), s.level, s.centre);
        let turn = s.loading;
        Paper.update(&mut s, Msg::Viewed(turn, Arc::new(shown), rect));
        assert_eq!(s.showing, (0, 1));
    }

    #[test]
    fn pinching_goes_a_step_at_a_time_and_stops_at_the_ends() {
        let mut s = with_a_sheet();
        let at = Point::new(536, 724);
        let _ = s.gesture(PictureGesture::Pinch { apart: false, at });
        assert_eq!(s.level, 0);
        for level in 1..LEVELS.len() {
            let _ = s.gesture(PictureGesture::Pinch { apart: true, at });
            assert_eq!(s.level, level);
        }
        let _ = s.gesture(PictureGesture::Pinch { apart: true, at });
        assert_eq!(s.level, LEVELS.len() - 1);
        let _ = s.gesture(PictureGesture::Pinch { apart: false, at });
        assert_eq!(s.level, LEVELS.len() - 2);
    }

    #[test]
    fn dragging_only_means_something_when_zoomed() {
        let mut s = with_a_sheet();
        let _ = s.gesture(PictureGesture::Drag { x: 200, y: 0 });
        assert_eq!(s.centre, (0.5, 0.5));
        s.level = 2;
        let (shown, rect) = view(s.sheet.as_ref().unwrap().source.as_ref(), 2, (0.5, 0.5));
        s.shown = Some((Arc::new(shown), rect));
        let _ = s.gesture(PictureGesture::Drag { x: 200, y: 0 });
        assert!(s.centre.0 < 0.5, "the page goes with the finger");
    }

    #[test]
    fn going_to_another_page_starts_it_out_whole() {
        let mut s = with_a_sheet();
        s.level = 2;
        s.centre = (0.3, 0.9);
        let _ = s.go(1);
        assert_eq!((s.level, s.centre), (0, (0.5, 0.5)));
    }

    #[test]
    fn staying_on_the_page_at_either_end_keeps_the_zoom() {
        let mut s = with_a_sheet();
        s.level = 2;
        s.centre = (0.3, 0.9);
        let _ = s.go(-1);
        assert_eq!((s.level, s.centre), (2, (0.3, 0.9)));
    }

    /// Writes how it looks as PGM files where `PAPER_SCREENS` says, to look at:
    /// `cargo test --lib -- --ignored paper_screens`.
    #[test]
    #[ignore]
    fn paper_screens() {
        dwindle_api::testing::install();
        use dwindle_ui::runtime::Ui;
        let dir = std::env::var("PAPER_SCREENS").unwrap();
        let save = |name: &str, s: State| {
            let mut ui = Ui::new(Paper.view(&s), SCREEN.0, SCREEN.1);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        let mut source = Surface::new(1072, 1448, 255);
        source.painter().fill_rect(Rect::new(100, 100, 870, 1250), 180);
        let source = Arc::new(source);
        let shown = |level, centre| {
            let (out, rect) = view(&source, level, centre);
            Some((Arc::new(out), rect))
        };
        let sheet = Some(Sheet { source: source.clone(), job: Some("18 - Hacker News, and a long name that goes on for some while".into()), when: Some(1_793_750_000) });
        let all = pages(&["a/1", "b/1", "b/2", "b/3"]);
        save("controls", State { pages: all.clone(), at: 2, showing: (2, 0), sheet: sheet.clone(), shown: shown(0, (0.5, 0.5)), controls: true, there: true, ..State::default() });
        save("zoomed", State { pages: all, at: 1, showing: (1, 2), sheet, shown: shown(2, (0.1, 0.1)), level: 2, controls: true, there: true, ..State::default() });
        save("empty", State { there: true, ..State::default() });
    }
}
