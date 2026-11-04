//! IPP's encoding (RFC 8010), as much as a printer needs: reading what's asked, in which
//! nothing is taken on trust, and writing answers.

/// Tags that start a group of attributes.
pub const GROUP_OPERATION: u8 = 0x01;
pub const GROUP_JOB: u8 = 0x02;
const GROUP_END: u8 = 0x03;
pub const GROUP_PRINTER: u8 = 0x04;

const TAG_INTEGER: u8 = 0x21;
const TAG_BOOLEAN: u8 = 0x22;
const TAG_ENUM: u8 = 0x23;
const TAG_RESOLUTION: u8 = 0x32;
const TAG_RANGE: u8 = 0x33;
const TAG_COLLECTION: u8 = 0x34;
const TAG_COLLECTION_END: u8 = 0x37;
const TAG_TEXT: u8 = 0x41;
const TAG_NAME: u8 = 0x42;
const TAG_KEYWORD: u8 = 0x44;
const TAG_URI: u8 = 0x45;
const TAG_URI_SCHEME: u8 = 0x46;
const TAG_CHARSET: u8 = 0x47;
const TAG_LANGUAGE: u8 = 0x48;
const TAG_MIME: u8 = 0x49;
const TAG_MEMBER: u8 = 0x4a;

pub const OP_PRINT_JOB: u16 = 0x0002;
pub const OP_VALIDATE_JOB: u16 = 0x0004;
pub const OP_CANCEL_JOB: u16 = 0x0008;
pub const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
pub const OP_GET_JOBS: u16 = 0x000a;
pub const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000b;

pub const STATUS_OK: u16 = 0x0000;
pub const STATUS_NOT_POSSIBLE: u16 = 0x0404;
pub const STATUS_NOT_FOUND: u16 = 0x0406;
pub const STATUS_FORMAT_NOT_SUPPORTED: u16 = 0x040a;
pub const STATUS_INTERNAL_ERROR: u16 = 0x0500;
pub const STATUS_NOT_SUPPORTED: u16 = 0x0501;
pub const STATUS_BUSY: u16 = 0x0507;

#[derive(Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub value: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub version: (u8, u8),
    pub operation: u16,
    pub id: u32,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// What's asked, and where the document after it starts.
    Done(Request, usize),
    /// It's so far fine, but there isn't all of it yet.
    NeedMore,
    Invalid,
}

impl Request {
    /// The first value of this attribute.
    pub fn value(&self, name: &str) -> Option<&[u8]> {
        self.attributes.iter().find(|a| a.name == name).map(|a| a.value.as_slice())
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        std::str::from_utf8(self.value(name)?).ok()
    }

    pub fn integer(&self, name: &str) -> Option<i32> {
        Some(i32::from_be_bytes(self.value(name)?.try_into().ok()?))
    }
}

/// Reads as much as there is of a request.
pub fn parse(bytes: &[u8]) -> Parsed {
    if bytes.len() < 8 {
        return Parsed::NeedMore;
    }
    let mut request = Request {
        version: (bytes[0], bytes[1]),
        operation: u16::from_be_bytes([bytes[2], bytes[3]]),
        id: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        attributes: Vec::new(),
    };
    let mut at = 8;
    let mut name = String::new();
    loop {
        let Some(&tag) = bytes.get(at) else { return Parsed::NeedMore };
        at += 1;
        if tag == GROUP_END {
            return Parsed::Done(request, at);
        }
        if tag < 0x10 {
            continue;
        }
        let Some(name_len) = length_at(bytes, at) else { return Parsed::NeedMore };
        at += 2;
        let Some(this_name) = bytes.get(at..at + name_len) else { return Parsed::NeedMore };
        at += name_len;
        let Some(value_len) = length_at(bytes, at) else { return Parsed::NeedMore };
        at += 2;
        let Some(value) = bytes.get(at..at + value_len) else { return Parsed::NeedMore };
        at += value_len;
        if name_len > 0 {
            match std::str::from_utf8(this_name) {
                Ok(n) => name = n.to_owned(),
                Err(_) => return Parsed::Invalid,
            }
        }
        // More of the same attribute, like the rest of a collection, isn't of interest,
        // and a name is what makes one to look at.
        if name_len > 0 && !matches!(tag, TAG_MEMBER | TAG_COLLECTION_END) {
            request.attributes.push(Attribute { name: name.clone(), value: value.to_vec() });
        }
    }
}

fn length_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes([*bytes.get(at)?, *bytes.get(at + 1)?])))
}

/// An answer being written.
pub struct Response(Vec<u8>);

