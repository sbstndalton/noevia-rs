//! The few shell text rules the check scripts are built from, on bytes (a file is never decoded, so two
//! different invalid sequences can never compare equal where the shell's byte comparison would not).
//!
//! - [`sed_suffixes`]: `sed -n 's/^PREFIX//p' FILE`, the remainder of every line that starts with `PREFIX`;
//! - [`command_output`]: what `$(…)` keeps of a command's output: NUL bytes dropped, trailing newlines cut;
//! - [`lock_value`]: the scripts' `val KEY FILE` (`sed -n "s/^KEY=//p" FILE | tail -1`);
//! - [`is_lower_hex`]: `[[ $x =~ ^[0-9a-f]{N}$ ]]` for a length range.

/// The lines of `data` as sed reads them: split on `\n`; a last line without its newline is still a line,
/// and a file that ends in `\n` has no empty line after it.
pub fn lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    if data.is_empty() || data.ends_with(b"\n") {
        out.pop();
    }
    out
}

/// `sed -n 's/^PREFIX//p'`: the remainder of each line that starts with `prefix`, in order.
pub fn sed_suffixes<'a>(data: &'a [u8], prefix: &[u8]) -> Vec<&'a [u8]> {
    lines(data)
        .into_iter()
        .filter_map(|l| l.strip_prefix(prefix))
        .collect()
}

/// sed's printed output for those remainders (each followed by `\n`) as `$(…)` keeps it.
pub fn sed_output(data: &[u8], prefix: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in sed_suffixes(data, prefix) {
        out.extend_from_slice(s);
        out.push(b'\n');
    }
    command_output(&out)
}

/// What bash's command substitution keeps of `out`: NUL bytes are dropped (bash warns and skips them),
/// then every trailing newline is removed.
pub fn command_output(out: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = out.iter().copied().filter(|b| *b != 0).collect();
    while v.last() == Some(&b'\n') {
        v.pop();
    }
    v
}

/// The scripts' `val KEY FILE`: the remainder of the LAST line that starts with `KEY=` (empty when none).
pub fn lock_value(lock: &[u8], key: &str) -> Vec<u8> {
    let mut prefix = key.as_bytes().to_vec();
    prefix.push(b'=');
    let last = sed_suffixes(lock, &prefix)
        .last()
        .map(|s| s.to_vec())
        .unwrap_or_default();
    command_output(&last)
}

/// `[[ $x =~ ^[0-9a-f]{min,max}$ ]]`.
pub fn is_lower_hex(x: &[u8], min: usize, max: usize) -> bool {
    (min..=max).contains(&x.len())
        && x.iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// Bytes for a message (the scripts echo values as they are; a terminal shows invalid UTF-8 as it can).
pub fn show(x: &[u8]) -> String {
    String::from_utf8_lossy(x).into_owned()
}

/// bash `${x:0:n}` in a UTF-8 locale: the first `n` characters.
pub fn first_chars(x: &str, n: usize) -> String {
    x.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_follow_sed() {
        assert!(lines(b"").is_empty());
        assert_eq!(lines(b"a\nb"), vec![b"a".as_slice(), b"b".as_slice()]);
        assert_eq!(lines(b"a\nb\n"), vec![b"a".as_slice(), b"b".as_slice()]);
        assert_eq!(lines(b"\n\n"), vec![b"".as_slice(), b"".as_slice()]);
    }

    #[test]
    fn lock_value_is_the_last_match_exactly() {
        let lock = b"NOEVIA_RS_REF=a\nNOEVIA_RS_REF_X=b\nNOEVIA_RS_REF=c\r\n NOEVIA_RS_REF=d\n";
        assert_eq!(lock_value(lock, "NOEVIA_RS_REF"), b"c\r");
        assert_eq!(lock_value(lock, "NOEVIA_WEB_REF"), b"");
        assert_eq!(lock_value(b"K=1\nK=", "K"), b"");
    }

    #[test]
    fn command_output_drops_nul_and_trailing_newlines() {
        assert_eq!(command_output(b"a\0b\n\n"), b"ab");
        assert_eq!(command_output(b"\n"), b"");
        assert_eq!(sed_output(b"P=x\nP=\nP=\n", b"P="), b"x");
        assert_eq!(sed_output(b"P=x\nP=y\n", b"P="), b"x\ny");
    }

    #[test]
    fn hex_ranges() {
        assert!(is_lower_hex(&[b'a'; 40], 40, 40));
        assert!(!is_lower_hex(&[b'A'; 40], 40, 40));
        assert!(!is_lower_hex(b"abc", 7, 40));
        assert!(is_lower_hex(b"0123abc", 7, 40));
        assert!(is_lower_hex(b"", 0, 0));
    }
}
