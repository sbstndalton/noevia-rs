//! `json_decode($raw, true, 512, JSON_THROW_ON_ERROR)` as PHP 8 does it: objects become ordered arrays
//! (a canonical decimal key becomes an integer key, a repeated key keeps its first place and takes the
//! last value), integers that fit a zend_long stay integers and the rest are doubles, at most 512
//! nested arrays/objects, strict UTF-8, no unpaired surrogate escapes, no raw control characters.

use crate::php::{Arr, Key, Val};

const DEPTH: usize = 512;

#[derive(Debug, PartialEq)]
pub struct DecodeError;

pub fn decode(raw: &[u8]) -> Result<Val, DecodeError> {
    let text = std::str::from_utf8(raw).map_err(|_| DecodeError)?;
    let mut p = Parser { s: text.as_bytes(), i: 0, depth: 0 };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(DecodeError);
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, lit: &[u8]) -> Result<(), DecodeError> {
        if self.s.get(self.i..self.i + lit.len()) == Some(lit) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(DecodeError)
        }
    }

    fn value(&mut self) -> Result<Val, DecodeError> {
        match self.peek().ok_or(DecodeError)? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Ok(Val::Str(self.string()?)),
            b't' => self.eat(b"true").map(|()| Val::Bool(true)),
            b'f' => self.eat(b"false").map(|()| Val::Bool(false)),
            b'n' => self.eat(b"null").map(|()| Val::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(DecodeError),
        }
    }

    fn enter(&mut self) -> Result<(), DecodeError> {
        if self.depth >= DEPTH {
            return Err(DecodeError);
        }
        self.depth += 1;
        self.i += 1;
        self.ws();
        Ok(())
    }

    fn object(&mut self) -> Result<Val, DecodeError> {
        self.enter()?;
        let mut arr = Arr::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Val::Arr(arr));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(DecodeError);
            }
            let key = self.string()?;
            self.ws();
            self.eat(b":")?;
            self.ws();
            let v = self.value()?;
            arr.set(Key::from_bytes(&key), v);
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.ws();
                }
                Some(b'}') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(Val::Arr(arr));
                }
                _ => return Err(DecodeError),
            }
        }
    }

    fn array(&mut self) -> Result<Val, DecodeError> {
        self.enter()?;
        let mut arr = Arr::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Val::Arr(arr));
        }
        loop {
            let v = self.value()?;
            arr.push(v);
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                    self.ws();
                }
                Some(b']') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(Val::Arr(arr));
                }
                _ => return Err(DecodeError),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, DecodeError> {
        let h = self.s.get(self.i..self.i + 4).ok_or(DecodeError)?;
        let h = std::str::from_utf8(h).map_err(|_| DecodeError)?;
        if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(DecodeError);
        }
        self.i += 4;
        u32::from_str_radix(h, 16).map_err(|_| DecodeError)
    }

    fn string(&mut self) -> Result<Vec<u8>, DecodeError> {
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let c = self.peek().ok_or(DecodeError)?;
            self.i += 1;
            match c {
                b'"' => return Ok(out),
                0..=0x1f => return Err(DecodeError),
                b'\\' => {
                    let e = self.peek().ok_or(DecodeError)?;
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xd800..0xdc00).contains(&hi) {
                                // A high surrogate must be followed by an escaped low one.
                                self.eat(b"\\u")?;
                                let lo = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&lo) {
                                    return Err(DecodeError);
                                }
                                0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
                            } else if (0xdc00..0xe000).contains(&hi) {
                                return Err(DecodeError);
                            } else {
                                hi
                            };
                            let ch = char::from_u32(code).ok_or(DecodeError)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(DecodeError),
                    }
                }
                _ => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Result<Val, DecodeError> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            _ => return Err(DecodeError),
        }
        let mut is_double = false;
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(DecodeError);
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
            is_double = true;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(DecodeError);
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
            is_double = true;
        }
        let text = std::str::from_utf8(self.s.get(start..self.i).ok_or(DecodeError)?).map_err(|_| DecodeError)?;
        if !is_double {
            if let Ok(n) = text.parse::<i64>() {
                return Ok(Val::Int(n));
            }
        }
        text.parse::<f64>().map(Val::Float).map_err(|_| DecodeError)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;

    fn d(s: &str) -> Result<Val, DecodeError> {
        decode(s.as_bytes())
    }

    #[test]
    fn objects_keep_order_and_turn_numeric_keys_into_integers() {
        let v = d(r#"{"b":1,"0":2,"a":3,"b":4}"#).unwrap();
        let a = v.as_arr().unwrap();
        let keys: Vec<_> = a.keys().cloned().collect();
        assert_eq!(keys, vec![Key::Str(b"b".to_vec()), Key::Int(0), Key::Str(b"a".to_vec())]);
        assert_eq!(a.get("b"), Some(&Val::Int(4)));
        assert!(d(r#"{"0":"x","1":"y"}"#).unwrap().as_arr().unwrap().is_list());
        assert!(d("{}").unwrap().as_arr().unwrap().is_list());
    }

    #[test]
    fn numbers() {
        // "-0" (int 0 or float -0.0 in PHP) and the case of literals are left to tests/php_differential.rs.
        assert_eq!(d("9223372036854775807").unwrap(), Val::Int(i64::MAX));
        assert_eq!(d("-9223372036854775808").unwrap(), Val::Int(i64::MIN));
        assert_eq!(d("9223372036854775808").unwrap(), Val::Float(9223372036854775808.0));
        assert_eq!(d("1.0").unwrap(), Val::Float(1.0));
        assert_eq!(d("1e2").unwrap(), Val::Float(100.0));
        assert_eq!(d("1e400").unwrap(), Val::Float(f64::INFINITY));
        for bad in ["01", "1.", ".5", "+1", "-", "1e", "0x1", "NaN", "Infinity"] {
            assert!(d(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn strings() {
        assert_eq!(d(r#""aé😀\/\n""#).unwrap(), Val::Str("aé😀/\n".as_bytes().to_vec()));
        assert_eq!(d(r#""\u0000""#).unwrap(), Val::Str(vec![0]));
        for bad in [r#""\ud800""#, r#""\udc00""#, r#""\ud800A""#, "\"\t\"", r#""\x""#, r#""abc"#, r#""\u12g4""#] {
            assert!(d(bad).is_err(), "{bad}");
        }
        assert!(decode(b"\"\xff\"").is_err());
    }

    #[test]
    fn structure_and_depth() {
        assert!(d(" [1, {\"a\": [true, false, null]}] \r\n").is_ok());
        for bad in ["", " ", "[1,]", "{\"a\":1,}", "[1 2]", "{\"a\" 1}", "{1:2}", "\u{feff}{}", "[]x", "tru", "nul"] {
            assert!(d(bad).is_err(), "{bad:?}");
        }
        let ok = "[".repeat(512) + &"]".repeat(512);
        assert!(d(&ok).is_ok());
        let deep = "[".repeat(513) + &"]".repeat(513);
        assert!(d(&deep).is_err());
        let mixed = "{\"a\":".repeat(511) + "[[]]" + &"}".repeat(511);
        assert!(d(&mixed).is_err());
    }
}
