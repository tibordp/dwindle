//! A web browser for reading: pages are fetched over HTTPS and shown as text, with links to
//! follow. Nothing on a page runs, and there are no images yet. Where a page says which part
//! of it is its main content, only that is shown at first.

use std::sync::Arc;

use dwindle_api::http;
use dwindle_api::system::Request;
use dwindle_html::{Block, Document, Inline, Kind, Options, Url};
use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::input::Purpose;
use dwindle_ui::text::{FontClass, Span, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::{Element, Keyed};
use dwindle_ui::widgets::{Align, Icon, Piece, Track, column, expand, grid, icon_button, linked, row, rule, scroll, space, text, text_input};

/// Where words typed in place of an address are looked up: a page of results that works
/// without scripts.
const SEARCH: &str = "https://html.duckduckgo.com/html/?q=";
/// Pages kept to go back and forward through, with what they showed.
const HISTORY: usize = 30;
/// How wide a list's numbers or bullets are.
const MARKER: i32 = 56;

struct Browser;

/// A page gone to.
struct Entry {
    url: String,
    whole_page: bool,
    shown: Option<Shown>,
}

#[derive(Clone)]
enum Shown {
    Page { doc: Arc<Document>, html: Option<Arc<String>> },
    Failed(String),
}

#[derive(Default)]
struct State {
    typed: String,
    history: Vec<Entry>,
    /// Which of `history` is shown.
    at: Option<usize>,
    /// What's being fetched, by the turn it was asked for in: answers for other turns are
    /// for something no longer wanted.
    loading: Option<String>,
    turn: u64,
    /// Counts what's been shown, so that each page starts at its top.
    shown: u64,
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
    Loaded(u64, String, Shown),
}

impl State {
    fn entry(&self) -> Option<&Entry> {
        self.at.and_then(|i| self.history.get(i))
    }

    fn page(&self) -> Option<&Document> {
        match self.entry()?.shown.as_ref()? {
            Shown::Page { doc, .. } => Some(doc),
            Shown::Failed(_) => None,
        }
    }

    /// Goes to `url`, after the page shown: forward from here is forgotten.
    fn go(&mut self, url: String) -> Update<Msg, Request> {
        let next = self.at.map_or(0, |i| i + 1);
        self.history.truncate(next);
        self.history.push(Entry { url, whole_page: false, shown: None });
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        self.at = Some(self.history.len() - 1);
        self.load()
    }

    /// Shows entry `i`, fetching it again only if there's nothing kept of it.
    fn show(&mut self, i: usize) -> Update<Msg, Request> {
        self.at = Some(i);
        let entry = &self.history[i];
        self.typed = entry.url.clone();
        if entry.shown.is_some() {
            self.loading = None;
            self.turn += 1;
            self.shown += 1;
            Update::none()
        } else {
            self.load()
        }
    }

    fn load(&mut self) -> Update<Msg, Request> {
        let Some(entry) = self.entry() else { return Update::none() };
        let (url, whole_page) = (entry.url.clone(), entry.whole_page);
        self.typed = url.clone();
        self.turn += 1;
        self.loading = Some(host(&url).to_owned());
        let turn = self.turn;
        Update::task(Task::future(async move {
            match fetch(&url, whole_page).await {
                Ok((url, shown)) => Msg::Loaded(turn, url, shown),
                Err(e) => Msg::Loaded(turn, url.clone(), Shown::Failed(format!("Couldn't open {}: {e}.", host(&url)))),
            }
        }))
    }
}

/// What to fetch for what's typed: an address, with `https://` if it has none, or else
/// words to search for.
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

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// Fetches and reads `url`: where it ended up, and what to show.
async fn fetch(url: &str, whole_page: bool) -> Result<(String, Shown), String> {
    let response = http::page(url).await.map_err(|e| e.to_string())?;
    let kind = response.content_type.clone().unwrap_or_default();
    let mime = kind.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let at = response.url.clone();
    let text = decode(response.body, &kind);
    let html = mime == "text/html" || mime == "application/xhtml+xml" || (mime.is_empty() && text.trim_start().starts_with('<'));
    if !html && !mime.starts_with("text/") && !mime.is_empty() {
        return Ok((at, Shown::Failed(format!("This is {mime}, which the browser can't show."))));
    }
    let base = Url::parse(&at).map_err(|e| e.to_string())?;
    // Reading a long page takes a moment: not on the thread that draws.
    let shown = tokio::task::spawn_blocking(move || {
        if html {
            let doc = dwindle_html::read(&text, &base, Options { whole_page });
            Shown::Page { doc: Arc::new(doc), html: Some(Arc::new(text)) }
        } else {
            Shown::Page { doc: Arc::new(dwindle_html::plain(&text)), html: None }
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok((at, shown))
}

/// The body as text, in the character set `Content-Type` names: UTF-8 unless it's one of
/// the single-byte Western ones.
fn decode(body: Vec<u8>, content_type: &str) -> String {
    let charset = content_type.split(';').find_map(|p| p.trim().strip_prefix("charset=")).map(|c| c.trim_matches('"').to_ascii_lowercase());
    match charset.as_deref() {
        Some("iso-8859-1" | "latin1" | "windows-1252") => body.iter().map(|&b| b as char).collect(),
        _ => String::from_utf8(body).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
    }
}

impl Component for Browser {
    type State = State;
    type Msg = Msg;
    type Out = Request;

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Typed(typed) => state.typed = typed,
            Msg::Go => {
                if let Some(url) = address(&state.typed) {
                    return state.go(url);
                }
            }
            Msg::Follow(link) => {
                let Some(url) = state.page().and_then(|d| d.links.get(link)).map(|u| secure(u.as_str())) else { return Update::none() };
                // Somewhere else on this page.
                if state.entry().is_some_and(|e| without_fragment(&e.url) == without_fragment(&url)) && url.contains('#') {
                    return Update::none();
                }
                return state.go(url);
            }
            Msg::Back => {
                if let Some(i) = state.at.filter(|&i| i > 0) {
                    return state.show(i - 1);
                }
            }
            Msg::Forward => {
                if let Some(i) = state.at.filter(|&i| i + 1 < state.history.len()) {
                    return state.show(i + 1);
                }
            }
            Msg::Reload => return state.load(),
            Msg::WholePage(whole) => {
                let Some(i) = state.at else { return Update::none() };
                let entry = &mut state.history[i];
                entry.whole_page = whole;
                let Some(Shown::Page { html: Some(html), .. }) = entry.shown.clone() else { return state.load() };
                let Ok(base) = Url::parse(&entry.url) else { return state.load() };
                let url = entry.url.clone();
                state.turn += 1;
                let turn = state.turn;
                return Update::task(Task::future(async move {
                    let reread = html.clone();
                    let doc = tokio::task::spawn_blocking(move || dwindle_html::read(&reread, &base, Options { whole_page: whole })).await;
                    match doc {
                        Ok(doc) => Msg::Loaded(turn, url, Shown::Page { doc: Arc::new(doc), html: Some(html) }),
                        Err(e) => Msg::Loaded(turn, url, Shown::Failed(e.to_string())),
                    }
                }));
            }
            Msg::Loaded(turn, url, shown) => {
                if turn != state.turn {
                    return Update::none();
                }
                let Some(i) = state.at else { return Update::none() };
                state.loading = None;
                state.typed = url.clone();
                state.shown += 1;
                let entry = &mut state.history[i];
                entry.url = url;
                entry.shown = Some(shown);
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
        if let Some(doc) = state.page().filter(|d| d.has_main) {
            menu.push(if doc.partial { ("Show whole page".to_owned(), Msg::WholePage(true)) } else { ("Show main content".to_owned(), Msg::WholePage(false)) });
        }
        let field = text_input(&state.typed).placeholder("Address or search").purpose(Purpose::Url).on_change(Msg::Typed).on_submit(Msg::Go).leave_on_submit();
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
        let status = match (&state.loading, state.page()) {
            (Some(host), _) => format!("Loading {host}…"),
            (None, Some(doc)) => doc.title.clone(),
            (None, None) => String::new(),
        };
        let status = text(status).style(TextStyle { grey: theme::DARK, ..theme::small() }).keep_lines(1);
        let body: Element<Msg> = match state.entry().and_then(|e| e.shown.as_ref()) {
            Some(Shown::Page { doc, .. }) => scroll(column(blocks(doc, &doc.blocks)).spacing(theme::SPACE_S).padding(theme::SPACE_M)).into(),
            Some(Shown::Failed(e)) => column([text(e.clone()).into()]).padding(theme::SPACE_M).into(),
            None => space(0, 0).into(),
        };
        column([
            bar.into(),
            row([space(theme::SPACE_M, 0).into(), expand(status).into(), space(theme::SPACE_M, 0).into()]).into(),
            expand(body).key(format!("page {}", state.shown)),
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

fn blocks(doc: &Document, blocks: &[Block]) -> Vec<Element<Msg>> {
    blocks.iter().map(|b| block(doc, b)).collect()
}

fn block(doc: &Document, block: &Block) -> Element<Msg> {
    match block {
        Block::Text { kind, inlines } => linked(pieces(inlines, style_of(*kind))).into(),
        Block::List { ordered, start, items } => column(items.iter().enumerate().map(|(n, item)| {
            let marker = if *ordered { format!("{}.", start + n as i64) } else { "•".to_owned() };
            row([
                grid([Track::Fixed(MARKER)], [text(marker).into()]).into(),
                expand(column(blocks(doc, item)).spacing(theme::SPACE_S)).into(),
            ])
            .align(Align::Start)
            .into()
        }))
        .spacing(theme::SPACE_S)
        .into(),
        Block::Quote(inner) => row([space(theme::SPACE_L, 0).into(), expand(column(blocks(doc, inner)).spacing(theme::SPACE_S)).into()]).align(Align::Start).into(),
        Block::Rule => rule().into(),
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
    fn hosts_and_fragments() {
        assert_eq!(host("https://en.wikipedia.org/wiki/E_Ink#History"), "en.wikipedia.org");
        assert_eq!(host("https://example.org?q"), "example.org");
        assert_eq!(without_fragment("https://a.example/b#c"), "https://a.example/b");
    }

    #[test]
    fn western_charsets_are_decoded_and_the_rest_taken_as_utf8() {
        assert_eq!(decode(vec![0x63, 0x61, 0x66, 0xe9], "text/html; charset=ISO-8859-1"), "café");
        assert_eq!(decode("café".as_bytes().to_vec(), "text/html; charset=utf-8"), "café");
        assert_eq!(decode(vec![0x63, 0xff], "text/html"), "c\u{fffd}");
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
}
