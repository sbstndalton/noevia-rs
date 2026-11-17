//! `webdav.py`: the WebDAV corpus backend (ETag-guarded writes, MKCOL of missing parents,
//! PROPFIND listings with a strict href-under-base check), as changed by track S1
//! (noevia-services#239): on a space address a create-only write checks first, and a file
//! still being processed (`425` propstat) is listed. The HTTP exchange goes through a
//! caller-supplied [`Transport`]; the retry sleep is injected.

use crate::http::{raise_for_status, refuse_redirect, HttpRequest, HttpResponse, Transport};
use crate::py::{strip, unquote};
use crate::{CorpusBackend, Entry, Error, FileRead, Put, PutOutcome};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use s3_sign::uri_encode;
use serde_json::Value;

pub const DEFAULT_READ_LIMIT: usize = 64 * 1024 * 1024;
const PROPFIND: &str = "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\"><d:prop><d:getetag/><d:getlastmodified/><d:resourcetype/></d:prop></d:propfind>";
const DAV: &str = "DAV:";

/// The connection settings `WebDAVCorpusBackend(base_url, username, password)` takes.
#[derive(Clone, Default)]
pub struct WebDavConfig {
    pub base_url: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for WebDavConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavConfig")
            .field("base_url", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// `clean_etag`: quoted, with a compression-variant suffix (`-gzip`, `-br`) removed.
pub fn clean_etag(etag: Option<&str>) -> Option<String> {
    match etag {
        None => None,
        Some("") => Some(String::new()),
        Some(e) => {
            let core = strip(e).trim_matches('"');
            let core = if core.ends_with("-gzip") || core.ends_with("-br") {
                core.rsplit_once('-').map_or(core, |(head, _)| head)
            } else {
                core
            };
            Some(format!("\"{core}\""))
        }
    }
}

/// urlsplit's input cleaning: leading C0 controls and spaces stripped, tab / CR / LF removed.
fn clean(url: &str) -> String {
    url.trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect()
}

/// The split of a cleaned reference: (authority or None, path, rest from `?`/`#`).
fn split_reference(url: &str) -> (Option<&str>, &str) {
    let rest = match url.find(':') {
        Some(i)
            if url.get(..i).is_some_and(|s| {
                s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            }) =>
        {
            url.get(i + 1..).unwrap_or_default()
        }
        _ => url,
    };
    let (authority, rest) = match rest.strip_prefix("//") {
        Some(after) => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            (after.get(..end), after.get(end..).unwrap_or_default())
        }
        None => (None, rest),
    };
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    (authority, rest.get(..end).unwrap_or_default())
}

/// `urlparse(url).path`, still encoded. Named difference (README D10): urlparse also cuts
/// `;params` off the last segment (a file named `a;b.md` would be listed as `a`); this port keeps
/// the whole segment.
fn url_path(url: &str) -> String {
    split_reference(&clean(url)).1.to_owned()
}

/// httpx's `normalize_path`: dot segments removed (RFC 3986 5.2.4) when there are any.
fn normalize_path(path: &str) -> String {
    let components: Vec<&str> = path.split('/').collect();
    if !path.contains('.') || !components.iter().any(|c| *c == "." || *c == "..") {
        return path.to_owned();
    }
    let mut out: Vec<&str> = Vec::new();
    for component in components {
        match component {
            "." => {}
            ".." => {
                if !(out.is_empty() || out == [""]) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out.join("/")
}

/// Whether a key is in the plain form the corpus uses: segments separated by single slashes.
/// Refused outright (README D12) instead of encoded or rebased: a backslash or a control
/// character anywhere, a percent-encoded dot, slash or backslash (`%2e`, `%2f`, `%5c`: a server
/// that decodes twice would read a separator or a dot segment), and an empty segment (`a//b`).
/// Leading slashes are dropped as Python's `_path` drops them (callers name keys both ways, the
/// recordings include `/2026/11/14.md`), and one trailing slash names a collection.
fn plain_key(key: &str) -> bool {
    if key.chars().any(|c| c == '\\' || c.is_control()) {
        return false;
    }
    let lower = key.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c"].iter().any(|seq| lower.contains(seq)) {
        return false;
    }
    let key = key.trim_start_matches('/');
    let key = key.strip_suffix('/').unwrap_or(key);
    key.is_empty() || key.split('/').all(|segment| !segment.is_empty())
}

/// Whether the normalised request path `path` is the normalised base or lies below it.
fn under_base(base: &str, path: &str) -> bool {
    let base = base.trim_end_matches('/');
    path.strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// httpx's `quote(path, safe=SUB_DELIMS + ":/[]@")`: valid `%XX` kept, every other character
/// outside the unreserved and safe sets percent-encoded as UTF-8.
fn quote_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    for (at, c) in path.char_indices() {
        if at < i {
            continue;
        }
        let escape = c == '%'
            && bytes.get(at + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(at + 2).is_some_and(u8::is_ascii_hexdigit);
        if escape {
            out.push_str(path.get(at..at + 3).unwrap_or_default());
            i = at + 3;
            continue;
        }
        if c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:/[]@".contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        i = at + c.len_utf8();
    }
    out
}

/// The space-address rule of S1 (noevia-services#239 `checks_first`): the decoded base path
/// names `/dav/spaces/`.
pub fn space_address(base_path: &str) -> bool {
    base_path.contains("/dav/spaces/")
}

/// One WebDAV folder as a corpus.
pub struct WebDavBackend<T: Transport> {
    base_url: String,
    origin_host: String,
    base_path: String,
    raw_base_path: String,
    authorization: Option<String>,
    checks_first: bool,
    transport: T,
    sleep: Box<dyn Fn(f64) + Send + Sync>,
}

impl<T: Transport> std::fmt::Debug for WebDavBackend<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavBackend")
            .field("checks_first", &self.checks_first)
            .finish_non_exhaustive()
    }
}

impl<T: Transport> WebDavBackend<T> {
    /// Named difference (README D9): the base URL must parse as an absolute http(s) URL (httpx
    /// would fail at the first request otherwise).
    pub fn new(
        config: &WebDavConfig,
        transport: T,
        sleep: Box<dyn Fn(f64) + Send + Sync>,
    ) -> Result<Self, Error> {
        let base_url = format!("{}/", config.base_url.trim_end_matches('/'));
        let base_path = format!("{}/", unquote(&url_path(&base_url)).trim_end_matches('/'));
        // httpx refuses a URL holding an ASCII control character (InvalidURL at the request); a
        // base that is not a plain absolute http(s) URL (leading blank, no `//` authority, a query,
        // fragment or backslash) would put the request elsewhere than Python's, so it is refused.
        if base_url
            .chars()
            .any(|c| c.is_ascii_control() || matches!(c, '?' | '#' | '\\'))
            || base_url.starts_with(|c: char| c <= ' ')
            || split_reference(&base_url).0.is_none_or(str::is_empty)
        {
            return Err(Error::Value(
                "WebDAV base_url must be an absolute http(s) URL".into(),
            ));
        }
        let parsed = url::Url::parse(&base_url)
            .map_err(|_| Error::Value("WebDAV base_url is not a valid URL".into()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::Value(
                "WebDAV base_url must use http or https".into(),
            ));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| Error::Value("WebDAV base_url has no host".into()))?;
        let origin_host = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        // httpx: the client's auth when a user name is configured, otherwise the URL's userinfo.
        let (user, password) = if config.username.is_empty() {
            (
                unquote(parsed.username()),
                parsed.password().map(unquote).unwrap_or_default(),
            )
        } else {
            (config.username.clone(), config.password.clone())
        };
        let authorization = (!user.is_empty() || !password.is_empty())
            .then(|| format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))));
        Ok(Self {
            checks_first: space_address(&base_path),
            raw_base_path: split_reference(&base_url).1.to_owned(),
            base_path,
            base_url,
            origin_host,
            authorization,
            transport,
            sleep,
        })
    }

    pub fn checks_first(&self) -> bool {
        self.checks_first
    }

    pub fn base_path(&self) -> &str {
        &self.base_path
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `_path`: each segment percent-encoded, `/` kept.
    fn rel(remote: &str) -> String {
        remote
            .trim_start_matches('/')
            .split('/')
            .map(uri_encode)
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The request path of `remote`: httpx normalises dot segments of the URL it is given.
    /// Named difference (README D12): Python sends whatever the dot segments make of the key;
    /// a key that leaves the configured base (`../other/file`) is refused here.
    fn contained(&self, remote: &str) -> Result<String, Error> {
        let refused = || {
            Error::Value(format!(
                "corpus path escapes configured base: {}",
                crate::py::str_repr(remote)
            ))
        };
        if !plain_key(remote) {
            return Err(refused());
        }
        let path = normalize_path(&format!("{}{}", self.raw_base_path, Self::rel(remote)));
        if !under_base(&normalize_path(&self.raw_base_path), &path) {
            return Err(refused());
        }
        Ok(path)
    }

    fn request(
        &self,
        method: &str,
        remote: &str,
        extra: &[(&str, &str)],
        body: &[u8],
        read_limit: Option<usize>,
    ) -> Result<HttpResponse, Error> {
        let mut headers = vec![
            ("host".to_owned(), self.origin_host.clone()),
            ("accept-encoding".to_owned(), "identity".to_owned()),
        ];
        if let Some(auth) = &self.authorization {
            headers.push(("authorization".into(), auth.clone()));
        }
        headers.extend(
            extra
                .iter()
                .map(|(k, v)| (k.to_lowercase(), (*v).to_owned())),
        );
        let path = self.contained(remote)?;
        let request = HttpRequest {
            method: method.into(),
            path: quote_path(&path),
            query: Vec::new(),
            headers,
            body: body.to_vec(),
        };
        self.transport.send(&request, read_limit)
    }

    fn read(&self, remote: &str, limit: usize) -> Result<FileRead, Error> {
        let response = self.request("GET", remote, &[("Accept", "*/*")], b"", Some(limit))?;
        if response.status == 404 {
            return Ok(None);
        }
        refuse_redirect(&response)?;
        raise_for_status(&response)?;
        if response.body.len() > limit {
            return Err(Error::Value("File exceeds its safety limit".into()));
        }
        let etag = clean_etag(response.header("etag").as_deref());
        Ok(Some((response.body, etag)))
    }

    /// `_ensure_parent_dirs`: MKCOL each missing collection, shallowest first (405 = exists).
    fn ensure_parent_dirs(&self, remote: &str) -> Result<(), Error> {
        let parts: Vec<&str> = remote.trim_matches('/').split('/').collect();
        let parents = parts.len().saturating_sub(1);
        for index in 1..=parents {
            let directory = parts.get(..index).unwrap_or_default().join("/");
            let response = self.request("MKCOL", &format!("{directory}/"), &[], b"", None)?;
            refuse_redirect(&response)?;
            if matches!(response.status, 201 | 405) {
                continue;
            }
            raise_for_status(&response)?;
        }
        Ok(())
    }

    /// `_occupied` (S1): whether anything is at the path (HEAD; a 425 file still being
    /// processed counts as present).
    fn occupied(&self, remote: &str) -> Result<bool, Error> {
        let response = self.request("HEAD", remote, &[], b"", Some(0))?;
        refuse_redirect(&response)?;
        match response.status {
            200 | 425 => Ok(true),
            404 => Ok(false),
            _ => raise_for_status(&response).map(|()| true),
        }
    }
}

fn dav_child<'a, 'b>(
    node: roxmltree::Node<'a, 'b>,
    local: &str,
) -> Option<roxmltree::Node<'a, 'b>> {
    node.children().find(|c| {
        c.is_element() && c.tag_name().namespace() == Some(DAV) && c.tag_name().name() == local
    })
}

/// ElementTree `.text`: the character data before the first child element.
fn text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            out.push_str(child.text().unwrap_or_default());
        }
    }
    out
}

