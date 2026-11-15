//! `check-switch-rows.sh <release-tree>`: the kit's switch tables checked against the code of an
//! assembled release tree (#2808). Read only.

use crate::reads::{reads_sides, row_holds, Side};
use std::path::Path;

/// What the script prints and its exit status (0 ok, 1 a row refused, 64 unusable input).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<Vec<u8>>,
    pub code: u8,
}

fn line(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// `[ -z "$(tail -c1 F)" ]`: empty, or the last byte is a newline. Named difference: a last NUL
/// byte (which command substitution drops, so the shell accepts it and then skips that last line)
/// is refused. A NUL inside a line (which `read` drops) leaves the field unreadable here.
fn ends_cleanly(t: &[u8]) -> bool {
    matches!(t.last(), None | Some(b'\n'))
}

/// `[[ "$re" == ^*$ ]]`
fn pattern_shape(re: &[u8]) -> bool {
    re.len() >= 2 && re.first() == Some(&b'^') && re.last() == Some(&b'$')
}

/// `grep -qE "^$k[[:space:]]" F`
fn table_has_row_of(text: &[u8], k: &[u8]) -> bool {
    crate::records(text).into_iter().any(|l| {
        l.strip_prefix(k)
            .and_then(|r| r.first())
            .is_some_and(|b| matches!(b, b' ' | b'\t' | 0x0b | 0x0c | b'\r'))
    })
}

/// Runs the check on `tree` with the two tables `web_switches` and `switch_code` (paths). `tree`
/// is printed as given.
pub fn check(tree: &Path, web_switches: &Path, switch_code: &Path) -> Report {
    let t = tree.to_string_lossy().into_owned();
    let tb = t.as_bytes();
    let err = |l: Vec<u8>| Report {
        lines: vec![l],
        code: 64,
    };
    if !(tree.join("rs/bins/noevia-server/src").is_dir() && tree.join("core/server").is_dir()) {
        return err(line(&[b"rows_error=tree_unreadable:", tb]));
    }
    if !(web_switches.is_file() && switch_code.is_file()) {
        return err(b"rows_error=tables_missing".to_vec());
    }
    let (Ok(ws), Ok(sc)) = (std::fs::read(web_switches), std::fs::read(switch_code)) else {
        return err(b"rows_error=tables_missing".to_vec());
    };
    if !(ends_cleanly(&ws) && ends_cleanly(&sc)) {
        return err(b"rows_error=table_without_final_newline".to_vec());
    }
    let mut out = Vec::new();
    let mut bad = false;
    let mut n = 0usize;
    let mut seen: Vec<Vec<u8>> = Vec::new();
    for rec in crate::records(&ws) {
        let f = crate::read_fields(rec, 4);
        let [k, re, side, extra] = f.as_slice() else {
            continue;
        };
        if k.is_empty() || k.first() == Some(&b'#') {
            continue;
        }
        n += 1;
        let declared = Side::parse(side);
        if !(crate::is_switch_key(k) && pattern_shape(re) && declared.is_some() && extra.is_empty())
        {
            out.push(line(&[
                b"ROW_UNREADABLE ",
                k,
                b" (want: KEY ^pattern$ front|core|both)",
            ]));
            bad = true;
            continue;
        }
        if seen.contains(k) {
            out.push(line(&[b"ROW_DUPLICATE ", k]));
            bad = true;
            continue;
        }
        seen.push(k.clone());
        let got = reads_sides(tree, k);
        if Some(got) == declared {
            out.push(line(&[b"row ok ", k, b" side=", side]));
        } else {
            let mut l = line(&[
                b"ROW_WRONG ",
                k,
                b" declared=",
                side,
                b" code_reads=",
                got.as_str().as_bytes(),
            ]);
            if got == Side::None {
                l.extend_from_slice(b" (a key nothing reads flips nothing: a typo, or a switch this release's pins do not carry)");
            }
            out.push(l);
            bad = true;
        }
    }
    let mut m = 0usize;
    for rec in crate::records(&sc) {
        let f = crate::read_fields(rec, 3);
        let [k, p, _] = f.as_slice() else {
            continue;
        };
        if k.is_empty() || k.first() == Some(&b'#') {
            continue;
        }
        m += 1;
        if !seen.contains(k) {
            out.push(line(&[
                b"CODE_ROW_KEY_UNKNOWN ",
                k,
                b" ",
                p,
                b" (not a web-switches.txt key)",
            ]));
            bad = true;
        }
    }
    for k in &seen {
        if !table_has_row_of(&sc, k) {
            continue;
        }
        if row_holds(tree, &sc, k) {
            out.push(line(&[b"code rows ok ", k]));
        } else {
            out.push(line(&[
                b"CODE_ROW_FAILS ",
                k,
                b" (a switch-code.txt row's file or code string is not in the tree)",
            ]));
            bad = true;
        }
    }
    out.push(
        format!(
            "rows={} web_switch_rows={n} switch_code_rows={m} tree={t}",
            if bad { "refused" } else { "ok" }
        )
        .into_bytes(),
    );
    Report {
        lines: out,
        code: u8::from(bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert!(pattern_shape(b"^$"));
        assert!(pattern_shape(b"^(on)$"));
        assert!(!pattern_shape(b"^"));
        assert!(!pattern_shape(b"on$"));
        assert!(ends_cleanly(b""));
        assert!(ends_cleanly(b"a\n"));
        assert!(!ends_cleanly(b"a"));
        assert!(table_has_row_of(b"# x\nK\tp\n", b"K"));
        assert!(!table_has_row_of(b"K\n", b"K"));
        assert!(!table_has_row_of(b"KX p\n", b"K"));
    }
}
