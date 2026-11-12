//! HTML read into a page of text: blocks (paragraphs, headings, lists, quotes,
//! pictures, fields) of styled text, with links resolved against the page's address.
//! Nothing runs. Of CSS, only the rules that decide whether an element shows are followed;
//! otherwise an element's tag decides how it shows. By default only a page's article is read,
//! found as Firefox's reader view finds it.
//!
//! Nothing here knows about the screen or the network: the addresses the page needs fetched
//! (style sheets, pictures, form targets) are listed, for the program showing the page to fetch.

mod article;
mod charset;
mod css;

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use html5ever::tendril::TendrilSink;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts, states::RawKind};
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{Attribute, ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, Node, NodeData, RcDom};
pub use url::Url;

pub use charset::decode;

/// How deep elements may nest before their contents are left out, so that a hostile
/// page can't run the stack out.
const DEEPEST: usize = 256;
/// Style sheets fetched for a page, at most.
const SHEETS: usize = 12;
/// How wide the screen is for choosing among a picture's sizes, in device pixels.
const SCREEN: u32 = 1072;
/// Pictures this small are icons and spacers, not worth fetching.
const TINY: u32 = 24;

/// A page, read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    /// From `<title>`, or else the first heading.
    pub title: String,
    pub blocks: Vec<Block>,
    /// Link targets, by [`Inline::link`].
    pub links: Vec<Url>,
    pub images: Vec<Image>,
    pub forms: Vec<Form>,
    /// There's an article to read on its own.
    pub has_article: bool,
    /// Only the article was read.
    pub partial: bool,
    /// The address the page sends the reader to straight away, with a `<meta>` refresh.
    pub refresh: Option<Url>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text { kind: Kind, inlines: Vec<Inline> },
    List { ordered: bool, start: i64, items: Vec<Vec<Block>> },
    Quote(Vec<Block>),
    Rule,
    /// Into [`Document::images`], with the alt text to show if the picture can't be shown.
    Image { image: usize, alt: String, link: Option<usize> },
    /// Into [`Document::forms`] and that form's fields.
    Field { form: usize, field: usize },
    /// The target of a link to `#name`: the blocks after it.
    Anchor(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    /// 1 to 6.
    Heading(u8),
    /// Set as it is, line breaks and spaces kept.
    Preformatted,
}

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq)]
pub struct Inline {
    pub text: String,
    pub style: Style,
    /// Into [`Document::links`].
    pub link: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
}

/// A picture, and how big the page says it is, in CSS pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub url: Url,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A form: its fields, its address and its method.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub action: Url,
    pub post: bool,
    pub fields: Vec<Field>,
}

/// A form, sent: the address, and by `POST`, the body.
#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    pub url: Url,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub value: String,
    pub kind: FieldKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    /// Sent as it is: hidden, or a choice already made.
    Fixed,
    /// Typed in; a password shown as dots.
    Text { placeholder: String, secret: bool },
    /// A button that sends the form, and itself if it has a name, somewhere else or another
    /// way if it says.
    Submit { label: String, action: Option<Url>, post: Option<bool> },
}

impl Form {
    /// The submission this form makes, with `typed` for the fields typed in (by field) and
    /// `pressed` the button pressed, if one was.
    pub fn submit(&self, typed: impl Fn(usize) -> Option<String>, pressed: Option<usize>) -> Submission {
        let button = pressed.and_then(|i| match &self.fields.get(i)?.kind {
            FieldKind::Submit { action, post, .. } => Some((action.clone(), *post)),
            _ => None,
        });
        let action = button.as_ref().and_then(|(a, _)| a.clone()).unwrap_or_else(|| self.action.clone());
        let post = button.and_then(|(_, p)| p).unwrap_or(self.post);
        let pairs: Vec<(String, String)> = self
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.name.is_empty())
            .filter_map(|(i, f)| match f.kind {
                FieldKind::Fixed => Some((f.name.clone(), f.value.clone())),
                FieldKind::Text { .. } => Some((f.name.clone(), typed(i).unwrap_or_else(|| f.value.clone()))),
                FieldKind::Submit { .. } => (pressed == Some(i)).then(|| (f.name.clone(), f.value.clone())),
            })
            .collect();
        let encoded = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
        let mut url = action;
        url.set_fragment(None);
        if post {
            return Submission { url, body: Some(encoded) };
        }
        url.set_query((!encoded.is_empty()).then_some(encoded.as_str()));
        Submission { url, body: None }
    }

    /// The button that sends it when Enter is pressed in one of its fields.
    pub fn default_button(&self) -> Option<usize> {
        self.fields.iter().position(|f| matches!(f.kind, FieldKind::Submit { .. }))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// All of the page, not only its article.
    pub whole_page: bool,
}

