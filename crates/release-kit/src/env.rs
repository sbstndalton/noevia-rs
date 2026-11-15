//! The `.env` helpers of lib.sh: `env_get`, `env_put`, `env_keys_differing`.

/// `env_get <file> <key>`: the value of the first `KEY=` line, `None` where the shell prints `-`.
pub fn get(text: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let mut prefix = key.to_vec();
    prefix.push(b'=');
    crate::records(text)
        .into_iter()
        .find(|l| l.starts_with(&prefix))
        .map(|l| l.get(prefix.len()..).unwrap_or_default().to_vec())
}

/// `env_put <file> <key> <value|->`: the file with KEY's lines replaced (every one), appended
/// when there is none (or the first one holds `-`, which `env_get` cannot tell from none) (to the bytes as they are: a file without its final newline gets the new
/// line joined to its last line, as `cat; printf` does), or removed for `None`.
///
/// Named difference: a key or value holding a backslash is refused (`awk -v` would rewrite its
/// escapes); switch values never hold one.
pub fn put(text: &[u8], key: &[u8], value: Option<&[u8]>) -> Result<Vec<u8>, String> {
    if key.contains(&b'\\') || value.is_some_and(|v| v.contains(&b'\\')) {
        return Err("env_put: a backslash in a key or value is refused".into());
    }
    let mut prefix = key.to_vec();
    prefix.push(b'=');
    let mut out = Vec::with_capacity(text.len() + 64);
    match value {
        None => {
            for l in crate::records(text) {
                if !l.starts_with(&prefix) {
                    out.extend_from_slice(l);
                    out.push(b'\n');
                }
            }
        }
        // env_get prints '-' for a missing key and for a literal `KEY=-` alike: both append
        Some(v) if get(text, key).is_none_or(|g| g == b"-") => {
            out.extend_from_slice(text);
            out.extend_from_slice(&prefix);
            out.extend_from_slice(v);
            out.push(b'\n');
        }
        Some(v) => {
            for l in crate::records(text) {
                if l.starts_with(&prefix) {
                    out.extend_from_slice(&prefix);
                    out.extend_from_slice(v);
                } else {
                    out.extend_from_slice(l);
                }
                out.push(b'\n');
            }
        }
    }
    Ok(out)
}

fn key_of(line: &[u8]) -> Option<&[u8]> {
    let first = *line.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let end = line
        .iter()
        .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))?;
    (line.get(end) == Some(&b'=')).then(|| line.get(..end).unwrap_or_default())
}

/// `env_keys_differing <a> <b>`: the key names whose lines differ between two .env files, sorted
/// bytewise and unique; a differing line that is not `KEY=...` is `(non-key-line)`. Never a value.
/// (`diff` of two sorted files reports exactly the multiset difference both ways.)
pub fn keys_differing(a: &[u8], b: &[u8]) -> Vec<Vec<u8>> {
    let mut la = crate::records(a);
    let mut lb = crate::records(b);
    la.sort_unstable();
    lb.sort_unstable();
    let (mut i, mut j) = (0, 0);
    let mut differing: Vec<&[u8]> = Vec::new();
    while i < la.len() || j < lb.len() {
        match (la.get(i), lb.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                differing.push(x);
                i += 1;
            }
            (Some(_), Some(y)) => {
                differing.push(y);
                j += 1;
            }
            (Some(x), None) => {
                differing.push(x);
                i += 1;
            }
            (None, Some(y)) => {
                differing.push(y);
                j += 1;
            }
            (None, None) => break,
        }
    }
    let mut keys: Vec<Vec<u8>> = differing
        .into_iter()
        .map(|l| key_of(l).map_or_else(|| b"(non-key-line)".to_vec(), <[u8]>::to_vec))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_put() {
        let e = b"A=1\nB=2\nA=3\n";
        assert_eq!(get(e, b"A"), Some(b"1".to_vec()));
        assert_eq!(get(e, b"C"), None);
        assert_eq!(put(e, b"A", Some(b"x")).ok(), Some(b"A=x\nB=2\nA=x\n".to_vec()));
        assert_eq!(put(e, b"A", None).ok(), Some(b"B=2\n".to_vec()));
        assert_eq!(put(b"B=2", b"C", Some(b"1")).ok(), Some(b"B=2C=1\n".to_vec()));
        assert_eq!(put(b"B=2", b"B", None).ok(), Some(b"".to_vec()));
        assert!(put(e, b"A", Some(b"a\\tb")).is_err());
        assert_eq!(put(b"A=-\n", b"A", Some(b"1")).ok(), Some(b"A=-\nA=1\n".to_vec()));
    }

    #[test]
    fn differing_keys() {
        let k = keys_differing(b"A=1\nB=2\n# c\n", b"B=2\nA=2\n\n");
        assert_eq!(k, vec![b"(non-key-line)".to_vec(), b"A".to_vec()]);
        assert!(keys_differing(b"A=1\nB=2", b"B=2\nA=1\n").is_empty());
    }
}
