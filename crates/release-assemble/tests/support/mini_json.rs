//! A small JSON reader for the recorded fixtures (objects, arrays, strings, numbers, true/false/null), so the
//! crate needs no JSON dependency (Cargo.lock unchanged). Strings decode as JSON.parse does; a lone surrogate
//! becomes U+FFFD (no fixture has one).
#![allow(dead_code)]

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(v) => Some(v),
            _ => None,
        }
    }
}

pub fn parse(text: &str) -> Result<Json, String> {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    let v = value(&c, &mut i)?;
    ws(&c, &mut i);
    if i != c.len() {
        return Err(format!("trailing text at {i}"));
    }
    Ok(v)
}

fn ws(c: &[char], i: &mut usize) {
    while *i < c.len() && matches!(c[*i], ' ' | '\t' | '\n' | '\r') {
        *i += 1;
    }
}

fn lit(c: &[char], i: &mut usize, word: &str, v: Json) -> Result<Json, String> {
    for ch in word.chars() {
        if c.get(*i) != Some(&ch) {
            return Err(format!("bad literal at {i}"));
        }
        *i += 1;
    }
    Ok(v)
}

fn value(c: &[char], i: &mut usize) -> Result<Json, String> {
    ws(c, i);
    match c.get(*i) {
        Some('{') => {
            *i += 1;
            let mut fields = Vec::new();
            ws(c, i);
            if c.get(*i) == Some(&'}') {
                *i += 1;
                return Ok(Json::Obj(fields));
            }
            loop {
                ws(c, i);
                let Json::Str(k) = string(c, i)? else { unreachable!() };
                ws(c, i);
                if c.get(*i) != Some(&':') {
                    return Err(format!("expected ':' at {i}"));
                }
                *i += 1;
                fields.push((k, value(c, i)?));
                ws(c, i);
                match c.get(*i) {
                    Some(',') => *i += 1,
                    Some('}') => {
                        *i += 1;
                        return Ok(Json::Obj(fields));
                    }
                    _ => return Err(format!("expected ',' or '}}' at {i}")),
                }
            }
        }
        Some('[') => {
            *i += 1;
            let mut items = Vec::new();
            ws(c, i);
            if c.get(*i) == Some(&']') {
                *i += 1;
                return Ok(Json::Arr(items));
            }
            loop {
                items.push(value(c, i)?);
                ws(c, i);
                match c.get(*i) {
                    Some(',') => *i += 1,
                    Some(']') => {
                        *i += 1;
                        return Ok(Json::Arr(items));
                    }
                    _ => return Err(format!("expected ',' or ']' at {i}")),
                }
            }
        }
        Some('"') => string(c, i),
        Some('t') => lit(c, i, "true", Json::Bool(true)),
        Some('f') => lit(c, i, "false", Json::Bool(false)),
        Some('n') => lit(c, i, "null", Json::Null),
        Some(ch) if *ch == '-' || ch.is_ascii_digit() => {
            let start = *i;
            while *i < c.len() && matches!(c[*i], '-' | '+' | '.' | 'e' | 'E' | '0'..='9') {
                *i += 1;
            }
            Ok(Json::Num(c[start..*i].iter().collect()))
        }
        _ => Err(format!("unexpected input at {i}")),
    }
}

fn hex4(c: &[char], i: &mut usize) -> Result<u32, String> {
    let h: String = c.get(*i..*i + 4).ok_or("short \\u")?.iter().collect();
    *i += 4;
    u32::from_str_radix(&h, 16).map_err(|e| e.to_string())
}

fn string(c: &[char], i: &mut usize) -> Result<Json, String> {
    if c.get(*i) != Some(&'"') {
        return Err(format!("expected a string at {i}"));
    }
    *i += 1;
    let mut s = String::new();
    loop {
        let ch = *c.get(*i).ok_or("unterminated string")?;
        *i += 1;
        match ch {
            '"' => return Ok(Json::Str(s)),
            '\\' => {
                let e = *c.get(*i).ok_or("unterminated escape")?;
                *i += 1;
                match e {
                    '"' => s.push('"'),
                    '\\' => s.push('\\'),
                    '/' => s.push('/'),
                    'b' => s.push('\u{8}'),
                    'f' => s.push('\u{c}'),
                    'n' => s.push('\n'),
                    'r' => s.push('\r'),
                    't' => s.push('\t'),
                    'u' => {
                        let hi = hex4(c, i)?;
                        if (0xd800..0xdc00).contains(&hi) && c.get(*i) == Some(&'\\') && c.get(*i + 1) == Some(&'u') {
                            let save = *i;
                            *i += 2;
                            let lo = hex4(c, i)?;
                            if (0xdc00..0xe000).contains(&lo) {
                                let cp = 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00);
                                s.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                                continue;
                            }
                            *i = save;
                        }
                        s.push(char::from_u32(hi).unwrap_or('\u{fffd}'));
                    }
                    _ => return Err(format!("bad escape at {i}")),
                }
            }
            ch => s.push(ch),
        }
    }
}
