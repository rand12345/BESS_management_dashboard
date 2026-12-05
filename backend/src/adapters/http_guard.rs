//! Browser request policy, shared by the HTTP guard and CORS predicate.
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use tower_http::cors::{AllowOrigin, CorsLayer};

pub const SPA_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; img-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'; manifest-src 'self'; worker-src 'self'";

#[derive(Clone)]
pub struct RequestPolicy {
    hosts: Vec<String>,
    origins: Vec<String>,
    rejected_hosts: Arc<Mutex<HashSet<String>>>,
}

impl RequestPolicy {
    pub fn new(hosts: &str, origins: &str) -> Self {
        let entries = |s: &str| s.split(',').map(str::trim).filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase).collect::<Vec<_>>();
        Self {
            hosts: entries(hosts).into_iter().filter_map(|h| hostname(&h)).collect(),
            origins: entries(origins).into_iter().filter(|o| origin_hostname(o).is_some()).collect(),
            rejected_hosts: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn from_env() -> Self {
        let policy = Self::new(
            &std::env::var("BESS_ALLOWED_HOSTS").unwrap_or_default(),
            &std::env::var("BESS_ALLOWED_ORIGINS").unwrap_or_default(),
        );
        tracing::info!(hosts = ?policy.hosts, origins = ?policy.origins, "HTTP request policy");
        policy
    }

    fn host_allowed(&self, host: &str) -> bool {
        host == "localhost" || host.parse::<IpAddr>().is_ok() || self.hosts.iter().any(|h| h == host)
    }

    fn warn_rejected(&self, host: String) {
        let mut seen = self.rejected_hosts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.len() < 64 && seen.insert(host.clone()) {
            tracing::warn!(host, "rejected HTTP Host");
        }
    }

    fn origin_allowed(&self, origin: &HeaderValue, headers: &HeaderMap) -> bool {
        let Ok(origin) = origin.to_str() else { return false; };
        let Some(origin_host) = origin_hostname(origin) else { return false; };
        request_hostname(headers).is_some_and(|host| host == origin_host)
            || self.origins.iter().any(|o| o.eq_ignore_ascii_case(origin))
    }

    pub fn cors(&self) -> CorsLayer {
        let policy = self.clone();
        CorsLayer::new()
            .allow_origin(AllowOrigin::predicate(move |origin, parts| policy.origin_allowed(origin, &parts.headers)))
            .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
            .allow_headers([header::CONTENT_TYPE])
    }
}

/// Parse a Host authority, excluding credentials and invalid/ambiguous ports.
/// Hostnames compare case-insensitively and ignore one DNS root trailing dot.
fn hostname(authority: &str) -> Option<String> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        (host, if suffix.is_empty() { None } else { Some(suffix.strip_prefix(':')?) })
    } else {
        let mut parts = authority.split(':');
        let host = parts.next()?;
        let port = parts.next();
        if parts.next().is_some() { return None; }
        (host, port)
    };
    if let Some(port) = port {
        if port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit()) || port.parse::<u16>().is_err() {
            return None;
        }
    }
    if let Ok(ip) = host.parse::<IpAddr>() { return Some(ip.to_string()); }
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() || host.len() > 253 || !host.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) { return None; }
    Some(host.to_ascii_lowercase())
}

fn request_hostname(headers: &HeaderMap) -> Option<String> {
    if headers.get_all(header::HOST).iter().count() != 1 { return None; }
    hostname(headers.get(header::HOST)?.to_str().ok()?)
}

fn origin_hostname(origin: &str) -> Option<String> {
    let (_, authority) = origin.split_once("://")?;
    // An origin is just scheme + authority, without userinfo, path, query or fragment.
    if authority.contains(['/', '?', '#', '@']) { return None; }
    let uri: Uri = origin.parse().ok()?;
    uri.scheme_str()?;
    uri.authority()?;
    hostname(authority)
}

