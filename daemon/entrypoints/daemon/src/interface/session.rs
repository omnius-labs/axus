use axum::http::{HeaderMap, header};
use axum_extra::extract::CookieJar;

/// The session tokens a request carries. A bearer token takes precedence over a cookie.
#[derive(Clone)]
pub struct SessionCredentials {
    bearer: Option<String>,
    cookie: Option<String>,
}

impl SessionCredentials {
    pub fn from_request(headers: &HeaderMap, cookies: &CookieJar) -> Self {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_string);
        let cookie = cookies
            .get(SessionCookie::SECURE_NAME)
            .or_else(|| cookies.get(SessionCookie::INSECURE_NAME))
            .map(|cookie| cookie.value().to_string());
        Self { bearer, cookie }
    }

    pub fn token(&self) -> Option<&str> {
        self.bearer.as_deref().or(self.cookie.as_deref())
    }

    /// A browser attaches a cookie by itself, so such a request needs the origin check.
    pub fn is_cookie(&self) -> bool {
        self.bearer.is_none()
    }
}

/// The `Set-Cookie` values that start and end a browser session.
pub struct SessionCookie {
    insecure: bool,
}

impl SessionCookie {
    const SECURE_NAME: &str = "__Host-axus_session";
    const INSECURE_NAME: &str = "axus_session";
    const MAX_AGE_SECS: u32 = 2_592_000;

    pub fn new(insecure: bool) -> Self {
        Self { insecure }
    }

    pub fn issue(&self, token: &str) -> String {
        self.build(token, Self::MAX_AGE_SECS)
    }

    pub fn clear(&self) -> String {
        self.build("", 0)
    }

    fn build(&self, token: &str, max_age: u32) -> String {
        let (name, secure) = if self.insecure { (Self::INSECURE_NAME, "") } else { (Self::SECURE_NAME, " Secure;") };
        format!("{name}={token}; Path=/; HttpOnly;{secure} SameSite=Strict; Max-Age={max_age}")
    }
}
