//! The part of CSS that decides whether elements show: rules that set `display` or
//! `visibility`, their selectors, and the media queries around them, for a narrow, monochrome,
//! touch screen. Rules for elements that only show on hover, focus or with a box ticked
//! (anything with a pseudo-class) are left out, so those elements stay as the rest of the sheet
//! has them.

use std::collections::{HashMap, HashSet};

use markup5ever_rcdom::{Handle, Node, NodeData};

use crate::{attr, children, name, parent};

/// The width and height a page is laid out for, in CSS pixels: the panel at two device pixels
/// to one, as a phone has it.
const VIEWPORT: (f32, f32) = (536.0, 724.0);
const EM: f32 = 16.0;

#[derive(Clone, Debug)]
pub struct Rule {
    /// Compounds from the right, each with how it joins the one to its left.
    selector: Vec<(Compound, Combinator)>,
    specificity: (u16, u16, u16),
    order: usize,
    /// `visibility`, rather than `display`.
    visibility: bool,
    hide: bool,
    important: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    /// The rightmost: nothing to its right.
    None,
    Descendant,
    Child,
    Next,
    Later,
}

#[derive(Clone, Debug, Default)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrTest>,
}

#[derive(Clone, Debug)]
struct AttrTest {
    name: String,
    op: Option<(char, String)>,
    case_insensitive: bool,
}

/// Rules in `css`, appended to `rules`, numbered on from `order`.
pub fn parse(css: &str, rules: &mut Vec<Rule>, order: &mut usize) {
    let css = strip_comments(css);
    parse_block(&css, rules, order);
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        rest = match rest[at + 2..].find("*/") {
            Some(end) => &rest[at + 2 + end + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Where the block that starts at `open` (a `{`) ends, past its `}`.
fn block_end(s: &str, open: usize) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 0;
    let mut quote = None;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(_) if c == b'\\' => i += 1,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'\\' => i += 1,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    s.len()
}

/// The next `{` or `;` outside quotes and brackets, from `from`.
fn next_stop(s: &str, from: usize) -> Option<(usize, u8)> {
    let bytes = s.as_bytes();
    let mut quote = None;
    let mut paren = 0;
    let mut i = from;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(_) if c == b'\\' => i += 1,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'\\' => i += 1,
                b'(' | b'[' => paren += 1,
                b')' | b']' => paren -= 1,
                b'{' | b';' if paren <= 0 => return Some((i, c)),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn parse_block(css: &str, rules: &mut Vec<Rule>, order: &mut usize) {
    let mut at = 0;
    while let Some((stop, c)) = next_stop(css, at) {
        let prelude = css[at..stop].trim();
        if c == b';' {
            // `@import` and the like, or stray text.
            at = stop + 1;
            continue;
        }
        let end = block_end(css, stop);
        let inner = &css[stop + 1..end.saturating_sub(1).max(stop + 1)];
        if let Some(at_rule) = prelude.strip_prefix('@') {
            let (keyword, rest) = at_rule.split_once(|c: char| c.is_whitespace() || c == '(').map_or((at_rule, ""), |(k, _)| (k, &at_rule[k.len()..]));
            match keyword.to_ascii_lowercase().as_str() {
                "media" if media_matches(rest) => parse_block(inner, rules, order),
                "supports" | "layer" | "document" | "-moz-document" | "scope" => parse_block(inner, rules, order),
                _ => {}
            }
        } else {
            let says = [(false, display(inner, "display")), (true, display(inner, "visibility"))];
            if says.iter().any(|(_, d)| d.is_some()) {
                for selector in split_top(prelude, ',') {
                    if let Some((selector, specificity)) = parse_selector(selector.trim()) {
                        for (visibility, d) in says {
                            if let Some((hide, important)) = d {
                                rules.push(Rule { selector: selector.clone(), specificity, order: *order, visibility, hide, important });
                            }
                        }
                    }
                }
                *order += 1;
            }
        }
        at = end;
    }
}

/// Whether declarations hide or show by `property` (`display: none`, `visibility: hidden`),
/// if they set it, and whether that's `!important`.
fn display(declarations: &str, property: &str) -> Option<(bool, bool)> {
    let mut found = None;
    for declaration in split_top(declarations, ';') {
        let Some((name, value)) = declaration.split_once(':') else { continue };
        if !name.trim().eq_ignore_ascii_case(property) {
            continue;
        }
        let value = value.trim().to_ascii_lowercase();
        let (value, important) = match value.strip_suffix("!important") {
            Some(v) => (v.trim().to_owned(), true),
            None => (value, false),
        };
        // A nested rule's `{` would have been in the way: not a plain declaration.
        if value.contains('{') {
            continue;
        }
        found = Some((value == "none" || value == "hidden" || value == "collapse", important));
    }
    found
}

/// `s` split at `sep` where it's not inside brackets or quotes.
fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None, 0);
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '\\' => escaped = true,
                '"' | '\'' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                c if c == sep && depth == 0 => {
                    parts.push(&s[start..i]);
                    start = i + c.len_utf8();
                }
                _ => {}
            },
        }
    }
    parts.push(&s[start..]);
    parts
}