/// `findtext(tag)`: `None` when no such child, its text (maybe empty) otherwise.
fn find_text(node: roxmltree::Node<'_, '_>, local: &str) -> Option<String> {
    dav_child(node, local).map(text)
}

/// `encodings.normalize_encoding` + the codec registry's lower-casing: runs of characters other
/// than ASCII letters, digits and `.` become one `_` (none at either end).
fn normalize_encoding(name: &str) -> String {
    let mut out = String::new();
    let mut punct = false;
    for c in name.chars() {
        if c.is_alphanumeric() || c == '.' {
            if punct && !out.is_empty() {
                out.push('_');
            }
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            }
            punct = false;
        } else {
            punct = true;
        }
    }
    out
}

const LATIN_1: [&str; 13] = [
    "latin_1",
    "8859",
    "cp819",
    "csisolatin1",
    "ibm819",
    "iso8859",
    "iso8859_1",
    "iso_8859_1",
    "iso_8859_1_1987",
    "iso_ir_100",
    "l1",
    "latin",
    "latin1",
];
const ASCII: [&str; 13] = [
    "ascii",
    "646",
    "ansi_x3.4_1968",
    "ansi_x3_4_1968",
    "ansi_x3.4_1986",
    "cp367",
    "csascii",
    "ibm367",
    "iso646_us",
    "iso_646.irv_1991",
    "iso_ir_6",
    "us",
    "us_ascii",
];

