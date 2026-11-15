//! Two account pairings of assemble-release.sh (council p22):
//! - retention PUT (script lines 2380-2404): the retention writer (`PUT /api/account/retention`) and the hourly
//!   sweep share one native writer, so Core's refusal row in `rust-auth.cjs` and the front's `routes.toml` row
//!   move together;
//! - account deletion (2479-2507): Core's `rust-admin-users.cjs` refusal and the front's `rust-admin-users`
//!   capability, with exactly DELETE of `/api/admin/users/{id}` Rust's, and no way left in Core to delete an
//!   account.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix.
use crate::bridged::{code_has, ere};
use crate::guard::{
    grep_fixed, move_capability, project_routes_core, read_file, records, routes_toml_file,
    tab_fields, MoveKind,
};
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

const DELETION: &str = "account deletion ownership pairing";
const USERS_PATH: &[u8] = b"/api/admin/users/{id}";

/// awk `n = split($4, m, /[^A-Z]+/)`, then every non-empty piece is DELETE and there is exactly one.
fn delete_only(methods: &[u8]) -> bool {
    let mut k = 0usize;
    for piece in methods.split(|c| !c.is_ascii_uppercase()) {
        if piece.is_empty() {
            continue;
        }
        if piece != b"DELETE" {
            return false;
        }
        k += 1;
    }
    k == 1
}

/// `grep -qE ERE FILE`: some line of the raw file matches; a missing file or a bad pattern is false.
fn file_matches(path: &Path, pattern: &str) -> bool {
    let (Some(src), Some(re)) = (read_file(path), ere(pattern)) else {
        return false;
    };
    records(&src).iter().any(|l| re.is_match(l))
}

/// The account deletion pairing on an assembled tree.
pub fn account_deletion_pairing(tree: &Path) -> Result<(), String> {
    let core = grep_fixed(
        &tree.join("core/server/index.cjs"),
        "require('./rust-admin-users.cjs')",
    );
    let rs = move_capability(
        read_file(&tree.join("rs/bins/noevia-server/src/lib.rs")).as_deref(),
        "FEATURES",
        "rust-admin-users",
        MoveKind::Features,
    );
    if core != rs {
        return Err(format!("{DELETION}: Core and Rust must move together"));
    }
    if !rs {
        return Ok(());
    }
    let contract = tree.join("rs/contracts/http/routes.toml");
    if !contract.is_file() {
        return Err(format!("{DELETION}: missing route contract"));
    }
    let must = || format!("{DELETION}: exactly DELETE /api/admin/users/{{id}} must belong to Rust");
    let rt = routes_toml_file(&contract);
    if rt.error.is_some() {
        // set -o pipefail: a refused routes.toml fails the pipeline.
        return Err(must());
    }
    let mut rows = 0usize;
    for r in &rt.routes {
        let [path, owner, switch, methods] = tab_fields(r);
        if path != USERS_PATH {
            continue;
        }
        if owner != b"rust" || switch != b"-" || !delete_only(&methods) {
            return Err(must());
        }
        rows += 1;
    }
    if rows != 1 {
        return Err(format!("{DELETION}: incomplete route ownership"));
    }
    let refused = project_routes_core(
        read_file(&tree.join("core/server/rust-admin-users.cjs")).as_deref(),
        "OWNED_ROUTES",
    );
    if refused != [b"DELETE /api/admin/users/{}".to_vec()] {
        return Err(format!(
            "{DELETION}: Core must refuse exactly DELETE /api/admin/users/{{id}}"
        ));
    }
    if file_matches(
        &tree.join("core/server/auth.cjs"),
        r"^[[:space:]]+deleteUser[[:space:]]*\(",
    ) || !grep_fixed(
        &tree.join("core/server/rust-auth.cjs"),
        "users is written by the Rust front",
    ) {
        return Err(format!("{DELETION}: Core can still delete an account (auth.cjs deleteUser, or rust-auth.cjs does not refuse users)"));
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
    fn delete_alone() {
        for yes in [&b"DELETE"[..], b" DELETE ", b"DELETE,", b"\"DELETE\""] {
            assert!(delete_only(yes), "{}", String::from_utf8_lossy(yes));
        }
        for no in [&b"-"[..], b"", b"GET,DELETE", b"DELETE,DELETE", b"DELETEX", b"delete"] {
            assert!(!delete_only(no), "{}", String::from_utf8_lossy(no));
        }
    }

    #[test]
    fn the_core_row_is_the_shell_needle() {
        assert_eq!(CORE_ROW, "  [/^\\/api\\/account\\/retention$/, ['GET', 'PUT']],");
    }
}
