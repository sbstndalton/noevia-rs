//! The slice of PHP's value model that check.php depends on: ordered arrays whose canonical decimal
//! string keys are integers, `??` lookups, `empty()`, `(string)`, `(int)` on strings, `trim()`,
//! `dirname()`, `array_is_list()`. Strings are bytes, as in PHP.

/// An array key. PHP stores `"12"` as the integer 12 but keeps `"012"`, `"-0"` and `"1.0"` as strings.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Int(i64),
    Str(Vec<u8>),
}

impl Key {
    /// `$array["…"] = …` with a string offset: ZEND_HANDLE_NUMERIC_STR.
    pub fn from_bytes(bytes: &[u8]) -> Key {
        match canonical_int(bytes) {
            Some(n) => Key::Int(n),
            None => Key::Str(bytes.to_vec()),
        }
    }

    /// The key as PHP prints it in `"$service: …"`.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Key::Int(n) => n.to_string().into_bytes(),
            Key::Str(s) => s.clone(),
        }
    }

    pub fn is_str(&self) -> bool {
        matches!(self, Key::Str(_))
    }

    pub fn is(&self, name: &str) -> bool {
        matches!(self, Key::Str(s) if s == name.as_bytes())
    }
}

/// `-?[1-9][0-9]*` or `0`, inside the zend_long range.
fn canonical_int(b: &[u8]) -> Option<i64> {
    let digits = b.strip_prefix(b"-").unwrap_or(b);
    let first = *digits.first()?;
    if !digits.iter().all(u8::is_ascii_digit) || (first == b'0' && (digits.len() > 1 || digits.len() < b.len())) {
        return None;
    }
    std::str::from_utf8(b).ok()?.parse::<i64>().ok()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Vec<u8>),
    Arr(Arr),
}

/// An ordered PHP array. Assigning an existing key replaces the value in place (the first position stays).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arr {
    entries: Vec<(Key, Val)>,
}

impl Arr {
    pub fn new() -> Arr {
        Arr::default()
    }

    pub fn set(&mut self, key: Key, value: Val) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// `$array[] = $value`.
    pub fn push(&mut self, value: Val) {
        let next = self
            .entries
            .iter()
            .filter_map(|(k, _)| match k {
                Key::Int(n) => Some(n.saturating_add(1).max(0)),
                Key::Str(_) => None,
            })
            .max()
            .unwrap_or(0);
        self.entries.push((Key::Int(next), value));
    }

    /// The value under a non-numeric string key (every key check.php looks up is one).
    pub fn get(&self, name: &str) -> Option<&Val> {
        self.entries.iter().find(|(k, _)| k.is(name)).map(|(_, v)| v)
    }

    pub fn get_key(&self, key: &Key) -> Option<&Val> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Key, Val)> {
        self.entries.iter()
    }

    pub fn values(&self) -> impl Iterator<Item = &Val> {
        self.entries.iter().map(|(_, v)| v)
    }

    pub fn keys(&self) -> impl Iterator<Item = &Key> {
        self.entries.iter().map(|(k, _)| k)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// array_is_list: keys are exactly 0, 1, 2, … in order.
    pub fn is_list(&self) -> bool {
        self.entries
            .iter()
            .enumerate()
            .all(|(i, (k, _))| matches!(k, Key::Int(n) if i64::try_from(i).is_ok_and(|i| i == *n)))
    }
}

