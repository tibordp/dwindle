//! A printer on the network: anything that can print to one can print to this, and what
//! it prints shows up on the screen. A computer finds it with mDNS and does all the work
//! of laying out pages, as driverless printing has it, sending them as grey rasters (IPP
//! Everywhere and AirPrint). Pages are kept on the user store, each job in a folder of its
//! own, and the [`APP`] shows them.
//!
//! It answers anyone on the network, as a home printer does, and it's a thing to turn off
//! in Settings if that's not wanted. So nothing a client sends is trusted: there are
//! limits on everything, here and in [`raster`], with PID 1 being on the other side of
//! them. It only hears anything while the system's awake, as Wi-Fi sleeps with it, and
//! a computer's print queue waits for it.

mod ipp;
mod raster;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwindle_ui::surface::Surface;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use self::ipp::{GROUP_JOB, GROUP_PRINTER, Parsed};
use self::raster::Kept;
use crate::changes::{self, Change};
use crate::net::mdns::{self, Service};
use crate::settings::{self, keys};
use crate::sys::clock;
use crate::{log, net, power, store, ui};

/// The app that shows what's printed.
pub const APP: &str = "paper";
/// Where on the user store.
const FOLDER: &str = "Printed";
const SPOOL_PREFIX: &str = ".spool-";
/// A page's file, as [`raster::Kept`] has it.
const PAGE_EXTENSION: &str = "page";
/// What a job called itself, in its folder.
const NAME_FILE: &str = "name.txt";

const PORT: u16 = 631;
const PATH: &str = "/ipp/print";
/// As much as is read of a request before its document.
const MOST_ATTRIBUTES: usize = 64 << 10;
/// As big as a job gets, compressed.
const MOST_JOB: u64 = 1 << 30;
const MOST_CONNECTIONS: usize = 8;
/// A connection doesn't get to linger or take forever, and neither does a job.
const CONNECTION_WITHIN: Duration = Duration::from_secs(15 * 60);
const JOB_WITHIN: Duration = Duration::from_secs(10 * 60);
const JOBS_REMEMBERED: usize = 8;

const DPI: i32 = 300;
/// Hundredths of a millimetre.
struct Size {
    keyword: &'static str,
    x: i32,
    y: i32,
}

/// The screen is the default, exactly: what lays itself out for the paper gets the most
/// of it, pixel for pixel.
const SIZES: [Size; 3] = [
    Size { keyword: "custom_kindle_90.77x122.6mm", x: 9077, y: 12260 },
    Size { keyword: "iso_a4_210x297mm", x: 21000, y: 29700 },
    Size { keyword: "na_letter_8.5x11in", x: 21590, y: 27940 },
];

/// Formats a client can send.
const URF: &str = "image/urf";
const PWG: &str = "image/pwg-raster";
const ANY_FORMAT: &str = "application/octet-stream";
const URF_SUPPORTED: [&str; 4] = ["V1.4", "W8", "RS300", "CP1"];

const OPERATIONS: [i32; 6] = [
    ipp::OP_PRINT_JOB as i32,
    ipp::OP_VALIDATE_JOB as i32,
    ipp::OP_CANCEL_JOB as i32,
    ipp::OP_GET_JOB_ATTRIBUTES as i32,
    ipp::OP_GET_JOBS as i32,
    ipp::OP_GET_PRINTER_ATTRIBUTES as i32,
];

const JOB_COMPLETED: i32 = 9;
const JOB_ABORTED: i32 = 8;
const PRINTER_IDLE: i32 = 3;
const PRINTER_PROCESSING: i32 = 4;

/// What it depends on, if it's to be there at all: it's called what the host's called.
pub fn state() -> Option<String> {
    settings::get(&keys::PRINT_ENABLED).then(net::hostname)
}

/// Is a printer called `hostname`, until this is dropped.
pub async fn serve(hostname: String) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).await?;
    let printer = Arc::new(Printer::new(hostname));
    let _advertised = mdns::advertise(printer.service());
    tokio::task::spawn_blocking(clean_spool).await.map_err(io::Error::other)?;
    log!("print: {} is a printer on port {PORT}", printer.name);
    let connections = Arc::new(Semaphore::new(MOST_CONNECTIONS));
    loop {
        let (stream, _) = listener.accept().await?;
        let Ok(slot) = connections.clone().try_acquire_owned() else { continue };
        let printer = printer.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let service = service_fn(move |request| {
                let printer = printer.clone();
                async move { Ok::<_, Infallible>(printer.handle(request).await) }
            });
            let connection = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service);
            let _ = tokio::time::timeout(CONNECTION_WITHIN, connection).await;
        });
    }
}

