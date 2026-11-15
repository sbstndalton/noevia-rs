//! `kit_code_lines <file> [js]` and `kit_rs_test_file <file>`: the code lines of a source file, as
//! the kit (and the assembler's `code_body`) read them, and whether a Rust file is a test module.

use std::path::Path;

/// The awk `cut(l)`: the line up to a `//` outside a string. Strings open on `"` (and, for JS, on
/// `'` and `` ` ``), end on the same quote, and a backslash in one takes the next byte with it.
/// A string still open at the end of the line simply ends there.
pub fn cut(line: &[u8], js: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while let Some(&c) = line.get(i) {
        if let Some(q) = quote {
            out.push(c);
            if c == b'\\' {
                i += 1;
                if let Some(&n) = line.get(i) {
                    out.push(n);
                }
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || (js && (c == b'\'' || c == b'`')) {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == b'/' && line.get(i + 1) == Some(&b'/') {
            break;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn strip_blanks(l: &[u8]) -> &[u8] {
    let s = l
        .iter()
        .position(|b| *b != b' ' && *b != b'\t')
        .unwrap_or(l.len());
    l.get(s..).unwrap_or_default()
}

const CFG_TEST: &[u8] = b"#[cfg(test)]";

/// The rest of `l` after `pub ` or `pub(<lowercase>) ` (the regexes' optional group).
fn after_pub(l: &[u8]) -> Option<&[u8]> {
    let r = l.strip_prefix(b"pub")?;
    let r = match r.strip_prefix(b"(") {
        Some(inner) => {
            let n = inner.iter().take_while(|b| b.is_ascii_lowercase()).count();
            if n == 0 || inner.get(n) != Some(&b')') {
                return None;
            }
            inner.get(n + 1..)?
        }
        None => r,
    };
    r.strip_prefix(b" ")
}

fn plain_mod(l: &[u8]) -> bool {
    l.starts_with(b"mod") && matches!(l.get(3), Some(b' ' | b'\t'))
}

/// `/^(pub(\([a-z]+\))? )?mod[ \t]/`
pub fn starts_mod(l: &[u8]) -> bool {
    after_pub(l).is_some_and(plain_mod) || plain_mod(l)
}

/// `cut(l) ~ /;[ \t]*$/`
fn ends_with_semicolon(l: &[u8], js: bool) -> bool {
    let c = cut(l, js);
    let end = c
        .iter()
        .rposition(|b| *b != b' ' && *b != b'\t')
        .and_then(|p| c.get(p));
    end == Some(&b';')
}

/// The code lines of file text (see lib.sh): no comment line or block, no trailing `//` comment,
/// nothing from a top-level `#[cfg(test)] mod x {` on (a declared `mod x;` line is only skipped).
pub fn code_lines(text: &[u8], js: bool) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut block = false;
    let mut pend = false;
    for rec in crate::records(text) {
        if block {
            if contains(rec, b"*/") {
                block = false;
            }
            continue;
        }
        if let Some(r) = rec.strip_prefix(CFG_TEST) {
            let r = strip_blanks(r);
            if starts_mod(r) {
                if ends_with_semicolon(r, js) {
                    continue;
                }
                return out;
            }
            if r.is_empty() {
                pend = true;
                continue;
            }
            // anything else after the attribute falls through to the rules below
        }
        if pend && strip_blanks(rec).starts_with(b"#[") {
            continue;
        }
        if pend {
            pend = false;
            if starts_mod(rec) {
                if ends_with_semicolon(rec, js) {
                    continue;
                }
                return out;
            }
        }
        let line = strip_blanks(rec);
        if line.starts_with(b"//") {
            continue;
        }
        if line.starts_with(b"/*") {
            if !contains(line, b"*/") {
                block = true;
            }
            continue;
        }
        out.push(cut(rec, js));
    }
    out
}

/// `kit_code_lines <file> [js]`: a file that is not there (or not a regular file) has none.
pub fn file_code_lines(path: &Path, js: bool) -> Vec<Vec<u8>> {
    if !path.is_file() {
        return Vec::new();
    }
    std::fs::read(path).map_or_else(|_| Vec::new(), |t| code_lines(&t, js))
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// The awk program of `kit_rs_test_file` over one candidate parent's text: a `#[cfg(test)]`
/// attribute (indented or not) on the line of `mod NAME;` or the line after (attributes between).
fn declares_test_mod(text: &[u8], name: &[u8]) -> bool {
    // `^[ \t]*(pub(\([a-z]+\))? )?mod[ \t]+NAME[ \t]*;([ \t]*//.*)?$`
    let m = |l: &[u8]| -> bool {
        let l = strip_blanks(l);
        after_pub(l).is_some_and(|r| mod_tail(r, name)) || mod_tail(l, name)
    };
    let mut pend = false;
    for rec in crate::records(text) {
        let s = strip_blanks(rec);
        if let Some(r) = s.strip_prefix(CFG_TEST) {
            let r = strip_blanks(r);
            if m(r) {
                return true;
            }
            if r.is_empty() {
                pend = true;
            }
            continue;
        }
        if pend && s.starts_with(b"#[") {
            continue;
        }
        if pend {
            pend = false;
            if m(rec) {
                return true;
            }
        }
    }
    false
}

/// `mod[ \t]+NAME[ \t]*;([ \t]*//.*)?$` at the start of `l`.
fn mod_tail(l: &[u8], name: &[u8]) -> bool {
    let Some(r) = l.strip_prefix(b"mod") else {
        return false;
    };
    let n = r.iter().take_while(|b| **b == b' ' || **b == b'\t').count();
    if n == 0 {
        return false;
    }
    let Some(r) = r.get(n..).and_then(|x| x.strip_prefix(name)) else {
        return false;
    };
    let r = strip_blanks(r);
    let Some(r) = r.strip_prefix(b";") else {
        return false;
    };
    // `;([ \t]*//.*)?$`: blanks after the `;` only before a comment
    r.is_empty() || strip_blanks(r).starts_with(b"//")
}

/// `kit_rs_test_file <file>`: the Rust file is a module its parent declares under `#[cfg(test)]`
/// (`mod x;` in lib.rs/main.rs/mod.rs beside it, or in the `<dir>.rs` whose directory holds it).
/// `file` is the path string the shell passes (`$t/$f`); parents are found by string surgery on it
/// exactly as the shell's parameter expansions do.
pub fn rs_test_file(file: &str) -> bool {
    let (d, n) = if let Some(d) = file.strip_suffix("/mod.rs") {
        let n = d.rsplit_once('/').map_or(d, |(_, n)| n);
        let d = d.rsplit_once('/').map_or(d, |(p, _)| p);
        (d.to_string(), n.to_string())
    } else {
        let d = file.rsplit_once('/').map_or(file, |(p, _)| p);
        let base = file.rsplit_once('/').map_or(file, |(_, b)| b);
        let n = base.strip_suffix(".rs").unwrap_or(base);
        (d.to_string(), n.to_string())
    };
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return false;
    }
    for p in [
        format!("{d}/lib.rs"),
        format!("{d}/main.rs"),
        format!("{d}/mod.rs"),
        format!("{d}.rs"),
    ] {
        if p == file || !Path::new(&p).is_file() {
            continue;
        }
        if std::fs::read(&p).is_ok_and(|t| declares_test_mod(&t, n.as_bytes())) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(t: &str, js: bool) -> Vec<String> {
        code_lines(t.as_bytes(), js)
            .into_iter()
            .map(|l| String::from_utf8_lossy(&l).into_owned())
            .collect()
    }

    #[test]
    fn comments_and_strings() {
        assert_eq!(cut(br#"let a = "x//y"; // c"#, false), br#"let a = "x//y"; "#.to_vec());
        assert_eq!(cut(b"a('//') // c", true), b"a('//') ".to_vec());
        assert_eq!(cut(b"a('//') // c", false), b"a('".to_vec());
        assert_eq!(cut(br#""a\"//" x"#, false), br#""a\"//" x"#.to_vec());
        assert_eq!(cut(b"\"open\\", false), b"\"open\\".to_vec());
        let t = "a\n  // c\n/* b\nstill\n*/ gone\nb /* x */\n  /* one */ dropped\nc";
        assert_eq!(lines(t, false), vec!["a", "b /* x */", "c"]);
    }

    #[test]
    fn test_modules() {
        let t = "a\n#[cfg(test)]\nmod tests;\nb\n#[cfg(test)]\n#[allow(x)]\nmod t {\nhidden\n}";
        assert_eq!(lines(t, false), vec!["a", "b"]);
        let t = "a\n#[cfg(test)] pub(crate) mod t {\nhidden";
        assert_eq!(lines(t, false), vec!["a"]);
        let t = "a\n#[cfg(test)] fn f() {}\nb";
        assert_eq!(lines(t, false), vec!["a", "#[cfg(test)] fn f() {}", "b"]);
        let t = "a\n  #[cfg(test)]\nmod t {\nb";
        assert_eq!(lines(t, false), vec!["a", "  #[cfg(test)]", "mod t {", "b"]);
    }

    #[test]
    fn mod_shapes() {
        assert!(starts_mod(b"mod x {"));
        assert!(starts_mod(b"pub mod x;"));
        assert!(starts_mod(b"pub(crate) mod\tx"));
        assert!(!starts_mod(b"pub(crate)mod x"));
        assert!(!starts_mod(b"pub(in x) mod y"));
        assert!(!starts_mod(b"module x"));
        assert!(mod_tail(b"mod x ; // c", b"x"));
        assert!(!mod_tail(b"mod x;  ", b"x"));
        assert!(!mod_tail(b"mod xy;", b"x"));
        assert!(declares_test_mod(b"#[cfg(test)]\n#[path = \"x\"]\n  pub mod t; // t\n", b"t"));
        assert!(!declares_test_mod(b"#[cfg(test)]\nfn f() {}\nmod t;\n", b"t"));
    }
}
