//! Prints a page as the reader sees it, and the style sheets it asks for:
//! `cargo run -p dwindle-html --example read FILE URL [whole] [SHEET…]`.

use dwindle_html::{Block, Kind, Options, decode, read, stylesheets};

fn show(blocks: &[Block], indent: &str, links: &[url::Url]) {
    for b in blocks {
        match b {
            Block::Text { kind, inlines } => {
                let mark = match kind {
                    Kind::Heading(n) => "#".repeat(*n as usize) + " ",
                    Kind::Preformatted => "| ".to_owned(),
                    Kind::Paragraph => String::new(),
                };
                let text: String = inlines.iter().map(|i| match i.link {
                    Some(l) if links[l].as_str().len() < 60 => format!("[{}]<{}>", i.text, links[l]),
                    Some(_) => format!("[{}]", i.text),
                    None => i.text.clone(),
                }).collect();
                println!("{indent}{mark}{}", text.replace('\n', &format!("\n{indent}")));
            }
            Block::List { ordered, start, items } => {
                for (n, item) in items.iter().enumerate() {
                    let bullet = if *ordered { format!("{}. ", *start + n as i64) } else { "• ".to_owned() };
                    println!("{indent}{bullet}");
                    show(item, &format!("{indent}   "), links);
                }
            }
            Block::Quote(inner) => show(inner, &format!("{indent}> "), links),
            Block::Rule => println!("{indent}---"),
            Block::Image { image, alt, .. } => println!("{indent}[image {image}: {alt}]"),
            Block::Field { form, field } => println!("{indent}[field {form}.{field}]"),
            Block::Anchor(name) => println!("{indent}#{name}"),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let html = decode(&std::fs::read(&args[1]).unwrap(), None);
    let url = url::Url::parse(&args[2]).unwrap();
    for sheet in stylesheets(&html, &url) {
        eprintln!("sheet: {sheet}");
    }
    let whole = args.get(3).is_some_and(|a| a == "whole");
    let sheets: Vec<String> = args.iter().skip(3).filter(|a| *a != "whole").map(|p| std::fs::read_to_string(p).unwrap()).collect();
    let start = std::time::Instant::now();
    let doc = read(&html, &url, &sheets, Options { whole_page: whole });
    eprintln!("read in {:?}: {} blocks, {} links, {} images, {} forms, article {} partial {}", start.elapsed(), doc.blocks.len(), doc.links.len(), doc.images.len(), doc.forms.len(), doc.has_article, doc.partial);
    println!("TITLE: {}", doc.title);
    show(&doc.blocks, "", &doc.links);
}
