//! `s3_storage.py`: the S3-compatible corpus backend (path-style addressing, optional SigV4,
//! guarded conditional writes). The HTTP exchange goes through a caller-supplied
//! [`Transport`]; the clock, the probe id and the retry sleep are injected too, so a recorded
//! stub can replay it exactly.

use crate::http::{raise_for_status, refuse_redirect, HttpRequest, HttpResponse, Transport};
use crate::py::strip;
use crate::{CorpusBackend, Entry, Error, FileRead, Put, PutOutcome};
use hmac::{Hmac, Mac};
use s3_sign::{cmp_utf16, js_trim, sha256_hex, uri_encode, ALGORITHM, DEFAULT_REGION};
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Reads that set no budget of their own (get, get_text, put's pre-read) stop at 64 MiB.
pub const DEFAULT_READ_LIMIT: usize = 64 * 1024 * 1024;
pub const MUST_ENFORCE: &str =
    "S3 storage must enforce atomic conditional writes (If-Match and If-None-Match)";
pub const NEEDS_DELETE: &str =
    "S3 storage needs DeleteObject permission to clean up its conditional-write probe";
pub const NO_ETAG: &str = "S3 storage did not report an ETag for the written object; conditional updates cannot be verified against this server.";
const BAD_PAGINATION: &str = "S3 returned invalid listing pagination";

/// The connection settings `S3CorpusBackend(...)` takes (the timeout belongs to the transport).
#[derive(Clone, Default)]
pub struct S3Config {
    pub endpoint_url: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    pub prefix: String,
    pub session_token: String,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint_url", &"<redacted>")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// The injected time and identity sources.
pub struct Hooks {
    /// `x-amz-date` now (`YYYYMMDDTHHMMSSZ`, UTC).
    pub amz_date: Box<dyn Fn() -> String + Send + Sync>,
    /// A fresh 32-hex-digit probe id (`uuid4().hex`).
    pub probe_id: Box<dyn Fn() -> String + Send + Sync>,
    /// Sleep this many seconds between put attempts.
    pub sleep: Box<dyn Fn(f64) + Send + Sync>,
}

/// The parts of the endpoint the backend keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub scheme: String,
    /// The Host value the client sends: lower case, IDNA, default port dropped.
    pub host: String,
    pub base: String,
}

/// `urlparse(endpoint)` + `httpx.URL(f"{scheme}://{netloc}").netloc`. Named difference (README
/// D8): only http and https are accepted (httpx fails other schemes at the first request), and
/// host normalisation is the WHATWG URL parser's (IDNA via UTS 46; Python uses IDNA 2008).
pub fn endpoint(endpoint_url: &str) -> Result<Endpoint, Error> {
    let full = if endpoint_url.contains("://") {
        endpoint_url.to_owned()
    } else {
        format!("https://{endpoint_url}")
    };
    // urlsplit: leading C0 controls and spaces are stripped, tab / CR / LF removed anywhere.
    let full: String = full
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let (scheme, rest) = full.split_once("://").unwrap_or(("", full.as_str()));
    let scheme_ok = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    let netloc = if scheme_ok {
        rest.split(['/', '?', '#']).next().unwrap_or_default()
    } else {
        ""
    };
    if netloc.contains('@') {
        return Err(Error::Value(
            "S3 endpoint_url must not contain credentials; use access_key and secret_key".into(),
        ));
    }
    let scheme = if scheme_ok {
        scheme.to_ascii_lowercase()
    } else {
        "https".into()
    };
    let no_host = || Error::Value("S3 endpoint_url has no host".into());
    if netloc.is_empty() {
        return Err(no_host());
    }
    if scheme != "http" && scheme != "https" {
        return Err(Error::Value(
            "S3 endpoint_url must use http or https".into(),
        ));
    }
    let parsed = url::Url::parse(&format!("{scheme}://{netloc}/")).map_err(|e| match e {
        url::ParseError::EmptyHost => no_host(),
        _ => Error::Value("S3 endpoint_url is not a valid URL".into()),
    })?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(no_host)?;
    let host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Ok(Endpoint {
        base: format!("{scheme}://{host}"),
        scheme,
        host,
    })
}

/// `clean_etag`: the quoted form used in If-Match comparisons (`None` and `""` pass through).
pub fn clean_etag(etag: Option<&str>) -> Option<String> {
    match etag {
        None => None,
        Some("") => Some(String::new()),
        Some(e) => Some(format!("\"{}\"", strip(e).trim_matches('"'))),
    }
}

/// `canonical_query`: pairs ordered by key, then value, in UTF-16 code units, each encoded.
fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs: Vec<&(String, String)> = query.iter().collect();
    pairs.sort_by(|a, b| cmp_utf16(&a.0, &b.0).then_with(|| cmp_utf16(&a.1, &b.1)));
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", uri_encode(k), uri_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn hmac(key: &[u8], msg: &str) -> Vec<u8> {
    // HMAC accepts keys of any length; new_from_slice cannot fail for it.
    let Ok(mut mac) = <Hmac<Sha256> as Mac>::new_from_slice(key) else {
        return Vec::new(); // unreachable: HMAC takes keys of any length
    };
    mac.update(msg.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// One S3 bucket (and key prefix) as a corpus.
pub struct S3Backend<T: Transport> {
    endpoint: Endpoint,
    bucket: String,
    prefix: String,
    region: String,
    access_key: String,
    secret_key: String,
    session_token: String,
    transport: T,
    hooks: Hooks,
    conditions_checked: Mutex<bool>,
}

impl<T: Transport> std::fmt::Debug for S3Backend<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Backend")
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl<T: Transport> S3Backend<T> {
    pub fn new(config: &S3Config, transport: T, hooks: Hooks) -> Result<Self, Error> {
        Ok(Self {
            endpoint: endpoint(&config.endpoint_url)?,
            bucket: config.bucket.trim_matches('/').to_owned(),
            prefix: config.prefix.trim_matches('/').to_owned(),
            region: if config.region.is_empty() {
                DEFAULT_REGION.into()
            } else {
                config.region.clone()
            },
            access_key: config.access_key.clone(),
            secret_key: config.secret_key.clone(),
            session_token: config.session_token.clone(),
            transport,
            hooks,
            conditions_checked: Mutex::new(false),
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    fn key(&self, remote: &str) -> String {
        let clean = remote.trim_start_matches('/');
        if self.prefix.is_empty() {
            clean.to_owned()
        } else {
            format!("{}/{clean}", self.prefix)
        }
    }

    fn path(&self, key: &str) -> String {
        let joined = format!("{}/{key}", self.bucket);
        format!(
            "/{}",
            joined
                .split('/')
                .map(uri_encode)
                .collect::<Vec<_>>()
                .join("/")
        )
    }

    /// `_signed_headers`: the extra headers are signed and sent too.
    fn signed_headers(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        payload: &[u8],
        extra: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        let amz_date = (self.hooks.amz_date)();
        let date_stamp: String = amz_date.chars().take(8).collect();
        let payload_hash = sha256_hex(payload);
        let mut signed: BTreeMap<String, String> = BTreeMap::new();
        signed.insert("host".into(), self.endpoint.host.clone());
        signed.insert("x-amz-content-sha256".into(), payload_hash.clone());
        signed.insert("x-amz-date".into(), amz_date.clone());
        if !self.session_token.is_empty() {
            signed.insert("x-amz-security-token".into(), self.session_token.clone());
        }
        for (k, v) in extra {
            signed.insert(k.to_lowercase(), (*v).to_owned());
        }
        let canonical_headers: String = signed
            .iter()
            .map(|(k, v)| format!("{k}:{}\n", js_trim(v)))
            .collect();
        let signed_names = signed.keys().cloned().collect::<Vec<_>>().join(";");
        let canonical_request = [
            method,
            path,
            &canonical_query(query),
            &canonical_headers,
            &signed_names,
            &payload_hash,
        ]
        .join("\n");
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let string_to_sign = [
            ALGORITHM,
            &amz_date,
            &scope,
            &sha256_hex(canonical_request.as_bytes()),
        ]
        .join("\n");
        let k_date = hmac(format!("AWS4{}", self.secret_key).as_bytes(), &date_stamp);
        let k_region = hmac(&k_date, &self.region);
        let k_service = hmac(&k_region, "s3");
        let k_signing = hmac(&k_service, "aws4_request");
        let signature: String = hmac(&k_signing, &string_to_sign)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut out: Vec<(String, String)> = extra
            .iter()
            .map(|(k, v)| (k.to_lowercase(), (*v).to_owned()))
            .collect();
        out.push(("x-amz-content-sha256".into(), payload_hash));
        out.push(("x-amz-date".into(), amz_date));
        out.push((
            "authorization".into(),
            format!("{ALGORITHM} Credential={}/{scope}, SignedHeaders={signed_names}, Signature={signature}", self.access_key),
        ));
        if !self.session_token.is_empty() {
            out.push(("x-amz-security-token".into(), self.session_token.clone()));
        }
        out
    }

    /// `_request`: one (signed, unless no secret is configured) request; redirects refused.
    fn request(
        &self,
        method: &str,
        key: &str,
        query: &[(String, String)],
        extra: &[(&str, &str)],
        data: &[u8],
        read_limit: Option<usize>,
    ) -> Result<HttpResponse, Error> {
        let path = self.path(key);
        let mut headers = vec![
            ("host".to_owned(), self.endpoint.host.clone()),
            ("accept-encoding".to_owned(), "identity".to_owned()),
        ];
        if self.secret_key.is_empty() {
            headers.extend(
                extra
                    .iter()
                    .map(|(k, v)| (k.to_lowercase(), (*v).to_owned())),
            );
        } else {
            headers.extend(self.signed_headers(method, &path, query, data, extra));
        }
        let request = HttpRequest {
            method: method.into(),
            path,
            query: query.to_vec(),
            headers,
            body: data.to_vec(),
        };
        let response = self.transport.send(&request, read_limit)?;
        refuse_redirect(&response)?;
        Ok(response)
    }

    fn read(&self, remote: &str, limit: usize) -> Result<FileRead, Error> {
        let response = self.request("GET", &self.key(remote), &[], &[], b"", Some(limit))?;
        if response.status == 404 {
            return Ok(None);
        }
        raise_for_status(&response)?;
        if response.body.len() > limit {
            return Err(Error::Value("File exceeds its safety limit".into()));
        }
        let etag = clean_etag(response.header("etag").as_deref());
        Ok(Some((response.body, etag)))
    }

    /// `_verify_conditions`: once per backend, a disposable probe object must see both
    /// preconditions refused (412), and is deleted again.
    fn verify_conditions(&self) -> Result<(), Error> {
        let mut checked = self
            .conditions_checked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *checked {
            return Ok(());
        }
        let key = self.key(&format!(".cowork-probes/{}", (self.hooks.probe_id)()));
        let mut created = false;
        let outcome = (|| -> Result<(), Error> {
            let response =
                self.request("PUT", &key, &[], &[("If-None-Match", "*")], b"probe", None)?;
            raise_for_status(&response)?;
            created = true;
            for condition in [
                ("If-None-Match", "*"),
                ("If-Match", "\"not-the-object-etag\""),
            ] {
                let response = self.request("PUT", &key, &[], &[condition], b"probe", None)?;
                if response.status != 412 {
                    return Err(Error::Runtime(MUST_ENFORCE.into()));
                }
            }
            Ok(())
        })();
        if outcome.is_ok() {
            *checked = true;
        }
        if created {
            // Python's `finally`: a failure here replaces whatever the probe raised.
            let response = self.request("DELETE", &key, &[], &[], b"", None)?;
            if !matches!(response.status, 200 | 204 | 404) {
                *checked = false;
                return Err(Error::Runtime(NEEDS_DELETE.into()));
            }
        }
        outcome
    }

    /// One `ListObjectsV2` page's XML.
    fn page(body: &[u8]) -> Result<String, Error> {
        String::from_utf8(body.to_vec())
            .map_err(|_| Error::Xml("not well-formed (invalid token)".into()))
    }
}

/// ElementTree's view of one element: its tag (`{ns}local`) and text before the first child.
fn tag(node: roxmltree::Node<'_, '_>) -> String {
    let name = node.tag_name();
    match name.namespace() {
        Some(ns) => format!("{{{ns}}}{}", name.name()),
        None => name.name().to_owned(),
    }
}

fn text(node: roxmltree::Node<'_, '_>) -> Option<String> {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            out.push_str(child.text().unwrap_or_default());
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// One parsed child of the (merged) result element.
struct Child {
    tag: String,
    text: Option<String>,
    children: Vec<(String, Option<String>)>,
}

fn children(doc: &roxmltree::Document<'_>) -> (String, Vec<Child>) {
    let root = doc.root_element();
    let kids = root
        .children()
        .filter(roxmltree::Node::is_element)
        .map(|c| Child {
            tag: tag(c),
            text: text(c),
            children: c
                .children()
                .filter(roxmltree::Node::is_element)
                .map(|g| (tag(g), text(g)))
                .collect(),
        })
        .collect();
    (tag(root), kids)
}

fn parse(body: &str) -> Result<roxmltree::Document<'_>, Error> {
    // ElementTree reads a DOCTYPE (internal entities included); roxmltree only with allow_dtd.
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..roxmltree::ParsingOptions::default()
    };
    roxmltree::Document::parse_with_options(body, options).map_err(|e| Error::Xml(e.to_string()))
}

impl<T: Transport> CorpusBackend for S3Backend<T> {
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
        // A negative budget behaves as zero: any byte of body is over it, an empty body is not.
        let limit = if limit < 0 {
            0
        } else {
            usize::try_from(limit).unwrap_or(usize::MAX)
        };
        self.read(path, limit)
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error> {
        self.verify_conditions()?;
        let key = self.key(path);
        let mut status = 0u16;
        for attempt in 0..put.max_retries {
            let current = self.get(path)?;
            let current_etag = current.as_ref().and_then(|(_, e)| e.as_deref());
            let stale = match put.if_match.as_deref() {
                Some(expected) => current_etag != Some(expected),
                None => put.if_none_match == "*" && current.is_some(),
            };
            if stale {
                status = 412;
            } else {
                let condition = match put.if_match.as_deref() {
                    Some(m) => ("If-Match", m),
                    None => ("If-None-Match", put.if_none_match.as_str()),
                };
                let headers = [("Content-Type", "text/markdown; charset=utf-8"), condition];
                let response = self.request("PUT", &key, &[], &headers, data, None)?;
                if matches!(response.status, 200 | 201 | 204) {
                    let mut etag = clean_etag(response.header("etag").as_deref());
                    if etag.is_none() {
                        // Some servers omit the ETag on PUT; a guessed one would never match later.
                        let head = self.request("HEAD", &key, &[], &[], b"", Some(0))?;
                        etag = if head.status == 200 {
                            clean_etag(head.header("etag").as_deref())
                        } else {
                            None
                        };
                    }
                    let Some(etag) = etag else {
                        return Err(Error::Runtime(NO_ETAG.into()));
                    };
                    return Ok(PutOutcome {
                        ok: true,
                        version: Some(etag),
                        status: response.status,
                    });
                }
                status = response.status;
                if !matches!(status, 412 | 409 | 405) {
                    raise_for_status(&response)?;
                }
            }
            (self.hooks.sleep)(0.2 * f64::from(attempt + 1));
        }
        Ok(PutOutcome {
            ok: false,
            version: None,
            status,
        })
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        let response = self.request("HEAD", &self.key(path), &[], &[], b"", Some(0))?;
        match response.status {
            200 => Ok(true),
            404 => Ok(false),
            _ => raise_for_status(&response).map(|()| false),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error> {
        let directory = path.trim_matches('/');
        let full = if self.prefix.is_empty() {
            directory.to_owned()
        } else {
            format!("{}/{directory}", self.prefix)
        };
        let mut query: Vec<(String, String)> = vec![
            ("list-type".into(), "2".into()),
            (
                "prefix".into(),
                if full.is_empty() {
                    String::new()
                } else {
                    format!("{full}/")
                },
            ),
            ("delimiter".into(), "/".into()),
            ("max-keys".into(), "1000".into()),
        ];
        let response = self.request("GET", "", &query, &[], b"", None)?;
        if response.status == 404 {
            return Ok(Vec::new());
        }
        raise_for_status(&response)?;
        let first = Self::page(&response.body)?;
        let doc = parse(&first)?;
        let (root_tag, mut merged) = children(&doc);
        let mut page = merged
            .iter()
            .map(|c| (c.tag.clone(), c.text.clone()))
            .collect::<Vec<_>>();
        let mut tokens: Vec<String> = Vec::new();
        loop {
            // {local name: text} over the latest page's children, the last one winning.
            let local = |name: &str| {
                page.iter()
                    .rev()
                    .find(|(t, _)| t.rsplit('}').next() == Some(name))
                    .map(|(_, v)| v.clone())
            };
            if local("IsTruncated").flatten().as_deref() != Some("true") {
                break;
            }
            let token = match local("NextContinuationToken").flatten() {
                Some(t) if !t.is_empty() && !tokens.contains(&t) => t,
                _ => return Err(Error::Runtime(BAD_PAGINATION.into())),
            };
            tokens.push(token.clone());
            match query.iter_mut().find(|(k, _)| k == "continuation-token") {
                Some(slot) => slot.1 = token,
                None => query.push(("continuation-token".into(), token)),
            }
            let response = self.request("GET", "", &query, &[], b"", None)?;
            raise_for_status(&response)?;
            let text = Self::page(&response.body)?;
            let doc = parse(&text)?;
            let (_, more) = children(&doc);
            page = more
                .iter()
                .map(|c| (c.tag.clone(), c.text.clone()))
                .collect();
            merged.extend(more);
        }
        let ns = root_tag
            .strip_prefix('{')
            .and_then(|t| t.split_once('}'))
            .map(|(ns, _)| ns.to_owned());
        let wanted = |local: &str| match &ns {
            Some(ns) => format!("{{{ns}}}{local}"),
            None => local.to_owned(),
        };
        let find = |child: &Child, local: &str| -> Option<Option<String>> {
            let want = wanted(local);
            child
                .children
                .iter()
                .find(|(t, _)| *t == want)
                .map(|(_, v)| v.clone())
        };
        let stripped = if self.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.prefix)
        };
        let relative = |full: &str| -> String {
            match full.strip_prefix(stripped.as_str()) {
                Some(rest) if !stripped.is_empty() => rest.to_owned(),
                _ => full.to_owned(),
            }
        };
        let mut entries = Vec::new();
        for cp in merged.iter().filter(|c| c.tag == wanted("CommonPrefixes")) {
            let full_dir = find(cp, "Prefix")
                .map(|t| t.unwrap_or_default())
                .unwrap_or_default();
            let rel = relative(full_dir.trim_end_matches('/'));
            if rel.is_empty() {
                continue;
            }
            entries.push(Entry {
                name: rel.rsplit('/').next().unwrap_or_default().to_owned(),
                path: rel,
                etag: None,
                lastmod: Value::Null,
                is_dir: true,
            });
        }
        for c in merged.iter().filter(|c| c.tag == wanted("Contents")) {
            let full_key = find(c, "Key")
                .map(|t| t.unwrap_or_default())
                .unwrap_or_default();
            if full_key.is_empty() || full_key.ends_with('/') {
                continue;
            }
            let rel = relative(&full_key);
            let name = rel.rsplit('/').next().unwrap_or_default().to_owned();
            let parent = rel.rsplit_once('/').map_or("", |(parent, _)| parent);
            if parent != directory {
                continue;
            }
            entries.push(Entry {
                etag: clean_etag(find(c, "ETag").flatten().as_deref()),
                lastmod: find(c, "LastModified")
                    .flatten()
                    .map_or(Value::Null, Value::String),
                is_dir: false,
                path: rel.clone(),
                name,
            });
        }
        entries.sort_by_cached_key(|e| e.name.to_lowercase());
        Ok(entries)
    }

    fn close(&self) {}
}