/// The style sheets `html`, from `url`, asks for, to fetch and give to [`read`].
pub fn stylesheets(html: &str, url: &Url) -> Vec<Url> {
    #[derive(Default)]
    struct Links {
        base: RefCell<Option<String>>,
        sheets: RefCell<Vec<String>>,
    }
    impl TokenSink for Links {
        type Handle = ();
        fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
            let Token::TagToken(tag) = token else { return TokenSinkResult::Continue };
            if tag.kind != TagKind::StartTag {
                return TokenSinkResult::Continue;
            }
            let get = |key: &str| tag.attrs.iter().find(|a| &*a.name.local == key).map(|a| a.value.to_string());
            match &*tag.name {
                "base" if self.base.borrow().is_none() => *self.base.borrow_mut() = get("href"),
                "link" => {
                    let rel = get("rel").unwrap_or_default().to_ascii_lowercase();
                    let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
                    let media = get("media").unwrap_or_default();
                    if rels.contains(&"stylesheet") && !rels.contains(&"alternate") && css::media_matches(&media)
                        && let Some(href) = get("href")
                    {
                        self.sheets.borrow_mut().push(href);
                    }
                }
                // The contents of these are text, not tags.
                "script" => return TokenSinkResult::RawData(RawKind::ScriptData),
                "style" | "textarea" | "title" | "xmp" | "iframe" | "noembed" | "noframes" => return TokenSinkResult::RawData(RawKind::Rawtext),
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }
    let tokenizer = Tokenizer::new(Links::default(), TokenizerOpts::default());
    let input = BufferQueue::default();
    input.push_back(html.into());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let base = tokenizer.sink.base.borrow().as_ref().and_then(|b| url.join(b.trim()).ok()).unwrap_or_else(|| url.clone());
    let mut out: Vec<Url> = Vec::new();
    for href in tokenizer.sink.sheets.borrow().iter() {
        if let Ok(u) = base.join(href.trim())
            && matches!(u.scheme(), "https" | "http")
            && !out.contains(&u)
        {
            out.push(u);
        }
    }
    out.truncate(SHEETS);
    out
}

/// Reads `html`, which came from `url`, with the style sheets it asked for that could be
/// fetched.
pub fn read(html: &str, url: &Url, sheets: &[String], options: Options) -> Document {
    let opts = ParseOpts {
        // Nothing runs, so the contents of `<noscript>` are shown.
        tree_builder: TreeBuilderOpts { scripting_enabled: false, ..Default::default() },
        ..Default::default()
    };
    let dom = parse_document(RcDom::default(), opts).one(html);
    let root = dom.document;
    let base = find(&root, &|n| is(n, "base") && attr(n, "href").is_some())
        .and_then(|b| attr(&b, "href"))
        .and_then(|href| url.join(href.trim()).ok())
        .unwrap_or_else(|| url.clone());

    // The rules that hide elements, from the page's sheets in order and its `<style>`s.
    let mut rules = Vec::new();
    let mut order = 0;
    for sheet in sheets {
        css::parse(sheet, &mut rules, &mut order);
    }
    for style in all(&root, &|n| is(n, "style") && css::media_matches(&attr(n, "media").unwrap_or_default())) {
        css::parse(&text_of(&style), &mut rules, &mut order);
    }
    let hidden = css::hidden(&root, &rules);

    let body = find(&root, &|n| is(n, "body")).unwrap_or(root.clone());
    let extract = article::extract(&body, &hidden);
    let has_article = extract.is_some();
    let (roots, skip) = match extract {
        Some(e) if !options.whole_page => (e.roots, e.dropped),
        _ => (vec![body.clone()], hidden),
    };
    let partial = has_article && !options.whole_page;

    // Where links into this page go, so that only those places are marked.
    let here = without_fragment(url);
    let mut targets: HashSet<String> = all(&root, &|n| is(n, "a"))
        .iter()
        .filter_map(|a| attr(a, "href"))
        .filter_map(|href| base.join(href.trim()).ok())
        .filter(|u| without_fragment(u) == here)
        .filter_map(|u| u.fragment().map(decode_fragment))
        .collect();
    if let Some(f) = url.fragment() {
        targets.insert(decode_fragment(f));
    }

    let mut reader = Reader { base, links: Vec::new(), images: Vec::new(), forms: Vec::new(), form: None, skip, targets };
    let mut flow = Flow::default();
    if partial {
        // The article's own heading is often outside the extracted article: put it first.
        if let Some(h1) = find_visible(&body, &reader.skip, &|n| is(n, "h1"))
            && !roots.iter().any(|r| article::descends_from(&h1, r))
        {
            reader.walk(&h1, &mut flow, Style::default(), None, 0);
        }
    }
    for root in &roots {
        reader.walk(root, &mut flow, Style::default(), None, 0);
    }
    flow.flush();
    let title = find(&root, &|n| is(n, "title")).map(|t| collapse(&text_of(&t))).filter(|t| !t.is_empty());
    let title = title.or_else(|| first_heading(&flow.blocks)).unwrap_or_default();
    let refresh = refresh(&root, &reader.base);
    Document { title, blocks: flow.blocks, links: reader.links, images: reader.images, forms: reader.forms, has_article, partial, refresh }
}

/// How long a refresh may wait and still be a page sending its reader on, not one that
/// updates itself now and then.
const SOON: f32 = 10.0;

/// Where a `<meta http-equiv=refresh>` sends the reader soon, if one does.
fn refresh(root: &Handle, base: &Url) -> Option<Url> {
    let meta = find(root, &|n| is(n, "meta") && attr(n, "http-equiv").is_some_and(|h| h.trim().eq_ignore_ascii_case("refresh")))?;
    let content = attr(&meta, "content")?;
    let (delay, rest) = content.split_once([';', ',']).unwrap_or((&content, ""));
    if delay.trim().parse::<f32>().ok()? > SOON {
        return None;
    }
    let rest = rest.trim();
    let target = rest.strip_prefix(|c: char| c.eq_ignore_ascii_case(&'u')).and_then(|r| r.strip_prefix(['r', 'R'])).and_then(|r| r.strip_prefix(['l', 'L'])).map_or(rest, |r| r.trim_start().strip_prefix('=').unwrap_or(r));
    let target = target.trim().trim_matches(['"', '\'']);
    if target.is_empty() {
        return None;
    }
    base.join(target).ok().filter(|u| matches!(u.scheme(), "https" | "http"))
}

/// Reads text that isn't HTML, as it is.
pub fn plain(text: &str) -> Document {
    let inlines = vec![Inline { text: text.trim_end().to_owned(), style: Style { mono: true, ..Style::default() }, link: None }];
    Document { blocks: vec![Block::Text { kind: Kind::Preformatted, inlines }], ..Document::default() }
}

/// `url` without its `#fragment`.
pub fn without_fragment(url: &Url) -> Url {
    let mut u = url.clone();
    u.set_fragment(None);
    u
}

/// A fragment as the page names the place: percent-escapes undone.
pub fn decode_fragment(fragment: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", fragment.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

fn first_heading(blocks: &[Block]) -> Option<String> {
    blocks.iter().find_map(|b| match b {
        Block::Text { kind: Kind::Heading(_), inlines } => Some(inlines.iter().map(|i| i.text.as_str()).collect::<String>()),
        _ => None,
    })
}

pub(crate) fn name(node: &Handle) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } => Some(&name.local),
        _ => None,
    }
}

