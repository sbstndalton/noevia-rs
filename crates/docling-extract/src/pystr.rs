//! The few Python 3.12 string rules extract.py relies on, written out so the port does not depend on
//! which Unicode version Rust's own `char` methods follow. Each table is checked against every code
//! point of the real interpreter by `tests/python_oracle.rs` (`str.isspace`, `int(c)`).

/// Python's `str.isspace()` for one character: bidirectional class WS, B or S, or category Zs. This is
/// Rust's `char::is_whitespace` plus U+001C..U+001F (the information separators), which Python counts
/// as whitespace and Rust does not.
pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{1c}'..='\u{20}'
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
    )
}

/// Python's `str.strip()` with no argument.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python's `str.rstrip()` with no argument.
pub fn rstrip(text: &str) -> &str {
    text.trim_end_matches(is_space)
}

/// extract.py `_visible`: how many characters are not whitespace.
pub fn visible(text: &str) -> usize {
    text.chars().filter(|&c| !is_space(c)).count()
}

/// Python's `len(text)`: code points, not bytes.
pub fn len(text: &str) -> usize {
    text.chars().count()
}

/// Python's `text[:count]` for a non-negative count, in code points.
pub fn head(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((at, _)) => text.get(..at).unwrap_or(text),
        None => text,
    }
}

/// The first code point of every run of ten decimal digits (Unicode category Nd) in Unicode 15.0, the
/// version Python 3.12 uses. `int()` accepts any of them, as the digit `c - zero`.
const DECIMAL_ZEROS: [u32; 68] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
    0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
    0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650,
    0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0,
    0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];

/// The decimal value Python's `int()` gives one character, if any.
pub fn decimal(c: char) -> Option<u32> {
    let code = u32::from(c);
    DECIMAL_ZEROS
        .iter()
        .find(|&&zero| (zero..zero + 10).contains(&code))
        .map(|zero| code - zero)
}

/// `sys.int_info.default_max_str_digits`.
pub const INT_MAX_STR_DIGITS: usize = 4300;

/// Python's `int(text)` (base 10) for a string: surrounding whitespace, one optional sign, decimal digits
/// of any script with single underscores between them. `None` where Python raises ValueError. Values
/// beyond i64 saturate (every caller only compares the value or asks whether it is positive).
pub fn int(text: &str) -> Option<i64> {
    let body = strip(text);
    let (negative, digits) = match body.chars().next() {
        Some('-') => (true, body.get(1..)?),
        Some('+') => (false, body.get(1..)?),
        _ => (false, body),
    };
    let mut value: i64 = 0;
    let mut seen = false;
    let mut count = 0usize;
    let mut underscore = false;
    for c in digits.chars() {
        if c == '_' {
            // Only between two digits: not first, not doubled (and not last, checked below).
            if !seen || underscore {
                return None;
            }
            underscore = true;
            continue;
        }
        let digit = decimal(c)?;
        count += 1;
        value = value.saturating_mul(10).saturating_add(i64::from(digit));
        seen = true;
        underscore = false;
    }
    // Python 3.12's default int_max_str_digits: longer decimal strings raise ValueError.
    if !seen || underscore || count > INT_MAX_STR_DIGITS {
        return None;
    }
    Some(if negative {
        value.saturating_neg()
    } else {
        value
    })
}

/// Python's `str.lower()` for the suffix test. Both follow Unicode's full lower-case mapping; no
/// character outside ASCII lowers to one of the ASCII suffixes extract.py accepts except through the
/// same mapping in both, so membership answers agree.
pub fn lower(text: &str) -> String {
    text.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_is_pythons() {
        for c in [
            '\t', '\n', '\u{b}', '\u{c}', '\r', '\u{1c}', '\u{1f}', ' ', '\u{85}', '\u{a0}',
            '\u{3000}',
        ] {
            assert!(is_space(c), "{c:?}");
        }
        for c in ['\u{0}', '\u{8}', '\u{180e}', '\u{200b}', '\u{feff}', 'a'] {
            assert!(!is_space(c), "{c:?}");
        }
        assert_eq!(strip("\u{1c} a b\u{2028}"), "a b");
        assert_eq!(rstrip(" a \u{a0}"), " a");
        assert_eq!(visible(" a\u{1f}b\u{3000}c "), 3);
    }

    #[test]
    fn head_counts_code_points() {
        assert_eq!(head("äöü", 2), "äö");
        assert_eq!(head("äöü", 3), "äöü");
        assert_eq!(head("äöü", 9), "äöü");
        assert_eq!(head("äöü", 0), "");
        assert_eq!(len("äöü"), 3);
    }

    #[test]
    fn int_is_pythons() {
        let cases: [(&str, Option<i64>); 20] = [
            ("", None),
            (" ", None),
            ("12", Some(12)),
            ("  +12\n", Some(12)),
            ("-3", Some(-3)),
            ("007", Some(7)),
            ("1_000", Some(1000)),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("+_1", None),
            ("- 1", None),
            ("+", None),
            ("1.5", None),
            ("0x10", None),
            ("\u{0663}\u{0660}", Some(30)),
            ("\u{ff11}\u{ff12}", Some(12)),
            ("\u{1d7ce}", Some(0)),
            ("\u{b2}", None),
            ("99999999999999999999999", Some(i64::MAX)),
        ];
        assert_eq!(int(&"1".repeat(4300)), Some(i64::MAX));
        assert_eq!(int(&"1".repeat(4301)), None);
        for (text, want) in cases {
            assert_eq!(int(text), want, "{text:?}");
        }
    }
}
