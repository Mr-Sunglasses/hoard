//! Request guards and response headers, applied to every request.
//!
//! In order: security headers → host check → password (with lockout) → CSRF check → cache headers.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use ipnet::IpNet;
use subtle::ConstantTimeEq;

use crate::{App, error::Error, selection::glob};

/// Names that can only point inside your network, so a website can't make them resolve to Hoard.
const LOCAL_SUFFIXES: [&str; 7] = [".local", ".lan", ".home", ".home.arpa", ".internal", ".localdomain", ".localhost"];

const SECURITY_HEADERS: [(HeaderName, &str); 7] = [
    // Scripts, styles, fonts and requests only from Hoard itself, and nothing inline.
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
         frame-ancestors 'none'",
    ),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "no-referrer"),
    (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
    (HeaderName::from_static("cross-origin-resource-policy"), "same-origin"),
    (HeaderName::from_static("permissions-policy"), "camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
];

pub async fn guard(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = match refuse(&app, peer.ip(), &request) {
        Some(refusal) => refusal,
        None => {
            let is_api = request.uri().path().starts_with("/api/");
            let mut response = next.run(request).await;
            if is_api {
                response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            response
        }
    };
    for (name, value) in SECURITY_HEADERS {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}

fn refuse(app: &App, peer: IpAddr, request: &Request) -> Option<Response> {
    let headers = request.headers();
    let path = request.uri().path();

    if !host_ok(headers, &app.config.allowed_hosts) {
        let message = "Hoard doesn't answer to this host name. If it's yours, add it to ALLOWED_HOSTS on the server.";
        return Some((StatusCode::MISDIRECTED_REQUEST, message).into_response());
    }
    // Docker's health check has no password.
    if let Some(password) = &app.config.app_password
        && path != "/healthz"
    {
        let visitor = visitor_address(peer, headers, &app.config.trusted_proxies);
        if let Err(refusal) = check_password(&app.lockout, visitor, headers, password) {
            return Some(refusal);
        }
    }
    // Changes need a custom header. Browsers can't send one cross-site without a CORS preflight
    // (which Hoard never answers), so other websites can't trigger deletes or token changes.
    let is_change = !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if path.starts_with("/api/") && is_change && headers.get("x-requested-with").is_none_or(|v| v != "hoard") {
        return Some(Error::new(StatusCode::FORBIDDEN, "Missing X-Requested-With header").into_response());
    }
    None
}

// ---------- host check ----------

/// Is this Host header one of ours? Blocks DNS rebinding, where a website points its own domain
/// name at your server's IP to talk to Hoard from inside your browser.
fn host_ok(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return false };
    let host = host.trim().to_lowercase();
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        return false;
    }
    name.parse::<IpAddr>().is_ok()
        || !name.contains('.') // "localhost", "nas"
        || LOCAL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || allowed.iter().any(|pattern| glob(pattern, name))
}

// ---------- password ----------

/// After `MAX_FAILURES` wrong passwords from one address within `WINDOW`, that address is refused
/// until the oldest failure is `WINDOW` old.
#[derive(Default)]
pub struct Lockout(Mutex<HashMap<IpAddr, Vec<Instant>>>);

const MAX_FAILURES: usize = 10;
const WINDOW: Duration = Duration::from_secs(15 * 60);

impl Lockout {
    /// How long this address still has to wait, if it does.
    fn wait(&self, visitor: IpAddr, now: Instant) -> Option<Duration> {
        let mut failures = self.0.lock().unwrap();
        let recent = failures.get_mut(&visitor)?;
        recent.retain(|&at| now.duration_since(at) < WINDOW);
        (recent.len() >= MAX_FAILURES).then(|| WINDOW - now.duration_since(recent[0]))
    }

    fn failed(&self, visitor: IpAddr, now: Instant) {
        let mut failures = self.0.lock().unwrap();
        // Forget addresses whose failures have all expired, so the table can't keep growing.
        failures.retain(|_, at| at.last().is_some_and(|&last| now.duration_since(last) < WINDOW));
        failures.entry(visitor).or_default().push(now);
    }

    fn succeeded(&self, visitor: IpAddr) {
        self.0.lock().unwrap().remove(&visitor);
    }
}

#[allow(clippy::result_large_err)] // the error is the response
fn check_password(lockout: &Lockout, visitor: IpAddr, headers: &HeaderMap, password: &str) -> Result<(), Response> {
    let now = Instant::now();
    if let Some(wait) = lockout.wait(visitor, now) {
        let seconds = wait.as_secs() + 1;
        let message = format!("Too many wrong passwords. Try again in {} min.", seconds / 60 + 1);
        let retry = [(header::RETRY_AFTER, seconds.to_string())];
        return Err((StatusCode::TOO_MANY_REQUESTS, retry, message).into_response());
    }
    if password_ok(headers, password) {
        lockout.succeeded(visitor);
        return Ok(());
    }
    // The browser's first request, without a password, isn't a wrong guess. Nor is a Hugging Face
    // token, which other programs send along by themselves: it's never accepted.
    let guess =
        headers.get(header::AUTHORIZATION).is_some_and(|v| !v.as_bytes().to_ascii_lowercase().starts_with(b"bearer "));
    if guess {
        lockout.failed(visitor, now);
    }
    let ask = [(header::WWW_AUTHENTICATE, "Basic realm=\"Hoard\", charset=\"UTF-8\"")];
    let message = "Hoard needs its password. Programs can send it as http://hoard:PASSWORD@host:port";
    Err((StatusCode::UNAUTHORIZED, ask, [("x-error-message", message)], message).into_response())
}

/// HTTP Basic auth. Any username is accepted; only the password matters.
fn password_ok(headers: &HeaderMap, password: &str) -> bool {
    let sent = || {
        let (scheme, credentials) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
        let decoded = BASE64_STANDARD.decode(credentials.trim()).ok()?;
        let colon = decoded.iter().position(|&b| b == b':')?;
        scheme.eq_ignore_ascii_case("basic").then(|| decoded[colon + 1..].to_vec())
    };
    // Takes the same time whether the password is nearly right or all wrong.
    sent().is_some_and(|sent| sent.ct_eq(password.as_bytes()).into())
}

/// The visitor's address. Behind a trusted reverse proxy every request comes from the proxy, so the
/// address is taken from X-Forwarded-For instead: the last entry that isn't a trusted proxy
/// (earlier entries could be made up by the visitor).
fn visitor_address(peer: IpAddr, headers: &HeaderMap, proxies: &[IpNet]) -> IpAddr {
    let trusted = |ip: &IpAddr| proxies.iter().any(|network| network.contains(ip));
    let peer = peer.to_canonical();
    if !trusted(&peer) {
        return peer;
    }
    let forwarded = headers.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok());
    let hops: Vec<IpAddr> = forwarded.flat_map(|v| v.split(',')).filter_map(|hop| hop.trim().parse().ok()).collect();
    hops.into_iter().rev().map(|ip: IpAddr| ip.to_canonical()).find(|ip| !trusted(ip)).unwrap_or(peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: HeaderName, value: &str) -> HeaderMap {
        HeaderMap::from_iter([(name, value.parse().unwrap())])
    }

    #[test]
    fn hosts() {
        let allowed = ["*.example.com".to_owned()];
        for good in [
            "192.168.1.5:8080",
            "nas:8080",
            "localhost",
            "NAS.local",
            "box.home.arpa",
            "[::1]:8080",
            "hoard.example.com:443",
        ] {
            assert!(host_ok(&with(header::HOST, good), &allowed), "{good}");
        }
        for bad in ["evil.example:8080", "192.168.1.5.evil.com", "example.org", "local.evil.com", ""] {
            assert!(!host_ok(&with(header::HOST, bad), &allowed), "{bad}");
        }
        assert!(!host_ok(&HeaderMap::new(), &allowed));
    }

    #[test]
    fn passwords() {
        let auth = |scheme: &str, text: &str| {
            with(header::AUTHORIZATION, &format!("{scheme} {}", BASE64_STANDARD.encode(text)))
        };
        assert!(password_ok(&auth("Basic", "me:pa:ss"), "pa:ss"));
        assert!(password_ok(&auth("basic", ":pä"), "pä"));
        for bad in [auth("Basic", "me:wrong"), auth("Basic", "pa:ss2"), auth("Bearer", "me:pa:ss"), HeaderMap::new()] {
            assert!(!password_ok(&bad, "pa:ss"));
        }
    }

    #[test]
    fn visitors_behind_a_trusted_proxy() {
        let proxies = ["172.16.0.0/12".parse().unwrap(), "10.0.0.5/32".parse().unwrap()];
        let address = |peer: &str, forwarded: &str| {
            let headers = with(HeaderName::from_static("x-forwarded-for"), forwarded);
            visitor_address(peer.parse().unwrap(), &headers, &proxies).to_string()
        };
        assert_eq!(address("172.18.0.1", "192.168.1.7"), "192.168.1.7");
        // Entries before the real visitor can be made up; the proxy appends the real one.
        assert_eq!(address("172.18.0.1", "6.6.6.6, 192.168.1.7"), "192.168.1.7");
        // Chained proxies: skip every trusted hop.
        assert_eq!(address("172.18.0.1", "192.168.1.7, 10.0.0.5"), "192.168.1.7");
        assert_eq!(address("172.18.0.1", ""), "172.18.0.1");
        // Anyone else's header is ignored.
        assert_eq!(address("192.168.1.9", "1.2.3.4"), "192.168.1.9");
    }

    #[test]
    fn lockouts_expire_and_are_forgotten() {
        let lockout = Lockout::default();
        let (visitor, other) = ("10.0.0.1".parse().unwrap(), "10.0.0.2".parse().unwrap());
        let start = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert!(lockout.wait(visitor, start).is_none());
            lockout.failed(visitor, start);
        }
        assert!(lockout.wait(visitor, start).is_some());
        assert!(lockout.wait(other, start).is_none());
        let later = start + WINDOW + Duration::from_secs(1);
        assert!(lockout.wait(visitor, later).is_none());
        lockout.failed(other, later);
        assert_eq!(lockout.0.lock().unwrap().len(), 1);
    }
}
