//! The part of `JSON.parse` the image checks read: a strict RFC 8259 scanner with V8's acceptance rules.
//!
//! Strings are kept as UTF-16 code units, so a lone surrogate escape (`"\ud800"`) parses as it does in
//! JavaScript; numbers are the correctly rounded `f64` of their lexeme (Rust's `str::parse` rounds as V8
//! does), and a duplicate key replaces the earlier value (last wins). Whitespace is JSON's four bytes only:
//! a byte order mark or any other Unicode space is a syntax error, as in `JSON.parse`.
//!
//! One named difference: nesting deeper than [`MAX_DEPTH`] is refused here, while V8's iterative parser
//! accepts any depth. Every caller treats a refusal as a failed check, so the difference only ever refuses.

/// Deepest nesting accepted (arrays and objects together).
pub const MAX_DEPTH: usize = 512;

/// A parsed JSON value. Object members keep their last value per key, in first-key order.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(Vec<u16>),
    Array(Vec<Value>),
    Object(Vec<(Vec<u16>, Value)>),
}

impl Value {
    /// `value[key]` for an object (the last duplicate); `None` for a missing key or a non-object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => {
                let wanted: Vec<u16> = key.encode_utf16().collect();
                members
                    .iter()
                    .find(|(name, _)| *name == wanted)
                    .map(|(_, value)| value)
            }
            _ => None,
        }
    }

    /// True when this is a string equal to `text`.
    pub fn is_str(&self, text: &str) -> bool {
        match self {
            Value::String(units) => units.iter().copied().eq(text.encode_utf16()),
            _ => false,
        }
    }
}

/// `JSON.parse` refused the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxError;

