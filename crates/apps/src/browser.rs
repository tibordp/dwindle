//! A web browser for reading: pages are fetched over HTTPS and shown as text, with pictures,
//! links to follow and forms that ask by `GET`. Nothing on a page runs. A page's article is
//! shown on its own where there is one, and the whole page on asking.
//!
//! A page goes on screen once, when it's ready: the page on screen stays until then. Its pictures
//! get a few seconds to arrive first; any later come all together, in one more update.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_api::cookies::Cookies;
use dwindle_api::system::Request;
use dwindle_api::{http, open};
use dwindle_html::{Block, Document, FieldKind, Inline, Kind, Options, Url};
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::image;
use dwindle_ui::input::Purpose;
use dwindle_ui::surface::Surface;
use dwindle_ui::text::{FontClass, Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{
    Align, Icon, Piece, Track, button, column, expand, grid, icon_button, image_view, linked, row, rule, scroll, space, text, text_input,
};
use tokio::sync::{Semaphore, mpsc};

/// Where words typed in place of an address are looked up: a page of results that works
/// without scripts.
const SEARCH: &str = "https://html.duckduckgo.com/html/?q=";
/// Pages kept to go back and forward through, with their contents.
const HISTORY: usize = 30;
/// How wide a list's numbers or bullets are.
const MARKER: i32 = 56;
/// How wide and tall a picture may be: the page, less its margins, and two screens.
const WIDE: u32 = (1072 - 2 * theme::SPACE_M) as u32;
const TALL: u32 = 2 * 1448;
/// A picture that would take more than this many pixels to decode isn't: there isn't the
/// memory to spare. Nor are more than this many in all, for one page.
const LARGEST: u64 = 12_000_000;
const PAGE_PIXELS: u64 = 24_000_000;
/// Pictures fetched for a page, at most, and how many at once.
const PICTURES: usize = 40;
const AT_ONCE: usize = 4;
/// How long a page waits for its pictures before it's shown without the rest.
const SETTLE: Duration = Duration::from_secs(3);
/// How long a style sheet may take, and how many are kept: pages of a site share them.
const SHEET_WITHIN: Duration = Duration::from_secs(8);
const SHEETS_KEPT: usize = 24;
/// The most of a file given by another app that's read.
const GIVEN_MOST: u64 = 4 << 20;
/// Pages that send the reader on, one after another, followed at most.
const REFRESHES: u32 = 5;

struct Browser;

/// A page gone to.
struct Entry {
    url: String,
    whole_page: bool,
    page: Option<Page>,
    /// How far down it was read.
    offset: i32,
    /// Where in it to go, by a link's `#fragment`.
    reveal: Option<String>,
    /// A file given to show, rather than an address to fetch.
    file: Option<Arc<Vec<u8>>>,
    /// A form sent there by `POST`, to send again on reloading.
    form: Option<Arc<String>>,
}

#[derive(Clone)]
enum Page {
    Shown {
        doc: Arc<Document>,
        /// The HTML it was read from, to read again with or without the whole page.
        html: Option<Arc<String>>,
        sheets: Arc<Vec<String>>,
        /// By address.
        pictures: Arc<HashMap<String, Picture>>,
    },
    Failed(String),
}

#[derive(Clone)]
enum Picture {
    Shown(Arc<Surface>),
    Failed,
}

/// Pictures still on their way, for whichever message waits for them next.
#[derive(Clone)]
struct Rest(Arc<tokio::sync::Mutex<mpsc::Receiver<(String, Picture)>>>, usize);

type Sheets = Arc<Mutex<HashMap<String, Arc<String>>>>;

#[derive(Default)]
struct State {
    typed: String,
    history: Vec<Entry>,
    /// Which of `history` is gone to, and which is on screen: the one before, until it's
    /// ready.
    at: Option<usize>,
    screen: Option<usize>,
    /// A note naming the page being loaded.
    loading: Option<String>,
    /// Answers for other turns are for something no longer wanted.
    turn: u64,
    /// Pages in a row that sent the reader on.
    refreshes: u32,
    /// Counts the pages put on screen, so that each starts afresh.
    shown: u64,
    /// The text typed in the fields of the page on screen, by form and field.
    fields: HashMap<(usize, usize), String>,
    cookies: Arc<Cookies>,
    sheets: Sheets,
}

#[derive(Clone)]
enum Msg {
    Typed(String),
    Go,
    Follow(usize),
    Back,
    Forward,
    Reload,
    WholePage(bool),
    Fetched(u64, String, Page),
    Pictures(u64, Vec<(String, Picture)>, Option<Rest>),
    Turned(i32),
    Field(usize, usize, String),
    Submit(usize, Option<usize>),
    Given(String, Arc<Vec<u8>>),
}

impl State {
    fn entry(&self) -> Option<&Entry> {
        self.at.and_then(|i| self.history.get(i))
    }

    fn on_screen(&self) -> Option<&Entry> {
        self.screen.and_then(|i| self.history.get(i))
    }

    fn doc(&self) -> Option<&Arc<Document>> {
        match self.on_screen()?.page.as_ref()? {
            Page::Shown { doc, .. } => Some(doc),
            Page::Failed(_) => None,
        }
    }

    /// Goes to `url`, after the page gone to: forward from there is forgotten.
    fn go(&mut self, url: String, file: Option<Arc<Vec<u8>>>, form: Option<Arc<String>>) -> Task<Msg> {
        let next = self.at.map_or(0, |i| i + 1);
        self.history.truncate(next);
        let reveal = Url::parse(&url).ok().and_then(|u| u.fragment().map(dwindle_html::decode_fragment));
        self.history.push(Entry { url, whole_page: false, page: None, offset: 0, reveal, file, form });
        if self.history.len() > HISTORY {
            self.history.remove(0);
            self.screen = self.screen.and_then(|s| s.checked_sub(1));
        }
        self.at = Some(self.history.len() - 1);
        self.load()
    }

    /// Goes to entry `i`, fetching it again only if there's nothing kept of it.
    fn go_to(&mut self, i: usize) -> Task<Msg> {
        self.at = Some(i);
        self.typed = self.history[i].url.clone();
        if self.history[i].page.is_some() { self.arrived() } else { self.load() }
    }

    /// Fetches the page gone to, or reads its file.
    fn load(&mut self) -> Task<Msg> {
        let Some(entry) = self.entry() else { return Task::none() };
        let (url, whole_page, file, form) = (entry.url.clone(), entry.whole_page, entry.file.clone(), entry.form.clone());
        self.typed = url.clone();
        self.turn += 1;
        self.loading = Some(format!("Loading {}…", host(&url)));
        let turn = self.turn;
        let (cookies, sheets) = (self.cookies.clone(), self.sheets.clone());
        Task::future(async move {
            let page = match file {
                Some(bytes) => Ok(read_file(&url, bytes, whole_page).await),
                None => fetch(&url, form.as_deref().map(String::as_str), whole_page, &cookies, &sheets).await,
            };
            match page {
                Ok((url, page)) => Msg::Fetched(turn, url, page),
                Err(e) => Msg::Fetched(turn, url.clone(), Page::Failed(format!("Couldn't open {}: {e}.", host(&url)))),
            }
        })
    }

    /// The page gone to is read: on screen now if it has all its pictures, or once they've
    /// come or had their time.
    fn arrived(&mut self) -> Task<Msg> {
        let Some(i) = self.at else { return Task::none() };
        let wanted = match &self.history[i].page {
            Some(Page::Shown { doc, pictures, .. }) => {
                let mut wanted: Vec<(String, Option<u32>)> = Vec::new();
                for image in &doc.images {
                    let url = image.url.to_string();
                    if !pictures.contains_key(&url) && !wanted.iter().any(|(u, _)| *u == url) && wanted.len() < PICTURES {
                        wanted.push((url, image.width));
                    }
                }
                wanted
            }
            _ => Vec::new(),
        };
        if wanted.is_empty() {
            self.put_on_screen(i);
            return Task::none();
        }
        self.turn += 1;
        self.loading = Some("Loading pictures…".to_owned());
        pictures(self.turn, wanted)
    }

    fn put_on_screen(&mut self, i: usize) {
        let before = self.screen.replace(i);
        self.loading = None;
        self.shown += 1;
        self.typed = self.history[i].url.clone();
        if before != Some(i) {
            self.fields.clear();
        }
        // Pictures take memory: only this page's and the one before keep theirs.
        for (j, entry) in self.history.iter_mut().enumerate() {
            if j != i && Some(j) != before
                && let Some(Page::Shown { pictures, .. }) = &mut entry.page
            {
                *pictures = Arc::default();
            }
        }
    }
}

/// The address to fetch for the typed text: an address as typed, with `https://` if it has
/// none, or else a search for the words.
fn address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    if typed.contains("://") {
        return Some(secure(typed));
    }
    if !typed.contains(char::is_whitespace) && (typed.contains('.') || typed.starts_with("localhost")) {
        return Some(format!("https://{typed}"));
    }
    Some(format!("{SEARCH}{}", http::encode(typed)))
}