/// Outermost request guard; common response headers also cover its own errors.
pub async fn host_and_headers(State(policy): State<RequestPolicy>, request: Request, next: Next) -> Response {
    let allowed = request_hostname(request.headers()).is_some_and(|host| policy.host_allowed(&host));
    let mut response = if allowed {
        next.run(request).await
    } else {
        let rejected = request_hostname(request.headers()).unwrap_or_else(|| "<missing or invalid>".into());
        policy.warn_rejected(rejected);
        (StatusCode::MISDIRECTED_REQUEST, "misdirected request").into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    response
}

pub async fn check_origin(State(policy): State<RequestPolicy>, request: Request, next: Next) -> Response {
    let unsafe_method = matches!(*request.method(), Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
    let websocket = request.method() == Method::GET && request.headers().get(header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
    if unsafe_method || websocket {
        let origins = request.headers().get_all(header::ORIGIN);
        if origins.iter().count() > 1 || origins.iter().any(|origin| !policy.origin_allowed(origin, request.headers())) {
            return (StatusCode::FORBIDDEN, "origin forbidden").into_response();
        }
    }
    next.run(request).await
}

/// Mounted on the static SPA service, including retired `/admin` bookmarks.
pub async fn spa_headers(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let spa = !(path == "/api" || path.starts_with("/api/"));
    let mut response = next.run(request).await;
    if spa {
        response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SPA_CSP));
        // Missing static paths also return index.html. Never cache that fallback
        // as an immutable asset, even when the requested URL starts /assets/.
        let html = response.headers().get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("text/html"));
        let cache = if html {
            "no-cache"
        } else if path.starts_with("/assets/") && (response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED) {
            "public, max-age=31536000, immutable"
        } else if path.starts_with("/icons/") && (response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED) {
            "public, max-age=86400"
        } else {
            "no-cache"
        };
        response.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static(cache));
        if path == "/manifest.webmanifest" && !html {
            response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/manifest+json"));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing_handles_ports_ipv6_case_and_root_dot() {
        for (input, expected) in [("192.0.2.5:8081", "192.0.2.5"), ("LOCALHOST.:5173", "localhost"),
            ("dashboard.example.com.:443", "dashboard.example.com"), ("[2001:db8::1]:8081", "2001:db8::1"),
            ("[::1]", "::1")] {
            assert_eq!(hostname(input).as_deref(), Some(expected), "{input}");
        }
        for input in ["", "a..", "host:", "host:65536", "host:abc", "::1", "[::1", "evil@localhost", "host/path"] {
            assert_eq!(hostname(input), None, "{input}");
        }
    }

    #[test]
    fn origins_are_strict_and_share_the_cors_rule() {
        let policy = RequestPolicy::new(" dashboard.example.com , ,", " HTTPS://OTHER.EXAMPLE.com:443, ,");
        assert_eq!(policy.hosts, ["dashboard.example.com"]);
        assert_eq!(policy.origins, ["https://other.example.com:443"]);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("dashboard.example.com.:8081"));
        for origin in ["http://dashboard.example.com:5173", "https://other.example.com:443"] {
            assert!(policy.origin_allowed(&origin.parse().unwrap(), &headers));
        }
        assert_eq!(origin_hostname("http://[::1]:5173").as_deref(), Some("::1"));
        headers.insert(header::HOST, HeaderValue::from_static("[0:0:0:0:0:0:0:1]:8081"));
        assert!(policy.origin_allowed(&HeaderValue::from_static("https://[::1]:5173"), &headers));
        headers.insert(header::HOST, HeaderValue::from_static("dashboard.example.com"));
        for origin in ["null", "", "evil.example.com", "https://evil.example.com", "https://other.example.com", "https://other.example.com:443/",
            "https://user@localhost", "https://dashboard.example.com?x", "https://dashboard.example.com#x"] {
            assert!(!policy.origin_allowed(&origin.parse().unwrap(), &headers), "{origin}");
        }
    }

    #[test]
    fn rejected_host_memory_is_bounded_and_deduplicated() {
        let policy = RequestPolicy::new("", "");
        for _ in 0..10 { policy.warn_rejected("same.example.com".into()); }
        assert_eq!(policy.rejected_hosts.lock().unwrap().len(), 1);
        for i in 0..100 { policy.warn_rejected(format!("{i}.example.com")); }
        assert_eq!(policy.rejected_hosts.lock().unwrap().len(), 64);
    }
}