fn ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

/// An identifier from the start of `s`, escapes undone, and the rest of `s`.
fn ident(s: &str) -> (String, &str) {
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    while let Some(&(i, c)) = chars.peek() {
        if c == '\\' {
            chars.next();
            let mut hex = String::new();
            while let Some(&(_, h)) = chars.peek() {
                if h.is_ascii_hexdigit() && hex.len() < 6 {
                    hex.push(h);
                    chars.next();
                } else {
                    break;
                }
            }
            if hex.is_empty() {
                if let Some((_, e)) = chars.next() {
                    out.push(e);
                }
            } else {
                out.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
                if chars.peek().is_some_and(|&(_, c)| c == ' ') {
                    chars.next();
                }
            }
        } else if ident_char(c) {
            out.push(c);
            chars.next();
        } else {
            return (out, &s[i..]);
        }
    }
    (out, "")
}

/// A selector this can match, from the right, and its specificity; none for selectors with
/// pseudo-classes or anything else this doesn't follow.
fn parse_selector(s: &str) -> Option<(Vec<(Compound, Combinator)>, (u16, u16, u16))> {
    let mut compounds: Vec<(Compound, Combinator)> = Vec::new();
    let mut rest = s.trim();
    let mut combinator = Combinator::None;
    let mut spec = (0, 0, 0);
    if rest.is_empty() {
        return None;
    }
    loop {
        let mut compound = Compound::default();
        let mut any = false;
        loop {
            let c = rest.chars().next();
            match c {
                Some('*') => {
                    rest = &rest[1..];
                    any = true;
                }
                Some('#') => {
                    let (id, r) = ident(&rest[1..]);
                    if id.is_empty() {
                        return None;
                    }
                    compound.id = Some(id);
                    spec.0 += 1;
                    rest = r;
                    any = true;
                }
                Some('.') => {
                    let (class, r) = ident(&rest[1..]);
                    if class.is_empty() {
                        return None;
                    }
                    compound.classes.push(class);
                    spec.1 += 1;
                    rest = r;
                    any = true;
                }
                Some('[') => {
                    let end = rest.find(']')?;
                    compound.attrs.push(parse_attr(&rest[1..end])?);
                    spec.1 += 1;
                    rest = &rest[end + 1..];
                    any = true;
                }
                Some(c) if ident_char(c) || c == '\\' => {
                    let (tag, r) = ident(rest);
                    compound.tag = Some(tag.to_ascii_lowercase());
                    spec.2 += 1;
                    rest = r;
                    any = true;
                }
                _ => break,
            }
        }
        if !any {
            return None;
        }
        compounds.push((compound, combinator));
        let trimmed = rest.trim_start();
        let spaced = trimmed.len() != rest.len();
        rest = trimmed;
        combinator = match rest.chars().next() {
            None => break,
            Some('>') => Combinator::Child,
            Some('+') => Combinator::Next,
            Some('~') => Combinator::Later,
            Some(_) if spaced => Combinator::Descendant,
            // A pseudo-class, or something else this doesn't follow.
            Some(_) => return None,
        };
        if combinator != Combinator::Descendant {
            rest = rest[1..].trim_start();
        }
    }
    // Each holds how it joins the one to its left; matching goes from the right.
    compounds.reverse();
    Some((compounds, spec))
}

