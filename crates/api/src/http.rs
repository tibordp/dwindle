//! Fetching over HTTPS, the only way out to the internet there is: rustls with
//! webpki's roots for the connection, hyper for HTTP/1.1 on it. One connection
//! per request. It trusts what's in the binary and checks certificates against
//! the clock, so a clock far enough off fails here, saying so.
//!
//! Dropping the future drops the connection, so an app that goes away takes its
//! requests with it. What a server sends is limited in time and size, but for
//! [`download`], which writes it out as it comes and only minds the server going
//! quiet.

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Bytes;
use hyper::header::{ACCEPT, CONNECTION, CONTENT_TYPE, COOKIE, HOST, LOCATION, SET_COOKIE, USER_AGENT};
use hyper::Method;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto};

use crate::cookies::Cookies;
use crate::{clock, net, power};

/// All of a request, redirects included.
const WITHIN: Duration = Duration::from_secs(30);
/// For there to be a network at all: it comes back a few seconds after a wake.
const NETWORK_WITHIN: Duration = Duration::from_secs(10);
const CONNECT_WITHIN: Duration = Duration::from_secs(10);
/// Addresses to try out of those a name gives.
const TRIES: usize = 3;
const REDIRECTS: usize = 5;
/// The most a response may be; memory is what it would otherwise cost.
const MOST: usize = 4 << 20;
/// A download, however big, as long as the server keeps sending.
const DOWNLOAD_WITHIN: Duration = Duration::from_secs(60 * 60);
/// How long a server may say nothing in the middle of a response.
const QUIET_WITHIN: Duration = Duration::from_secs(30);
const AGENT: &str = concat!("dwindle/", env!("CARGO_PKG_VERSION"));
/// What's asked for: anything, for an app's own requests, and for a page to show, what a
/// page can be shown as.
const ANYTHING: &str = "*/*";
const PAGES: &str = "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5";

