//! The few Python behaviours the backends depend on: `str.isspace`/`strip`, `repr(str)`,
//! truthiness and `str()` of a JSON value, and `json.dumps(..., sort_keys=True)` for the
//! import fingerprint. `is_space`, `printable` and `str_repr` follow
//! crates/diary-retrieval/src/embedding/pystr.rs (same rules, recorded there).

use serde_json::Value;
use std::fmt::Write as _;

/// `str.isspace`: the Unicode White_Space characters plus `\x1c`-`\x1f`.
pub fn is_space(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | '\u{001c}'..='\u{001f}' | ' ' | '\u{0085}' | '\u{00a0}'
        | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// `str.strip()` with no argument.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.isprintable`, decided without the full Unicode category tables: ASCII exactly, C1
/// controls, the Zs / Zl / Zp spaces, the format (Cf) characters and private use (Co)
/// exactly; unassigned (Cn) characters count as printable (Python does not).
fn printable(c: char) -> bool {
    if c.is_ascii() {
        return (' '..='~').contains(&c);
    }
    let format = matches!(c, '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{890}'..='\u{891}'
        | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}'
        | '\u{e0020}'..='\u{e007f}');
    let private = matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}');
    !(c.is_control() || (is_space(c) && c != '\u{0085}') || format || private)
}

/// `repr(str)`.
pub fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            c if c == quote || c == '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if printable(c) => out.push(c),
            c => {
                let n = u32::from(c);
                let _ = if n <= 0xff {
                    write!(out, "\\x{n:02x}")
                } else if n <= 0xffff {
                    write!(out, "\\u{n:04x}")
                } else {
                    write!(out, "\\U{n:08x}")
                };
            }
        }
    }
    out.push(quote);
    out
}

/// Python truthiness of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `str(value)` for the scalar JSON values a configuration holds; `None` for containers
/// (their Python `str()` is a repr this port does not reproduce).
pub fn scalar_str(v: &Value) -> Option<String> {
    Some(match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        Value::Number(n) => float_repr(n.as_f64()?),
        Value::Array(_) | Value::Object(_) => return None,
    })
}

/// `repr(float)`: shortest round-trip digits, exponent form below 1e-4 and from 1e16.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let a = x.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let s = format!("{x:e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        return format!(
            "{mantissa}e{}{:02}",
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        );
    }
    let s = format!("{x}");
    if s.contains('.') {
        s
    } else {
        format!("{s}.0")
    }
}

/// `float(value)` for a configuration value: numbers and booleans as Python converts them,
/// strings with Python's float grammar (surrounding whitespace, `_` between digits,
/// inf/infinity/nan in any case). Non-ASCII digits are refused (Python accepts them).
pub fn to_float(v: &Value) -> Result<f64, crate::Error> {
    match v {
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| crate::Error::Value("number out of range".into())),
        Value::String(s) => parse_float(s).ok_or_else(|| {
            crate::Error::Value(format!(
                "could not convert string to float: {}",
                str_repr(s)
            ))
        }),
        Value::Null => Err(crate::Error::Type(
            "float() argument must be a string or a real number, not 'NoneType'".into(),
        )),
        Value::Array(_) => Err(crate::Error::Type(
            "float() argument must be a string or a real number, not 'list'".into(),
        )),
        Value::Object(_) => Err(crate::Error::Type(
            "float() argument must be a string or a real number, not 'dict'".into(),
        )),
    }
}

fn parse_float(s: &str) -> Option<f64> {
    let t = strip(s);
    if t.is_empty() || !t.is_ascii() {
        return None;
    }
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let lower = body.to_ascii_lowercase();
    if matches!(lower.as_str(), "inf" | "infinity" | "nan") {
        return t.parse().ok();
    }
    if !body
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-' | b'_'))
    {
        return None;
    }
    let bytes = t.as_bytes();
    let mut clean = String::with_capacity(t.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let before = i
                .checked_sub(1)
                .and_then(|j| bytes.get(j))
                .is_some_and(u8::is_ascii_digit);
            let after = bytes.get(i + 1).is_some_and(u8::is_ascii_digit);
            if !before || !after {
                return None;
            }
            continue;
        }
        clean.push(b as char);
    }
    clean.parse().ok()
}

