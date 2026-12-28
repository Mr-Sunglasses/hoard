//! Request guards and response headers, applied to every request.

use std::{net::IpAddr, sync::Arc};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use subtle::ConstantTimeEq;

use crate::{config::Config, error::Error};

/// Names only a home network can give out, so no public website can have one.
const LOCAL_SUFFIXES: [&str; 8] =
    [".local", ".lan", ".home", ".internal", ".home.arpa", ".localdomain", ".localhost", ".ts.net"];

pub async fn guard(State(config): State<Arc<Config>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let path = request.uri().path();

    let mut response = if path == "/healthz" {
        next.run(request).await
    } else if let Some(password) = &config.app_password
        && !password_ok(headers, password)
    {
        let ask = [(header::WWW_AUTHENTICATE, "Basic realm=\"Hoard\"")];
        (StatusCode::UNAUTHORIZED, ask).into_response()
    } else if config.app_password.is_none() && !host_ok(headers, &config.allowed_hosts) {
        // DNS rebinding: a website can point its own name at this server's address and then act as
        // if it were Hoard. A password stops that too, since browsers don't send it for that name.
        Error::new(
            StatusCode::FORBIDDEN,
            "Hoard doesn't know this host name. Set APP_PASSWORD, or add the name to ALLOWED_HOSTS.",
        )
        .into_response()
    } else if path.starts_with("/api/") && !is_safe(request.method()) && !csrf_ok(headers) {
        Error::new(StatusCode::FORBIDDEN, "Missing X-Requested-With header").into_response()
    } else {
        next.run(request).await
    };

    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"), // no clickjacking
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Changes need a custom header. Browsers can't send one cross-site without a CORS preflight
/// (which Hoard never answers), so other websites can't trigger deletes or token changes.
fn csrf_ok(headers: &HeaderMap) -> bool {
    headers.get("x-requested-with").is_some_and(|v| v == "hoard")
}

/// HTTP Basic auth. Any username is accepted; only the password matters.
fn password_ok(headers: &HeaderMap, password: &str) -> bool {
    let sent = || {
        let (scheme, credentials) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
        let decoded = BASE64_STANDARD.decode(credentials.trim()).ok()?;
        let colon = decoded.iter().position(|&b| b == b':')?;
        scheme.eq_ignore_ascii_case("basic").then(|| decoded[colon + 1..].to_vec())
    };
    sent().is_some_and(|sent| sent.ct_eq(password.as_bytes()).into())
}

fn host_ok(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(host) = headers.get(header::HOST) else {
        return true; // browsers always send it
    };
    let Ok(host) = host.to_str() else { return false };
    let host = host.to_lowercase();
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    let name = name.trim_end_matches('.');
    name.parse::<IpAddr>().is_ok()
        || !name.contains('.') // "localhost", "nas"
        || LOCAL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || allowed.iter().any(|a| a == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: header::HeaderName, value: &str) -> HeaderMap {
        HeaderMap::from_iter([(name, value.parse().unwrap())])
    }

    #[test]
    fn hosts() {
        let allowed = ["models.example.com".to_owned()];
        for good in ["192.168.1.5:8080", "nas:8080", "localhost", "NAS.local", "[::1]:8080", "models.example.com"] {
            assert!(host_ok(&with(header::HOST, good), &allowed), "{good}");
        }
        for bad in ["evil.example:8080", "192.168.1.5.evil.com", "x.models.example.com", "local.evil.com"] {
            assert!(!host_ok(&with(header::HOST, bad), &allowed), "{bad}");
        }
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
}