impl Response {
    /// To a request of this version and id, in the language and character set everything's
    /// in, and in the version it came in as far as that's one this knows.
    pub fn new(status: u16, version: (u8, u8), request_id: u32) -> Response {
        let mut response = Response(Vec::with_capacity(4096));
        let (major, minor) = if version.0 >= 2 { (2, 0) } else { (1, 1) };
        response.0.extend_from_slice(&[major, minor]);
        response.0.extend_from_slice(&status.to_be_bytes());
        response.0.extend_from_slice(&request_id.to_be_bytes());
        response.group(GROUP_OPERATION);
        response.value(TAG_CHARSET, "attributes-charset", b"utf-8");
        response.value(TAG_LANGUAGE, "attributes-natural-language", b"en");
        response
    }

    pub fn group(&mut self, tag: u8) {
        self.0.push(tag);
    }

    fn value(&mut self, tag: u8, name: &str, value: &[u8]) {
        self.0.push(tag);
        self.0.extend_from_slice(&(name.len() as u16).to_be_bytes());
        self.0.extend_from_slice(name.as_bytes());
        self.0.extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.0.extend_from_slice(value);
    }

    /// Several values of one kind: the first has the name, the others go on from it.
    fn values<'a>(&mut self, tag: u8, name: &str, values: impl IntoIterator<Item = &'a [u8]>) {
        for (i, value) in values.into_iter().enumerate() {
            self.value(tag, if i == 0 { name } else { "" }, value);
        }
    }

    pub fn integer(&mut self, name: &str, value: i32) {
        self.value(TAG_INTEGER, name, &value.to_be_bytes());
    }

    pub fn integers(&mut self, name: &str, values: &[i32]) {
        let bytes: Vec<[u8; 4]> = values.iter().map(|v| v.to_be_bytes()).collect();
        self.values(TAG_INTEGER, name, bytes.iter().map(<[u8; 4]>::as_slice));
    }

    pub fn boolean(&mut self, name: &str, value: bool) {
        self.value(TAG_BOOLEAN, name, &[u8::from(value)]);
    }

    pub fn enumeration(&mut self, name: &str, value: i32) {
        self.value(TAG_ENUM, name, &value.to_be_bytes());
    }

    pub fn enumerations(&mut self, name: &str, values: &[i32]) {
        let bytes: Vec<[u8; 4]> = values.iter().map(|v| v.to_be_bytes()).collect();
        self.values(TAG_ENUM, name, bytes.iter().map(<[u8; 4]>::as_slice));
    }

    pub fn text(&mut self, name: &str, value: &str) {
        self.value(TAG_TEXT, name, value.as_bytes());
    }

    pub fn name(&mut self, name: &str, value: &str) {
        self.value(TAG_NAME, name, value.as_bytes());
    }

    pub fn keyword(&mut self, name: &str, value: &str) {
        self.value(TAG_KEYWORD, name, value.as_bytes());
    }

    pub fn keywords(&mut self, name: &str, values: &[&str]) {
        self.values(TAG_KEYWORD, name, values.iter().map(|v| v.as_bytes()));
    }

    pub fn uri(&mut self, name: &str, value: &str) {
        self.value(TAG_URI, name, value.as_bytes());
    }

    pub fn uri_scheme(&mut self, name: &str, value: &str) {
        self.value(TAG_URI_SCHEME, name, value.as_bytes());
    }

    pub fn charset(&mut self, name: &str, value: &str) {
        self.value(TAG_CHARSET, name, value.as_bytes());
    }

    pub fn language(&mut self, name: &str, value: &str) {
        self.value(TAG_LANGUAGE, name, value.as_bytes());
    }

    pub fn mimes(&mut self, name: &str, values: &[&str]) {
        self.values(TAG_MIME, name, values.iter().map(|v| v.as_bytes()));
    }

    pub fn mime(&mut self, name: &str, value: &str) {
        self.value(TAG_MIME, name, value.as_bytes());
    }

    /// Dots per inch, the same both ways.
    pub fn resolution(&mut self, name: &str, dpi: i32) {
        let mut value = Vec::with_capacity(9);
        value.extend_from_slice(&dpi.to_be_bytes());
        value.extend_from_slice(&dpi.to_be_bytes());
        value.push(3);
        self.value(TAG_RESOLUTION, name, &value);
    }

    pub fn range(&mut self, name: &str, low: i32, high: i32) {
        let mut value = Vec::with_capacity(8);
        value.extend_from_slice(&low.to_be_bytes());
        value.extend_from_slice(&high.to_be_bytes());
        self.value(TAG_RANGE, name, &value);
    }

    /// A collection's start: `name` for the first of them, "" for more of the same.
    pub fn collection(&mut self, name: &str, members: impl FnOnce(&mut Members)) {
        self.value(TAG_COLLECTION, name, b"");
        members(&mut Members(self));
        self.value(TAG_COLLECTION_END, "", b"");
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.group(GROUP_END);
        self.0
    }
}

/// What's in a collection.
pub struct Members<'a>(&'a mut Response);

