//! HTML read into what a page of text shows: blocks (paragraphs, headings, lists, quotes)
//! of styled text, with links resolved against the page's address. No CSS is applied and
//! nothing runs: what an element is for decides how it shows, and what can't be shown
//! (scripts, forms, images for now) is left out.
//!
//! Nothing here knows about the screen, so anything that shows documents can use it.

use std::cell::RefCell;

use html5ever::tendril::TendrilSink;
use html5ever::tree_builder::TreeBuilderOpts;
use html5ever::{Attribute, ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
pub use url::Url;

/// How deep elements may nest before what's inside them is left out, so that a hostile
/// page can't run the stack out.
const DEEPEST: usize = 256;

/// A page, read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    /// From `<title>`, or else the first heading.
    pub title: String,
    pub blocks: Vec<Block>,
    /// What links lead to, by [`Inline::link`].
    pub links: Vec<Url>,
    /// The page says which part of it is its main content.
    pub has_main: bool,
    /// Only that part was read.
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text { kind: Kind, inlines: Vec<Inline> },
    List { ordered: bool, start: i64, items: Vec<Vec<Block>> },
    Quote(Vec<Block>),
    Rule,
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

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// All of the page, not only its `<main>`.
    pub whole_page: bool,
}

/// Reads `html`, which came from `url`.
pub fn read(html: &str, url: &Url, options: Options) -> Document {
    let opts = ParseOpts {
        // Nothing runs, so what `<noscript>` holds is what to show.
        tree_builder: TreeBuilderOpts { scripting_enabled: false, ..Default::default() },
        ..Default::default()
    };
    let dom = parse_document(RcDom::default(), opts).one(html);
    let root = dom.document;
    let base = find(&root, &|n| is(n, "base") && attr(n, "href").is_some())
        .and_then(|b| attr(&b, "href"))
        .and_then(|href| url.join(href.trim()).ok())
        .unwrap_or_else(|| url.clone());
    let main = find(&root, &|n| is(n, "main") || attr(n, "role").is_some_and(|r| r.eq_ignore_ascii_case("main")));
    let partial = main.is_some() && !options.whole_page;
    let start = match &main {
        Some(main) if partial => main.clone(),
        _ => find(&root, &|n| is(n, "body")).unwrap_or(root.clone()),
    };
    let mut reader = Reader { base, links: Vec::new() };
    let mut flow = Flow::default();
    reader.walk(&start, &mut flow, Style::default(), None, 0);
    flow.flush();
    let title = find(&root, &|n| is(n, "title")).map(|t| collapse(&text_of(&t))).filter(|t| !t.is_empty());
    let title = title.or_else(|| first_heading(&flow.blocks)).unwrap_or_default();
    Document { title, blocks: flow.blocks, links: reader.links, has_main: main.is_some(), partial }
}

/// Reads text that isn't HTML, as it is.
pub fn plain(text: &str) -> Document {
    let inlines = vec![Inline { text: text.trim_end().to_owned(), style: Style { mono: true, ..Style::default() }, link: None }];
    Document { blocks: vec![Block::Text { kind: Kind::Preformatted, inlines }], ..Document::default() }
}

fn first_heading(blocks: &[Block]) -> Option<String> {
    blocks.iter().find_map(|b| match b {
        Block::Text { kind: Kind::Heading(_), inlines } => Some(inlines.iter().map(|i| i.text.as_str()).collect::<String>()),
        _ => None,
    })
}

fn name(node: &Handle) -> Option<&str> {
    match &node.data {
        NodeData::Element { name, .. } => Some(&name.local),
        _ => None,
    }
}

fn is(node: &Handle, tag: &str) -> bool {
    name(node) == Some(tag)
}