fn is(node: &Handle, tag: &str) -> bool {
    name(node) == Some(tag)
}

pub(crate) fn attr(node: &Handle, key: &str) -> Option<String> {
    let NodeData::Element { attrs, .. } = &node.data else { return None };
    let attrs: &RefCell<Vec<Attribute>> = attrs;
    attrs.borrow().iter().find(|a| &*a.name.local == key).map(|a| a.value.to_string())
}

pub(crate) fn children(node: &Handle) -> Vec<Handle> {
    node.children.borrow().clone()
}

pub(crate) fn parent(node: &Handle) -> Option<Handle> {
    let weak = node.parent.take();
    let p = weak.as_ref().and_then(|w| w.upgrade());
    node.parent.set(weak);
    p
}

/// The first node, depth first, that `pred` holds for.
fn find(node: &Handle, pred: &dyn Fn(&Handle) -> bool) -> Option<Handle> {
    let mut stack = vec![node.clone()];
    while let Some(n) = stack.pop() {
        if pred(&n) {
            return Some(n);
        }
        stack.extend(n.children.borrow().iter().rev().cloned());
    }
    None
}

/// As [`find`], not looking in the nodes in `skip`.
fn find_visible(node: &Handle, skip: &HashSet<*const Node>, pred: &dyn Fn(&Handle) -> bool) -> Option<Handle> {
    let mut stack = vec![node.clone()];
    while let Some(n) = stack.pop() {
        if skip.contains(&Rc::as_ptr(&n)) || hidden(&n) {
            continue;
        }
        if pred(&n) {
            return Some(n);
        }
        stack.extend(n.children.borrow().iter().rev().cloned());
    }
    None
}

/// Every node, in document order, that `pred` holds for.
fn all(node: &Handle, pred: &dyn Fn(&Handle) -> bool) -> Vec<Handle> {
    let mut out = Vec::new();
    let mut stack = vec![node.clone()];
    while let Some(n) = stack.pop() {
        if pred(&n) {
            out.push(n.clone());
        }
        stack.extend(n.children.borrow().iter().rev().cloned());
    }
    out
}

pub(crate) fn text_of(node: &Handle) -> String {
    let mut out = String::new();
    let mut stack = vec![node.clone()];
    while let Some(n) = stack.pop() {
        if let NodeData::Text { contents } = &n.data {
            out.push_str(&contents.borrow());
        }
        stack.extend(n.children.borrow().iter().rev().cloned());
    }
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Elements whose content isn't for reading, or can't be shown.
fn skipped(tag: &str) -> bool {
    matches!(
        tag,
        "head" | "script" | "style" | "template" | "svg" | "math" | "iframe" | "object" | "embed" | "canvas" | "option" | "audio" | "video" | "map"
            | "source" | "track" | "link" | "meta" | "title" | "dialog" | "datalist"
    )
}

/// Elements that start and end a block of their own.
fn block(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dd" | "div" | "dl" | "dt" | "fieldset" | "figcaption"
            | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "hgroup" | "hr" | "li" | "main" | "nav"
            | "ol" | "p" | "pre" | "section" | "summary" | "table" | "tbody" | "thead" | "tfoot" | "tr" | "caption" | "ul" | "menu"
            | "legend" | "search"
    )
}