/// What a job that went away left behind.
fn clean_spool() {
    let Some(folder) = store::path().map(|root| root.join(FOLDER)) else { return };
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(SPOOL_PREFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[derive(Clone)]
struct Job {
    id: i32,
    name: String,
    state: i32,
}

struct Printer {
    name: String,
    uuid: String,
    jobs: Mutex<(i32, VecDeque<Job>)>,
    /// One at a time.
    printing: tokio::sync::Mutex<()>,
}

/// A name's hash, as a UUID: the same each time for the same name.
fn uuid_of(name: &str) -> String {
    let mut hash = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58du128;
    for byte in name.bytes() {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    let bytes = hash.to_be_bytes();
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", hex(0..4), hex(4..6), hex(6..8), hex(8..10), hex(10..16))
}

/// Where this printer was reached, going by what the client called it, as it wants that
/// back, or by its name if that's not something to repeat.
fn uri_for(host: Option<&str>, name: &str) -> String {
    let fine = |h: &&str| !h.is_empty() && h.len() <= 255 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b));
    match host.filter(fine) {
        Some(host) => format!("ipp://{host}{PATH}"),
        None => format!("ipp://{name}.local:{PORT}{PATH}"),
    }
}

impl Printer {
    fn new(name: String) -> Printer {
        let uuid = uuid_of(&name);
        Printer { name, uuid, jobs: Mutex::new((1, VecDeque::new())), printing: tokio::sync::Mutex::new(()) }
    }

    fn service(&self) -> Service {
        let txt = [
            "txtvers=1".to_owned(),
            "qtotal=1".to_owned(),
            format!("rp={}", &PATH[1..]),
            format!("ty={} (dwindle)", self.name),
            "product=(dwindle)".to_owned(),
            format!("pdl={URF},{PWG}"),
            format!("URF={}", URF_SUPPORTED.join(",")),
            "Color=F".to_owned(),
            "Duplex=F".to_owned(),
            "kind=document".to_owned(),
            "PaperMax=<legal-A4".to_owned(),
            "air=none".to_owned(),
            format!("UUID={}", self.uuid),
        ];
        Service { instance: self.name.clone(), kind: "_ipp._tcp", subtypes: &["_universal", "_print"], port: PORT, txt: txt.into() }
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, (i32, VecDeque<Job>)> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new_job_id(&self) -> i32 {
        let mut jobs = self.jobs();
        jobs.0 = jobs.0.wrapping_add(1).max(1);
        jobs.0
    }

    fn remember(&self, job: Job) {
        let mut jobs = self.jobs();
        jobs.1.push_back(job);
        if jobs.1.len() > JOBS_REMEMBERED {
            jobs.1.pop_front();
        }
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<Full<Bytes>> {
        if request.method() != Method::POST {
            return http(StatusCode::OK, "text/plain", format!("{} is a printer. Print to it.\n", self.name).into_bytes());
        }
        let host = request.headers().get(HOST).and_then(|h| h.to_str().ok()).map(str::to_owned);
        let mut body = request.into_body();
        let mut head = Vec::new();
        let (asked, document_at) = loop {
            match ipp::parse(&head) {
                Parsed::Done(asked, at) => break (asked, at),
                Parsed::Invalid => return http(StatusCode::BAD_REQUEST, "text/plain", Vec::new()),
                Parsed::NeedMore if head.len() >= MOST_ATTRIBUTES => return http(StatusCode::BAD_REQUEST, "text/plain", Vec::new()),
                Parsed::NeedMore => {}
            }
            match next_chunk(&mut body).await {
                Ok(Some(chunk)) => head.extend_from_slice(&chunk),
                _ => return http(StatusCode::BAD_REQUEST, "text/plain", Vec::new()),
            }
        };
        let uri = uri_for(host.as_deref(), &self.name);
        let answer = match asked.operation {
            ipp::OP_GET_PRINTER_ATTRIBUTES => self.printer_attributes(&asked, &uri),
            ipp::OP_VALIDATE_JOB => match format_problem(&asked) {
                Some(status) => ipp::Response::new(status, asked.version, asked.id).finish(),
                None => ipp::Response::new(ipp::STATUS_OK, asked.version, asked.id).finish(),
            },
            ipp::OP_PRINT_JOB => self.print_job(&asked, &uri, &head[document_at..], body).await,
            ipp::OP_GET_JOB_ATTRIBUTES => {
                let wanted = asked.integer("job-id");
                let job = self.jobs().1.iter().find(|j| Some(j.id) == wanted).cloned();
                match job {
                    Some(job) => {
                        let mut response = ipp::Response::new(ipp::STATUS_OK, asked.version, asked.id);
                        job_attributes(&mut response, &job, &uri);
                        response.finish()
                    }
                    None => ipp::Response::new(ipp::STATUS_NOT_FOUND, asked.version, asked.id).finish(),
                }
            }
            ipp::OP_GET_JOBS => {
                let mut response = ipp::Response::new(ipp::STATUS_OK, asked.version, asked.id);
                // Nothing's waiting: what's done is all there is.
                if asked.text("which-jobs") == Some("completed") {
                    for job in self.jobs().1.iter() {
                        job_attributes(&mut response, job, &uri);
                    }
                }
                response.finish()
            }
            // Everything's finished by the time anyone gets to ask.
            ipp::OP_CANCEL_JOB => {
                let known = self.jobs().1.iter().any(|j| Some(j.id) == asked.integer("job-id"));
                ipp::Response::new(if known { ipp::STATUS_NOT_POSSIBLE } else { ipp::STATUS_NOT_FOUND }, asked.version, asked.id).finish()
            }
            _ => ipp::Response::new(ipp::STATUS_NOT_SUPPORTED, asked.version, asked.id).finish(),
        };
        http(StatusCode::OK, "application/ipp", answer)
    }

    fn printer_attributes(&self, asked: &ipp::Request, uri: &str) -> Vec<u8> {
        let mut r = ipp::Response::new(ipp::STATUS_OK, asked.version, asked.id);
        r.group(GROUP_PRINTER);
        r.charset("charset-configured", "utf-8");
        r.charset("charset-supported", "utf-8");
        r.keyword("compression-supported", "none");
        r.integer("copies-default", 1);
        r.range("copies-supported", 1, 1);
        r.mime("document-format-default", URF);
        r.mimes("document-format-supported", &[URF, PWG, ANY_FORMAT]);
        r.language("generated-natural-language-supported", "en");
        r.keywords("ipp-features-supported", &["ipp-everywhere", "airprint-1.8"]);
        r.keywords("ipp-versions-supported", &["1.1", "2.0"]);
        r.keyword("job-creation-attributes-supported", "media");
        r.range("job-pages-per-set-supported", 1, 1);
        r.integers("landscape-orientation-requested-preferred", &[4]);
        r.keyword("media-default", SIZES[0].keyword);
        let keywords: Vec<&str> = SIZES.iter().map(|s| s.keyword).collect();
        r.keywords("media-ready", &keywords[..1]);
        r.keywords("media-supported", &keywords);
        for margin in ["bottom", "left", "right", "top"] {
            r.integer(&format!("media-{margin}-margin-supported"), 0);
        }
        media_collection(&mut r, "media-col-default", &SIZES[0]);
        media_collection(&mut r, "media-col-ready", &SIZES[0]);
        for (i, size) in SIZES.iter().enumerate() {
            media_collection(&mut r, if i == 0 { "media-col-database" } else { "" }, size);
        }
        for (i, size) in SIZES.iter().enumerate() {
            r.collection(if i == 0 { "media-size-supported" } else { "" }, |c| {
                c.integer("x-dimension", size.x);
                c.integer("y-dimension", size.y);
            });
        }
        r.keyword("media-source-supported", "main");
        r.keyword("media-type-supported", "stationery");
        r.language("natural-language-configured", "en");
        r.enumerations("operations-supported", &OPERATIONS);
        r.enumeration("orientation-requested-default", 3);
        r.enumerations("orientation-requested-supported", &[3, 4, 5, 6]);
        r.keyword("output-bin-default", "face-up");
        r.keyword("output-bin-supported", "face-up");
        r.integer("pages-per-minute", 30);
        r.keyword("pdl-override-supported", "attempted");
        r.keyword("print-color-mode-default", "monochrome");
        r.keywords("print-color-mode-supported", &["monochrome", "auto"]);
        r.enumeration("print-quality-default", 4);
        r.enumerations("print-quality-supported", &[3, 4, 5]);
        r.text("printer-device-id", &format!("MFG:dwindle;MDL:{};CMD:PWGRaster,URF;", self.name));
        r.name("printer-dns-sd-name", &self.name);
        r.text("printer-info", &format!("{}, a Kindle running dwindle", self.name));
        r.boolean("printer-is-accepting-jobs", true);
        r.text("printer-location", "");
        r.text("printer-make-and-model", "dwindle Kindle");
        r.uri("printer-more-info", &uri.replacen("ipp://", "http://", 1).replace(PATH, "/"));
        r.name("printer-name", &self.name);
        r.text("printer-organization", "");
        r.text("printer-organizational-unit", "");
        r.resolution("printer-resolution-default", DPI);
        r.resolution("printer-resolution-supported", DPI);
        let printing = self.printing.try_lock().is_err();
        r.enumeration("printer-state", if printing { PRINTER_PROCESSING } else { PRINTER_IDLE });
        r.keyword("printer-state-reasons", "none");
        r.integer("printer-up-time", clock::since_boot().as_secs().clamp(1, i32::MAX as u64) as i32);
        r.uri("printer-uri-supported", uri);
        r.uri("printer-uuid", &format!("urn:uuid:{}", self.uuid));
        r.resolution("pwg-raster-document-resolution-supported", DPI);
        r.keyword("pwg-raster-document-sheet-back", "normal");
        r.keyword("pwg-raster-document-type-supported", "sgray_8");
        r.integer("queued-job-count", 0);
        r.keyword("sides-default", "one-sided");
        r.keyword("sides-supported", "one-sided");
        r.keywords("urf-supported", &URF_SUPPORTED);
        r.keyword("uri-authentication-supported", "none");
        r.keyword("uri-security-supported", "none");
        r.uri_scheme("uri-schemes-supported", "ipp");
        r.keywords("which-jobs-supported", &["completed", "not-completed"]);
        r.finish()
    }

    async fn print_job(&self, asked: &ipp::Request, uri: &str, start: &[u8], body: Incoming) -> Vec<u8> {
        if let Some(status) = format_problem(asked) {
            return ipp::Response::new(status, asked.version, asked.id).finish();
        }
        // A computer has the store, or a job's being done: it's to try again.
        let (Some(root), Ok(_printing)) = (store::path(), self.printing.try_lock()) else {
            return ipp::Response::new(ipp::STATUS_BUSY, asked.version, asked.id).finish();
        };
        let _awake = power::hold("print").awake().at_most(JOB_WITHIN);
        power::activity();
        let id = self.new_job_id();
        let name = asked.text("job-name").unwrap_or("Untitled").chars().take(255).collect::<String>();
        let received = tokio::time::timeout(JOB_WITHIN, print(root.to_owned(), id, name.clone(), start.to_vec(), body)).await;
        let result = received.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "the job took too long")));
        let state = match &result {
            Ok(Printed { pages, .. }) => {
                log!("print: job {id}, {name:?}: {pages} pages");
                JOB_COMPLETED
            }
            Err(e) => {
                log!("print: job {id}, {name:?}: {e}");
                JOB_ABORTED
            }
        };
        let job = Job { id, name, state };
        self.remember(job.clone());
        if matches!(result, Ok(Printed { pages, .. }) if pages > 0) {
            bring_to_front().await;
        }
        let status = match &result {
            Ok(_) => ipp::STATUS_OK,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => ipp::STATUS_FORMAT_NOT_SUPPORTED,
            Err(_) => ipp::STATUS_INTERNAL_ERROR,
        };
        let mut response = ipp::Response::new(status, asked.version, asked.id);
        job_attributes(&mut response, &job, uri);
        response.finish()
    }
}