/// httpx's `.text`: the declared charset (UTF-8 when none or unknown), errors replaced. Named
/// difference (README D9): codecs other than UTF-8, Latin-1 and ASCII are read as UTF-8.
fn text_of(response: &HttpResponse) -> String {
    let charset = response.header("content-type").and_then(|ct| {
        ct.split(';').skip(1).find_map(|param| {
            let (key, value) = param.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| normalize_encoding(value.trim().trim_matches('"')))
        })
    });
    let known = |set: &[&str], name: &str| {
        set.contains(&name) || set.contains(&name.replace('.', "_").as_str())
    };
    match charset.as_deref() {
        Some(name) if known(&LATIN_1, name) => {
            response.body.iter().map(|&b| char::from(b)).collect()
        }
        Some(name) if known(&ASCII, name) => response
            .body
            .iter()
            .map(|&b| {
                if b.is_ascii() {
                    char::from(b)
                } else {
                    '\u{fffd}'
                }
            })
            .collect(),
        _ => String::from_utf8_lossy(&response.body).into_owned(),
    }
}

fn reply(message: &str) -> Error {
    Error::StorageReply(message.into())
}

impl<T: Transport> CorpusBackend for WebDavBackend<T> {
    fn get(&self, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.read(path, DEFAULT_READ_LIMIT)
    }