/// Hidden by its own `hidden` or `aria-hidden` attribute.
fn hidden(node: &Handle) -> bool {
    attr(node, "hidden").is_some() || attr(node, "aria-hidden").is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Whether a `method` is `POST`, if it's one there is.
fn method(m: Option<String>) -> Option<bool> {
    match m?.trim().to_ascii_lowercase().as_str() {
        "post" => Some(true),
        "get" => Some(false),
        _ => None,
    }
}

/// A size as an attribute gives it, in CSS pixels.
fn pixels(v: Option<String>) -> Option<u32> {
    let v = v?;
    let v = v.trim().trim_end_matches("px");
    v.parse::<f32>().ok().filter(|n| *n > 0.0 && n.is_finite()).map(|n| n.round() as u32)
}

/// Of a `srcset`, the source that suits this screen best: the narrowest at least as wide as
/// it, or the densest up to twice.
fn best_source(srcset: &str) -> Option<String> {
    let mut by_width: Vec<(u32, String)> = Vec::new();
    let mut by_density: Vec<(f32, String)> = Vec::new();
    for candidate in srcset.split(", ").flat_map(|c| c.split(",\n")) {
        let mut parts = candidate.split_whitespace();
        let Some(url) = parts.next() else { continue };
        if url.starts_with("data:") {
            continue;
        }
        match parts.next() {
            Some(d) if d.ends_with('w') => {
                if let Ok(w) = d.trim_end_matches('w').parse() {
                    by_width.push((w, url.to_owned()));
                }
            }
            Some(d) if d.ends_with('x') => {
                if let Ok(x) = d.trim_end_matches('x').parse() {
                    by_density.push((x, url.to_owned()));
                }
            }
            _ => by_density.push((1.0, url.to_owned())),
        }
    }
    if !by_width.is_empty() {
        by_width.sort_by_key(|(w, _)| *w);
        return by_width.iter().find(|(w, _)| *w >= SCREEN).or(by_width.last()).map(|(_, u)| u.clone());
    }
    by_density.sort_by(|a, b| a.0.total_cmp(&b.0));
    by_density.iter().rev().find(|(x, _)| *x <= 2.0).or(by_density.first()).map(|(_, u)| u.clone())
}

/// Whether a picture's type, as a `<source>` names it, can be shown.
fn shown_type(kind: Option<String>) -> bool {
    kind.is_none_or(|k| matches!(k.trim().to_ascii_lowercase().as_str(), "image/jpeg" | "image/jpg" | "image/png" | "image/webp" | "image/gif" | ""))
}

struct Reader {
    base: Url,
    links: Vec<Url>,
    images: Vec<Image>,
    forms: Vec<Form>,
    /// The form being read, if it can be sent.
    form: Option<usize>,
    /// The nodes hidden, or not part of the article.
    skip: HashSet<*const Node>,
    /// Places links lead to.
    targets: HashSet<String>,
}

impl Reader {
    fn link(&mut self, href: &str) -> Option<usize> {
        let url = self.base.join(href.trim()).ok()?;
        if !matches!(url.scheme(), "https" | "http") {
            return None;
        }
        self.links.push(url);
        Some(self.links.len() - 1)
    }

    fn children(&mut self, node: &Handle, flow: &mut Flow, style: Style, link: Option<usize>, depth: usize) {
        for child in node.children.borrow().iter() {
            self.walk(child, flow, style, link, depth + 1);
        }
    }

    /// Reads `node` into `flow`, in `style`, inside link `link`.
    fn walk(&mut self, node: &Handle, flow: &mut Flow, style: Style, link: Option<usize>, depth: usize) {
        if depth > DEEPEST {
            return;
        }
        let tag = match &node.data {
            NodeData::Text { contents } => return flow.text(&contents.borrow(), style, link),
            NodeData::Document => return self.children(node, flow, style, link, depth),
            NodeData::Element { name, .. } => name.local.clone(),
            _ => return,
        };
        let tag: &str = &tag;
        if skipped(tag) || hidden(node) || self.skip.contains(&Rc::as_ptr(node)) {
            return;
        }
        for place in [attr(node, "id"), if tag == "a" { attr(node, "name") } else { None }].into_iter().flatten() {
            if self.targets.remove(&place) {
                // A block's place is after the content before it.
                if block(tag) {
                    flow.flush();
                }
                flow.blocks.push(Block::Anchor(place));
            }
        }
        let mut style = style;
        let mut link = link;
        match tag {
            "br" => return flow.line_break(style),
            "hr" => {
                flow.flush();
                flow.blocks.push(Block::Rule);
                return;
            }
            "img" => return self.image(node, flow, link, None),
            "picture" => {
                // The first source that suits, else the picture's own `<img>`.
                let sources = children(node);
                let chosen = sources.iter().find(|s| is(s, "source") && shown_type(attr(s, "type")) && css::media_matches(&attr(s, "media").unwrap_or_default()));
                let img = sources.iter().find(|s| is(s, "img"));
                if let Some(img) = img {
                    let srcset = chosen.and_then(|s| attr(s, "srcset").or_else(|| attr(s, "data-srcset")));
                    self.image(img, flow, link, srcset);
                }
                return;
            }
            "form" => return self.form(node, flow, style, link, depth),
            "input" | "button" | "select" | "textarea" => return self.field(node, tag, flow),
            "details" => {
                // Closed, only its summary shows.
                if attr(node, "open").is_none() {
                    let saved = flow.begin(None);
                    for child in children(node).iter().filter(|c| is(c, "summary")) {
                        self.walk(child, flow, style, link, depth + 1);
                    }
                    flow.end(saved);
                    return;
                }
            }
            "b" | "strong" | "th" | "dt" | "summary" => style.bold = true,
            "i" | "em" | "cite" | "var" | "dfn" | "address" => style.italic = true,
            "code" | "kbd" | "samp" | "tt" | "pre" => style.mono = true,
            "a" => {
                if let Some(href) = attr(node, "href") {
                    link = self.link(&href).or(link);
                }
            }
            "ul" | "ol" | "menu" => return self.list(node, flow, style, link, depth, tag == "ol"),
            "blockquote" => {
                let saved = flow.begin(None);
                let mut inner = Flow::default();
                self.children(node, &mut inner, style, link, depth);
                inner.flush();
                if !inner.blocks.is_empty() {
                    flow.blocks.push(Block::Quote(inner.blocks));
                }
                flow.end(saved);
                return;
            }
            "tr" => {
                let saved = flow.begin(Some(Kind::Paragraph));
                for cell in node.children.borrow().iter() {
                    if matches!(name(cell), Some("td" | "th")) && !flow.line.is_empty() {
                        flow.space = false;
                        flow.push(" · ", Style::default(), None);
                    }
                    self.walk(cell, flow, style, link, depth + 1);
                }
                flow.end(saved);
                return;
            }
            "q" => {
                flow.text("“", style, link);
                self.children(node, flow, style, link, depth);
                flow.text("”", style, link);
                return;
            }
            _ => {}
        }
        let kind = match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(Kind::Heading(tag.as_bytes()[1] - b'0')),
            "pre" | "listing" | "xmp" | "plaintext" => Some(Kind::Preformatted),
            _ => None,
        };
        if block(tag) || kind.is_some() {
            let saved = flow.begin(kind);
            self.children(node, flow, style, link, depth);
            flow.end(saved);
        } else {
            self.children(node, flow, style, link, depth);
        }
    }

    /// A picture, from `srcset` if a `<picture>` chose one, else the `<img>`'s own sources:
    /// those put off until a script would load them first.
    fn image(&mut self, img: &Handle, flow: &mut Flow, link: Option<usize>, srcset: Option<String>) {
        let (width, height) = (pixels(attr(img, "width")), pixels(attr(img, "height")));
        if width.is_some_and(|w| w <= TINY) || height.is_some_and(|h| h <= TINY) {
            return;
        }
        let src = srcset
            .or_else(|| attr(img, "data-srcset"))
            .or_else(|| attr(img, "srcset"))
            .and_then(|s| best_source(&s))
            .or_else(|| ["data-src", "data-lazy-src", "data-original", "src"].iter().find_map(|k| attr(img, k).filter(|v| !v.trim().is_empty() && !v.starts_with("data:"))));
        let Some(url) = src.and_then(|s| self.base.join(s.trim()).ok()).filter(|u| matches!(u.scheme(), "https" | "http")) else { return };
        if url.path().to_ascii_lowercase().ends_with(".svg") {
            return;
        }
        flow.flush();
        self.images.push(Image { url, width, height });
        let alt = collapse(&attr(img, "alt").unwrap_or_default());
        flow.blocks.push(Block::Image { image: self.images.len() - 1, alt, link });
    }

    fn form(&mut self, node: &Handle, flow: &mut Flow, style: Style, link: Option<usize>, depth: usize) {
        let post = method(attr(node, "method")).unwrap_or(false);
        // Forms sent as files or plain text aren't sent at all.
        let encoding = attr(node, "enctype").unwrap_or_default().trim().to_ascii_lowercase();
        let sendable = !post || encoding.is_empty() || encoding == "application/x-www-form-urlencoded";
        let action = self.action(attr(node, "action")).unwrap_or_else(|| self.base.clone());
        let saved_form = self.form;
        self.form = None;
        if sendable && matches!(action.scheme(), "https" | "http") {
            self.forms.push(Form { action, post, fields: Vec::new() });
            self.form = Some(self.forms.len() - 1);
        }
        let saved = flow.begin(None);
        self.children(node, flow, style, link, depth);
        flow.end(saved);
        self.form = saved_form;
    }

    fn action(&self, action: Option<String>) -> Option<Url> {
        action.filter(|a| !a.trim().is_empty()).and_then(|a| self.base.join(a.trim()).ok()).filter(|u| matches!(u.scheme(), "https" | "http"))
    }

    /// A form's field: shown if it's typed in or pressed, kept to send otherwise. Outside a
    /// form that can be sent, nothing.
    fn field(&mut self, node: &Handle, tag: &str, flow: &mut Flow) {
        let Some(form) = self.form else { return };
        let field_name = attr(node, "name").unwrap_or_default();
        let value = attr(node, "value").unwrap_or_default();
        let kind = attr(node, "type").unwrap_or_default().to_ascii_lowercase();
        let disabled = attr(node, "disabled").is_some();
        let field = match (tag, kind.as_str()) {
            _ if disabled => return,
            ("input", "hidden") => Field { name: field_name, value, kind: FieldKind::Fixed },
            ("input", "checkbox" | "radio") => {
                if attr(node, "checked").is_none() {
                    return;
                }
                Field { name: field_name, value: if value.is_empty() { "on".to_owned() } else { value }, kind: FieldKind::Fixed }
            }
            ("input", "submit" | "image") => {
                let label = if value.is_empty() { attr(node, "alt").unwrap_or_else(|| "Submit".to_owned()) } else { value.clone() };
                Field { name: field_name, value, kind: self.submit(node, label) }
            }
            ("input", "" | "text" | "search" | "email" | "url" | "tel" | "number" | "password") => {
                Field { name: field_name, value, kind: FieldKind::Text { placeholder: attr(node, "placeholder").unwrap_or_default(), secret: kind == "password" } }
            }
            ("button", "" | "submit") => {
                let label = collapse(&text_of(node));
                Field { name: field_name, value, kind: self.submit(node, if label.is_empty() { "Submit".to_owned() } else { label }) }
            }
            ("select", _) => {
                let options = all(node, &|n| is(n, "option"));
                let chosen = options.iter().find(|o| attr(o, "selected").is_some()).or(options.first());
                let value = chosen.map(|o| attr(o, "value").unwrap_or_else(|| collapse(&text_of(o)))).unwrap_or_default();
                Field { name: field_name, value, kind: FieldKind::Fixed }
            }
            ("textarea", _) => Field { name: field_name, value: text_of(node), kind: FieldKind::Text { placeholder: attr(node, "placeholder").unwrap_or_default(), secret: false } },
            _ => return,
        };
        let shown = !matches!(field.kind, FieldKind::Fixed);
        self.forms[form].fields.push(field);
        if shown {
            flow.flush();
            flow.blocks.push(Block::Field { form, field: self.forms[form].fields.len() - 1 });
        }
    }

    fn submit(&self, node: &Handle, label: String) -> FieldKind {
        FieldKind::Submit { label, action: self.action(attr(node, "formaction")), post: method(attr(node, "formmethod")) }
    }

    fn list(&mut self, node: &Handle, flow: &mut Flow, style: Style, link: Option<usize>, depth: usize, ordered: bool) {
        let saved = flow.begin(None);
        let start = if ordered { attr(node, "start").and_then(|s| s.trim().parse().ok()).unwrap_or(1) } else { 1 };
        let mut items: Vec<Vec<Block>> = Vec::new();
        // Content between items that isn't an item goes with the item before it.
        let mut item = Flow::default();
        let mut open = false;
        for child in node.children.borrow().iter() {
            if is(child, "li") {
                if hidden(child) || self.skip.contains(&Rc::as_ptr(child)) {
                    continue;
                }
                if open {
                    item.flush();
                    items.push(std::mem::take(&mut item.blocks));
                }
                open = true;
                self.children(child, &mut item, style, link, depth + 1);
            } else {
                self.walk(child, &mut item, style, link, depth + 1);
                open |= !item.line.is_empty() || !item.blocks.is_empty();
            }
        }
        if open {
            item.flush();
            items.push(item.blocks);
        }
        items.retain(|i| i.iter().any(|b| !matches!(b, Block::Anchor(_))));
        if !items.is_empty() {
            flow.blocks.push(Block::List { ordered, start, items });
        }
        flow.end(saved);
    }
}

