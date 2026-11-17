//! The HTTP exchange a remote backend needs, as data. The backends build requests and read
//! replies; the caller supplies the [`Transport`] (the Diary process: its HTTP client behind the
//! storage gate, no redirects, no proxy; the tests: recorded replies), so this crate has no
//! network code of its own.

use crate::Error;

/// One request: the raw (already percent-encoded) path, the query pairs decoded and in wire
/// order, and the headers the backend sets (lower-case names). `Debug` redacts credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Headers whose values are credentials (or signatures over them).
const SECRET_HEADERS: [&str; 2] = ["authorization", "x-amz-security-token"];

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let secret = SECRET_HEADERS.iter().any(|s| k.eq_ignore_ascii_case(s));
                (k.as_str(), if secret { "<redacted>" } else { v.as_str() })
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query", &self.query)
            .field("headers", &headers)
            .field("body_len", &self.body.len())
            .finish()
    }
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The header of that name (case-insensitive), as httpx's `headers.get`: repeated headers are
    /// joined with `", "`.
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect();
        (!values.is_empty()).then(|| values.join(", "))
    }
}

/// Sends one request to the configured origin and returns the reply without following
/// redirects. With `read_limit`, a body longer than that many bytes may be cut to
/// `read_limit + 1` bytes (the caller only needs to see that it is too long).
///
/// The body is the decoded content, as httpx gives it: a reply with a `Content-Encoding` other
/// than identity (the backends ask for identity) is either decoded, with the limit applied to
/// the decoded size, or refused; compressed bytes must never be returned as content.
pub trait Transport {
    fn send(&self, request: &HttpRequest, read_limit: Option<usize>)
        -> Result<HttpResponse, Error>;
}

/// `ensure_not_redirect`: a user-configured endpoint must not bounce a request elsewhere.
pub(crate) fn refuse_redirect(response: &HttpResponse) -> Result<(), Error> {
    if (300..400).contains(&response.status) {
        return Err(Error::Runtime(format!(
            "storage endpoint redirected (HTTP {}) \u{2014} configure the server by its final URL instead; redirects are refused for security",
            response.status
        )));
    }
    Ok(())
}

/// httpx's `raise_for_status()`: anything but 2xx.
pub(crate) fn raise_for_status(response: &HttpResponse) -> Result<(), Error> {
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(Error::Http {
            status: response.status,
        })
    }
}