/// Whether what a job says it is, is something that can't be printed.
fn format_problem(asked: &ipp::Request) -> Option<u16> {
    match asked.text("document-format") {
        None | Some(URF | PWG | ANY_FORMAT) => None,
        Some(_) => Some(ipp::STATUS_FORMAT_NOT_SUPPORTED),
    }
}

fn media_collection(r: &mut ipp::Response, name: &str, size: &Size) {
    r.collection(name, |c| {
        c.collection("media-size", |s| {
            s.integer("x-dimension", size.x);
            s.integer("y-dimension", size.y);
        });
        for margin in ["bottom", "left", "right", "top"] {
            c.integer(&format!("media-{margin}-margin"), 0);
        }
        c.keyword("media-source", "main");
        c.keyword("media-type", "stationery");
    });
}

fn job_attributes(r: &mut ipp::Response, job: &Job, uri: &str) {
    r.group(GROUP_JOB);
    r.integer("job-id", job.id);
    r.uri("job-uri", &format!("{uri}/{}", job.id));
    r.uri("job-printer-uri", uri);
    r.name("job-name", &job.name);
    r.enumeration("job-state", job.state);
    r.keyword("job-state-reasons", if job.state == JOB_COMPLETED { "job-completed-successfully" } else { "aborted-by-system" });
}