static TLS: LazyLock<TlsConnector> = LazyLock::new(|| {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = ClientConfig::builder_with_provider(Arc::new(crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("ring does the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
});

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// Where it came from in the end, after redirects.
    pub url: String,
    /// What the server says it is, as `Content-Type` has it.
    pub content_type: Option<String>,
}

impl Response {
    /// The body if the server says all's well, and otherwise what it said as an error.
    pub fn ok(self) -> io::Result<Vec<u8>> {
        if (200..300).contains(&self.status) {
            Ok(self.body)
        } else {
            Err(io::Error::other(format!("the server answered {}", self.status)))
        }
    }
}

/// Fetches `url`, which must be `https://`, following redirects. Stays awake for it.
pub async fn get(url: &str) -> io::Result<Response> {
    let _awake = power::hold("https").awake().low_latency().at_most(WITHIN);
    tokio::time::timeout(WITHIN, async {
        net::online(NETWORK_WITHIN).await.map_err(io::Error::other)?;
        follow(url, ANYTHING, None, None).await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the server took too long"))?
}

/// Fetches `url` as [`get`] does, asking for something to show: HTML, or else text. With
/// `cookies`, it sends what's kept there for each address on the way, and keeps what's set.
/// With `form`, it sends that by `POST` (as `application/x-www-form-urlencoded`), as far as
/// a redirect that says to go on with `GET`.
pub async fn page(url: &str, cookies: Option<&Cookies>, form: Option<&str>) -> io::Result<Response> {
    let _awake = power::hold("https").awake().low_latency().at_most(WITHIN);
    tokio::time::timeout(WITHIN, async {
        net::online(NETWORK_WITHIN).await.map_err(io::Error::other)?;
        follow(url, PAGES, cookies, form).await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the server took too long"))?
}

/// Fetches `url`, as [`get`] does, writing what the server sends to `to` as it comes, however
/// much there is. Returns how many bytes that was. A status other than success is an error,
/// and nothing is written.
pub async fn download(url: &str, to: &mut (dyn AsyncWrite + Unpin + Send)) -> io::Result<u64> {
    let _awake = power::hold("download").awake().low_latency().at_most(DOWNLOAD_WITHIN);
    tokio::time::timeout(NETWORK_WITHIN, net::online(NETWORK_WITHIN))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no network"))?
        .map_err(io::Error::other)?;
    let mut url = Url::parse(url)?;
    for _ in 0..=REDIRECTS {
        let (response, location, written) = fetch(&url, ANYTHING, None, None, Some(&mut *to)).await?;
        match location.filter(|_| matches!(response.status, 301 | 302 | 303 | 307 | 308)) {
            Some(location) => url = url.join(&location)?,
            None => return response.ok().map(|_| written),
        }
    }
    Err(io::Error::other("too many redirects"))
}

/// `text` as it can go in a URL's query.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[derive(Debug, PartialEq, Eq)]
struct Url {
    host: String,
    port: u16,
    /// The path and the query.
    target: String,
}

impl Url {
    fn parse(url: &str) -> io::Result<Url> {
        let rest = url.strip_prefix("https://").ok_or_else(|| invalid(format!("{url} isn't an https:// URL")))?;
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, target) = match rest.find(['/', '?']) {
            Some(at) => rest.split_at(at),
            None => (rest, "/"),
        };
        let target = if target.starts_with('?') { format!("/{target}") } else { target.to_owned() };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| invalid(format!("{url} has a bad port")))?),
            None => (authority, 443),
        };
        if host.is_empty() || host.contains('@') {
            return Err(invalid(format!("{url} has a bad host")));
        }
        Ok(Url { host: host.to_owned(), port, target })
    }

    fn text(&self) -> String {
        format!("https://{}{}", self.authority(), self.target)
    }

    fn authority(&self) -> String {
        if self.port == 443 { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }

    /// Where a redirect from here to `location` leads.
    fn join(&self, location: &str) -> io::Result<Url> {
        if location.starts_with("https://") {
            return Url::parse(location);
        }
        if location.contains("://") {
            return Err(invalid(format!("redirected away from HTTPS, to {location}")));
        }
        if let Some(network_path) = location.strip_prefix("//") {
            return Url::parse(&format!("https://{network_path}"));
        }
        let target = if location.starts_with('/') {
            location.to_owned()
        } else {
            let path = self.target.split('?').next().unwrap_or_default();
            format!("{}{location}", &path[..path.rfind('/').map_or(0, |i| i + 1)])
        };
        Ok(Url { host: self.host.clone(), port: self.port, target })
    }
}

async fn follow(url: &str, accept: &str, cookies: Option<&Cookies>, mut form: Option<&str>) -> io::Result<Response> {
    let mut url = Url::parse(url)?;
    for _ in 0..=REDIRECTS {
        let (response, location, _) = fetch(&url, accept, cookies, form, None).await?;
        match location.filter(|_| matches!(response.status, 301 | 302 | 303 | 307 | 308)) {
            Some(location) => {
                url = url.join(&location)?;
                // Only these two say to send the form again; the rest go on with `GET`, as
                // browsers do.
                if !matches!(response.status, 307 | 308) {
                    form = None;
                }
            }
            None => return Ok(Response { url: url.text(), ..response }),
        }
    }
    Err(io::Error::other("too many redirects"))
}

/// Whether the kernel has IPv6, which Amazon's doesn't: without it, an IPv6 address is one
/// more thing to fail on.
fn ipv6() -> bool {
    std::path::Path::new("/proc/net/if_inet6").exists()
}

async fn connect(url: &Url) -> io::Result<TcpStream> {
    let addresses: Vec<SocketAddr> = tokio::time::timeout(CONNECT_WITHIN, tokio::net::lookup_host((url.host.as_str(), url.port)))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "looking up the name timed out"))??
        // In the order getaddrinfo puts them, which is IPv6 first where there's a route for it.
        .filter(|a| a.is_ipv4() || ipv6())
        .take(TRIES)
        .collect();
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{} has no address", url.host));
    for address in addresses {
        match tokio::time::timeout(CONNECT_WITHIN, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last = e,
            Err(_) => last = io::Error::new(io::ErrorKind::TimedOut, format!("connecting to {address} timed out")),
        }
    }
    Err(last)
}

/// One request on one connection: the response, where it redirects to if it does, and how
/// much was written to `to`. A successful response's body goes there as it comes, if there's
/// somewhere, rather than in the response.
async fn fetch(
    url: &Url,
    accept: &str,
    cookies: Option<&Cookies>,
    form: Option<&str>,
    mut to: Option<&mut (dyn AsyncWrite + Unpin + Send)>,
) -> io::Result<(Response, Option<String>, u64)> {
    let name = ServerName::try_from(url.host.clone()).map_err(|_| invalid(format!("{} isn't a host name", url.host)))?;
    let tcp = connect(url).await?;
    let tls = TLS.connect(name, tcp).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await.map_err(io::Error::other)?;
    let path = url.target.split('?').next().unwrap_or("/").to_owned();
    let mut request = Request::builder().method(if form.is_some() { Method::POST } else { Method::GET }).uri(url.target.as_str());
    if form.is_some() {
        request = request.header(CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    if let Some(cookie) = cookies.and_then(|c| c.header(&url.host, &path, clock::now())) {
        request = request.header(COOKIE, cookie);
    }
    let request = request
        .header(HOST, url.authority())
        .header(USER_AGENT, AGENT)
        .header(ACCEPT, accept)
        .header(CONNECTION, "close")
        .body(Full::new(Bytes::from(form.unwrap_or_default().to_owned())))
        .map_err(|e| invalid(e.to_string()))?;
    let exchange = async move {
        let mut response = sender.send_request(request).await.map_err(io::Error::other)?;
        let status = response.status().as_u16();
        let location = response.headers().get(LOCATION).and_then(|l| l.to_str().ok()).map(str::to_owned);
        let content_type = response.headers().get(CONTENT_TYPE).and_then(|l| l.to_str().ok()).map(str::to_owned);
        if let Some(cookies) = cookies {
            for set in response.headers().get_all(SET_COOKIE).iter().filter_map(|v| v.to_str().ok()) {
                cookies.store(&url.host, &path, set, clock::now());
            }
        }
        let mut body = Vec::new();
        let mut written = 0u64;
        let to = to.as_deref_mut().filter(|_| (200..300).contains(&status));
        let mut to = to;
        loop {
            let frame = tokio::time::timeout(QUIET_WITHIN, response.body_mut().frame())
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the server stopped sending"))?;
            let Some(frame) = frame else { break };
            let Some(data) = frame.map_err(io::Error::other)?.data_ref().cloned() else { continue };
            match &mut to {
                Some(to) => {
                    to.write_all(&data).await?;
                    written += data.len() as u64;
                }
                None if body.len() + data.len() > MOST => return Err(io::Error::other(format!("the response is over {MOST} bytes"))),
                None => body.extend_from_slice(&data),
            }
        }
        if let Some(to) = &mut to {
            to.flush().await?;
        }
        Ok((Response { status, body, url: url.text(), content_type }, location, written))
    };
    // Together, so that dropping this drops the connection too. Reading the body is
    // what drives it, and it ends once the sender and the body are gone.
    let (_, result) = tokio::join!(connection, exchange);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn urls_come_apart() {
        assert_eq!(url("https://a.example"), Url { host: "a.example".into(), port: 443, target: "/".into() });
        assert_eq!(url("https://a.example:8443/b/c?d=e#f"), Url { host: "a.example".into(), port: 8443, target: "/b/c?d=e".into() });
        assert_eq!(url("https://a.example?d=e").target, "/?d=e");
        assert_eq!(url("https://a.example:8443").authority(), "a.example:8443");
        assert_eq!(url("https://a.example/").authority(), "a.example");
    }

    #[test]
    fn only_https_will_do() {
        for bad in ["http://a.example/", "a.example", "ftp://a.example", "https://", "https://:443/", "https://u@a.example/", "https://a.example:port/"] {
            assert!(Url::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redirects_stay_on_https() {
        let from = url("https://a.example/b/c?d=e");
        assert_eq!(from.join("https://z.example/y").unwrap(), url("https://z.example/y"));
        assert_eq!(from.join("//z.example/y").unwrap(), url("https://z.example/y"));
        assert_eq!(from.join("/y?z=1").unwrap(), url("https://a.example/y?z=1"));
        assert_eq!(from.join("y").unwrap(), url("https://a.example/b/y"));
        assert!(from.join("http://z.example/").is_err());
    }

    #[test]
    fn queries_are_encoded_byte_by_byte() {
        assert_eq!(encode("Škofja Loka"), "%C5%A0kofja%20Loka");
        assert_eq!(encode("a-b_c.d~e"), "a-b_c.d~e");
        assert_eq!(encode("a&b=c"), "a%26b%3Dc");
    }

    #[test]
    fn a_failing_status_is_an_error() {
        let response = |status, body| Response { status, body, url: String::new(), content_type: None };
        assert_eq!(response(200, vec![1]).ok().unwrap(), [1]);
        assert!(response(429, vec![]).ok().is_err());
    }

    /// Over the real internet, so not with the rest: `cargo test -- --ignored https`.
    #[tokio::test]
    #[ignore]
    async fn https_against_real_servers() {
        let ok = follow("https://api.open-meteo.com/v1/forecast?latitude=46&longitude=14&current=temperature_2m", ANYTHING, None, None).await.unwrap();
        assert_eq!(ok.status, 200);
        assert!(std::str::from_utf8(&ok.body).unwrap().contains("temperature_2m"));

        // "latest" redirects to whichever release that is.
        let redirected = follow("https://github.com/rustls/rustls/releases/latest", ANYTHING, None, None).await.unwrap();
        assert_eq!(redirected.status, 200);

        // A form by POST, and a 303 after one going on with GET.
        let posted = follow("https://httpbin.org/post", ANYTHING, None, Some("a=1&b=two+words")).await.unwrap();
        assert!(std::str::from_utf8(&posted.body).unwrap().contains("two words"));
        let then = follow("https://httpbin.org/redirect-to?url=%2Fget&status_code=303", ANYTHING, None, Some("a=1")).await.unwrap();
        assert_eq!((then.status, then.url.as_str()), (200, "https://httpbin.org/get"));

        // The roots are what say no to these.
        for bad in ["https://expired.badssl.com/", "https://self-signed.badssl.com/", "https://wrong.host.badssl.com/", "https://untrusted-root.badssl.com/"] {
            let e = follow(bad, ANYTHING, None, None).await.expect_err(bad);
            println!("{bad}: {e}");
        }
    }
}