/// `url`, over HTTPS: plain HTTP isn't fetched, and most sites have both.
fn secure(url: &str) -> String {
    match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Fetches and reads `url`: the final address, after redirects, and the page to show.
async fn fetch(url: &str, form: Option<&str>, whole_page: bool, cookies: &Cookies, kept: &Sheets) -> Result<(String, Page), String> {
    let response = http::page(url, Some(cookies), form).await.map_err(|e| e.to_string())?;
    let kind = response.content_type.clone().unwrap_or_default();
    let mime = kind.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let at = response.url.clone();
    let base = Url::parse(&at).map_err(|e| e.to_string())?;
    let looks_like_html = response.body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<');
    let html = mime == "text/html" || mime == "application/xhtml+xml" || (mime.is_empty() && looks_like_html);
    // JSON and XML are text too, shown as they are.
    let text = mime.starts_with("text/") || mime.ends_with("json") || mime.ends_with("xml") || mime.is_empty();
    if !html && !text {
        return Ok((at, Page::Failed(format!("This is {mime}, which the browser can't show."))));
    }
    let text = dwindle_html::decode(&response.body, Some(&kind));
    if !html {
        return Ok((at, plain(&text)));
    }
    let (text, wanted) = tokio::task::spawn_blocking(move || {
        let wanted = dwindle_html::stylesheets(&text, &base);
        (text, wanted)
    })
    .await
    .map_err(|e| e.to_string())?;
    let sheets = style_sheets(wanted, kept).await;
    let page = read(at.clone(), Arc::new(text), Arc::new(sheets), whole_page, Arc::default()).await;
    Ok((at, page))
}

fn plain(text: &str) -> Page {
    Page::Shown { doc: Arc::new(dwindle_html::plain(text)), html: None, sheets: Arc::default(), pictures: Arc::default() }
}

/// A file given by another app, read as a page.
async fn read_file(url: &str, bytes: Arc<Vec<u8>>, whole_page: bool) -> (String, Page) {
    let text = dwindle_html::decode(&bytes, None);
    let page = if url.ends_with(".txt") { plain(&text) } else { read(url.to_owned(), Arc::new(text), Arc::default(), whole_page, Arc::default()).await };
    (url.to_owned(), page)
}

/// The sheets a page asks for, those kept and those that come in time, in its order.
async fn style_sheets(wanted: Vec<Url>, kept: &Sheets) -> Vec<String> {
    let mut fetches = tokio::task::JoinSet::new();
    let mut sheets: Vec<Option<Arc<String>>> = vec![None; wanted.len()];
    for (i, url) in wanted.iter().enumerate() {
        let key = url.to_string();
        if let Some(sheet) = kept.lock().ok().and_then(|k| k.get(&key).cloned()) {
            sheets[i] = Some(sheet);
            continue;
        }
        fetches.spawn(async move {
            let got = tokio::time::timeout(SHEET_WITHIN, http::get(&secure(&key))).await;
            let sheet = got.ok().and_then(Result::ok).and_then(|r| r.ok().ok()).map(|b| Arc::new(dwindle_html::decode(&b, None)));
            (i, key, sheet)
        });
    }
    while let Some(Ok((i, key, sheet))) = fetches.join_next().await {
        if let Some(sheet) = sheet {
            if let Ok(mut k) = kept.lock() {
                if k.len() >= SHEETS_KEPT {
                    k.clear();
                }
                k.insert(key, sheet.clone());
            }
            sheets[i] = Some(sheet);
        }
    }
    sheets.into_iter().flatten().map(|s| s.as_ref().clone()).collect()
}

/// Reads a page off the thread that draws: a long one takes a moment.
async fn read(url: String, html: Arc<String>, sheets: Arc<Vec<String>>, whole_page: bool, pictures: Arc<HashMap<String, Picture>>) -> Page {
    let base = match Url::parse(&url) {
        Ok(base) => base,
        Err(e) => return Page::Failed(format!("{url} isn't an address: {e}.")),
    };
    let (h, s) = (html.clone(), sheets.clone());
    match tokio::task::spawn_blocking(move || dwindle_html::read(&h, &base, &s, Options { whole_page })).await {
        Ok(doc) => Page::Shown { doc: Arc::new(doc), html: Some(html), sheets, pictures },
        Err(e) => Page::Failed(e.to_string()),
    }
}

/// Fetches `wanted` (addresses, with the width the page gives them), a few at a time: the
/// pictures that come within [`SETTLE`], and the rest to wait for.
fn pictures(turn: u64, wanted: Vec<(String, Option<u32>)>) -> Task<Msg> {
    Task::future(async move {
        let count = wanted.len();
        let (tx, rx) = mpsc::channel(count.max(1));
        let budget = Arc::new(AtomicU64::new(PAGE_PIXELS));
        tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(AT_ONCE));
            for (url, width) in wanted {
                // Nobody's waiting any more: the page was left.
                if tx.is_closed() {
                    return;
                }
                let Ok(slot) = slots.clone().acquire_owned().await else { return };
                let (tx, budget) = (tx.clone(), budget.clone());
                tokio::spawn(async move {
                    let picture = picture(&url, width, &budget).await;
                    let _ = tx.send((url, picture)).await;
                    drop(slot);
                });
            }
        });
        collect(turn, Rest(Arc::new(tokio::sync::Mutex::new(rx)), count), Some(SETTLE)).await
    })
}