impl Val {
    pub fn as_arr(&self) -> Option<&Arr> {
        match self {
            Val::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&[u8]> {
        match self {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `$v['name'] ?? …`: None when `$v` is not an array (a string offset 'name' is never set), the key is
    /// missing or the value is null.
    pub fn idx(&self, name: &str) -> Option<&Val> {
        match self.as_arr()?.get(name)? {
            Val::Null => None,
            v => Some(v),
        }
    }

    pub fn is_scalar(&self) -> bool {
        matches!(self, Val::Bool(_) | Val::Int(_) | Val::Float(_) | Val::Str(_))
    }

    /// `(string)$v` / strval(): arrays give "Array" (PHP warns and goes on).
    pub fn to_php_string(&self) -> Vec<u8> {
        match self {
            Val::Null | Val::Bool(false) => Vec::new(),
            Val::Bool(true) => b"1".to_vec(),
            Val::Int(n) => n.to_string().into_bytes(),
            Val::Float(f) => float_to_string(*f).into_bytes(),
            Val::Str(s) => s.clone(),
            Val::Arr(_) => b"Array".to_vec(),
        }
    }
}

/// `empty($v['name'])` (None = unset).
pub fn empty(v: Option<&Val>) -> bool {
    match v {
        None | Some(Val::Null) | Some(Val::Bool(false)) | Some(Val::Int(0)) => true,
        Some(Val::Float(f)) => *f == 0.0,
        Some(Val::Str(s)) => s.is_empty() || s == b"0",
        Some(Val::Arr(a)) => a.is_empty(),
        Some(_) => false,
    }
}

/// `(string)$float` with PHP's default precision=14: `%.14G`, PHP style ("1.0E+25", "-0", "INF").
pub fn float_to_string(f: f64) -> String {
    if f.is_nan() {
        return "NAN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "INF".into() } else { "-INF".into() };
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0");
    }
    // 14 significant digits, correctly rounded, then trailing zeros dropped (zend_dtoa mode 2).
    let sci = format!("{:.13e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let mut digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let decpt = exp + 1; // value = 0.DIGITS × 10^decpt
    let mut out = String::from(sign);
    let exponential = if decpt < 0 { decpt < -3 } else { decpt > 14 };
    if exponential {
        let e = decpt - 1;
        let mut chars = digits.chars();
        out.extend(chars.next());
        out.push('.');
        let rest: String = chars.collect();
        out.push_str(if rest.is_empty() { "0" } else { &rest });
        out.push('E');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.unsigned_abs().to_string());
    } else if decpt <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', decpt.unsigned_abs() as usize));
        out.push_str(&digits);
    } else {
        let point = decpt as usize;
        if digits.len() <= point {
            out.push_str(&digits);
            out.extend(std::iter::repeat_n('0', point - digits.len()));
        } else {
            let (int, frac) = digits.split_at(point);
            out.push_str(int);
            out.push('.');
            out.push_str(frac);
        }
    }
    out
}

/// `(int)$string` in PHP 8: leading whitespace, then the longest numeric prefix (sign, digits, fraction,
/// exponent); an integer that fits is exact, anything else goes through a double and saturates
/// (zend_dval_to_lval_cap); no numeric prefix is 0.
pub fn int_from_str(s: &[u8]) -> i64 {
    let start = s.iter().position(|c| !matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)).unwrap_or(s.len());
    let t = s.get(start..).unwrap_or_default();
    let mut i = 0;
    if matches!(t.first(), Some(b'+' | b'-')) {
        i = 1;
    }
    let int_start = i;
    while t.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut is_double = false;
    if t.get(i) == Some(&b'.') {
        let mut j = i + 1;
        while t.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        // "5." and ".5" are doubles; "." alone is not a number.
        if int_digits > 0 || j > i + 1 {
            i = j;
            is_double = true;
        }
    }
    if int_digits == 0 && !is_double {
        return 0;
    }
    if matches!(t.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(t.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let exp_start = j;
        while t.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > exp_start {
            i = j;
            is_double = true;
        }
    }
    let text = std::str::from_utf8(t.get(..i).unwrap_or_default()).unwrap_or("0");
    if !is_double {
        if let Ok(n) = text.parse::<i64>() {
            return n;
        }
    }
    let d: f64 = text.parse().unwrap_or(0.0);
    dval_to_lval_cap(d)
}

// UNSURE (settled by tests/php_differential.rs, palette "1e999"): whether PHP 8's cap returns 0 or the
// zend_long bound for an infinite double. This keeps 0.
fn dval_to_lval_cap(d: f64) -> i64 {
    if !d.is_finite() {
        return 0;
    }
    // Rust's `as` truncates and saturates at the i64 bounds, as the _cap variant does.
    d as i64
}

/// PHP trim() with its default character list " \t\n\r\0\x0B".
pub fn trim(s: &[u8]) -> &[u8] {
    let ws = |c: &u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0 | 0x0b);
    let start = s.iter().position(|c| !ws(c)).unwrap_or(s.len());
    let end = s.iter().rposition(|c| !ws(c)).map_or(start, |e| e + 1);
    s.get(start..end).unwrap_or_default()
}

/// PHP dirname() (zend_dirname) on bytes.
pub fn dirname(path: &[u8]) -> Vec<u8> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut end = path.len();
    while end > 0 && path.get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    if end == 0 {
        return b"/".to_vec();
    }
    while end > 0 && path.get(end - 1) != Some(&b'/') {
        end -= 1;
    }
    if end == 0 {
        return b".".to_vec();
    }
    while end > 0 && path.get(end - 1) == Some(&b'/') {
        end -= 1;
    }
    if end == 0 {
        return b"/".to_vec();
    }
    path.get(..end).unwrap_or_default().to_vec()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;

    #[test]
    fn numeric_keys_are_canonical_integers_only() {
        assert_eq!(Key::from_bytes(b"12"), Key::Int(12));
        assert_eq!(Key::from_bytes(b"0"), Key::Int(0));
        assert_eq!(Key::from_bytes(b"-7"), Key::Int(-7));
        assert_eq!(Key::from_bytes(b"-9223372036854775808"), Key::Int(i64::MIN));
        for s in ["012", "-0", "1.0", "+1", " 1", "1 ", "", "-", "9223372036854775808", "0x1"] {
            assert_eq!(Key::from_bytes(s.as_bytes()), Key::Str(s.as_bytes().to_vec()), "{s:?}");
        }
    }

    #[test]
    fn floats_print_as_php_precision_14() {
        for (f, s) in [
            (1.0, "1"),
            (0.1, "0.1"),
            (0.1 + 0.2, "0.3"),
            (1.5, "1.5"),
            (-0.0, "-0"),
            (1e14, "1.0E+14"),
            (1e13, "10000000000000"),
            (1.25e25, "1.25E+25"),
            (0.0001, "0.0001"),
            (0.00001, "1.0E-5"),
            (8040.0, "8040"),
            (123456789012344.0, "1.2345678901234E+14"),
            (f64::INFINITY, "INF"),
            (f64::NEG_INFINITY, "-INF"),
            (-2.5, "-2.5"),
        ] {
            assert_eq!(float_to_string(f), s, "{f:e}");
        }
    }

    #[test]
    fn int_cast_reads_the_numeric_prefix() {
        for (s, n) in [
            ("123", 123),
            ("  12", 12),
            ("12abc", 12),
            ("abc", 0),
            ("", 0),
            ("1e3", 1000),
            ("-5", -5),
            ("+5", 5),
            ("4294967295", 4294967295),
            ("4294967294.9", 4294967294),
            (".5e10", 5_000_000_000),
            ("5.", 5),
            ("99999999999999999999", i64::MAX),
            ("0x10", 0),
            ("\n7", 7),
            ("1e", 1),
            (".", 0),
        ] {
            assert_eq!(int_from_str(s.as_bytes()), n, "{s:?}");
        }
    }

    #[test]
    fn dirname_and_trim_match_php() {
        for (p, d) in [("/a/b", "/a"), ("/a", "/"), ("/", "/"), ("a", "."), ("a/b/", "a"), ("//a//b//", "//a"), ("///", "/"), ("", "")] {
            assert_eq!(dirname(p.as_bytes()), d.as_bytes(), "{p:?}");
        }
        assert_eq!(trim(b" \t\0x\x0b\n"), b"x");
        assert_eq!(trim(b"\x0c x"), b"\x0c x");
        assert_eq!(trim(b"   "), b"");
    }

    #[test]
    fn lists_and_push() {
        let mut a = Arr::new();
        a.push(Val::Int(1));
        a.push(Val::Int(2));
        assert!(a.is_list());
        a.set(Key::Int(0), Val::Int(9));
        assert!(a.is_list());
        assert_eq!(a.values().next(), Some(&Val::Int(9)));
        let mut b = Arr::new();
        b.set(Key::Int(1), Val::Null);
        assert!(!b.is_list());
        assert!(Arr::new().is_list());
    }
}