fn http(status: StatusCode, kind: &'static str, body: Vec<u8>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(kind));
    response
}

async fn next_chunk(body: &mut Incoming) -> io::Result<Option<Bytes>> {
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(io::Error::other)?.into_data() {
            return Ok(Some(data));
        }
    }
    Ok(None)
}

/// A file that goes away with this, whatever happens to the job.
struct Spool(PathBuf);

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Printed {
    pages: u32,
}

/// Saves the document, for reading at its own pace, then turns it into pages.
async fn print(root: PathBuf, id: i32, name: String, start: Vec<u8>, mut body: Incoming) -> io::Result<Printed> {
    let folder = root.join(FOLDER);
    tokio::fs::create_dir_all(&folder).await?;
    let spool = Spool(folder.join(format!("{SPOOL_PREFIX}{id}")));
    let mut file = tokio::fs::File::create(&spool.0).await?;
    file.write_all(&start).await?;
    let mut written = start.len() as u64;
    while let Some(chunk) = next_chunk(&mut body).await? {
        written += chunk.len() as u64;
        if written > MOST_JOB {
            return Err(io::Error::other("the job is too big"));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    tokio::task::spawn_blocking(move || {
        let job = format!("{:012}-{id}", clock::now());
        let job = folder.join(job);
        let printed = pages_of(&spool.0, &job);
        if job.is_dir() {
            let _ = fs::write(job.join(NAME_FILE), name);
        }
        unsafe { libc::sync() };
        printed
    })
    .await
    .map_err(io::Error::other)?
}

/// Writes each page of the raster at `spool` to the folder `job`. If only some can be
/// read, those stay and it's still an error.
fn pages_of(spool: &Path, job: &Path) -> io::Result<Printed> {
    let mut input = File::open(spool)?;
    let mut magic = [0u8; raster::MAGIC_LEN];
    input.read_exact(&mut magic).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "there's nothing in it"))?;
    if raster::format_of(&magic).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "it isn't a raster"));
    }
    fs::create_dir_all(job)?;
    let input = io::BufReader::new(File::open(spool)?);
    let decoded = raster::decode(
        input,
        |page, n| Kept::new(BufWriter::new(File::create(job.join(format!("{:03}.{PAGE_EXTENSION}", n + 1)))?), page),
        |out, _| out.finish(),
    );
    let pages = match &decoded {
        Ok(pages) => *pages,
        Err(_) => pages_in(job).len() as u32,
    };
    if pages == 0 {
        let _ = fs::remove_dir(job);
    }
    decoded.map(|pages| Printed { pages })
}