async fn collect(turn: u64, rest: Rest, within: Option<Duration>) -> Msg {
    let Rest(rx, count) = rest;
    let mut got = Vec::new();
    {
        let mut rx = rx.lock().await;
        let until = within.map(|w| tokio::time::Instant::now() + w);
        while got.len() < count {
            let next = match until {
                Some(until) => tokio::time::timeout_at(until, rx.recv()).await.unwrap_or(None),
                None => rx.recv().await,
            };
            let Some(next) = next else { break };
            got.push(next);
        }
    }
    let left = count - got.len();
    Msg::Pictures(turn, got, (left > 0 && within.is_some()).then(|| Rest(rx, left)))
}

/// One picture, at twice the width the page gives it (the page is laid out at two device
/// pixels to one), or twice its own, no wider than the page.
async fn picture(url: &str, width: Option<u32>, budget: &AtomicU64) -> Picture {
    let Ok(Ok(bytes)) = http::get(&secure(url)).await.map(http::Response::ok) else { return Picture::Failed };
    let budget_left = budget.load(Ordering::Relaxed);
    let decoded = tokio::task::spawn_blocking(move || {
        let (w, h) = image::size(&bytes)?;
        if w as u64 * h as u64 > LARGEST {
            return None;
        }
        let shown = width.unwrap_or(w).saturating_mul(2).min(WIDE).max(1);
        image::decode(&bytes, Some(shown), (WIDE, TALL)).ok()
    })
    .await
    .ok()
    .flatten();
    match decoded {
        Some(s) if (s.width as u64 * s.height as u64) <= budget_left => {
            budget.fetch_sub(s.width as u64 * s.height as u64, Ordering::Relaxed);
            Picture::Shown(Arc::new(s))
        }
        _ => Picture::Failed,
    }
}

