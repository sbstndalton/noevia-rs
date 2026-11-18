//! Hrefs as the tools show and take them: paths relative to the account's calendar (or address
//! book) home, never absolute URLs or absolute paths.
//!
//! A href keeps the server's percent-encoding (so it can be sent back as it came) and is checked
//! on its decoded form: every `%` starts a valid escape, the decoded text is UTF-8 with no control
//! character, and no segment decodes to `.`, `..`, or anything holding `/` or `\`. The decoded path
//! must also be one the storage path rule (`storage-path`) keeps unchanged: no empty segment, no
//! leading or trailing white space, at most 500 UTF-16 units.

/// The longest href accepted, in bytes.
pub const MAX_HREF_BYTES: usize = 500;
/// The most segments in a href.
pub const MAX_SEGMENTS: usize = 8;

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode one segment; `None` for a bad escape, invalid UTF-8, a control character, or a
/// decoded `/` or `\`.
pub fn decode_segment(segment: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut iter = segment.bytes();
    while let Some(b) = iter.next() {
        if b == b'%' {
            let high = hex(iter.next()?)?;
            let low = hex(iter.next()?)?;
            bytes.push(high * 16 + low);
        } else {
            bytes.push(b);
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return None;
    }
    Some(text)
}

/// The segments of a relative href, and whether it ends in `/`; `None` when it breaks a rule.
fn segments(href: &str) -> Option<(Vec<&str>, bool)> {
    if href.is_empty()
        || href.len() > MAX_HREF_BYTES
        || href.starts_with('/')
        || href
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#' | '"'))
    {
        return None;
    }
    let trailing = href.ends_with('/');
    let body = href.strip_suffix('/').unwrap_or(href);
    let parts: Vec<&str> = body.split('/').collect();
    if parts.is_empty() || parts.len() > MAX_SEGMENTS {
        return None;
    }
    // A first segment with a colon reads as a URL scheme (`https:`, `mailto:`).
    if parts.first().is_some_and(|first| first.contains(':')) {
        return None;
    }
    let mut decoded = Vec::with_capacity(parts.len());
    for part in &parts {
        let text = decode_segment(part)?;
        if text.is_empty() || text == "." || text == ".." {
            return None;
        }
        decoded.push(text);
    }
    let joined = decoded.join("/");
    if storage_path::safe_relative_path(&joined).ok()? != joined {
        return None;
    }
    Some((parts, trailing))
}

/// A calendar (collection) href: one segment, given with or without its trailing `/`; returned
/// with it.
pub fn calendar(href: &str) -> Option<String> {
    let (parts, _) = segments(href.trim())?;
    match parts.as_slice() {
        [one] => Some(format!("{one}/")),
        _ => None,
    }
}

/// An object href: a calendar's segment and the object's name (at least two segments), with no
/// trailing `/`.
pub fn object(href: &str) -> Option<String> {
    let href = href.trim();
    let (parts, trailing) = segments(href)?;
    if trailing || parts.len() < 2 {
        return None;
    }
    Some(href.to_owned())
}

/// The path a request for `href` goes to: the home's path and `href` (already checked).
pub fn request_path(home_path: &str, href: &str) -> String {
    format!("{}/{href}", home_path.trim_end_matches('/'))
}

/// The path of an address: an absolute path as it is, or an `http(s)` URL's path; without query
/// or fragment. `None` for anything else.
fn path_of(address: &str) -> Option<&str> {
    let address = address.trim();
    let path = if address.starts_with('/') {
        address
    } else {
        let lower = address.get(..8).unwrap_or(address).to_ascii_lowercase();
        let after = if lower.starts_with("https://") {
            address.get(8..)?
        } else if lower.starts_with("http://") {
            address.get(7..)?
        } else {
            return None;
        };
        let slash = after.find('/')?;
        after.get(slash..)?
    };
    let end = path.find(['?', '#']).unwrap_or(path.len());
    path.get(..end)
}

/// A calendar or address-book home: where the tools' hrefs are relative to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    /// The decoded segments of the home's path.
    decoded: Vec<String>,
}

impl Home {
    /// The home at `address` (an absolute path or an `http(s)` URL); `None` for a path with no
    /// segment (`/`, `https://host/`): every href on the server would be "inside" it.
    pub fn new(address: &str) -> Option<Self> {
        let path = path_of(address)?;
        let decoded = path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(decode_segment)
            .collect::<Option<Vec<_>>>()?;
        if decoded.is_empty() || decoded.iter().any(|s| s == "." || s == "..") {
            return None;
        }
        Some(Self { decoded })
    }

    /// Whether a response href (absolute path or URL) is this home or under it, segments compared
    /// decoded.
    pub fn contains(&self, response_href: &str) -> bool {
        let Some(path) = path_of(response_href) else {
            return false;
        };
        let raw: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        raw.len() >= self.decoded.len()
            && raw.iter().zip(&self.decoded).all(|(segment, wanted)| {
                decode_segment(segment).as_deref() == Some(wanted.as_str())
            })
    }

    /// A response href (absolute path or URL) as a href relative to this home, keeping the
    /// server's percent-encoding; `None` for the home itself, anything outside it, or a href the
    /// tools would refuse. Segments compare decoded, so `%40` and `@` are the same.
    pub fn relative(&self, response_href: &str) -> Option<String> {
        let path = path_of(response_href)?;
        let trailing = path.ends_with('/');
        let raw: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let (head, rest) = raw.split_at_checked(self.decoded.len())?;
        if rest.is_empty() {
            return None;
        }
        for (segment, wanted) in head.iter().zip(&self.decoded) {
            if decode_segment(segment).as_deref() != Some(wanted.as_str()) {
                return None;
            }
        }
        let mut relative = rest.join("/");
        if trailing {
            relative.push('/');
        }
        segments(&relative)?;
        Some(relative)
    }
}