/// Gets the pages in front of whoever's there, without showing the same thing twice.
async fn bring_to_front() {
    changes::notify(Change::Printed);
    let front = ui::apps().await.map(|apps| apps.iter().any(|a| a.front && a.name == APP));
    if matches!(front, Ok(false)) {
        if let Err(e) = ui::switch(APP).await {
            log!("print: {e}");
        }
    }
}

fn pages_in(job: &Path) -> Vec<PathBuf> {
    let mut pages: Vec<PathBuf> = fs::read_dir(job).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == PAGE_EXTENSION)).collect()).unwrap_or_default();
    pages.sort();
    pages
}

/// Every page there is on the store under `root`, oldest job first, and within each from
/// the first page on.
pub fn pages(root: &Path) -> Vec<PathBuf> {
    let mut jobs: Vec<PathBuf> = fs::read_dir(root.join(FOLDER)).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
    jobs.sort();
    jobs.iter().flat_map(|job| pages_in(job)).collect()
}

/// What a page's job called itself and when that was, in Unix seconds, as far as there's
/// any telling.
pub fn job_of(page: &Path) -> (Option<String>, Option<i64>) {
    let Some(job) = page.parent() else { return (None, None) };
    let name = fs::read_to_string(job.join(NAME_FILE)).ok().map(|n| n.trim().chars().take(255).collect());
    let when = job.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('-').next()).and_then(|t| t.parse().ok());
    (name, when)
}

