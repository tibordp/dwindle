//! The third-party licences: THIRD-PARTY.md, which build.rs gzips into the main build, read
//! back as each licence, the crates under it, and its text.

use std::io::Read;
use std::sync::LazyLock;

/// One licence's text and the crates under it.
pub struct Notice {
    pub name: String,
    /// Each as `name version`.
    pub crates: Vec<String>,
    /// Paragraphs as one line each: the files are wrapped narrower than the screen.
    pub text: String,
}

static GZIPPED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/third-party.md.gz"));

/// Read the first time they're asked for.
pub fn notices() -> &'static [Notice] {
    static NOTICES: LazyLock<Vec<Notice>> = LazyLock::new(|| {
        let mut text = String::new();
        match flate2::read::GzDecoder::new(GZIPPED).read_to_string(&mut text) {
            Ok(_) => parse(&text),
            Err(_) => Vec::new(),
        }
    });
    &NOTICES
}

/// THIRD-PARTY.md, as about.hbs writes it: a heading for each licence, the crates under it as
/// a list after "Used by:", and the text between fences, which can have headings of its own.
fn parse(md: &str) -> Vec<Notice> {
    let mut notices: Vec<Notice> = Vec::new();
    let (mut fenced, mut body) = (false, String::new());
    for line in md.lines() {
        if line.starts_with("```") {
            if fenced && let Some(last) = notices.last_mut() {
                last.text = reflow(&std::mem::take(&mut body));
            }
            fenced = !fenced;
        } else if fenced {
            body.push_str(line);
            body.push('\n');
        } else if let Some(name) = line.strip_prefix("## ") {
            notices.push(Notice { name: name.trim().to_owned(), crates: Vec::new(), text: String::new() });
        } else if let (Some(one), Some(last)) = (line.strip_prefix("- "), notices.last_mut()) {
            last.crates.push(one.to_owned());
        }
    }
    notices
}

/// Lines joined into paragraphs, which are kept apart by a blank line.
fn reflow(text: &str) -> String {
    text.split("\n\n")
        .map(|p| p.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_licence_is_read_back_with_its_crates_and_text() {
        let notices = notices();
        assert!(notices.len() > 10, "{} notices", notices.len());
        assert!(notices.iter().all(|n| !n.crates.is_empty() && !n.text.is_empty()), "an empty notice");
        let mit = notices.iter().find(|n| n.name == "MIT License").expect("MIT is among them");
        assert!(mit.text.contains("Permission is hereby granted"), "{}", mit.text);
        assert!(!mit.text.contains("```"));
    }

    #[test]
    fn hard_wrapped_lines_become_paragraphs() {
        assert_eq!(reflow("one\ntwo\n\n  three\n"), "one two\n\nthree");
    }
}
