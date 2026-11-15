//! The Compose override helpers: `ovr_line`, `ovr_block`, `ovr_drop`, and switch.sh's anchor
//! insert. A service's block starts at a line `^  [A-Za-z0-9_-]+:` whose first field is
//! `<service>:` and runs to the next such line (a top-level key at column 0 does not end it).

/// `ovr_line KEY`: `      KEY: ${KEY:-}`
pub fn line(key: &[u8]) -> Vec<u8> {
    let mut l = b"      ".to_vec();
    l.extend_from_slice(key);
    l.extend_from_slice(b": ${");
    l.extend_from_slice(key);
    l.extend_from_slice(b":-}");
    l
}

/// `/^  [A-Za-z0-9_-]+:/ { cur = $1 }`: the new `cur` when the line opens a service.
fn service_header(l: &[u8]) -> Option<&[u8]> {
    let r = l.strip_prefix(b"  ")?;
    let n = r
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
        .count();
    if n == 0 || r.get(n) != Some(&b':') {
        return None;
    }
    // awk's $1: the first run of non-blanks (blanks = space, tab)
    let end = r
        .iter()
        .position(|b| *b == b' ' || *b == b'\t')
        .unwrap_or(r.len());
    r.get(..end)
}

fn svc_label(service: &[u8]) -> Vec<u8> {
    let mut s = service.to_vec();
    s.push(b':');
    s
}

/// Every record with the service block it is in (`cur` after the line's own header rule).
fn tagged(text: &[u8]) -> Vec<(&[u8], Option<&[u8]>)> {
    let mut cur: Option<&[u8]> = None;
    crate::records(text)
        .into_iter()
        .map(|l| {
            if let Some(h) = service_header(l) {
                cur = Some(h);
            }
            (l, cur)
        })
        .collect()
}

fn join(lines: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Vec<u8> {
    let mut out = Vec::new();
    for l in lines {
        out.extend_from_slice(l.as_ref());
        out.push(b'\n');
    }
    out
}

/// `ovr_block <file> <service>`: the lines of that service's block.
pub fn block(text: &[u8], service: &[u8]) -> Vec<Vec<u8>> {
    let s = svc_label(service);
    tagged(text)
        .into_iter()
        .filter(|(_, c)| *c == Some(s.as_slice()))
        .map(|(l, _)| l.to_vec())
        .collect()
}

/// `ovr_drop <file> <service> <key>`: the file without KEY's switch line in that block.
pub fn drop(text: &[u8], service: &[u8], key: &[u8]) -> Vec<u8> {
    let s = svc_label(service);
    let kl = line(key);
    join(
        tagged(text)
            .into_iter()
            .filter(|(l, c)| !(*c == Some(s.as_slice()) && *l == kl.as_slice()))
            .map(|(l, _)| l),
    )
}

/// The anchor regex `^      AK: ` for an anchor key; `None` for a key holding `.` or `+` (ERE
/// operators in the shell's dynamic regex; named difference: refused here).
pub fn anchor_prefix(anchor_key: &[u8]) -> Option<Vec<u8>> {
    if anchor_key
        .iter()
        .any(|b| !(b.is_ascii_alphanumeric() || b"_:@,/-".contains(b)))
    {
        return None;
    }
    let mut p = b"      ".to_vec();
    p.extend_from_slice(anchor_key);
    p.extend_from_slice(b": ");
    Some(p)
}

/// `ovr_block "$OVR" web | grep -cE -- "$ANCHOR_RE"`
pub fn anchor_count(text: &[u8], service: &[u8], prefix: &[u8]) -> usize {
    block(text, service)
        .iter()
        .filter(|l| l.starts_with(prefix))
        .count()
}

/// switch.sh's insert: every line, and after each line of the service's block that starts with
/// the anchor prefix, the switch line `l`.
pub fn insert_after_anchor(text: &[u8], service: &[u8], prefix: &[u8], l: &[u8]) -> Vec<u8> {
    let s = svc_label(service);
    let mut out = Vec::new();
    for (rec, c) in tagged(text) {
        out.extend_from_slice(rec);
        out.push(b'\n');
        if c == Some(s.as_slice()) && rec.starts_with(prefix) {
            out.extend_from_slice(l);
            out.push(b'\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const O: &[u8] = b"services:\n  web:\n    environment:\n      NOEVIA_RUST_STATS: ${NOEVIA_RUST_STATS:-}\n      K: ${K:-}\n  egress: # x\n      K: ${K:-}\nvolumes:\n  web:x\n";

    #[test]
    fn blocks() {
        assert_eq!(line(b"K"), b"      K: ${K:-}".to_vec());
        assert_eq!(block(O, b"web").len(), 4);
        assert_eq!(block(O, b"egress").len(), 3);
        let d = drop(O, b"web", b"K");
        assert_eq!(d.len() + 15, O.len());
        let p = anchor_prefix(b"NOEVIA_RUST_STATS").unwrap_or_default();
        assert_eq!(anchor_count(O, b"web", &p), 1);
        assert!(anchor_prefix(b"A.B").is_none());
        let i = insert_after_anchor(O, b"web", &p, b"      X: ${X:-}");
        assert!(crate::code_lines::contains(&i, b"${NOEVIA_RUST_STATS:-}\n      X: ${X:-}\n      K:"));
    }
}