/// The next file given by another app, read and let go of at once.
fn given() -> Task<Msg> {
    Task::future(async {
        let opened = open::next().await;
        let bytes = tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::new();
            let _ = opened.file.take(GIVEN_MOST).read_to_end(&mut bytes);
            bytes
        })
        .await
        .unwrap_or_default();
        Msg::Given(opened.name, Arc::new(bytes))
    })
}

impl Component for Browser {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, _state: &mut State) -> Task<Msg> {
        given()
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Typed(typed) => state.typed = typed,
            Msg::Go => {
                if let Some(url) = address(&state.typed) {
                    return Update::task(state.go(url, None, None));
                }
            }
            Msg::Follow(link) => {
                let Some(url) = state.doc().and_then(|d| d.links.get(link)).cloned() else { return Update::none() };
                // Somewhere else on the page on screen: go there.
                let here = state.on_screen().and_then(|e| Url::parse(&e.url).ok());
                if let (Some(here), Some(fragment)) = (here, url.fragment())
                    && dwindle_html::without_fragment(&here) == dwindle_html::without_fragment(&url)
                {
                    let fragment = dwindle_html::decode_fragment(fragment);
                    if let Some(i) = state.screen {
                        state.history[i].reveal = Some(fragment);
                    }
                    return Update::none();
                }
                return Update::task(state.go(secure(url.as_str()), None, None));
            }
            Msg::Back => {
                if let Some(i) = state.at.filter(|&i| i > 0) {
                    return Update::task(state.go_to(i - 1));
                }
            }
            Msg::Forward => {
                if let Some(i) = state.at.filter(|&i| i + 1 < state.history.len()) {
                    return Update::task(state.go_to(i + 1));
                }
            }
            Msg::Reload => {
                if let Some(i) = state.at {
                    state.history[i].page = None;
                }
                return Update::task(state.load());
            }
            Msg::WholePage(whole) => {
                let Some(i) = state.screen else { return Update::none() };
                state.at = Some(i);
                let entry = &mut state.history[i];
                entry.whole_page = whole;
                entry.offset = 0;
                let Some(Page::Shown { html: Some(html), sheets, pictures, .. }) = entry.page.clone() else { return Update::task(state.load()) };
                let url = entry.url.clone();
                state.turn += 1;
                let turn = state.turn;
                return Update::task(Task::future(async move {
                    let page = read(url.clone(), html, sheets, whole, pictures).await;
                    Msg::Fetched(turn, url, page)
                }));
            }
            Msg::Fetched(turn, url, page) => {
                if turn != state.turn {
                    return Update::none();
                }
                let Some(i) = state.at else { return Update::none() };
                // A page that only sends the reader on is passed through, in its place.
                if let Page::Shown { doc, .. } = &page
                    && let Some(next) = &doc.refresh
                    && state.refreshes < REFRESHES
                {
                    state.refreshes += 1;
                    state.history[i].url = secure(next.as_str());
                    state.history[i].form = None;
                    return Update::task(state.load());
                }
                state.refreshes = 0;
                let entry = &mut state.history[i];
                // Sent on elsewhere: the page there is fetched again by `GET`.
                if entry.url != url {
                    entry.form = None;
                }
                entry.url = url;
                entry.page = Some(page);
                return Update::task(state.arrived());
            }
            Msg::Pictures(turn, got, rest) => {
                if turn != state.turn {
                    return Update::none();
                }
                let Some(i) = state.at else { return Update::none() };
                if let Some(Page::Shown { pictures, .. }) = &mut state.history[i].page {
                    Arc::make_mut(pictures).extend(got);
                }
                if state.screen != Some(i) {
                    state.put_on_screen(i);
                }
                if let Some(rest) = rest {
                    return Update::task(Task::future(collect(turn, rest, None)));
                }
            }
            Msg::Turned(offset) => {
                // Read on from where a link led: coming back is to here, not there.
                if let Some(i) = state.screen {
                    state.history[i].offset = offset;
                    state.history[i].reveal = None;
                }
            }
            Msg::Field(form, field, value) => {
                state.fields.insert((form, field), value);
            }
            Msg::Submit(form, pressed) => {
                let Some(form) = state.doc().and_then(|d| d.forms.get(form)).cloned().map(|f| (form, f)) else { return Update::none() };
                let (index, form) = form;
                let fields = &state.fields;
                let sent = form.submit(|f| fields.get(&(index, f)).cloned(), pressed);
                return Update::task(state.go(secure(sent.url.as_str()), None, sent.body.map(Arc::new)));
            }
            Msg::Given(name, bytes) => {
                let open = state.go(format!("file:///{}", name.trim_start_matches('/')), Some(bytes), None);
                return Update::task(Task::batch([open, given()]));
            }
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let at = state.at.unwrap_or(0);
        let mut menu = Vec::new();
        if state.entry().is_some() {
            menu.push(("Reload".to_owned(), Msg::Reload));
        }
        if let Some(doc) = state.doc().filter(|d| d.has_article) {
            menu.push(if doc.partial { ("Show whole page".to_owned(), Msg::WholePage(true)) } else { ("Show article".to_owned(), Msg::WholePage(false)) });
        }
        let field = text_input(&state.typed)
            .placeholder("Address or search")
            .purpose(Purpose::Url)
            .on_change(Msg::Typed)
            .on_submit(Msg::Go)
            .leave_on_submit()
            .select_all_on_focus();
        let field: Element<Msg> = if state.history.is_empty() { Element::from(field).autofocus() } else { field.into() };
        let bar = row([
            icon_button(Icon::Back).enabled(state.at.is_some_and(|i| i > 0)).on_press(Msg::Back).into(),
            icon_button(Icon::Forward).enabled(at + 1 < state.history.len()).on_press(Msg::Forward).into(),
            expand(field).into(),
            icon_button(Icon::More).enabled(!menu.is_empty()).menu(menu).into(),
        ])
        .spacing(theme::SPACE_S)
        .padding(theme::SPACE_S);
        // One line, always there, so that nothing under it moves.
        let status = match (&state.loading, state.doc()) {
            (Some(loading), _) => loading.clone(),
            (None, Some(doc)) => doc.title.clone(),
            (None, None) => String::new(),
        };
        let status = text(status).style(TextStyle { grey: theme::DARK, ..theme::small() }).keep_lines(1);
        let body: Element<Msg> = match state.on_screen().and_then(|e| e.page.as_ref().map(|p| (e, p))) {
            Some((entry, Page::Shown { doc, pictures, .. })) => {
                let page = Shown { doc, pictures, fields: &state.fields };
                scroll(column(page.blocks(&doc.blocks)).spacing(theme::SPACE_S).padding(theme::SPACE_M))
                    .start_at(entry.offset)
                    .reveal(entry.reveal.as_ref().map(|place| ("place", place)))
                    .on_turn(Msg::Turned)
                    .into()
            }
            Some((_, Page::Failed(e))) => column([text(e.clone()).into()]).padding(theme::SPACE_M).into(),
            None => space(0, 0).into(),
        };
        column([
            bar.into(),
            row([space(theme::SPACE_M, 0).into(), expand(status).into(), space(theme::SPACE_M, 0).into()]).into(),
            expand(body).key(("page", state.shown)),
        ])
        .into()
    }
}

