//! Which side of an assembled release tree reads a web switch: `kit_side_reads`,
//! `kit_reads_sides`, `kit_reads`, and `kit_row_holds` for switch-code.txt rows.
//!
//! The tree is walked as `find` walks it without `-L`: symbolic links are never followed (a
//! linked starting directory yields nothing), and only regular files count.
//!
//! Named differences (stricter only): a tree path that is not UTF-8 reads nothing; where the shell's
//! `grep -E` would test a byte next to the key against `[^A-Za-z0-9_$]`, a line that is not valid
//! UTF-8 counts a non-ASCII byte there as no match (grep in a UTF-8 locale does the same for an
//! invalid byte; in the C locale it would match).

use crate::code_lines::{contains, file_code_lines, rs_test_file};
use std::path::{Path, PathBuf};

/// A side of the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Front,
    Core,
    Both,
    None,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Front => "front",
            Side::Core => "core",
            Side::Both => "both",
            Side::None => "none",
        }
    }

    pub fn parse(s: &[u8]) -> Option<Side> {
        match s {
            b"front" => Some(Side::Front),
            b"core" => Some(Side::Core),
            b"both" => Some(Side::Both),
            _ => None,
        }
    }
}

/// Every regular file under `dir` (relative path string `rel`), not following links.
fn walk(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(md) = std::fs::symlink_metadata(root.join(rel)) else {
        return;
    };
    if md.file_type().is_file() {
        out.push(rel.to_string());
        return;
    }
    if !md.file_type().is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    for n in names {
        walk(root, &format!("{rel}/{n}"), out);
    }
}

fn base(rel: &str) -> &str {
    rel.rsplit_once('/').map_or(rel, |(_, b)| b)
}

/// `cd $t; find rs/bins/noevia-server/src rs/crates/*/src -type f -name '*.rs' ! -name tests.rs
/// ! -path '*/tests/*'` (the glob as bash expands it: names not starting with `.`, sorted, `src`
/// existing in any form).
pub fn front_files(tree: &Path) -> Vec<String> {
    let mut starts = vec!["rs/bins/noevia-server/src".to_string()];
    if let Ok(rd) = std::fs::read_dir(tree.join("rs/crates")) {
        let mut names: Vec<String> = rd
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .filter(|n| std::fs::symlink_metadata(tree.join("rs/crates").join(n).join("src")).is_ok())
            .collect();
        names.sort();
        starts.extend(names.into_iter().map(|n| format!("rs/crates/{n}/src")));
    }
    let mut all = Vec::new();
    for s in starts {
        walk(tree, &s, &mut all);
    }
    all.retain(|f| {
        let b = base(f);
        b.ends_with(".rs") && b != "tests.rs" && !f.contains("/tests/")
    });
    all
}

