//! Finding a page's article, as Firefox's reader view does: paragraphs score the elements
//! they're in by how much they say, names like `article` or `sidebar` add or take away, and
//! links count against. The best scorer, with those beside it that score well too, is the
//! article; inside it, lists, tables and boxes that are mostly links or furniture go.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use markup5ever_rcdom::{Handle, Node, NodeData};

use crate::{attr, children, name, parent};

/// Too little text for there to be an article, and too low a score.
const LEAST: usize = 400;
const WORTH: f32 = 20.0;

const UNLIKELY: &[&str] = &[
    "-ad-", "ai2html", "banner", "breadcrumbs", "combx", "comment", "community", "cover-wrap", "disqus", "extra", "footer", "gdpr", "header", "legends",
    "menu", "related", "remark", "replies", "rss", "shoutbox", "sidebar", "skyscraper", "social", "sponsor", "supplemental", "ad-break", "agegate",
    "pagination", "pager", "popup", "yom-remote", "navbox", "catlinks", "editsection", "jump-link",
];
const MAYBE: &[&str] = &["and", "article", "body", "column", "content", "main", "shadow"];
const POSITIVE: &[&str] = &["article", "body", "content", "entry", "hentry", "h-entry", "main", "page", "post", "text", "blog", "story"];
const NEGATIVE: &[&str] = &[
    "-ad-", "hidden", "banner", "combx", "comment", "com-", "contact", "footer", "gdpr", "masthead", "media", "meta", "outbrain", "promo", "related",
    "scroll", "share", "shoutbox", "sidebar", "skyscraper", "sponsor", "shopping", "tags", "widget", "navbox", "nav",
];

fn key(node: &Rc<Node>) -> *const Node {
    Rc::as_ptr(node)
}

/// The article: these roots, in order, without the nodes in `dropped`.
pub struct Extract {
    pub roots: Vec<Handle>,
    pub dropped: HashSet<*const Node>,
}

fn names(node: &Handle) -> String {
    format!("{} {}", attr(node, "class").unwrap_or_default(), attr(node, "id").unwrap_or_default()).to_ascii_lowercase()
}

fn has_any(s: &str, words: &[&str]) -> bool {
    words.iter().any(|w| s.contains(w))
}

/// A score from its class and id: more for article-like names, less for furniture.
fn weight(node: &Handle) -> f32 {
    let mut w = 0.0;
    for part in [attr(node, "class"), attr(node, "id")].into_iter().flatten() {
        let part = part.to_ascii_lowercase();
        if has_any(&part, NEGATIVE) {
            w -= 25.0;
        }
        if has_any(&part, POSITIVE) {
            w += 25.0;
        }
    }
    w
}

/// Text and how much of it is in links, of everything in `node` that isn't skipped.
fn text_and_links(node: &Handle, skip: &HashSet<*const Node>) -> (usize, usize, usize) {
    let (mut text, mut linked, mut commas) = (0, 0, 0);
    let mut stack = vec![(node.clone(), false)];
    while let Some((n, in_link)) = stack.pop() {
        if skip.contains(&key(&n)) {
            continue;
        }
        match &n.data {
            NodeData::Text { contents } => {
                let t = contents.borrow();
                let len = t.split_whitespace().map(|w| w.chars().count() + 1).sum::<usize>();
                text += len;
                commas += t.matches(',').count();
                if in_link {
                    linked += len;
                }
            }
            NodeData::Element { .. } => {
                if matches!(name(&n), Some("script" | "style" | "noscript" | "template" | "svg")) {
                    continue;
                }
                let link = in_link || name(&n) == Some("a");
                stack.extend(children(&n).into_iter().map(|c| (c, link)));
            }
            _ => stack.extend(children(&n).into_iter().map(|c| (c, in_link))),
        }
    }
    (text, linked, commas)
}

fn link_density(node: &Handle, skip: &HashSet<*const Node>) -> f32 {
    let (text, linked, _) = text_and_links(node, skip);
    if text == 0 { 0.0 } else { linked as f32 / text as f32 }
}

pub(crate) fn descends_from(node: &Handle, ancestor: &Handle) -> bool {
    let mut at = Some(node.clone());
    while let Some(n) = at {
        if Rc::ptr_eq(&n, ancestor) {
            return true;
        }
        at = parent(&n);
    }
    false
}