/// `urllib.parse.unquote(s)`: `%XX` escapes inside each run of ASCII characters are decoded as
/// UTF-8 with replacement; anything else (an invalid escape, non-ASCII text) is kept.
pub fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut run: Vec<u8> = Vec::new();
    let hex = |b: u8| char::from(b).to_digit(16);
    let flush = |run: &mut Vec<u8>, out: &mut String| {
        let bytes = std::mem::take(run);
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while let Some(&b) = bytes.get(i) {
            let pair = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            );
            match (b, pair) {
                (b'%', (Some(hi), Some(lo))) => {
                    decoded.push(u8::try_from(hi * 16 + lo).unwrap_or(0));
                    i += 3;
                }
                _ => {
                    decoded.push(b);
                    i += 1;
                }
            }
        }
        out.push_str(&String::from_utf8_lossy(&decoded));
    };
    for c in s.chars() {
        if c.is_ascii() {
            run.push(c as u8);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// `json.dumps(value, sort_keys=True)` with the default `ensure_ascii=True` and separators
/// `", "` / `": "`, for strings, integers, booleans, null, arrays and objects.
pub fn dumps_sorted(v: &Value) -> String {
    let mut out = String::new();
    dump(v, &mut out);
    out
}

fn dump(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_f64() {
            Some(f) if !(n.is_i64() || n.is_u64()) => out.push_str(&float_repr(f)),
            _ => out.push_str(&n.to_string()),
        },
        Value::String(s) => dump_str(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump_str(key, out);
                out.push_str(": ");
                dump(value, out);
            }
            out.push('}');
        }
    }
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dumps_matches_python_for_the_fingerprint_shapes() {
        let v = json!({"files": [{"sha256": "ab", "path": "Ü 😀\u{7f}\"\\\n", "bytes": 3}], "directories": []});
        assert_eq!(
            dumps_sorted(&v),
            r#"{"directories": [], "files": [{"bytes": 3, "path": "\u00dc \ud83d\ude00\u007f\"\\\n", "sha256": "ab"}]}"#
        );
    }

    #[test]
    fn floats_follow_python_grammar() {
        for (text, want) in [
            (" 2.5 ", Some(2.5)),
            ("1_0", Some(10.0)),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("1_.5", None),
            ("Infinity", Some(f64::INFINITY)),
            ("-iNf", Some(f64::NEG_INFINITY)),
            (".5", Some(0.5)),
            ("5.", Some(5.0)),
            ("1e3", Some(1000.0)),
            ("soon", None),
            ("", None),
            ("0x10", None),
        ] {
            assert_eq!(parse_float(text), want, "{text:?}");
        }
        assert!(parse_float("nan").is_some_and(f64::is_nan));
    }

    #[test]
    fn unquote_like_python() {
        assert_eq!(unquote("a%20b%2Fc"), "a b/c");
        assert_eq!(unquote("%C3%A9t%C3"), "\u{e9}t\u{fffd}");
        assert_eq!(unquote("%zz%4"), "%zz%4");
        assert_eq!(unquote("%C3\u{e9}%A9"), "\u{fffd}\u{e9}\u{fffd}");
        assert_eq!(unquote("s1%24p1"), "s1$p1");
    }

    #[test]
    fn repr_quotes_like_python() {
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(str_repr("a'\"b"), "'a\\'\"b'");
        assert_eq!(str_repr("l\u{f6}kal\u{200b}\0"), "'l\u{f6}kal\\u200b\\x00'");
        assert_eq!(float_repr(15.0), "15.0");
        assert_eq!(float_repr(1e16), "1e+16");
        assert_eq!(float_repr(0.25), "0.25");
    }
}