fn attr(node: &Handle, key: &str) -> Option<String> {
    let NodeData::Element { attrs, .. } = &node.data else { return None };
    let attrs: &RefCell<Vec<Attribute>> = attrs;
    attrs.borrow().iter().find(|a| &*a.name.local == key).map(|a| a.value.to_string())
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

fn text_of(node: &Handle) -> String {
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
        "head" | "script" | "style" | "template" | "svg" | "math" | "iframe" | "object" | "embed" | "canvas" | "select" | "option" | "input"
            | "textarea" | "button" | "audio" | "video" | "map" | "img" | "picture" | "source" | "track" | "link" | "meta" | "title" | "dialog"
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

/// Hidden by what it says of itself, as far as that can be told without CSS.
fn hidden(node: &Handle) -> bool {
    if attr(node, "hidden").is_some() || attr(node, "aria-hidden").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return true;
    }
    attr(node, "style").is_some_and(|s| {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        s.contains("display:none") || s.contains("visibility:hidden")
    })
}

struct Reader {
    base: Url,
    links: Vec<Url>,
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
                // A space goes with what came before, unless that's another link: an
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

    /// What `node` is inside `flow`, read in `style`, inside link `link`.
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
        if skipped(tag) || hidden(node) {
            return;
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
            "b" | "strong" | "th" | "dt" => style.bold = true,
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

    fn list(&mut self, node: &Handle, flow: &mut Flow, style: Style, link: Option<usize>, depth: usize, ordered: bool) {
        let saved = flow.begin(None);
        let start = if ordered { attr(node, "start").and_then(|s| s.trim().parse().ok()).unwrap_or(1) } else { 1 };
        let mut items: Vec<Vec<Block>> = Vec::new();
        // What's between items that isn't one goes with the item before it.
        let mut item = Flow::default();
        let mut open = false;
        for child in node.children.borrow().iter() {
            if is(child, "li") && !hidden(child) {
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
        items.retain(|i| !i.is_empty());
        if !items.is_empty() {
            flow.blocks.push(Block::List { ordered, start, items });
        }
        flow.end(saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(html: &str) -> Document {
        read(html, &Url::parse("https://example.org/a/b.html").unwrap(), Options::default())
    }

    fn plain_text(blocks: &[Block]) -> Vec<String> {
        blocks
            .iter()
            .map(|b| match b {
                Block::Text { kind, inlines } => format!("{kind:?}: {}", inlines.iter().map(|i| i.text.as_str()).collect::<String>()),
                Block::List { ordered, items, .. } => format!("List {ordered}: {:?}", items.iter().map(|i| plain_text(i).join(" / ")).collect::<Vec<_>>()),
                Block::Quote(inner) => format!("Quote: {:?}", plain_text(inner)),
                Block::Rule => "Rule".to_owned(),
            })
            .collect()
    }

    #[test]
    fn paragraphs_and_headings_with_whitespace_collapsed() {
        let d = page("<title> A  page </title><h1>Hello</h1>\n<p>One  <b>two</b>\n three </p><div>four<p>five</p>six</div>");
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
        let d = page("<pre>a  b\n  c</pre><p>one<br>two</p>");
        assert_eq!(plain_text(&d.blocks), ["Preformatted: a  b\n  c", "Paragraph: one\ntwo"]);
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
    fn main_is_read_unless_the_whole_page_is_asked_for() {
        let html = "<nav><a href='/'>Home</a></nav><main><h1>Article</h1></main><footer>f</footer>";
        let d = page(html);
        assert!(d.partial);
        assert_eq!(plain_text(&d.blocks), ["Heading(1): Article"]);
        let whole = read(html, &Url::parse("https://example.org/").unwrap(), Options { whole_page: true });
        assert!(!whole.partial && whole.has_main);
        assert_eq!(plain_text(&whole.blocks), ["Paragraph: Home", "Heading(1): Article", "Paragraph: f"]);
    }

    #[test]
    fn nesting_too_deep_doesnt_overflow() {
        let html = "<div>".repeat(1_000) + "deep";
        assert!(page(&html).blocks.is_empty(), "past the deepest, it's left out");
    }
}
