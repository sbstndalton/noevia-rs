//! The worker half of the conversion protocol (port of noevia-services docling/isolated_worker.py):
//! one JSON request per line in, one length-prefixed JSON reply per request out. The native server
//! (crates/docling-service) is the parent; this is what a worker built on [`crate::extract`] answers.
//!
//! Replies are `{"ready": true}` once, then `{"ok": <result>}` or `{"error": true}` (no message:
//! exception text can quote document content). Each is a 4-byte big-endian length and that many bytes
//! of JSON, written as Python's `json.dumps` writes it (ASCII only, `", "` and `": "`), so a frame is
//! byte-for-byte the frame the Python worker sends.
//!
//! Named differences from `json.loads` on the request line, none of which the native server ever
//! writes: NaN/Infinity tokens, numbers beyond f64 (`1e400`), lone-surrogate escapes (`"\ud800"`), a
//! byte-order mark or UTF-16/32 text, and nesting deeper than serde_json's 128 levels refuse the line
//! (Python reads them); a page bound beyond i64 is not an integer here (Python's is), so the range is
//! ignored.

use serde::Serialize;
use serde_json::Value;

/// One conversion request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub path: String,
    pub name: String,
    /// `"figures": true` exactly (any other value, `1` included, is no).
    pub figures: bool,
    /// `"pages": [first, last]` when both are integers (not booleans or floats), at least 1, in order;
    /// anything else is ignored and the default range applies.
    pub pages: Option<(i64, i64)>,
}

/// isolated_worker.py's reading of a request line. `None` = the worker answers `{"error": true}` (not
/// JSON, not an object, no path or name, or a path or name that is not a string: Python would hand it
/// on and fail in the name check or the conversion).
pub fn parse_request(line: &[u8]) -> Option<Request> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let object = value.as_object()?;
    let path = object.get("path")?.as_str()?.to_owned();
    let name = object.get("name")?.as_str()?.to_owned();
    let figures = object.get("figures") == Some(&Value::Bool(true));
    let pages = match object
        .get("pages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        Some([first, last]) => match (first.as_i64(), last.as_i64()) {
            (Some(first), Some(last)) if first >= 1 && first <= last => Some((first, last)),
            _ => None,
        },
        _ => None,
    };
    Some(Request {
        path,
        name,
        figures,
        pages,
    })
}

/// A reply frame: 4-byte big-endian length, then Python-`json.dumps`-shaped JSON.
pub fn frame(json: &str) -> Vec<u8> {
    // Python's struct.pack refuses such a length and the worker sends the error frame instead.
    let Ok(length) = u32::try_from(json.len()) else {
        return error();
    };
    let mut out = Vec::with_capacity(json.len() + 4);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(json.as_bytes());
    out
}

/// `{"ready": true}`.
pub fn ready() -> Vec<u8> {
    frame("{\"ready\": true}")
}

/// `{"error": true}`.
pub fn error() -> Vec<u8> {
    frame("{\"error\": true}")
}

/// `{"ok": result}`; a result that cannot be written is `{"error": true}`, as in the Python worker.
pub fn ok<T: Serialize>(result: &T) -> Vec<u8> {
    #[derive(Serialize)]
    struct Reply<'a, T> {
        ok: &'a T,
    }
    match serde_json::to_string(&Reply { ok: result }) {
        Ok(compact) => frame(&python_dumps(&compact)),
        Err(_) => error(),
    }
}

/// Python's default `json.dumps` text from serde_json's compact text: `", "` and `": "` between items
/// and every character outside printable ASCII (DEL included) as `\uXXXX`, astral ones as a lower-case
/// surrogate pair. serde_json's own escapes (`\"`, `\\`, `\n`, `\u001f`, …) are already Python's.
pub fn python_dumps(compact: &str) -> String {
    let mut out = String::with_capacity(compact.len() + compact.len() / 8);
    let mut in_string = false;
    let mut escaped = false;
    for c in compact.chars() {
        if in_string {
            if escaped {
                escaped = false;
                out.push(c);
            } else if c == '\\' {
                escaped = true;
                out.push(c);
            } else if c == '"' {
                in_string = false;
                out.push(c);
            } else if (' '..='~').contains(&c) {
                out.push(c);
            } else {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        } else {
            match c {
                '"' => {
                    in_string = true;
                    out.push(c);
                }
                ',' => out.push_str(", "),
                ':' => out.push_str(": "),
                _ => out.push(c),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_read_like_the_python_worker() {
        let read = |line: &str| parse_request(line.as_bytes());
        assert_eq!(
            read(r#"{"path":"/t/a.pdf","name":"a.pdf"}"#),
            Some(Request {
                path: "/t/a.pdf".into(),
                name: "a.pdf".into(),
                figures: false,
                pages: None
            })
        );
        let full = read(r#"{"path":"p","name":"n.pdf","figures":true,"pages":[2,5]}"#);
        assert_eq!(
            full.map(|r| (r.figures, r.pages)),
            Some((true, Some((2, 5))))
        );
        for pages in [
            "[2]", "[5,2]", "[0,3]", "[1.0,3]", "[true,3]", "[1,2,3]", "\"1-3\"", "null",
        ] {
            let line = format!(r#"{{"path":"p","name":"n.pdf","pages":{pages}}}"#);
            assert_eq!(read(&line).and_then(|r| r.pages), None, "{pages}");
        }
        for figures in ["1", "\"true\"", "false", "null"] {
            let line = format!(r#"{{"path":"p","name":"n.pdf","figures":{figures}}}"#);
            assert_eq!(read(&line).map(|r| r.figures), Some(false), "{figures}");
        }
        for bad in [
            "",
            "\n",
            "[]",
            "{}",
            r#"{"path":"p"}"#,
            r#"{"path":1,"name":"n.pdf"}"#,
            r#"{"path":"p","name":null}"#,
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        // Last duplicate wins, as in json.loads.
        assert_eq!(
            read(r#"{"path":"a","path":"b","name":"n"}"#).map(|r| r.path),
            Some("b".into())
        );
    }

    #[test]
    fn frames_are_pythons() {
        assert_eq!(ready(), [&[0, 0, 0, 15][..], b"{\"ready\": true}"].concat());
        assert_eq!(error(), [&[0, 0, 0, 15][..], b"{\"error\": true}"].concat());
        assert_eq!(
            python_dumps(r#"{"a":[1,2],"b":"x,y: \"q\" \\ é😀\u001f"}"#),
            "{\"a\": [1, 2], \"b\": \"x,y: \\\"q\\\" \\\\ \\u00e9\\ud83d\\ude00\\u001f\"}"
        );
        assert_eq!(python_dumps("\"\u{7f}\""), "\"\\u007f\"");
        let framed = ok(&serde_json::json!({"n": 1}));
        assert_eq!(
            framed,
            [&[0, 0, 0, 16][..], b"{\"ok\": {\"n\": 1}}"].concat()
        );
    }
}