/// A page as a picture. Files on the store can be anything by the time they're read.
pub fn read_page(path: &Path) -> io::Result<Surface> {
    let (width, height, pixels) = raster::read_kept(&fs::read(path)?)?;
    Ok(Surface { width: width as i32, height: height as i32, pixels })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own, gone at the end.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("dwindle-print-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(FOLDER)).unwrap();
            Temp(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn printer() -> Printer {
        Printer::new("dwindle".to_owned())
    }

    fn asked(operation: u16) -> ipp::Request {
        ipp::Request { version: (2, 0), operation, id: 9, attributes: Vec::new() }
    }

    #[test]
    fn its_attributes_read_back_as_a_client_needs_them() {
        let bytes = printer().printer_attributes(&asked(ipp::OP_GET_PRINTER_ATTRIBUTES), "ipp://dwindle.local:631/ipp/print");
        assert_eq!(bytes[..8], [2, 0, 0, 0, 0, 0, 0, 9]);
        let old = printer().printer_attributes(&ipp::Request { version: (1, 1), ..asked(ipp::OP_GET_PRINTER_ATTRIBUTES) }, "ipp://x/ipp/print");
        assert_eq!(old[..2], [1, 1], "in the version it was asked in");
        let Parsed::Done(read, at) = ipp::parse(&bytes) else { panic!("didn't parse") };
        assert_eq!(at, bytes.len());
        assert_eq!(read.text("printer-uri-supported"), Some("ipp://dwindle.local:631/ipp/print"));
        assert_eq!(read.text("document-format-default"), Some(URF));
        assert_eq!(read.text("media-default"), Some(SIZES[0].keyword));
        assert_eq!(read.text("pwg-raster-document-type-supported"), Some("sgray_8"));
        assert_eq!(read.integer("printer-state"), Some(PRINTER_IDLE));
        assert!(read.value("media-col-database").is_some());
        assert_eq!(read.integer("x-dimension"), None, "members stay in their collection");
    }

    #[test]
    fn the_default_paper_is_exactly_the_screen() {
        let pixels = |hundredths: i32| (f64::from(hundredths) * f64::from(DPI) / 2540.0).round() as i32;
        assert_eq!((pixels(SIZES[0].x), pixels(SIZES[0].y)), (1072, 1448));
    }

    #[test]
    fn what_it_advertises_says_where_and_how() {
        let service = printer().service();
        assert_eq!((service.kind, service.port), ("_ipp._tcp", 631));
        assert!(service.txt.contains(&"rp=ipp/print".to_owned()));
        assert!(service.txt.iter().any(|t| t == "URF=V1.4,W8,RS300,CP1"));
        assert!(service.txt.iter().all(|t| t.len() <= 255));
    }

    #[test]
    fn the_uri_is_what_the_client_called_it_if_thats_fine_to_repeat() {
        assert_eq!(uri_for(Some("192.168.0.64:631"), "dwindle"), "ipp://192.168.0.64:631/ipp/print");
        assert_eq!(uri_for(Some("dwindle.local"), "dwindle"), "ipp://dwindle.local/ipp/print");
        assert_eq!(uri_for(Some("evil/\"><x"), "dwindle"), "ipp://dwindle.local:631/ipp/print");
        assert_eq!(uri_for(None, "dwindle"), "ipp://dwindle.local:631/ipp/print");
    }

    #[test]
    fn a_name_always_gets_the_same_uuid_and_others_another() {
        assert_eq!(uuid_of("dwindle"), uuid_of("dwindle"));
        assert_ne!(uuid_of("dwindle"), uuid_of("dwindle-black"));
        assert_eq!(uuid_of("dwindle").len(), 36);
    }

    #[test]
    fn only_rasters_can_be_printed() {
        let with = |format: &str| ipp::Request { attributes: vec![ipp::Attribute { name: "document-format".into(), value: format.as_bytes().to_vec() }], ..asked(ipp::OP_PRINT_JOB) };
        assert_eq!(format_problem(&asked(ipp::OP_PRINT_JOB)), None);
        assert_eq!(format_problem(&with(URF)), None);
        assert_eq!(format_problem(&with(ANY_FORMAT)), None);
        assert_eq!(format_problem(&with("application/pdf")), Some(ipp::STATUS_FORMAT_NOT_SUPPORTED));
    }

    #[test]
    fn a_raster_becomes_pages_that_read_back() {
        let t = Temp::new("pages");
        let (spool, job) = (t.0.join(FOLDER).join(".spool-1"), t.0.join(FOLDER).join("000000000100-1"));
        fs::write(&spool, raster::tests::pwg(2, 2, &[1, 1, 0x40])).unwrap();
        assert_eq!(pages_of(&spool, &job).unwrap(), Printed { pages: 1 });
        let found = pages(&t.0);
        assert_eq!(found, [job.join("001.page")]);
        let surface = read_page(&found[0]).unwrap();
        assert_eq!((surface.width, surface.height), (2, 2));
        assert_eq!(surface.pixels, [0x40, 0x40, 0x40, 0x40]);
    }

    #[test]
    fn a_page_knows_its_job_as_far_as_it_can() {
        let t = Temp::new("job");
        let job = t.0.join(FOLDER).join("000000000100-1");
        fs::create_dir_all(&job).unwrap();
        assert_eq!(job_of(&job.join("001.page")), (None, Some(100)));
        fs::write(job.join(NAME_FILE), "A letter\n").unwrap();
        assert_eq!(job_of(&job.join("001.page")), (Some("A letter".to_owned()), Some(100)));
        assert_eq!(job_of(&t.0.join("not-a-time").join("001.page")).1, None);
    }

    #[test]
    fn what_isnt_a_raster_leaves_nothing_behind() {
        let t = Temp::new("nothing");
        let (spool, job) = (t.0.join(FOLDER).join(".spool-1"), t.0.join(FOLDER).join("000000000100-1"));
        fs::write(&spool, b"%PDF-1.7 and then some").unwrap();
        assert_eq!(pages_of(&spool, &job).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!job.exists());
        assert_eq!(pages(&t.0), Vec::<PathBuf>::new());
    }

    #[test]
    fn jobs_list_oldest_first_and_the_spool_isnt_one() {
        let t = Temp::new("order");
        let folder = t.0.join(FOLDER);
        for (job, page) in [("000000000200-2", "001.page"), ("000000000100-1", "002.page"), ("000000000100-1", "001.page")] {
            fs::create_dir_all(folder.join(job)).unwrap();
            fs::write(folder.join(job).join(page), b"").unwrap();
        }
        fs::write(folder.join(".spool-3"), b"").unwrap();
        fs::write(folder.join("000000000100-1").join("notes.txt"), b"").unwrap();
        let names: Vec<String> = pages(&t.0).iter().map(|p| p.strip_prefix(&folder).unwrap().display().to_string()).collect();
        assert_eq!(names, ["000000000100-1/001.page", "000000000100-1/002.page", "000000000200-2/001.page"]);
    }

    #[test]
    fn a_bad_page_on_the_store_is_an_error_and_nothing_worse() {
        let t = Temp::new("bad");
        let path = t.0.join("x.page");
        for bad in [&b""[..], b"P5\n1 1\n255\n\0", b"DWP1", b"DWP1\xff\xff\xff\xff\xff\xff\xff\xff"] {
            fs::write(&path, bad).unwrap();
            assert!(read_page(&path).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(read_page(&t.0.join("not there")).is_err());
    }

    #[test]
    fn job_ids_keep_going_and_old_jobs_get_forgotten() {
        let p = printer();
        let first = p.new_job_id();
        assert_eq!(p.new_job_id(), first + 1);
        for id in 0..20 {
            p.remember(Job { id, name: "x".into(), state: JOB_COMPLETED });
        }
        assert_eq!(p.jobs().1.len(), JOBS_REMEMBERED);
        assert_eq!(p.jobs().1.back().unwrap().id, 19);
    }
}