    fn bounded(&self) -> bool {
        true
    }

    fn get_bounded(
        &self,
        path: &str,
        limit: i64,
    ) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.read(path, usize::try_from(limit).unwrap_or(0))
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error> {
        // Before the parent collections are made: a prefix of an escaping key can lie inside.
        self.contained(path)?;
        let condition = match put.if_match.as_deref() {
            Some(m) => ("If-Match", m),
            None => {
                self.ensure_parent_dirs(path)?;
                ("If-None-Match", put.if_none_match.as_str())
            }
        };
        let headers = [("Content-Type", "text/markdown; charset=utf-8"), condition];
        let check = put.if_match.is_none() && put.if_none_match == "*" && self.checks_first;
        let mut status = 0u16;
        for attempt in 0..put.max_retries {
            // Before every attempt, retries included: that server would not refuse an overwrite.
            if check && self.occupied(path)? {
                return Ok(PutOutcome {
                    ok: false,
                    version: None,
                    status: 412,
                });
            }
            let response = self.request("PUT", path, &headers, data, None)?;
            refuse_redirect(&response)?;
            if matches!(response.status, 200 | 201 | 204) {
                return Ok(PutOutcome {
                    ok: true,
                    version: clean_etag(response.header("etag").as_deref()),
                    status: response.status,
                });
            }
            status = response.status;
            if matches!(status, 412 | 409) || (put.if_match.is_none() && status == 405) {
                (self.sleep)(0.2 * f64::from(attempt + 1));
                continue;
            }
            raise_for_status(&response)?;
        }
        // Named difference (README D9): max_retries=0 answers (False, None, 0); Python raises
        // UnboundLocalError there.
        Ok(PutOutcome {
            ok: false,
            version: None,
            status,
        })
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        let response = self.request("HEAD", path, &[], b"", Some(0))?;
        refuse_redirect(&response)?;
        match response.status {
            200 => Ok(true),
            404 => Ok(false),
            _ => raise_for_status(&response).map(|()| false),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error> {
        // The key as the caller gave it: the trimming below would hide a malformed tail.
        self.contained(path)?;
        let target = format!("{}/", path.trim_end_matches('/'));
        let headers = [("Depth", "1"), ("Content-Type", "application/xml")];
        let response = self.request("PROPFIND", &target, &headers, PROPFIND.as_bytes(), None)?;
        if response.status == 404 {
            return Ok(Vec::new());
        }
        refuse_redirect(&response)?;
        raise_for_status(&response)?;
        let body = text_of(&response);
        let options = roxmltree::ParsingOptions {
            allow_dtd: true,
            ..roxmltree::ParsingOptions::default()
        };
        let doc = roxmltree::Document::parse_with_options(&body, options)
            .map_err(|_| reply("Invalid WebDAV directory response"))?;
        let root = doc.root_element();
        if root.tag_name().namespace() != Some(DAV) || root.tag_name().name() != "multistatus" {
            return Err(reply("Invalid WebDAV directory response"));
        }
        let wanted = path.trim_matches('/');
        let mut entries = Vec::new();
        for item in root.children().filter(|c| {
            c.is_element()
                && c.tag_name().namespace() == Some(DAV)
                && c.tag_name().name() == "response"
        }) {
            let href = find_text(item, "href").unwrap_or_default();
            if href.is_empty() {
                return Err(reply("WebDAV directory response omitted a path"));
            }
            let href_path = unquote(&url_path(&href));
            let Some(rest) = href_path.strip_prefix(self.base_path.as_str()) else {
                return Err(reply("WebDAV directory response escaped its root"));
            };
            let rel = rest.trim_end_matches('/');
            if rel == wanted {
                continue;
            }
            let parent = rel.rsplit_once('/').map_or("", |(p, _)| p);
            if parent != wanted {
                return Err(reply(
                    "WebDAV directory response contained an unrelated path",
                ));
            }
            // A 200 propstat wins; else a 425 one (a file the server is still processing).
            let mut props = None;
            for status in [" 200 ", " 425 "] {
                for propstat in item.children().filter(|c| {
                    c.is_element()
                        && c.tag_name().namespace() == Some(DAV)
                        && c.tag_name().name() == "propstat"
                }) {
                    if find_text(propstat, "status")
                        .unwrap_or_default()
                        .contains(status)
                    {
                        props = dav_child(propstat, "prop");
                        break;
                    }
                }
                if props.is_some() {
                    break;
                }
            }
            let Some(props) = props else {
                return Err(reply("WebDAV directory properties could not be read"));
            };
            let is_dir = dav_child(props, "resourcetype")
                .is_some_and(|r| dav_child(r, "collection").is_some());
            entries.push(Entry {
                name: rel.rsplit('/').next().unwrap_or_default().to_owned(),
                path: rel.to_owned(),
                is_dir,
                etag: clean_etag(find_text(props, "getetag").as_deref()),
                lastmod: find_text(props, "getlastmodified").map_or(Value::Null, Value::String),
            });
        }
        Ok(entries)
    }

    fn close(&self) {}
}