fn parse_attr(s: &str) -> Option<AttrTest> {
    let s = s.trim();
    let (name, rest) = ident(s);
    if name.is_empty() {
        return None;
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Some(AttrTest { name: name.to_ascii_lowercase(), op: None, case_insensitive: false });
    }
    let (op, rest) = match rest.as_bytes() {
        [b'=', ..] => ('=', &rest[1..]),
        [o @ (b'~' | b'|' | b'^' | b'$' | b'*'), b'=', ..] => (*o as char, &rest[2..]),
        _ => return None,
    };
    let rest = rest.trim();
    let (value, flags) = match rest.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let end = rest[1..].find(q)? + 1;
            (rest[1..end].to_owned(), rest[end + 1..].trim())
        }
        _ => {
            let (v, r) = ident(rest);
            (v, r.trim())
        }
    };
    Some(AttrTest { name: name.to_ascii_lowercase(), op: Some((op, value)), case_insensitive: flags.eq_ignore_ascii_case("i") })
}

/// Whether a media query list holds for this screen.
pub fn media_matches(query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    split_top(query, ',').iter().any(|q| query_matches(q.trim()))
}

fn query_matches(q: &str) -> bool {
    let lower = q.to_ascii_lowercase();
    let (negated, rest) = match lower.strip_prefix("not ") {
        Some(r) => (true, r.trim().to_owned()),
        None => (false, lower.strip_prefix("only ").unwrap_or(&lower).trim().to_owned()),
    };
    let held = split_and(&rest).iter().all(|part| {
        let part = part.trim();
        match part {
            "screen" | "all" => true,
            "print" | "speech" | "tty" | "tv" | "projection" | "handheld" | "braille" | "embossed" | "aural" => false,
            p if p.starts_with('(') && p.ends_with(')') => feature(&p[1..p.len() - 1]),
            _ => false,
        }
    });
    held != negated
}

/// A query's parts, at ` and `s outside brackets.
fn split_and(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut current = String::new();
    let words: Vec<&str> = s.split_whitespace().collect();
    for w in words {
        if depth == 0 && w == "and" {
            parts.push(std::mem::take(&mut current));
            continue;
        }
        depth += w.matches('(').count() as i32 - w.matches(')').count() as i32;
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(w);
    }
    parts.push(current);
    parts.retain(|p| !p.is_empty());
    parts
}

fn length(v: &str) -> Option<f32> {
    let v = v.trim();
    let (number, unit) = v.find(|c: char| c.is_ascii_alphabetic()).map_or((v, ""), |i| v.split_at(i));
    let n: f32 = number.trim().parse().ok()?;
    Some(match unit {
        "px" | "" => n,
        "em" | "rem" => n * EM,
        _ => return None,
    })
}

