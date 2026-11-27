//! Pre-upgrade checks: Host, Origin and bearer token.
//!
//! These run before the WebSocket upgrade so that a web page in the user's
//! browser cannot drive the daemon (DNS rebinding, cross-site WebSocket).

use axum::http::{HeaderMap, StatusCode, header};
use subtle::ConstantTimeEq;

/// Validate the request headers. Never logs the token or the Authorization header.
///
/// * `Host` must be exactly `127.0.0.1:<port>` or `localhost:<port>` (else 403).
/// * `Origin` must be absent or `http://127.0.0.1:<port>` / `http://localhost:<port>` (else 403).
/// * `Authorization` must be `Bearer <token>` (else 401).
pub fn check(headers: &HeaderMap, port: u16, token: &str) -> Result<(), StatusCode> {
    // Fail closed: an unconfigured token must never authenticate anyone.
    if token.is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return Err(StatusCode::FORBIDDEN);
    }

    if let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().map_err(|_| StatusCode::FORBIDDEN)?;
        if origin != format!("http://127.0.0.1:{port}")
            && origin != format!("http://localhost:{port}")
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }

    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    // `ct_eq` on slices returns false for a length mismatch.
    if bool::from(presented.as_bytes().ct_eq(token.as_bytes())) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(host: Option<&str>, origin: Option<&str>, auth: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(v) = host {
            h.insert(header::HOST, v.parse().unwrap());
        }
        if let Some(v) = origin {
            h.insert(header::ORIGIN, v.parse().unwrap());
        }
        if let Some(v) = auth {
            h.insert(header::AUTHORIZATION, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn missing_host_is_forbidden() {
        let h = headers(None, None, Some("Bearer t"));
        assert_eq!(check(&h, 1, "t"), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn host_without_port_is_forbidden() {
        let h = headers(Some("127.0.0.1"), None, Some("Bearer t"));
        assert_eq!(check(&h, 1, "t"), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn prefix_of_token_is_rejected() {
        let h = headers(Some("127.0.0.1:1"), None, Some("Bearer t"));
        assert_eq!(check(&h, 1, "tt"), Err(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn empty_configured_token_rejects_everything() {
        for auth in ["Bearer ", "Bearer", "Bearer t"] {
            let h = headers(Some("127.0.0.1:1"), None, Some(auth));
            assert_eq!(check(&h, 1, ""), Err(StatusCode::UNAUTHORIZED), "{auth}");
        }
    }

    #[test]
    fn ok_when_all_match() {
        let h = headers(
            Some("localhost:1"),
            Some("http://localhost:1"),
            Some("Bearer t"),
        );
        assert_eq!(check(&h, 1, "t"), Ok(()));
    }
}