/// The style a block of text starts from.
fn style_of(kind: Kind) -> TextStyle {
    match kind {
        Kind::Heading(1) => TextStyle::new(FontClass::Sans, theme::TITLE).bold(),
        Kind::Heading(2) => TextStyle::new(FontClass::Sans, 58.0).bold(),
        Kind::Heading(3) => TextStyle::new(FontClass::Sans, theme::LARGE).bold(),
        Kind::Heading(_) => theme::body().bold(),
        Kind::Preformatted => TextStyle::new(FontClass::Mono, theme::SMALL),
        Kind::Paragraph => theme::body(),
    }
}

fn span(inline: &Inline, base: TextStyle) -> Span {
    let mut style = base;
    style.bold |= inline.style.bold;
    style.italic |= inline.style.italic;
    if inline.style.mono && base.class != FontClass::Mono {
        style.class = FontClass::Mono;
        style.size = (base.size * 0.85).round();
    }
    Span::new(inline.text.clone(), style)
}

/// A block of text as pieces: runs that share a link are one link.
fn pieces(inlines: &[Inline], base: TextStyle) -> Vec<Piece<Msg>> {
    let mut pieces = Vec::new();
    let mut i = 0;
    while i < inlines.len() {
        match inlines[i].link {
            None => {
                pieces.push(Piece::Text(span(&inlines[i], base)));
                i += 1;
            }
            Some(link) => {
                let run: Vec<Span> = inlines[i..].iter().take_while(|n| n.link == Some(link)).map(|n| span(n, base)).collect();
                i += run.len();
                pieces.push(Piece::Link(run, Msg::Follow(link)));
            }
        }
    }
    pieces
}