/// Blocks as they're read, and the line of text not yet made one.
#[derive(Default)]
struct Flow {
    blocks: Vec<Block>,
    line: Vec<Inline>,
    kind: Option<Kind>,
    /// Whitespace was seen since the last text, to show as one space if more text follows.
    space: bool,
}

impl Flow {
    fn kind(&self) -> Kind {
        self.kind.unwrap_or(Kind::Paragraph)
    }

    fn push(&mut self, text: &str, style: Style, link: Option<usize>) {
        if text.is_empty() {
            return;
        }
        match self.line.last_mut() {
            Some(last) if last.style == style && last.link == link => last.text.push_str(text),
            _ => self.line.push(Inline { text: text.to_owned(), style, link }),
        }
    }

    /// Text as HTML has it: runs of whitespace are one space, and none at the start of a line.
    fn text(&mut self, text: &str, style: Style, link: Option<usize>) {
        if self.kind() == Kind::Preformatted {
            self.push(text, style, link);
            return;
        }
        let mut words = String::new();
        for c in text.chars() {
            if c.is_whitespace() {
                self.space = true;
                continue;
            }
            if self.space {
                self.space = false;
                let after_break = self.line.last().is_none_or(|l| l.text.ends_with('\n'));
                // A space goes with the text before it, unless that text is another link: an
                // underline doesn't reach out over the space after it.
                let before = self.line.last().map(|l| l.link);
                if words.is_empty() && !after_break && before.is_some_and(|l| l.is_none() || l == link) {
                    self.line.last_mut().unwrap().text.push(' ');
                } else if words.is_empty() && !after_break && link.is_some() {
                    // Between two links: in neither.
                    self.push(" ", style, None);
                } else if !words.is_empty() || !after_break {
                    words.push(' ');
                }
            }
            words.push(c);
        }
        self.push(&words, style, link);
    }