/// Parse a whole document: one value with optional JSON whitespace around it.
pub fn parse(text: &str) -> Result<Value, SyntaxError> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        at: 0,
    };
    parser.skip_ws();
    let value = parser.value(0)?;
    parser.skip_ws();
    if parser.at != parser.bytes.len() {
        return Err(SyntaxError);
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }

    fn eat(&mut self, byte: u8) -> Result<(), SyntaxError> {
        if self.bump() == Some(byte) {
            Ok(())
        } else {
            Err(SyntaxError)
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &[u8], value: Value) -> Result<Value, SyntaxError> {
        let end = self.at.checked_add(word.len()).ok_or(SyntaxError)?;
        if self.bytes.get(self.at..end) == Some(word) {
            self.at = end;
            Ok(value)
        } else {
            Err(SyntaxError)
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, SyntaxError> {
        match self.peek().ok_or(SyntaxError)? {
            b'n' => self.literal(b"null", Value::Null),
            b't' => self.literal(b"true", Value::Bool(true)),
            b'f' => self.literal(b"false", Value::Bool(false)),
            b'"' => Ok(Value::String(self.string()?)),
            b'-' | b'0'..=b'9' => self.number(),
            b'[' => {
                if depth >= MAX_DEPTH {
                    return Err(SyntaxError);
                }
                self.at += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    self.skip_ws();
                    items.push(self.value(depth + 1)?);
                    self.skip_ws();
                    match self.bump() {
                        Some(b',') => {}
                        Some(b']') => return Ok(Value::Array(items)),
                        _ => return Err(SyntaxError),
                    }
                }
            }
            b'{' => {
                if depth >= MAX_DEPTH {
                    return Err(SyntaxError);
                }
                self.at += 1;
                let mut members: Vec<(Vec<u16>, Value)> = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(Value::Object(members));
                }
                loop {
                    self.skip_ws();
                    if self.peek() != Some(b'"') {
                        return Err(SyntaxError);
                    }
                    let key = self.string()?;
                    self.skip_ws();
                    self.eat(b':')?;
                    self.skip_ws();
                    let value = self.value(depth + 1)?;
                    match members.iter_mut().find(|(name, _)| *name == key) {
                        Some(slot) => slot.1 = value,
                        None => members.push((key, value)),
                    }
                    self.skip_ws();
                    match self.bump() {
                        Some(b',') => {}
                        Some(b'}') => return Ok(Value::Object(members)),
                        _ => return Err(SyntaxError),
                    }
                }
            }
            _ => Err(SyntaxError),
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Result<Value, SyntaxError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(SyntaxError),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return Err(SyntaxError);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return Err(SyntaxError);
            }
        }
        let lexeme = std::str::from_utf8(self.bytes.get(start..self.at).ok_or(SyntaxError)?)
            .map_err(|_| SyntaxError)?;
        // Overflow gives ±infinity and underflow ±0, as in JavaScript.
        lexeme
            .parse::<f64>()
            .map(Value::Number)
            .map_err(|_| SyntaxError)
    }

    fn hex4(&mut self) -> Result<u16, SyntaxError> {
        let mut unit: u16 = 0;
        for _ in 0..4 {
            let digit = match self.bump().ok_or(SyntaxError)? {
                byte @ b'0'..=b'9' => byte - b'0',
                byte @ b'a'..=b'f' => byte - b'a' + 10,
                byte @ b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(SyntaxError),
            };
            unit = (unit << 4) | u16::from(digit);
        }
        Ok(unit)
    }

    fn string(&mut self) -> Result<Vec<u16>, SyntaxError> {
        self.eat(b'"')?;
        let mut units = Vec::new();
        loop {
            let start = self.at;
            // Copy the run up to the next quote, backslash or control byte as text.
            while matches!(self.peek(), Some(byte) if byte != b'"' && byte != b'\\' && byte >= 0x20)
            {
                self.at += 1;
            }
            let run = std::str::from_utf8(self.bytes.get(start..self.at).ok_or(SyntaxError)?)
                .map_err(|_| SyntaxError)?;
            units.extend(run.encode_utf16());
            match self.bump().ok_or(SyntaxError)? {
                b'"' => return Ok(units),
                b'\\' => {
                    let unit = match self.bump().ok_or(SyntaxError)? {
                        b'"' => 0x22,
                        b'\\' => 0x5c,
                        b'/' => 0x2f,
                        b'b' => 0x08,
                        b'f' => 0x0c,
                        b'n' => 0x0a,
                        b'r' => 0x0d,
                        b't' => 0x09,
                        b'u' => self.hex4()?,
                        _ => return Err(SyntaxError),
                    };
                    units.push(unit);
                }
                // An unescaped control character inside a string.
                _ => return Err(SyntaxError),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn accepts_what_json_parse_accepts() {
        assert_eq!(parse(" \t\r\n1 "), Ok(Value::Number(1.0)));
        assert_eq!(parse("-0"), Ok(Value::Number(-0.0)));
        assert_eq!(parse("6.5536e4"), Ok(Value::Number(65536.0)));
        assert_eq!(parse("1e400"), Ok(Value::Number(f64::INFINITY)));
        assert_eq!(parse("\"\\ud800\""), Ok(Value::String(vec![0xd800])));
        assert_eq!(
            parse("\"\\u00e9\u{e9}\""),
            Ok(Value::String(units("\u{e9}\u{e9}")))
        );
        assert_eq!(parse("[]"), Ok(Value::Array(Vec::new())));
        assert_eq!(
            parse("{\"a\":1,\"b\":2,\"a\":3}"),
            Ok(Value::Object(vec![
                (units("a"), Value::Number(3.0)),
                (units("b"), Value::Number(2.0)),
            ]))
        );
        assert_eq!(
            parse("{\"__proto__\":null}").map(|v| v.get("__proto__").cloned()),
            Ok(Some(Value::Null))
        );
    }

    #[test]
    fn refuses_what_json_parse_refuses() {
        for text in [
            "",
            " ",
            "\u{feff}{}",
            "\u{a0}1",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "-",
            "NaN",
            "Infinity",
            "[1,]",
            "{\"a\":1,}",
            "{a:1}",
            "'a'",
            "\"a\nb\"",
            "\"\\x41\"",
            "\"\\u12\"",
            "tru",
            "nulls",
            "[1] [2]",
            "{\"a\" 1}",
            "\"open",
            "\u{b}1",
        ] {
            assert_eq!(parse(text), Err(SyntaxError), "{text:?}");
        }
    }

    #[test]
    fn depth_is_bounded() {
        let ok = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(&ok).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert_eq!(parse(&deep), Err(SyntaxError));
    }
}