/// One media feature, without its brackets.
fn feature(f: &str) -> bool {
    let compare = |size: f32, op: &str, n: f32| match op {
        ">=" => size >= n,
        "<=" => size <= n,
        ">" => size > n,
        "<" => size < n,
        "=" => (size - n).abs() < 0.5,
        _ => false,
    };
    // Range syntax: `width >= 600px`, `400px < width`.
    for op in [">=", "<=", ">", "<", "="] {
        if let Some((left, right)) = f.split_once(op)
            && !left.contains(':')
        {
            let (left, right) = (left.trim(), right.trim());
            let size = |name: &str| match name {
                "width" => Some(VIEWPORT.0),
                "height" => Some(VIEWPORT.1),
                _ => None,
            };
            return match (size(left), size(right)) {
                (Some(s), _) => length(right).is_some_and(|n| compare(s, op, n)),
                (_, Some(s)) => {
                    let flipped = match op {
                        ">=" => "<=",
                        "<=" => ">=",
                        ">" => "<",
                        "<" => ">",
                        o => o,
                    };
                    length(left).is_some_and(|n| compare(s, flipped, n))
                }
                _ => false,
            };
        }
    }
    let (name, value) = match f.split_once(':') {
        Some((n, v)) => (n.trim(), Some(v.trim())),
        None => (f.trim(), None),
    };
    let px = || value.and_then(length);
    match (name, value) {
        ("min-width", _) => px().is_some_and(|n| VIEWPORT.0 >= n),
        ("max-width", _) => px().is_some_and(|n| VIEWPORT.0 <= n),
        ("width", Some(_)) => px().is_some_and(|n| (VIEWPORT.0 - n).abs() < 0.5),
        ("min-height", _) => px().is_some_and(|n| VIEWPORT.1 >= n),
        ("max-height", _) => px().is_some_and(|n| VIEWPORT.1 <= n),
        ("orientation", Some(o)) => o == "portrait",
        ("prefers-color-scheme", Some(s)) => s == "light",
        ("prefers-reduced-motion", Some(s)) => s == "reduce",
        ("hover" | "any-hover", Some(s)) => s == "none",
        ("pointer" | "any-pointer", Some(s)) => s == "coarse",
        ("monochrome", _) => true,
        ("color", None) => false,
        ("grid", Some(v)) => v == "0",
        ("width" | "height" | "hover" | "pointer", None) => true,
        _ => false,
    }
}

/// Elements the rules hide, with their descendants: by their addresses in memory.
pub fn hidden(root: &Handle, rules: &[Rule]) -> HashSet<*const Node> {
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_class: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_tag: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut any = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        let (right, _) = &rule.selector[0];
        if let Some(id) = &right.id {
            by_id.entry(id).or_default().push(i);
        } else if let Some(class) = right.classes.first() {
            by_class.entry(class).or_default().push(i);
        } else if let Some(tag) = &right.tag {
            by_tag.entry(tag).or_default().push(i);
        } else {
            any.push(i);
        }
    }
    let mut out = HashSet::new();
    let mut stack = vec![root.clone()];
    let mut candidates: Vec<usize> = Vec::new();
    while let Some(node) = stack.pop() {
        if let Some(tag) = name(&node) {
            candidates.clear();
            if let Some(id) = attr(&node, "id") {
                candidates.extend(by_id.get(id.as_str()).into_iter().flatten());
            }
            if let Some(class) = attr(&node, "class") {
                for c in class.split_ascii_whitespace() {
                    candidates.extend(by_class.get(c).into_iter().flatten());
                }
            }
            candidates.extend(by_tag.get(tag).into_iter().flatten());
            candidates.extend(&any);
            // Display and visibility each by the rule that wins for it.
            let mut best: [Option<&Rule>; 2] = [None, None];
            for &i in &candidates {
                let rule: &Rule = &rules[i];
                let slot = &mut best[rule.visibility as usize];
                let beats = slot.is_none_or(|b| (rule.important, rule.specificity, rule.order) > (b.important, b.specificity, b.order));
                if beats && matches(&rule.selector, 0, &node) {
                    *slot = Some(rule);
                }
            }
            let style = attr(&node, "style");
            let hides = |slot: usize, property: &str| match (best[slot], style.as_deref().and_then(|s| display(s, property))) {
                (Some(rule), _) if rule.important => rule.hide,
                (_, Some((hide, _))) => hide,
                (Some(rule), None) => rule.hide,
                (None, None) => false,
            };
            if hides(0, "display") || hides(1, "visibility") {
                out.insert(std::rc::Rc::as_ptr(&node));
                continue;
            }
        }
        stack.extend(children(&node));
    }
    out
}