/// A `div` that holds no blocks is a paragraph, for scoring.
fn holds_blocks(node: &Handle) -> bool {
    children(node).iter().any(|c| {
        matches!(
            name(c),
            Some("a" | "blockquote" | "dl" | "div" | "img" | "ol" | "p" | "pre" | "table" | "ul" | "section" | "article" | "figure" | "header" | "footer" | "aside" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
        )
    })
}

/// The article in `body`, leaving out the nodes in `hidden`; none if there's nothing like one.
pub fn extract(body: &Handle, hidden: &HashSet<*const Node>) -> Option<Extract> {
    // Furniture by its name goes first, unless it's in something by a better one.
    let mut skip = hidden.clone();
    let mut scored: Vec<Handle> = Vec::new();
    let mut stack = vec![body.clone()];
    while let Some(node) = stack.pop() {
        if skip.contains(&key(&node)) {
            continue;
        }
        let Some(tag) = name(&node) else {
            stack.extend(children(&node));
            continue;
        };
        if matches!(tag, "script" | "style" | "noscript" | "template" | "svg" | "nav" | "aside" | "footer" | "form" | "button" | "select" | "textarea" | "iframe") {
            skip.insert(key(&node));
            continue;
        }
        let n = names(&node);
        if !matches!(tag, "body" | "a" | "html" | "main" | "article") && has_any(&n, UNLIKELY) && !has_any(&n, MAYBE) {
            skip.insert(key(&node));
            continue;
        }
        if attr(&node, "role").is_some_and(|r| matches!(r.as_str(), "navigation" | "complementary" | "banner" | "contentinfo" | "menu" | "menubar" | "dialog" | "alert")) {
            skip.insert(key(&node));
            continue;
        }
        if matches!(tag, "p" | "pre" | "td" | "blockquote") || (matches!(tag, "div" | "section") && !holds_blocks(&node)) {
            scored.push(node.clone());
        }
        stack.extend(children(&node));
    }

    let mut scores: HashMap<*const Node, (Handle, f32)> = HashMap::new();
    let start = |node: &Handle| -> f32 {
        let base = match name(node) {
            Some("div" | "article" | "main" | "section") => 5.0,
            Some("pre" | "td" | "blockquote") => 3.0,
            Some("address" | "ol" | "ul" | "dl" | "dd" | "dt" | "li" | "form") => -3.0,
            Some("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th") => -5.0,
            _ => 0.0,
        };
        base + weight(node)
    };
    for p in &scored {
        let (text, _, commas) = text_and_links(p, &skip);
        if text < 25 {
            continue;
        }
        let score = 1.0 + commas as f32 + (text as f32 / 100.0).min(3.0);
        let mut at = parent(p);
        let mut level = 0;
        while let Some(ancestor) = at {
            if level > 4 || name(&ancestor).is_none() {
                break;
            }
            let share = match level {
                0 => score,
                1 => score / 2.0,
                n => score / (n as f32 * 3.0),
            };
            let k = key(&ancestor);
            if !scores.contains_key(&k) {
                let s = start(&ancestor);
                scores.insert(k, (ancestor.clone(), s));
            }
            scores.get_mut(&k).unwrap().1 += share;
            at = parent(&ancestor);
            level += 1;
        }
    }
    let top = scores
        .values()
        .map(|(node, score)| (node.clone(), score * (1.0 - link_density(node, &skip))))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let (top, best) = top;
    // A page of links, or of a few words, has nothing to read on its own.
    if best < WORTH || link_density(&top, &skip) > 0.5 || text_and_links(&top, &skip).0 < LEAST {
        return None;
    }

    // Those beside it that score well enough, or read like paragraphs, come too.
    let threshold = (best * 0.2).max(10.0);
    let roots = match parent(&top) {
        Some(p) if name(&p).is_some_and(|t| t != "html") => children(&p)
            .into_iter()
            .filter(|s| {
                if Rc::ptr_eq(s, &top) {
                    return true;
                }
                if skip.contains(&key(s)) || name(s).is_none() {
                    return false;
                }
                let score = scores.get(&key(s)).map(|(_, v)| *v * (1.0 - link_density(s, &skip)));
                if score.is_some_and(|v| v >= threshold) {
                    return true;
                }
                if name(s) == Some("p") {
                    let (text, linked, _) = text_and_links(s, &skip);
                    let density = if text == 0 { 1.0 } else { linked as f32 / text as f32 };
                    return (text > 80 && density < 0.25) || (text > 0 && density == 0.0 && crate::text_of(s).contains(". "));
                }
                false
            })
            .collect(),
        _ => vec![top.clone()],
    };

    // Inside, boxes that are mostly links, pictures or fields, or named as furniture, go.
    let mut dropped = skip;
    for root in &roots {
        let mut stack = children(root);
        while let Some(node) = stack.pop() {
            if dropped.contains(&key(&node)) {
                continue;
            }
            if let Some(tag) = name(&node)
                && matches!(tag, "table" | "ul" | "ol" | "div" | "section" | "fieldset" | "aside" | "dl")
                && clutter(&node, tag, &dropped)
            {
                dropped.insert(key(&node));
                continue;
            }
            stack.extend(children(&node));
        }
    }
    Some(Extract { roots, dropped })
}

/// Whether a list, table or box in an article is clutter, as reader view judges it.
fn clutter(node: &Handle, tag: &str, skip: &HashSet<*const Node>) -> bool {
    let weight = weight(node);
    if weight < 0.0 {
        return true;
    }
    let (text, linked, commas) = text_and_links(node, skip);
    if commas >= 10 {
        return false;
    }
    let density = if text == 0 { 0.0 } else { linked as f32 / text as f32 };
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut stack = children(node);
    while let Some(n) = stack.pop() {
        if skip.contains(&key(&n)) {
            continue;
        }
        if let Some(t) = name(&n) {
            *counts.entry(match t {
                "p" => "p",
                "img" => "img",
                "li" => "li",
                "input" => "input",
                "pre" => "pre",
                "table" => "table",
                _ => "",
            })
            .or_default() += 1;
        }
        stack.extend(children(&n));
    }
    let count = |t| counts.get(t).copied().unwrap_or(0);
    let (p, img, li, input) = (count("p"), count("img"), count("li"), count("input"));
    // Code and data tables are never clutter.
    if count("pre") > 0 || (tag == "table" && count("table") == 0 && density < 0.5 && text > 0) {
        return false;
    }
    let list = matches!(tag, "ul" | "ol" | "dl");
    (img > 1 && (p as f32) / (img as f32) < 0.5)
        || (!list && li > p + 10)
        || input > p / 3 + 1
        || (text < 25 && (img == 0 || img > 2) && !list)
        || (weight < 25.0 && density > 0.2 + if list { 0.3 } else { 0.0 })
        || (weight >= 25.0 && density > 0.5)
}
