//! Same-origin check for cookie-authenticated browser requests.

use axum::http::{HeaderMap, header};
use url::Url;

/// True if `Origin` is an `https://` origin naming the same host and port as
/// `Host` (443 when either omits the port). The hub is only ever served over
/// HTTPS, so a plain-HTTP page (another vhost, or injected by a MITM) never
/// passes. A missing or opaque Origin is not same-origin.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let get = |k| headers.get(k).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(host)) = (get(header::ORIGIN), get(header::HOST)) else {
        return false;
    };
    let Ok(o) = Url::parse(origin) else {
        return false;
    };
    if o.scheme() != "https" || o.host_str().is_none() {
        return false;
    }
    let Ok(h) = Url::parse(&format!("https://{host}")) else {
        return false;
    };
    // `Host` must be a bare authority.
    if h.path() != "/" || h.query().is_some() || !h.username().is_empty() || h.password().is_some()
    {
        return false;
    }
    o.host_str() == h.host_str() && o.port_or_known_default() == h.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(origin: Option<&str>, host: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        if let Some(v) = host {
            h.insert(header::HOST, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn origin_rules() {
        let ok = |o, h| same_origin(&headers(Some(o), Some(h)));
        assert!(ok("https://192.0.2.10:8443", "192.0.2.10:8443"));
        // Plain-HTTP pages never pass, whatever the Host.
        assert!(!ok("http://logs.example.org", "logs.example.org"));
        assert!(!ok("http://logs.example.org:80", "logs.example.org:80"));
        assert!(!ok("http://192.0.2.10:8443", "192.0.2.10:8443"));
        assert!(ok("https://logs.example.org", "logs.example.org"));
        assert!(ok("https://logs.example.org:443", "logs.example.org"));
        assert!(!ok("https://logs.example.org:8443", "logs.example.org"));
        assert!(!ok("null", "x"));
        assert!(ok("https://Logs.Example.org", "logs.example.org"));
        assert!(ok("https://logs.example.org", "logs.example.org:443"));
        assert!(ok("https://[2001:db8::1]:8443", "[2001:db8::1]:8443"));
        assert!(!ok("https://192.0.2.10:8443", "192.0.2.10:9443"));
        assert!(!ok("https://evil.example", "logs.example.org"));
        assert!(!ok("https://logs.example.org:8443", "logs.example.org"));
        assert!(!ok("null", "logs.example.org"));
        assert!(!ok("https://a.example", "a.example/x"));
        assert!(!ok("https://a.example", "u@a.example"));
        assert!(!ok("file:///x", "x"));
        assert!(!same_origin(&headers(None, Some("a.example"))));
        assert!(!same_origin(&headers(Some("https://a.example"), None)));
    }
}