fn compound_matches(c: &Compound, node: &Handle) -> bool {
    let Some(tag) = name(node) else { return false };
    if c.tag.as_deref().is_some_and(|t| t != tag) {
        return false;
    }
    if let Some(id) = &c.id
        && attr(node, "id").as_deref() != Some(id.as_str())
    {
        return false;
    }
    if !c.classes.is_empty() {
        let Some(class) = attr(node, "class") else { return false };
        if !c.classes.iter().all(|c| class.split_ascii_whitespace().any(|have| have == c)) {
            return false;
        }
    }
    c.attrs.iter().all(|a| {
        let Some(value) = attr(node, &a.name) else { return false };
        let Some((op, want)) = &a.op else { return true };
        let (value, want) = if a.case_insensitive { (value.to_lowercase(), want.to_lowercase()) } else { (value, want.clone()) };
        match op {
            '=' => value == want,
            '~' => value.split_ascii_whitespace().any(|v| v == want),
            '|' => value == want || value.starts_with(&format!("{want}-")),
            '^' => !want.is_empty() && value.starts_with(&want),
            '$' => !want.is_empty() && value.ends_with(&want),
            '*' => !want.is_empty() && value.contains(&want),
            _ => false,
        }
    })
}

fn element_siblings_before(node: &Handle) -> Vec<Handle> {
    let Some(p) = parent(node) else { return Vec::new() };
    let siblings = children(&p);
    let at = siblings.iter().position(|s| std::rc::Rc::ptr_eq(s, node)).unwrap_or(0);
    siblings[..at].iter().rev().filter(|s| matches!(s.data, NodeData::Element { .. })).cloned().collect()
}

/// Whether compounds `i` on of `selector` match `node`.
fn matches(selector: &[(Compound, Combinator)], i: usize, node: &Handle) -> bool {
    let (compound, join) = &selector[i];
    if !compound_matches(compound, node) {
        return false;
    }
    if i + 1 == selector.len() {
        return true;
    }
    match join {
        Combinator::Child => parent(node).is_some_and(|p| matches(selector, i + 1, &p)),
        Combinator::Descendant => {
            let mut at = parent(node);
            while let Some(p) = at {
                if matches(selector, i + 1, &p) {
                    return true;
                }
                at = parent(&p);
            }
            false
        }
        Combinator::Next => element_siblings_before(node).first().is_some_and(|s| matches(selector, i + 1, s)),
        Combinator::Later => element_siblings_before(node).iter().any(|s| matches(selector, i + 1, s)),
        Combinator::None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(css: &str) -> Vec<Rule> {
        let mut out = Vec::new();
        parse(css, &mut out, &mut 0);
        out
    }

    #[test]
    fn only_rules_that_set_display_are_kept() {
        let r = rules("/* x */ p { color: red } .a, #b > .c { display: none } @media print { .d { display: none } } @media (max-width: 720px) { .e { display:none !important } } .f:hover { display: none } @font-face { src: x }");
        let shape: Vec<(usize, bool, bool)> = r.iter().map(|r| (r.selector.len(), r.hide, r.important)).collect();
        assert_eq!(shape, [(1, true, false), (2, true, false), (1, true, true)]);
        assert_eq!(r[1].selector[0].0.classes, ["c"]);
        assert_eq!(r[1].selector[0].1, Combinator::Child);
        assert_eq!(r[1].selector[1].0.id.as_deref(), Some("b"));
        assert_eq!(r[1].selector[1].1, Combinator::None);
    }

    #[test]
    fn media_for_a_narrow_monochrome_touch_screen() {
        assert!(media_matches("screen and (max-width: 720px)"));
        assert!(!media_matches("(min-width: 1000px)"));
        assert!(media_matches("print, (min-width: 30em)"));
        assert!(!media_matches("print"));
        assert!(media_matches("not print"));
        assert!(media_matches("(width < 600px)"));
        assert!(!media_matches("(600px <= width)"));
        assert!(!media_matches("(hover: hover)"));
        assert!(!media_matches("(prefers-color-scheme: dark)"));
    }

    #[test]
    fn escapes_and_attributes_are_read() {
        let r = rules(r#".md\:hidden, a[href^="http" i] { display: none }"#);
        assert_eq!(r[0].selector[0].0.classes, ["md:hidden"]);
        let a = &r[1].selector[0].0.attrs[0];
        assert!(a.case_insensitive && a.op == Some(('^', "http".to_owned())));
    }
}
