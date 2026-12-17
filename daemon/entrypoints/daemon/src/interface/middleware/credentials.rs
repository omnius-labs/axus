use axum::http::{HeaderMap, header};
use axum_extra::extract::CookieJar;

/// The session token of a request and the transport that carried it.
pub struct Credentials {
    pub token: String,
    pub transport: CredentialTransport,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CredentialTransport {
    Bearer,
    Cookie,
}

impl Credentials {
    pub const SECURE_COOKIE_NAME: &'static str = "__Host-axus_session";
    pub const PLAIN_COOKIE_NAME: &'static str = "axus_session";

    /// Reads the Bearer token, falling back to the session cookie, in that order.
    pub fn from_request(headers: &HeaderMap, cookies: &CookieJar) -> Option<Self> {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_string);
        if let Some(token) = bearer {
            return Some(Self {
                token,
                transport: CredentialTransport::Bearer,
            });
        }
        cookies.get(Self::SECURE_COOKIE_NAME).or_else(|| cookies.get(Self::PLAIN_COOKIE_NAME)).map(|cookie| Self {
            token: cookie.value().to_string(),
            transport: CredentialTransport::Cookie,
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, header};
    use axum_extra::extract::CookieJar;

    use super::*;

    fn cookies(value: &str) -> CookieJar {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(value).unwrap());
        CookieJar::from_headers(&headers)
    }

    #[test]
    fn a_bearer_token_wins_over_a_cookie() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer from-header"));
        let credentials = Credentials::from_request(&headers, &cookies("axus_session=from-cookie")).unwrap();
        assert_eq!(credentials.token, "from-header");
        assert!(credentials.transport == CredentialTransport::Bearer);
    }

    #[test]
    fn the_secure_cookie_name_is_read_before_the_plain_one() {
        let headers = HeaderMap::new();
        let credentials = Credentials::from_request(&headers, &cookies("axus_session=plain; __Host-axus_session=secure")).unwrap();
        assert_eq!(credentials.token, "secure");
        assert!(credentials.transport == CredentialTransport::Cookie);
        let credentials = Credentials::from_request(&headers, &cookies("axus_session=plain")).unwrap();
        assert_eq!(credentials.token, "plain");
    }

    #[test]
    fn a_request_without_a_token_has_no_credentials() {
        let mut headers = HeaderMap::new();
        assert!(Credentials::from_request(&headers, &cookies("other=1")).is_none());
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert!(Credentials::from_request(&headers, &CookieJar::default()).is_none());
    }
}