/// `cd $t; find core/server -type f \( -name '*.cjs' -o -name '*.js' -o -name '*.mjs' \)
/// ! -name '*.test.*' ! -name '*.spec.*' ! -path '*/test/*' ! -path '*/tests/*'
/// ! -path '*/__tests__/*' ! -path '*/node_modules/*'`
pub fn core_files(tree: &Path) -> Vec<String> {
    let mut all = Vec::new();
    walk(tree, "core/server", &mut all);
    all.retain(|f| {
        let b = base(f);
        (b.ends_with(".cjs") || b.ends_with(".js") || b.ends_with(".mjs"))
            && !b.contains(".test.")
            && !b.contains(".spec.")
            && !["/test/", "/tests/", "/__tests__/", "/node_modules/"]
                .iter()
                .any(|p| f.contains(p))
    });
    all
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Does the byte at `i` (if any) match `[^A-Za-z0-9_$]` the way grep in a UTF-8 locale tests it?
fn non_word_at(line: &[u8], valid: bool, i: usize) -> bool {
    match line.get(i) {
        Some(&b) if b < 0x80 => !word(b),
        Some(_) => valid,
        None => false,
    }
}

/// The core grep: `["'\x60]KEY["'\x60]|(^|[^A-Za-z0-9_$])env\.KEY([^A-Za-z0-9_$]|$)`.
pub fn core_line_reads(line: &[u8], key: &[u8]) -> bool {
    if key.is_empty() {
        return false;
    }
    let valid = std::str::from_utf8(line).is_ok();
    let quote = |b: Option<&u8>| matches!(b, Some(b'"' | b'\'' | b'`'));
    let mut i = 0;
    while i + key.len() <= line.len() {
        if line.get(i..i + key.len()) == Some(key) {
            let end = i + key.len();
            if i >= 1 && quote(line.get(i - 1)) && quote(line.get(end)) {
                return true;
            }
            if i >= 4 && line.get(i - 4..i) == Some(b"env.".as_slice()) {
                let before = i == 4 || non_word_at(line, valid, i - 5);
                let after = end == line.len() || non_word_at(line, valid, end);
                if before && after {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn tree_str(tree: &Path) -> Option<&str> {
    tree.to_str()
}

/// `kit_side_reads <tree> <key> <front|core>`.
pub fn side_reads(tree: &Path, key: &[u8], side: Side) -> bool {
    if !crate::is_switch_key(key) {
        return false;
    }
    let Some(t) = tree_str(tree) else {
        return false;
    };
    match side {
        Side::Front => {
            let mut lit = vec![b'"'];
            lit.extend_from_slice(key);
            lit.push(b'"');
            front_files(tree).into_iter().any(|f| {
                let full = format!("{t}/{f}");
                let Ok(text) = std::fs::read(&full) else {
                    return false;
                };
                contains(&text, key)
                    && !rs_test_file(&full)
                    && crate::code_lines::code_lines(&text, false)
                        .iter()
                        .any(|l| contains(l, &lit))
            })
        }
        Side::Core => core_files(tree).into_iter().any(|f| {
            let full = format!("{t}/{f}");
            let Ok(text) = std::fs::read(&full) else {
                return false;
            };
            contains(&text, key)
                && crate::code_lines::code_lines(&text, true)
                    .iter()
                    .any(|l| core_line_reads(l, key))
        }),
        Side::Both | Side::None => false,
    }
}

/// `kit_reads_sides <tree> <key>`: front, core, both or none.
pub fn reads_sides(tree: &Path, key: &[u8]) -> Side {
    match (side_reads(tree, key, Side::Front), side_reads(tree, key, Side::Core)) {
        (true, true) => Side::Both,
        (true, false) => Side::Front,
        (false, true) => Side::Core,
        (false, false) => Side::None,
    }
}

/// `kit_reads <tree> <key> <front|core|both>`: every side named reads KEY.
pub fn reads(tree: &Path, key: &[u8], side: Side) -> bool {
    match side {
        Side::Front | Side::Core => side_reads(tree, key, side),
        Side::Both => side_reads(tree, key, Side::Front) && side_reads(tree, key, Side::Core),
        Side::None => false,
    }
}

/// `kit_row_holds <tree> <switch-code.txt text> <key>`: every row of KEY holds: the file is there
/// (a regular file, links followed) and, when the row names a string, one of its code lines
/// carries it.
pub fn row_holds(tree: &Path, switch_code: &[u8], key: &[u8]) -> bool {
    let t = tree.to_string_lossy();
    for rec in crate::records(switch_code) {
        let f = crate::read_fields(rec, 3);
        let (k, p, s) = match f.as_slice() {
            [k, p, s] => (k, p, s),
            _ => continue,
        };
        if k.is_empty() || k.first() == Some(&b'#') || k.as_slice() != key {
            continue;
        }
        let path = PathBuf::from(format!("{t}/{}", String::from_utf8_lossy(p)));
        if p.contains(&0) || std::str::from_utf8(p).is_err() || !path.is_file() {
            return false;
        }
        if s.is_empty() {
            continue;
        }
        let js = [b".cjs".as_slice(), b".js", b".mjs"]
            .iter()
            .any(|x| p.ends_with(x));
        if !file_code_lines(&path, js).iter().any(|l| contains(l, s)) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_grep() {
        assert!(core_line_reads(b"x('NOEVIA_X')", b"NOEVIA_X"));
        assert!(core_line_reads(b"x(\"NOEVIA_X`)", b"NOEVIA_X"));
        assert!(core_line_reads(b"process.env.NOEVIA_X)", b"NOEVIA_X"));
        assert!(core_line_reads(b"env.NOEVIA_X", b"NOEVIA_X"));
        assert!(!core_line_reads(b"myenv.NOEVIA_X", b"NOEVIA_X"));
        assert!(!core_line_reads(b"$env.NOEVIA_X", b"NOEVIA_X"));
        assert!(!core_line_reads(b"env.NOEVIA_X2", b"NOEVIA_X"));
        assert!(!core_line_reads(b"env.NOEVIA_X$", b"NOEVIA_X"));
        assert!(!core_line_reads(b"'NOEVIA_X2'", b"NOEVIA_X"));
        assert!(core_line_reads("é env.NOEVIA_Xé".as_bytes(), b"NOEVIA_X"));
        assert!(core_line_reads("éenv.NOEVIA_X".as_bytes(), b"NOEVIA_X"));
        assert!(!core_line_reads(b"\xffenv.NOEVIA_X", b"NOEVIA_X"));
    }
}