/// A page on screen, with its pictures and typed fields.
struct Shown<'a> {
    doc: &'a Document,
    pictures: &'a HashMap<String, Picture>,
    fields: &'a HashMap<(usize, usize), String>,
}

impl Shown<'_> {
    fn blocks(&self, blocks: &[Block]) -> Vec<Element<Msg>> {
        blocks.iter().map(|b| self.block(b)).collect()
    }

    fn block(&self, block: &Block) -> Element<Msg> {
        match block {
            Block::Text { kind, inlines } => linked(pieces(inlines, style_of(*kind))).into(),
            Block::List { ordered, start, items } => column(items.iter().enumerate().map(|(n, item)| {
                let marker = if *ordered { format!("{}.", start + n as i64) } else { "•".to_owned() };
                row([grid([Track::Fixed(MARKER)], [text(marker).into()]).into(), expand(column(self.blocks(item)).spacing(theme::SPACE_S)).into()])
                    .align(Align::Start)
                    .into()
            }))
            .spacing(theme::SPACE_S)
            .into(),
            Block::Quote(inner) => row([space(theme::SPACE_L, 0).into(), expand(column(self.blocks(inner)).spacing(theme::SPACE_S)).into()]).align(Align::Start).into(),
            Block::Rule => rule().into(),
            Block::Anchor(place) => space(0, 0).key(("place", place)),
            Block::Image { image, alt, .. } => {
                let Some(meta) = self.doc.images.get(*image) else { return space(0, 0).into() };
                match self.pictures.get(meta.url.as_str()) {
                    Some(Picture::Shown(surface)) => image_view(surface.clone()).into(),
                    Some(Picture::Failed) if !alt.is_empty() => text(alt.clone()).style(TextStyle { grey: theme::DARK, ..theme::small().italic() }).into(),
                    Some(Picture::Failed) => space(0, 0).into(),
                    // Still coming: its room, if the page says how big it is.
                    None => match (meta.width, meta.height) {
                        (Some(w), Some(h)) => {
                            let width = (w * 2).min(WIDE);
                            space(width as i32, (h as u64 * width as u64 / w.max(1) as u64) as i32).into()
                        }
                        _ => space(0, 0).into(),
                    },
                }
            }
            Block::Field { form, field } => {
                let Some(f) = self.doc.forms.get(*form).and_then(|f| f.fields.get(*field)) else { return space(0, 0).into() };
                let (form, field) = (*form, *field);
                match &f.kind {
                    FieldKind::Text { placeholder, secret } => {
                        let value = self.fields.get(&(form, field)).cloned().unwrap_or_else(|| f.value.clone());
                        let default = self.doc.forms[form].default_button();
                        text_input(value)
                            .placeholder(placeholder.clone())
                            .secret(*secret)
                            .on_change(move |v| Msg::Field(form, field, v))
                            .on_submit(Msg::Submit(form, default))
                            .leave_on_submit()
                            .into()
                    }
                    FieldKind::Submit { label, .. } => row([button(label.clone()).on_press(Msg::Submit(form, Some(field))).into()]).into(),
                    FieldKind::Fixed => space(0, 0).into(),
                }
            }
        }
    }
}

