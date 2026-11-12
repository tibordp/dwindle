//! Bytes to text, in the character set the server or the page names: UTF-8 (and UTF-16 with a
//! byte order mark), or the Western single-byte ones. Anything else is taken as UTF-8.

/// The characters windows-1252 has at 0x80 to 0x9f, where Latin-1 has control characters.
const W1252: [u16; 32] = [
    0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c,
    0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178,
];

/// `bytes` as text: by a byte order mark, else the charset `content_type` names, else one a
/// `<meta>` near the start names.
pub fn decode(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some(rest) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        return utf8(rest);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xff\xfe") {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xfe\xff") {
        return utf16(rest, u16::from_be_bytes);
    }
    let named = content_type.and_then(from_content_type).or_else(|| from_meta(bytes));
    match named.as_deref() {
        Some("iso-8859-1" | "latin1" | "l1" | "windows-1252" | "cp1252" | "us-ascii" | "ascii" | "iso-8859-15" | "latin-1") => western(bytes),
        _ => utf8(bytes),
    }
}

fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
}

fn western(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9f => char::from_u32(W1252[(b - 0x80) as usize] as u32).unwrap_or('\u{fffd}'),
            _ => b as char,
        })
        .collect()
}

fn from_content_type(content_type: &str) -> Option<String> {
    content_type.split(';').find_map(|p| {
        let (key, value) = p.split_once('=')?;
        key.trim().eq_ignore_ascii_case("charset").then(|| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
    })
}

/// A charset named in a `<meta>` in the first kilobyte, as `charset=` in it.
fn from_meta(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
    let mut rest = head.as_str();
    while let Some(at) = rest.find("<meta") {
        let tag = &rest[at..];
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        if let Some(c) = tag.find("charset") {
            let value = tag[c + "charset".len()..].trim_start().strip_prefix('=')?.trim_start();
            let value = value.trim_start_matches(['"', '\'']);
            let end = value.find(|c: char| c == '"' || c == '\'' || c == ';' || c == '/' || c.is_whitespace()).unwrap_or(value.len());
            return Some(value[..end].to_owned()).filter(|v| !v.is_empty());
        }
        rest = &rest[at + 5..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_then_the_page_say_what_it_is() {
        assert_eq!(decode(b"caf\xe9", Some("text/html; charset=ISO-8859-1")), "café");
        assert_eq!(decode(b"\x93quoted\x94", Some("text/html; charset=windows-1252")), "“quoted”");
        assert_eq!(decode("café".as_bytes(), Some("text/html")), "café");
        assert_eq!(decode(b"<meta charset=\"windows-1252\"><p>caf\xe9", None), "<meta charset=\"windows-1252\"><p>café");
        assert_eq!(decode(b"<meta http-equiv=Content-Type content='text/html; charset=iso-8859-1'>\xe9", None).chars().last(), Some('é'));
        assert_eq!(decode(b"\xef\xbb\xbfhi", Some("text/html; charset=iso-8859-1")), "hi");
        assert_eq!(decode(b"\xff\xfeh\0i\0", None), "hi");
        assert_eq!(decode(b"c\xff", None), "c\u{fffd}");
    }
}
