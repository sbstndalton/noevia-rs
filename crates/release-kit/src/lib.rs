//! The web half of noevia's `deploy/release-kit/` in Rust (inert: no script or workflow calls it yet).
//!
//! Each module ports one group of `lib.sh` helpers or one kit script, behaviour first: the verbatim
//! scripts in `fixtures/` (noevia at `fixtures/NOEVIA_REF`) are the oracle of the differential tests.
//! File contents are handled as bytes, as `awk`, `grep` and `read` do. The Diary scripts
//! (`*-diary.sh`, `manifest-compare.sh`, the `diary_*` helpers) are not ported here.
//!
//! Named differences (stricter than the shell, never looser) are listed on the function that has one.

pub mod clock;
pub mod code_lines;
pub mod conf;
pub mod dry;
pub mod env;
pub mod ovr;
pub mod reads;
pub mod rollback;
pub mod rows;
pub mod running;
pub mod stamp;
pub mod switch;

/// Splits bytes into awk records: on `\n`, a last line without its newline is a record too, and an
/// empty input has none.
pub fn records(text: &[u8]) -> Vec<&[u8]> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix(b"\n").unwrap_or(text);
    body.split(|b| *b == b'\n').collect()
}

/// `read -r a b c` with the default IFS: fields split on runs of spaces and tabs, leading and
/// trailing blanks dropped, the last name takes the rest of the line (its own trailing blanks
/// dropped, inner blanks kept). Returns exactly `n` fields, missing ones empty.
pub fn read_fields(line: &[u8], n: usize) -> Vec<Vec<u8>> {
    let blank = |b: &u8| *b == b' ' || *b == b'\t';
    let mut out = Vec::with_capacity(n);
    let mut rest = line;
    for i in 0..n {
        let start = rest.iter().position(|b| !blank(b)).unwrap_or(rest.len());
        rest = rest.get(start..).unwrap_or_default();
        if i + 1 == n {
            let end = rest.iter().rposition(|b| !blank(b)).map_or(0, |p| p + 1);
            out.push(rest.get(..end).unwrap_or_default().to_vec());
            break;
        }
        let end = rest.iter().position(blank).unwrap_or(rest.len());
        out.push(rest.get(..end).unwrap_or_default().to_vec());
        rest = rest.get(end..).unwrap_or_default();
    }
    while out.len() < n {
        out.push(Vec::new());
    }
    out
}

/// `[[ "$k" =~ ^[A-Z][A-Z0-9_]*$ ]]`: the shape of every switch key.
pub fn is_switch_key(k: &[u8]) -> bool {
    match k.split_first() {
        Some((first, rest)) => {
            first.is_ascii_uppercase()
                && rest
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_like_awk() {
        assert!(records(b"").is_empty());
        assert_eq!(records(b"\n"), vec![b"".as_slice()]);
        assert_eq!(records(b"a\nb"), vec![b"a".as_slice(), b"b"]);
        assert_eq!(records(b"a\n\nb\n"), vec![b"a".as_slice(), b"", b"b"]);
    }

    #[test]
    fn read_fields_like_bash() {
        let f = read_fields(b"  K  p  some  string \t", 3);
        assert_eq!(f, vec![b"K".to_vec(), b"p".to_vec(), b"some  string".to_vec()]);
        assert_eq!(read_fields(b"K", 3), vec![b"K".to_vec(), vec![], vec![]]);
        assert_eq!(read_fields(b"", 2), vec![Vec::<u8>::new(), vec![]]);
    }

    #[test]
    fn switch_key_shape() {
        assert!(is_switch_key(b"NOEVIA_RUST_X1"));
        assert!(!is_switch_key(b"1X"));
        assert!(!is_switch_key(b"x"));
        assert!(!is_switch_key(b""));
        assert!(!is_switch_key(b"A-B"));
    }
}