    fn line_break(&mut self, style: Style) {
        self.space = false;
        if !self.line.is_empty() {
            self.push("\n", style, None);
        }
    }

    /// Ends the line as a block of `kind`.
    fn flush(&mut self) {
        self.space = false;
        let mut line = std::mem::take(&mut self.line);
        if self.kind() != Kind::Preformatted {
            while let Some(last) = line.last_mut() {
                let trimmed = last.text.trim_end().len();
                last.text.truncate(trimmed);
                if !last.text.is_empty() {
                    break;
                }
                line.pop();
            }
        }
        if line.iter().any(|i| !i.text.trim().is_empty()) {
            self.blocks.push(Block::Text { kind: self.kind(), inlines: line });
        }
    }

    /// Ends the line, and goes on as `kind` until [`Self::end`].
    fn begin(&mut self, kind: Option<Kind>) -> Option<Kind> {
        self.flush();
        let next = kind.or(self.kind);
        std::mem::replace(&mut self.kind, next)
    }

    fn end(&mut self, kind: Option<Kind>) {
        self.flush();
        self.kind = kind;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(url: &str, html: &str, whole_page: bool) -> Document {
        read(html, &Url::parse(url).unwrap(), &[], Options { whole_page })
    }

    fn page(html: &str) -> Document {
        at("https://example.org/a/b.html", html, true)
    }

    fn plain_text(blocks: &[Block]) -> Vec<String> {
        blocks
            .iter()
            .map(|b| match b {
                Block::Text { kind, inlines } => format!("{kind:?}: {}", inlines.iter().map(|i| i.text.as_str()).collect::<String>()),
                Block::List { ordered, items, .. } => format!("List {ordered}: {:?}", items.iter().map(|i| plain_text(i).join(" / ")).collect::<Vec<_>>()),
                Block::Quote(inner) => format!("Quote: {:?}", plain_text(inner)),
                Block::Rule => "Rule".to_owned(),
                Block::Image { image, alt, .. } => format!("Image {image}: {alt}"),
                Block::Field { form, field } => format!("Field {form}.{field}"),
                Block::Anchor(name) => format!("#{name}"),
            })
            .collect()
    }

    #[test]
    fn paragraphs_and_headings_with_whitespace_collapsed() {
        let d = page("<title> A  page </title><h1>Hello</h1>
<p>One  <b>two</b>
 three </p><div>four<p>five</p>six</div>");
        assert_eq!(d.title, "A page");
        assert_eq!(plain_text(&d.blocks), ["Heading(1): Hello", "Paragraph: One two three", "Paragraph: four", "Paragraph: five", "Paragraph: six"]);
        let Block::Text { inlines, .. } = &d.blocks[1] else { panic!() };
        assert_eq!(inlines.iter().map(|i| (i.text.as_str(), i.style.bold)).collect::<Vec<_>>(), [("One ", false), ("two ", true), ("three", false)]);
    }

    #[test]
    fn links_resolve_against_the_page_and_spaces_stay_outside_them() {
        let d = page("<p>See <a href='../c'> this </a> and <a href='https://x.example/'>that</a> <a href='/d'>other</a> or <a href='javascript:void(0)'>nothing</a>.</p>");
        assert_eq!(d.links.iter().map(Url::as_str).collect::<Vec<_>>(), ["https://example.org/c", "https://x.example/", "https://example.org/d"]);
        let Block::Text { inlines, .. } = &d.blocks[0] else { panic!() };
        let linked: Vec<(&str, Option<usize>)> = inlines.iter().map(|i| (i.text.as_str(), i.link)).collect();
        assert_eq!(linked, [("See ", None), ("this", Some(0)), (" and ", None), ("that", Some(1)), (" ", None), ("other", Some(2)), (" or nothing.", None)]);
    }

    #[test]
    fn a_base_element_changes_where_links_lead() {
        let d = page("<head><base href='https://cdn.example/x/'></head><a href='y'>y</a>");
        assert_eq!(d.links[0].as_str(), "https://cdn.example/x/y");
    }

    #[test]
    fn preformatted_text_keeps_its_lines_and_breaks_break() {
        let d = page("<pre>a  b
  c</pre><p>one<br>two</p>");
        assert_eq!(plain_text(&d.blocks), ["Preformatted: a  b
  c", "Paragraph: one
two"]);
    }

    #[test]
    fn lists_nest_and_quotes_hold_blocks() {
        let d = page("<ol start=3><li>a<ul><li>b</li></ul></li><li>c</li></ol><blockquote><p>q</p></blockquote><hr>");
        assert_eq!(plain_text(&d.blocks), [r#"List true: ["Paragraph: a / List false: [\"Paragraph: b\"]", "Paragraph: c"]"#, r#"Quote: ["Paragraph: q"]"#, "Rule"]);
        assert!(matches!(d.blocks[0], Block::List { start: 3, .. }));
    }

    #[test]
    fn what_cant_be_shown_is_left_out() {
        let d = page("<script>x()</script><style>p{}</style><p hidden>h</p><p style='display: none'>n</p><span aria-hidden=true>a</span><noscript>shown</noscript><button>b</button>");
        assert_eq!(plain_text(&d.blocks), ["Paragraph: shown"]);
    }

    #[test]
    fn table_rows_are_lines_of_cells() {
        let d = page("<table><tr><th>Born</th><td>1 May</td></tr><tr><td>a</td><td>b</td></tr></table>");
        assert_eq!(plain_text(&d.blocks), ["Paragraph: Born · 1 May", "Paragraph: a · b"]);
    }

    #[test]
    fn nesting_too_deep_doesnt_overflow() {
        let html = "<div>".repeat(1_000) + "deep";
        assert!(page(&html).blocks.is_empty(), "past the deepest, it's left out");
    }

    #[test]
    fn style_sheets_hide_what_they_hide() {
        let html = "<style>.menu { display: none } .menu.open { display: block } @media (min-width: 1000px) { .wide { display: none } } @media (max-width: 700px) { .narrow { display: none } }</style>            <ul class=menu><li>a</ul><ul class='menu open'><li>b</ul><p class=wide>wide</p><p class=narrow>narrow</p><p id=x style='display:block'>x</p><div class=drop><p class=content>dropped</p></div>";
        let sheet = "#x { display: none } nav > a { display: none !important } .drop .content { visibility: hidden; height: 0 }".to_owned();
        let d = read(html, &Url::parse("https://example.org/").unwrap(), &[sheet], Options { whole_page: true });
        assert_eq!(plain_text(&d.blocks), [r#"List false: ["Paragraph: b"]"#, "Paragraph: wide", "Paragraph: x"]);
    }

    #[test]
    fn the_sheets_a_page_asks_for() {
        let html = "<base href='/s/'><link rel=stylesheet href=a.css><link rel='alternate stylesheet' href=b.css><link rel=stylesheet media=print href=c.css><script>'<link rel=stylesheet href=d.css>'</script><link rel=icon href=i.png>";
        let sheets = stylesheets(html, &Url::parse("https://example.org/p").unwrap());
        assert_eq!(sheets.iter().map(Url::as_str).collect::<Vec<_>>(), ["https://example.org/s/a.css"]);
    }

    #[test]
    fn the_article_is_found_and_the_furniture_left() {
        let sentence = "This is a sentence of the article, with commas, and enough words to count for something. ";
        let html = format!(
            "<title>Story</title><body><header><nav><a href=/>Home</a> <a href=/news>News</a></nav></header>             <div class=sidebar><p>Subscribe to our newsletter for more stories like this one.</p></div>             <h1>The headline</h1><div id=story class=article-body><p>{0}{0}</p><p>{0}</p><ul class=share><li><a href=/s>Share</a><li><a href=/t>Tweet</a></ul><p>{0}{0}</p></div>             <footer><p>Copyright, all rights reserved, and so on, and so forth.</p></footer></body>",
            sentence.repeat(2)
        );
        let d = at("https://example.org/story", &html, false);
        assert!(d.has_article && d.partial);
        let text = plain_text(&d.blocks);
        assert_eq!(text[0], "Heading(1): The headline");
        assert_eq!(text.len(), 4, "{text:?}");
        assert!(text[1..].iter().all(|t| t.starts_with("Paragraph: This is a sentence")));
        let whole = at("https://example.org/story", &html, true);
        assert!(whole.has_article && !whole.partial);
        assert!(plain_text(&whole.blocks).iter().any(|t| t.contains("Home")));
    }

    #[test]
    fn a_page_of_links_has_no_article() {
        let html = (0..40).map(|i| format!("<p><a href=/{i}>Story number {i} of the day</a></p>")).collect::<String>();
        let d = at("https://example.org/", &html, false);
        assert!(!d.has_article && !d.partial);
        assert_eq!(d.blocks.len(), 40);
    }

    #[test]
    fn places_links_lead_to_are_marked() {
        let d = page("<p><a href='#notes'>1</a></p><p>text<span id=unused>u</span></p><h2 id=notes>Notes</h2><ol><li id='note%201'>n</ol><a href='b.html#x%20y'>here</a><p id='x y'>xy</p>");
        assert_eq!(plain_text(&d.blocks), ["Paragraph: 1", "Paragraph: textu", "#notes", "Heading(2): Notes", r#"List true: ["Paragraph: n"]"#, "Paragraph: here", "#x y", "Paragraph: xy"]);
    }

    #[test]
    fn pictures_choose_a_source_and_skip_icons() {
        let d = page(
            "<p>a<img src=small.jpg srcset='w400.jpg 400w, w1200.jpg 1200w, w2000.jpg 2000w' alt=' A  picture '>b</p>             <img src=icon.png width=16 height=16><img src='data:image/gif;base64,R0' data-src=lazy.jpg><img src=x.svg>             <picture><source type=image/avif srcset=p.avif><source srcset='p1.webp 1x, p2.webp 2x, p3.webp 3x'><img src=p.jpg></picture>",
        );
        let urls: Vec<&str> = d.images.iter().map(|i| i.url.path()).collect();
        assert_eq!(urls, ["/a/w1200.jpg", "/a/lazy.jpg", "/a/p2.webp"]);
        assert_eq!(plain_text(&d.blocks)[..3], ["Paragraph: a", "Image 0: A picture", "Paragraph: b"]);
    }

    #[test]
    fn forms_are_kept_to_send() {
        let d = page(concat!(
            "<form action=/search><input type=hidden name=lang value=en><label>Find <input name=q placeholder=Words></label>",
            "<input type=checkbox name=all checked><input type=submit name=go value=Go><button>Other</button></form>",
            "<form method=post action=/login><input name=user><input type=password name=pw><input type=submit value='Log in'></form>",
            "<form method=post enctype=multipart/form-data><input type=file name=f><input type=submit value=Upload></form>",
        ));
        assert_eq!(d.forms.len(), 2, "forms sent as files aren't sent at all");
        let form = &d.forms[0];
        assert_eq!(plain_text(&d.blocks), ["Paragraph: Find", "Field 0.1", "Field 0.3", "Field 0.4", "Field 1.0", "Field 1.1", "Field 1.2"]);
        let sent = form.submit(|i| (i == 1).then(|| "e ink & more".to_owned()), Some(3));
        assert_eq!((sent.url.as_str(), sent.body), ("https://example.org/search?lang=en&q=e+ink+%26+more&all=on&go=Go", None));
        assert_eq!(form.default_button(), Some(3));
        assert_eq!(form.submit(|_| None, None).url.as_str(), "https://example.org/search?lang=en&q=&all=on");
        assert!(matches!(d.forms[1].fields[1].kind, FieldKind::Text { secret: true, .. }));
        let login = d.forms[1].submit(|i| Some(["me", "p@ss"][i].to_owned()), Some(2));
        assert_eq!((login.url.as_str(), login.body.as_deref()), ("https://example.org/login", Some("user=me&pw=p%40ss")));
    }

    #[test]
    fn a_button_can_send_somewhere_else_another_way() {
        let d = page(concat!(
            "<form action='https://consent.example/save' method=post><input type=hidden name=continue value='https://example.org/search?q=x'>",
            "<button name=set value=false>Reject all</button><button name=set value=true formaction=/accept formmethod=get>Accept all</button></form>",
        ));
        let form = &d.forms[0];
        let reject = form.submit(|_| None, Some(1));
        assert_eq!((reject.url.as_str(), reject.body.as_deref()), ("https://consent.example/save", Some("continue=https%3A%2F%2Fexample.org%2Fsearch%3Fq%3Dx&set=false")));
        let accept = form.submit(|_| None, Some(2));
        assert_eq!((accept.url.as_str(), accept.body), ("https://example.org/accept?continue=https%3A%2F%2Fexample.org%2Fsearch%3Fq%3Dx&set=true", None));
    }

    #[test]
    fn a_refresh_soon_sends_the_reader_on() {
        let d = page("<body><noscript><META http-equiv='refresh' content=\"0;URL=https://elsewhere.example/x\"></noscript>");
        assert_eq!(d.refresh.map(String::from).as_deref(), Some("https://elsewhere.example/x"));
        assert_eq!(page("<meta http-equiv=refresh content='5; url=/y'>").refresh.map(String::from).as_deref(), Some("https://example.org/y"));
        assert!(page("<meta http-equiv=refresh content='300; url=/y'>").refresh.is_none(), "a page that updates itself");
        assert!(page("<meta http-equiv=refresh content='0'>").refresh.is_none());
    }

    #[test]
    fn a_closed_details_shows_its_summary() {
        let d = page("<details><summary>More</summary><p>hidden</p></details><details open><summary>Open</summary><p>shown</p></details>");
        assert_eq!(plain_text(&d.blocks), ["Paragraph: More", "Paragraph: Open", "Paragraph: shown"]);
    }
}
