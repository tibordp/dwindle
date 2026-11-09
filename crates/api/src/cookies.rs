//! Cookies, kept in memory for as long as whoever holds the jar: what sites set over
//! [`crate::http::page`] and want back. Everything is over HTTPS, so `Secure` changes nothing;
//! nothing runs, so `HttpOnly` doesn't either. Without a list of public suffixes, a cookie for
//! a whole top-level domain is refused, but one for `co.uk` isn't.

use std::sync::Mutex;

/// Cookies kept, at most, and the most a cookie may be.
const MOST: usize = 300;
const LARGEST: usize = 4096;

#[derive(Clone, Debug, PartialEq)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    /// Only for `domain` itself, not its subdomains: it said no `Domain`.
    host_only: bool,
    path: String,
    /// Unix seconds; none for as long as the jar.
    expires: Option<i64>,
}

#[derive(Default)]
pub struct Cookies {
    jar: Mutex<Vec<Cookie>>,
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

fn path_matches(path: &str, cookie: &str) -> bool {
    path == cookie || (path.starts_with(cookie) && (cookie.ends_with('/') || path[cookie.len()..].starts_with('/')))
}

/// The path a cookie without one gets: where the page is, up to its last `/`.
fn default_path(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
    }
}

/// An HTTP date, as `Expires` has it (`Wed, 21 Oct 2015 07:28:00 GMT`, or with dashes), in
/// unix seconds.
fn http_date(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split([' ', '-', ',']).filter(|p| !p.is_empty()).collect();
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time = None;
    for p in parts {
        if p.contains(':') {
            let t: Vec<i64> = p.split(':').filter_map(|n| n.parse().ok()).collect();
            if t.len() == 3 {
                time = Some(t[0] * 3600 + t[1] * 60 + t[2]);
            }
        } else if let Some(m) = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| p.to_ascii_lowercase().starts_with(m)) {
            month = Some(m as i64 + 1);
        } else if let Ok(n) = p.parse::<i64>() {
            if day.is_none() && n <= 31 && p.len() <= 2 {
                day = Some(n);
            } else {
                year = Some(if n < 70 { n + 2000 } else if n < 100 { n + 1900 } else { n });
            }
        }
    }
    let (y, m, d) = (year?, month?, day?);
    // Days from the civil date, Howard Hinnant's way.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + time.unwrap_or(0))
}

impl Cookies {
    pub fn new() -> Cookies {
        Cookies::default()
    }

    /// What to send to `host` for `path` at `now`, as a `Cookie` header, if anything.
    pub fn header(&self, host: &str, path: &str, now: i64) -> Option<String> {
        let mut jar = self.jar.lock().ok()?;
        jar.retain(|c| c.expires.is_none_or(|e| e > now));
        let host = host.to_ascii_lowercase();
        let mut sent: Vec<&Cookie> = jar
            .iter()
            .filter(|c| if c.host_only { host == c.domain } else { domain_matches(&host, &c.domain) })
            .filter(|c| path_matches(path, &c.path))
            .collect();
        sent.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        (!sent.is_empty()).then(|| sent.iter().map(|c| format!("{}={}", c.name, c.value)).collect::<Vec<_>>().join("; "))
    }

    /// Keeps what a `Set-Cookie` from `host`, for a page at `path`, says, at `now`.
    pub fn store(&self, host: &str, path: &str, set_cookie: &str, now: i64) {
        if set_cookie.len() > LARGEST {
            return;
        }
        let mut parts = set_cookie.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { return };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() {
            return;
        }
        let host = host.to_ascii_lowercase();
        let mut cookie = Cookie { name: name.to_owned(), value: value.to_owned(), domain: host.clone(), host_only: true, path: default_path(path), expires: None };
        let mut max_age = None;
        for attribute in parts {
            let (key, v) = attribute.split_once('=').map_or((attribute.trim(), ""), |(k, v)| (k.trim(), v.trim()));
            match key.to_ascii_lowercase().as_str() {
                "domain" if !v.is_empty() => {
                    let domain = v.trim_start_matches('.').to_ascii_lowercase();
                    // Somewhere else, or a whole top-level domain: no.
                    if !domain_matches(&host, &domain) || (!domain.contains('.') && domain != host) {
                        return;
                    }
                    cookie.domain = domain;
                    cookie.host_only = false;
                }
                "path" if v.starts_with('/') => cookie.path = v.to_owned(),
                "max-age" => max_age = v.parse::<i64>().ok(),
                "expires" => cookie.expires = cookie.expires.or(http_date(v)),
                _ => {}
            }
        }
        if let Some(age) = max_age {
            cookie.expires = Some(now.saturating_add(age));
        }
        let Ok(mut jar) = self.jar.lock() else { return };
        jar.retain(|c| !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path));
        if cookie.expires.is_none_or(|e| e > now) {
            jar.push(cookie);
            if jar.len() > MOST {
                jar.remove(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_762_600_000;

    #[test]
    fn cookies_go_back_where_they_came_from() {
        let jar = Cookies::new();
        jar.store("www.example.org", "/a/page", "id=1; Path=/; Secure; HttpOnly", NOW);
        jar.store("www.example.org", "/a/page", "here=2", NOW);
        jar.store("www.example.org", "/", "wide=3; Domain=.example.org", NOW);
        assert_eq!(jar.header("www.example.org", "/a/other", NOW).as_deref(), Some("here=2; id=1; wide=3"));
        assert_eq!(jar.header("www.example.org", "/b", NOW).as_deref(), Some("id=1; wide=3"));
        assert_eq!(jar.header("img.example.org", "/", NOW).as_deref(), Some("wide=3"));
        assert_eq!(jar.header("example.com", "/", NOW), None);
    }

    #[test]
    fn cookies_for_elsewhere_are_refused() {
        let jar = Cookies::new();
        jar.store("www.example.org", "/", "a=1; Domain=other.org", NOW);
        jar.store("www.example.org", "/", "b=1; Domain=org", NOW);
        jar.store("www.example.org", "/", "c=1; Domain=ample.org", NOW);
        assert_eq!(jar.header("www.example.org", "/", NOW), None);
    }

    #[test]
    fn they_expire_and_are_replaced_and_removed() {
        let jar = Cookies::new();
        jar.store("a.example", "/", "s=1; Max-Age=60", NOW);
        jar.store("a.example", "/", "t=1; Expires=Wed, 21 Oct 2015 07:28:00 GMT", NOW);
        jar.store("a.example", "/", "u=1; Expires=Sat, 01-Jan-2050 00:00:00 GMT", NOW);
        assert_eq!(jar.header("a.example", "/", NOW).as_deref(), Some("s=1; u=1"));
        jar.store("a.example", "/", "u=2", NOW);
        assert_eq!(jar.header("a.example", "/", NOW).as_deref(), Some("s=1; u=2"));
        jar.store("a.example", "/", "u=; Max-Age=0", NOW);
        assert_eq!(jar.header("a.example", "/", NOW).as_deref(), Some("s=1"));
        assert_eq!(jar.header("a.example", "/", NOW + 61), None);
    }

    #[test]
    fn http_dates() {
        assert_eq!(http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480));
        assert_eq!(http_date("Thu, 01-Jan-1970 00:00:01 GMT"), Some(1));
        assert_eq!(http_date("whenever"), None);
    }
}
