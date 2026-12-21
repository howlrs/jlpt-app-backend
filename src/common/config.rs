//! Settings read from the environment once, so every part of the server agrees on them.

use std::sync::LazyLock;

use log::error;

const DEFAULT_FRONTEND_URL: &str = "https://jlpt.howlrs.net";

/// The origin of the web frontend: the one origin CORS allows, and what decides whether
/// the auth cookie is `Secure`. `FRONTEND_URL`, or the production origin when it is unset
/// or is not a valid header value.
pub fn frontend_url() -> &'static str {
    static URL: LazyLock<String> =
        LazyLock::new(|| resolve_frontend_url(std::env::var("FRONTEND_URL").ok().as_deref()));
    &URL
}

fn resolve_frontend_url(configured: Option<&str>) -> String {
    match configured {
        Some(url) if axum::http::HeaderValue::from_str(url).is_ok() && !url.is_empty() => {
            url.to_string()
        }
        Some(url) => {
            error!("FRONTEND_URLが不正です ({url:?})。デフォルト: {DEFAULT_FRONTEND_URL}");
            DEFAULT_FRONTEND_URL.to_string()
        }
        None => {
            error!("FRONTEND_URL未設定。デフォルト: {DEFAULT_FRONTEND_URL}");
            DEFAULT_FRONTEND_URL.to_string()
        }
    }
}

/// Whether the auth cookie carries the `Secure` flag: whenever the frontend is on https.
pub fn auth_cookie_secure() -> bool {
    frontend_is_https(frontend_url())
}

fn frontend_is_https(url: &str) -> bool {
    url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontend_url_falls_back_to_production_when_unset_or_invalid() {
        assert_eq!(resolve_frontend_url(None), DEFAULT_FRONTEND_URL);
        assert_eq!(resolve_frontend_url(Some("")), DEFAULT_FRONTEND_URL);
        assert_eq!(resolve_frontend_url(Some("bad\nurl")), DEFAULT_FRONTEND_URL);
        assert_eq!(
            resolve_frontend_url(Some("http://localhost:3000")),
            "http://localhost:3000"
        );
    }

    #[test]
    fn cookie_is_secure_only_for_an_https_frontend() {
        assert!(frontend_is_https(DEFAULT_FRONTEND_URL));
        assert!(!frontend_is_https("http://localhost:3000"));
    }
}