impl Members<'_> {
    fn member(&mut self, name: &str) {
        self.0.value(TAG_MEMBER, "", name.as_bytes());
    }

    pub fn integer(&mut self, name: &str, value: i32) {
        self.member(name);
        self.0.value(TAG_INTEGER, "", &value.to_be_bytes());
    }

    pub fn keyword(&mut self, name: &str, value: &str) {
        self.member(name);
        self.0.value(TAG_KEYWORD, "", value.as_bytes());
    }

    pub fn collection(&mut self, name: &str, members: impl FnOnce(&mut Members)) {
        self.member(name);
        self.0.collection("", members);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a client would send, with these attributes and a document after them.
    pub(super) fn request(operation: u16, attributes: &[(u8, &str, &[u8])], document: &[u8]) -> Vec<u8> {
        let mut out = vec![2, 0];
        out.extend_from_slice(&operation.to_be_bytes());
        out.extend_from_slice(&7u32.to_be_bytes());
        out.push(GROUP_OPERATION);
        for (tag, name, value) in attributes {
            out.push(*tag);
            out.extend_from_slice(&(name.len() as u16).to_be_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(value.len() as u16).to_be_bytes());
            out.extend_from_slice(value);
        }
        out.push(GROUP_END);
        out.extend_from_slice(document);
        out
    }

    #[test]
    fn it_reads_what_is_asked_and_where_the_document_starts() {
        let bytes = request(OP_PRINT_JOB, &[(TAG_MIME, "document-format", b"image/urf"), (TAG_INTEGER, "job-id", &9i32.to_be_bytes())], b"DOC");
        let Parsed::Done(request, at) = parse(&bytes) else { panic!("not done") };
        assert_eq!((request.operation, request.id, request.version), (OP_PRINT_JOB, 7, (2, 0)));
        assert_eq!(request.text("document-format"), Some("image/urf"));
        assert_eq!(request.integer("job-id"), Some(9));
        assert_eq!(&bytes[at..], b"DOC");
    }

    #[test]
    fn however_short_it_is_it_wants_more() {
        let bytes = request(OP_PRINT_JOB, &[(TAG_MIME, "document-format", b"image/urf")], b"");
        for n in 0..bytes.len() {
            assert_eq!(parse(&bytes[..n]), Parsed::NeedMore, "{n} bytes");
        }
    }

    #[test]
    fn a_length_claiming_too_much_never_reads_past_the_end() {
        let mut bytes = vec![2, 0, 0, 2, 0, 0, 0, 1, GROUP_OPERATION, TAG_NAME, 0xff, 0xff, b'x'];
        assert_eq!(parse(&bytes), Parsed::NeedMore);
        bytes = vec![2, 0, 0, 2, 0, 0, 0, 1, GROUP_OPERATION, TAG_NAME, 0, 1, b'x', 0xff, 0xff];
        assert_eq!(parse(&bytes), Parsed::NeedMore);
    }

    #[test]
    fn nonsense_never_upsets_it() {
        let good = request(OP_PRINT_JOB, &[(TAG_MIME, "document-format", b"image/urf"), (TAG_KEYWORD, "requested-attributes", b"all")], b"");
        for at in 0..good.len() {
            for byte in [0, 3, 0x10, 0x34, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = byte;
                let _ = parse(&bad);
            }
        }
    }

    #[test]
    fn a_name_that_isnt_text_is_refused() {
        let bytes = vec![2, 0, 0, 2, 0, 0, 0, 1, GROUP_OPERATION, TAG_NAME, 0, 1, 0xff, 0, 0, GROUP_END];
        assert_eq!(parse(&bytes), Parsed::Invalid);
    }

    #[test]
    fn answers_are_what_they_should_be_and_read_back() {
        let mut r = Response::new(STATUS_OK, (2, 0), 7);
        r.group(GROUP_PRINTER);
        r.integer("queued-job-count", 0);
        r.keywords("sides-supported", &["one-sided", "two-sided"]);
        let bytes = r.finish();
        assert_eq!(bytes[..8], [2, 0, 0, 0, 0, 0, 0, 7]);
        let Parsed::Done(read, at) = parse(&bytes) else { panic!("not done") };
        assert_eq!(at, bytes.len());
        assert_eq!(read.integer("queued-job-count"), Some(0));
        assert_eq!(read.text("sides-supported"), Some("one-sided"));
        assert_eq!(read.text("attributes-charset"), Some("utf-8"));
    }

    #[test]
    fn a_collection_reads_as_one_attribute_of_that_name() {
        let mut r = Response::new(STATUS_OK, (2, 0), 1);
        r.collection("media-col-default", |c| {
            c.collection("media-size", |size| {
                size.integer("x-dimension", 9077);
                size.integer("y-dimension", 12260);
            });
            c.keyword("media-source", "main");
        });
        r.integer("after", 5);
        let bytes = r.finish();
        let Parsed::Done(read, _) = parse(&bytes) else { panic!("not done") };
        assert!(read.value("media-col-default").is_some());
        assert_eq!(read.integer("after"), Some(5));
        assert_eq!(read.integer("x-dimension"), None);
    }
}