pub fn root() -> Element<Request> {
    component(Browser)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_becomes_an_address_or_a_search() {
        assert_eq!(address("example.org/a").unwrap(), "https://example.org/a");
        assert_eq!(address(" https://example.org ").unwrap(), "https://example.org");
        assert_eq!(address("http://example.org/").unwrap(), "https://example.org/");
        assert_eq!(address("e ink displays").unwrap(), format!("{SEARCH}e%20ink%20displays"));
        assert_eq!(address("wikipedia").unwrap(), format!("{SEARCH}wikipedia"));
        assert!(address("  ").is_none());
    }

    #[test]
    fn hosts() {
        assert_eq!(host("https://en.wikipedia.org/wiki/E_Ink#History"), "en.wikipedia.org");
        assert_eq!(host("https://example.org?q"), "example.org");
    }

    #[test]
    fn runs_with_the_same_link_are_one_link() {
        let i = |text: &str, bold, link| Inline { text: text.into(), style: dwindle_html::Style { bold, ..Default::default() }, link };
        let p = pieces(&[i("a ", false, None), i("b", false, Some(3)), i("c", true, Some(3)), i(" d", false, None)], theme::body());
        let shape: Vec<String> = p
            .iter()
            .map(|p| match p {
                Piece::Text(s) => s.text.clone(),
                Piece::Link(spans, Msg::Follow(n)) => format!("{n}:{}", spans.iter().map(|s| s.text.as_str()).collect::<String>()),
                Piece::Link(..) => unreachable!(),
            })
            .collect();
        assert_eq!(shape, ["a ", "3:bc", " d"]);
    }

    fn page(url: &str, html: &str) -> Page {
        let doc = dwindle_html::read(html, &Url::parse(url).unwrap(), &[], Options { whole_page: true });
        Page::Shown { doc: Arc::new(doc), html: None, sheets: Arc::default(), pictures: Arc::default() }
    }

    #[test]
    fn a_page_goes_on_screen_once_its_pictures_have_come_and_keeps_its_place() {
        let b = Browser;
        let mut s = State::default();
        let _ = s.go("https://a.example/".to_owned(), None, None);
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Fetched(t, "https://a.example/".to_owned(), page("https://a.example/", "<p><a href='/b#x'>b</a></p>")));
        assert_eq!(s.screen, Some(0));
        assert!(s.loading.is_none());

        let _ = b.update(&mut s, Msg::Follow(0));
        assert_eq!(s.history[1].reveal.as_deref(), Some("x"));
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Fetched(t, "https://a.example/b".to_owned(), page("https://a.example/b", "<img src=p.png width=100 height=50><p id=x>x</p>")));
        assert_eq!(s.screen, Some(0), "the page before stays until the pictures come");
        assert_eq!(s.loading.as_deref(), Some("Loading pictures…"));
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Pictures(t, vec![("https://a.example/p.png".to_owned(), Picture::Failed)], None));
        assert_eq!(s.screen, Some(1));

        let _ = b.update(&mut s, Msg::Turned(500));
        let _ = b.update(&mut s, Msg::Back);
        assert_eq!(s.screen, Some(0), "kept, so at once");
        let _ = b.update(&mut s, Msg::Forward);
        assert_eq!((s.screen, s.history[1].offset), (Some(1), 500), "and where it was read to");
    }

    #[test]
    fn a_link_within_the_page_goes_there_and_a_form_sends_whats_typed() {
        let b = Browser;
        let mut s = State::default();
        let html = "<p><a href='#notes'>1</a></p><form action=/find><input name=q><input type=submit value=Go></form><p id=notes>n</p>";
        let _ = s.go("https://a.example/page".to_owned(), None, None);
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Fetched(t, "https://a.example/page".to_owned(), page("https://a.example/page", html)));
        let _ = b.update(&mut s, Msg::Follow(0));
        assert_eq!((s.history.len(), s.history[0].reveal.as_deref()), (1, Some("notes")));
        let _ = b.update(&mut s, Msg::Field(0, 0, "e ink".to_owned()));
        let _ = b.update(&mut s, Msg::Submit(0, None));
        assert_eq!(s.history[1].url, "https://a.example/find?q=e+ink");
    }

    #[test]
    fn a_form_sent_by_post_is_sent_again_on_reloading_until_its_sent_on() {
        let b = Browser;
        let mut s = State::default();
        let html = "<form method=post action=/save><input type=hidden name=choice value=no><button>Reject all</button></form>";
        let _ = s.go("https://a.example/consent".to_owned(), None, None);
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Fetched(t, "https://a.example/consent".to_owned(), page("https://a.example/consent", html)));
        let _ = b.update(&mut s, Msg::Submit(0, Some(1)));
        assert_eq!((s.history[1].url.as_str(), s.history[1].form.as_deref().map(String::as_str)), ("https://a.example/save", Some("choice=no")));
        let t = s.turn;
        let _ = b.update(&mut s, Msg::Fetched(t, "https://a.example/search".to_owned(), page("https://a.example/search", "<p>results</p>")));
        assert_eq!((s.history[1].url.as_str(), s.history[1].form.is_none()), ("https://a.example/search", true));
    }
}
