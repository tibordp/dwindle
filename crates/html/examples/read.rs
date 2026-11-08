//! Prints a page as the reader sees it: `cargo run -p dwindle-html --example read FILE URL [whole]`.

use dwindle_html::{Block, Kind, Options, read};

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
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let html = std::fs::read(&args[1]).unwrap();
    let url = url::Url::parse(&args[2]).unwrap();
    let start = std::time::Instant::now();
    let doc = read(&String::from_utf8_lossy(&html), &url, Options { whole_page: args.get(3).is_some() });
    eprintln!("read in {:?}: {} blocks, {} links, partial {}", start.elapsed(), doc.blocks.len(), doc.links.len(), doc.partial);
    println!("TITLE: {}", doc.title);
    show(&doc.blocks, "", &doc.links);
}
