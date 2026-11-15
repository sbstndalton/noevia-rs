//! The retention PUT ownership pairing of assemble-release.sh (script lines 2380-2404, council p22): the
//! retention writer (`PUT /api/account/retention`) and the hourly sweep share one native writer, so Core's
//! refusal row in `rust-auth.cjs` and the front's `routes.toml` row move together.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix.
use crate::bridged::code_has;
use crate::guard::{grep_fixed, read_file, routes_toml_file, tab_fields};
use std::path::Path;

const RETENTION: &str = "retention PUT ownership pairing";
const RETENTION_PATH: &[u8] = b"/api/account/retention";
/// `grep -qF "  [/^\\/api\\/account\\/retention$/, ['GET', 'PUT']],"` (bash turns each `\\` into `\`).
pub const CORE_ROW: &str = r"  [/^\/api\/account\/retention$/, ['GET', 'PUT']],";

/// awk `$4 ~ /(^|,)[ \t]*PUT([ \t]*,|[ \t]*$)/`: one comma-separated element is `PUT` between blanks.
fn names_put(methods: &[u8]) -> bool {
    methods
        .split(|c| *c == b',')
        .any(|m| trim_blanks(m) == b"PUT")
}

/// Spaces and tabs off both ends (the awk class `[ \t]`).
fn trim_blanks(s: &[u8]) -> &[u8] {
    let is = |c: &u8| *c == b' ' || *c == b'\t';
    let start = s.iter().position(|c| !is(c)).unwrap_or(s.len());
    let end = s.iter().rposition(|c| !is(c)).map_or(start, |e| e + 1);
    s.get(start..end).unwrap_or_default()
}

/// How many `routes.toml` rows give Rust the PUT (the awk prints one line each); a table that `routes_toml`
/// refuses reads as empty (`|| retention_table=""`), as does a missing one.
fn rs_rows(tree: &Path) -> usize {
    let contract = tree.join("rs/contracts/http/routes.toml");
    if !contract.is_file() {
        return 0;
    }
    let rt = routes_toml_file(&contract);
    if rt.error.is_some() {
        return 0;
    }
    rt.routes
        .iter()
        .filter(|r| {
            let [path, owner, _switch, methods] = tab_fields(r);
            path == RETENTION_PATH && owner == b"rust" && (methods == b"-" || names_put(&methods))
        })
        .count()
}

/// The retention PUT pairing on an assembled tree.
pub fn retention_pairing(tree: &Path) -> Result<(), String> {
    let core = grep_fixed(&tree.join("core/server/rust-auth.cjs"), CORE_ROW);
    // `[ "$core" = "$rs" ]`: core is empty or one line; two rows print two lines and never match.
    let rs = rs_rows(tree);
    let paired = if core { rs == 1 } else { rs == 0 };
    if !paired {
        return Err(format!("{RETENTION}: Core and Rust must move together"));
    }
    if !core {
        return Ok(());
    }
    let account = tree.join("core/server/routes/account.cjs");
    let src = read_file(&account);
    if !code_has(src.as_deref(), "Retention settings are owned by the Rust front.") {
        return Err(format!("{RETENTION}: Core must refuse the moved writer"));
    }
    if code_has(src.as_deref(), r"retention\.write\(") {
        return Err(format!("{RETENTION}: Core still writes retention settings"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_in_a_method_list() {
        for yes in [&b"PUT"[..], b"GET,PUT", b"GET, PUT", b" PUT \t", b"PUT,GET", b"\tPUT"] {
            assert!(names_put(yes), "{}", String::from_utf8_lossy(yes));
        }
        for no in [&b"GET"[..], b"PUTX", b"XPUT", b"GET PUT", b"", b"put"] {
            assert!(!names_put(no), "{}", String::from_utf8_lossy(no));
        }
    }

    #[test]
    fn the_core_row_is_the_shell_needle() {
        assert_eq!(CORE_ROW, "  [/^\\/api\\/account\\/retention$/, ['GET', 'PUT']],");
    }
}
