//! The web-address pairings of assemble-release.sh (council p23), on an assembled tree:
//! - [`web_address_no_routes_pairing`] (script lines 3395-3401): a Core that refuses the web-address GETs with no
//!   Rust `routes.toml` at all cannot be paired (kept outside the routes-file block so removing the file does
//!   not bypass the pairing);
//! - [`web_address_pairing`] (4180-4201, inside the `routes.toml` block): the three GETs (`/api/admin/web-address`,
//!   `/api/instance`, `/.well-known/webauthn`) move together, and the two POST writers (`/api/admin/web-address`
//!   and `…/remove`) move with them on the dependent pair; HEAD and every other method stay Node's. Then the
//!   front's compiled `FEATURES` capabilities and the web supervisor's prelaunch comparison.
//!
//! [`routes_rs`] is `web_address_routes_rs` and [`routes_core`] is `web_address_routes_core`, each as the set of
//! lines it prints (`sort -u`; both sides are compared as sets, so the shell's collation does not matter).
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix.
//!
//! In `order::ORDER` as `web-address-no-routes` (3400) and `web-address` (4189) since council p23.
use crate::guard::{grep_fixed, move_capability, read_file, routes_toml_file, tab_fields, MoveKind, Route};
use std::collections::BTreeSet;
use std::path::Path;

const PAIR: &str = "web-address ownership pairing";
const GET_PAIR: &str = "web-address GET ownership pairing";
const POST_PAIR: &str = "web-address POST ownership pairing";

const PATHS: [&[u8]; 4] =
    [b"/api/instance", b"/.well-known/webauthn", b"/api/admin/web-address", b"/api/admin/web-address/remove"];

const READ_OWNER: &str = "const WEB_ADDRESS_READ_OWNER = 'noevia-web-address-read-rust/1';";
const GET_METHOD: &str = "  return method === 'GET' && OWNED_GET_PATHS.includes(pathname);";
const WRITE_OWNER: &str = "const WEB_ADDRESS_WRITE_OWNER = 'noevia-web-address-write-rust/1';";
const WRITE_EXPORT: &str = "module.exports = { WEB_ADDRESS_READ_OWNER, WEB_ADDRESS_WRITE_OWNER, OWNED_GET_PATHS, OWNED_POST_PATHS, ROUTE_REFUSAL, WRITE_REFUSAL, ownedRead, ownedWrite, refuseOwnedRead, refuseOwnedWrite, refuseOwned };";
const WRITE_PATHS: &str =
    "const OWNED_POST_PATHS = Object.freeze(['/api/admin/web-address', '/api/admin/web-address/remove']);";
const POST_METHOD: &str = "  return method === 'POST' && OWNED_POST_PATHS.includes(pathname);";
const WRITE_REFUSAL: &str =
    "  return refuseOwnedRead(req, res, pathname, json) || refuseOwnedWrite(req, res, pathname, json);";
const WRITE_WIRING: &str = "    if (require('./rust-web-address.cjs').refuseOwned(req, res, p, json)) return;";
const WRITE_GUARD: &str =
    "  previous_origins: ['Web address changes are owned by the Rust front.', 'RUST_WEB_ADDRESS_WRITE_OWNED'],";
const READ_EXPORT: &str =
    "module.exports = { WEB_ADDRESS_READ_OWNER, OWNED_GET_PATHS, ROUTE_REFUSAL, ownedRead, refuseOwnedRead };";
const READ_WIRING: &str = "    if (require('./rust-web-address.cjs').refuseOwnedRead(req, res, p, json)) return;";

/// The lines both sides print when the GETs alone are Rust's.
pub fn expected_get() -> BTreeSet<Vec<u8>> {
    ["GET /api/admin/web-address", "GET /api/instance", "GET /.well-known/webauthn"]
        .iter()
        .map(|l| l.as_bytes().to_vec())
        .collect()
}

/// The lines both sides print when the POST writers moved too.
pub fn expected_write() -> BTreeSet<Vec<u8>> {
    let mut all = expected_get();
    all.insert(b"POST /api/admin/web-address".to_vec());
    all.insert(b"POST /api/admin/web-address/remove".to_vec());
    all
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// `web_address_routes_rs`: for each of the four paths owned by `rust`, `invalid PATH` when it is switched or
/// has no method list, else `METHOD PATH` per comma-separated method (blanks removed), `invalid PATH` (and the
/// rest of that row skipped, awk `next`) at the first that is not exactly GET or POST.
pub fn routes_rs(routes: &[Route]) -> BTreeSet<Vec<u8>> {
    let mut out = BTreeSet::new();
    for r in routes {
        let [path, owner, switch, methods] = tab_fields(r);
        if !PATHS.contains(&path.as_slice()) || owner != b"rust" {
            continue;
        }
        if switch != b"-" || methods == b"-" {
            out.insert(cat(&[b"invalid ".as_slice(), path.as_slice()]));
            continue;
        }
        // awk `split("", m, ",")` has no element: an empty field prints nothing.
        if methods.is_empty() {
            continue;
        }
        for m in methods.split(|c| *c == b',') {
            let m: Vec<u8> = m.iter().copied().filter(|c| *c != b' ' && *c != b'\t').collect();
            if m != b"GET" && m != b"POST" {
                out.insert(cat(&[b"invalid ".as_slice(), path.as_slice()]));
                break;
            }
            out.insert(cat(&[m.as_slice(), b" ".as_slice(), path.as_slice()]));
        }
    }
    out
}

/// The file's lines as grep reads them (split at `\n`).
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|c| *c == b'\n')
}

/// `grep -qxF LINE FILE`: some line is exactly LINE; a missing or unreadable file is false.
fn has_line(path: &Path, line: &str) -> bool {
    match std::fs::read(path) {
        Ok(text) => lines(&text).any(|l| l == line.as_bytes()),
        Err(_) => false,
    }
}

/// `sed -n '/^START/,/]);/p'`: from each line starting with `start` through the next later line holding
/// `]);` (to the end when there is none); a range may start again after it ends.
fn sed_range<'a>(text: &'a [u8], start: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let mut inside = false;
    for l in lines(text) {
        if inside {
            out.push(l);
            if l.windows(3).any(|w| w == b"]);") {
                inside = false;
            }
        } else if l.starts_with(start) {
            out.push(l);
            inside = true;
        }
    }
    out
}

/// `grep -oE "'(ALT|…)'" | tr -d "'"`: each quoted alternative, left to right, without overlap. The
/// alternatives all end at the closing quote, so at most one matches at a position (longest listed first).
fn quoted(lines: &[&[u8]], alts: &[&str]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for l in lines {
        let mut i = 0usize;
        while i < l.len() {
            let rest = l.get(i..).unwrap_or_default();
            match alts.iter().find(|a| {
                rest.strip_prefix(b"'")
                    .and_then(|r| r.strip_prefix(a.as_bytes()))
                    .is_some_and(|r| r.starts_with(b"'"))
            }) {
                Some(a) => {
                    out.push(a.as_bytes().to_vec());
                    i += a.len() + 2;
                }
                None => i += 1,
            }
        }
    }
    out
}

const GET_ALTS: [&str; 3] = ["/api/instance", "/api/admin/web-address", "/.well-known/webauthn"];
const POST_ALTS: [&str; 2] = ["/api/admin/web-address/remove", "/api/admin/web-address"];

fn prefixed(method: &[u8], paths: Vec<Vec<u8>>) -> impl Iterator<Item = Vec<u8>> + '_ {
    paths.into_iter().map(move |p| cat(&[method, b" ".as_slice(), p.as_slice()]))
}

/// The script's silent exit: `web_core="$(web_address_routes_core)"` under `set -e -o pipefail` when the
/// read-only branch's last pipeline (`sed … | grep -oE …`) finds no GET path (grep status 1, no `die` text).
pub const CORE_ABORT: &str =
    "exit 1 without a message: web_address_routes_core read no OWNED_GET_PATHS entry (set -e, pipefail)";

/// `web_address_routes_core`: nothing when Core has no `rust-web-address.cjs`; one `invalid-…` token at the
/// first exact line missing; else the GET lines (and on a writer-capable Core the POST lines) read from the
/// `OWNED_GET_PATHS`/`OWNED_POST_PATHS` arrays. `Err(())` is the read-only branch with no GET path, where the
/// function's status is grep's 1 and the script exits ([`CORE_ABORT`]). The writer branch ends in the POST
/// pipeline, which always matches once its exact `OWNED_POST_PATHS` line is there.
pub fn routes_core(tree: &Path) -> Result<BTreeSet<Vec<u8>>, ()> {
    let source = tree.join("core/server/rust-web-address.cjs");
    let index = tree.join("core/server/index.cjs");
    let auth = tree.join("core/server/rust-auth.cjs");
    let token = |t: &str| Ok(BTreeSet::from([t.as_bytes().to_vec()]));
    // [ -f "$source" ] || return 0
    if !source.is_file() {
        return Ok(BTreeSet::new());
    }
    let text = std::fs::read(&source).unwrap_or_default();
    let has = |line: &str| lines(&text).any(|l| l == line.as_bytes());
    if !has(READ_OWNER) {
        return token("invalid-marker");
    }
    if !has(GET_METHOD) {
        return token("invalid-method");
    }
    let gets = prefixed(b"GET", quoted(&sed_range(&text, b"const OWNED_GET_PATHS = "), &GET_ALTS));
    if has(WRITE_OWNER) {
        for (line, what) in [
            (WRITE_EXPORT, "invalid-export"),
            (WRITE_PATHS, "invalid-write-paths"),
            (POST_METHOD, "invalid-write-method"),
            (WRITE_REFUSAL, "invalid-write-refusal"),
        ] {
            if !has(line) {
                return token(what);
            }
        }
        if !has_line(&index, WRITE_WIRING) {
            return token("invalid-wiring");
        }
        if !has_line(&auth, WRITE_GUARD) {
            return token("invalid-write-guard");
        }
        let posts = prefixed(b"POST", quoted(&sed_range(&text, b"const OWNED_POST_PATHS = "), &POST_ALTS));
        Ok(gets.chain(posts).collect())
    } else {
        if !has(READ_EXPORT) {
            return token("invalid-export");
        }
        if !has_line(&index, READ_WIRING) {
            return token("invalid-wiring");
        }
        let gets: BTreeSet<Vec<u8>> = gets.collect();
        if gets.is_empty() {
            return Err(());
        }
        Ok(gets)
    }
}

/// Lines 3397-3400: with no `rs/contracts/http/routes.toml`, a Core that prints anything is refused.
pub fn web_address_no_routes_pairing(tree: &Path) -> Result<(), String> {
    if tree.join("rs/contracts/http/routes.toml").is_file() {
        return Ok(());
    }
    match routes_core(tree) {
        Err(()) => Err(CORE_ABORT.to_string()),
        Ok(core) if core.is_empty() => Ok(()),
        Ok(_) => Err(format!("{GET_PAIR}: core refuses GETs but Rust routes.toml is missing")),
    }
}

/// Lines 4182-4201 (the caller has a `routes.toml`; the script has already died at 4174 on a table that
/// `routes_toml` refuses, which is refused here too).
pub fn web_address_pairing(tree: &Path) -> Result<(), String> {
    let contract = tree.join("rs/contracts/http/routes.toml");
    // `if [ -f "$tree/rs/contracts/http/routes.toml" ]` around the whole block.
    if !contract.is_file() {
        return Ok(());
    }
    let rt = routes_toml_file(&contract);
    if let Some(e) = rt.error {
        return Err(format!(
            "routes.toml cannot be read safely, so the switch checks would not be trustworthy (#2096): {e}"
        ));
    }
    let rs = routes_rs(&rt.routes);
    let core = routes_core(tree).map_err(|()| CORE_ABORT.to_string())?;
    if rs.is_empty() && core.is_empty() {
        return Ok(());
    }
    let (get, write) = (expected_get(), expected_write());
    let get_pair = rs == get && core == get;
    let write_pair = rs == write && core == write;
    if !get_pair && !write_pair {
        return Err(format!(
            "{PAIR}: Rust and Node must agree on three GETs and both POST writers together; preserve HEAD/other methods"
        ));
    }
    let lib = read_file(&tree.join("rs/bins/noevia-server/src/lib.rs"));
    if !move_capability(lib.as_deref(), "FEATURES", "rust-web-address-read", MoveKind::Features) {
        return Err(format!("{GET_PAIR}: Rust route table lacks a compiled --features declaration"));
    }
    let supervisor = tree.join("noevia/build/web-supervisor.sh");
    if rs == write {
        if !move_capability(lib.as_deref(), "FEATURES", "rust-web-address-write", MoveKind::Features) {
            return Err(format!("{POST_PAIR}: Rust route table lacks a compiled --features declaration"));
        }
        if !grep_fixed(&supervisor, "rust-web-address-write") {
            return Err(format!("{POST_PAIR}: web supervisor lacks a prelaunch capability comparison"));
        }
    }
    if !(grep_fixed(&supervisor, "WEB_ADDRESS_READ_OWNER") && grep_fixed(&supervisor, "rust-web-address-read")) {
        return Err(format!("{GET_PAIR}: web supervisor lacks a prelaunch capability comparison"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::expect_used)]
    use super::*;

    #[test]
    fn quoted_paths_are_read_left_to_right() {
        let l: &[u8] = b"const OWNED_POST_PATHS = Object.freeze(['/api/admin/web-address', '/api/admin/web-address/remove']);";
        let got = quoted(&[l], &POST_ALTS);
        assert_eq!(got, vec![b"/api/admin/web-address".to_vec(), b"/api/admin/web-address/remove".to_vec()]);
        // The closing quote is part of the match: a longer unquoted path is not read.
        let longer: &[u8] = b"'/api/instance/x'";
        assert!(quoted(&[longer], &GET_ALTS).is_empty());
        let twice: &[u8] = b"'/api/instance''/api/instance'";
        assert_eq!(quoted(&[twice], &GET_ALTS).len(), 2);
    }

    #[test]
    fn sed_range_runs_to_the_closing_line() {
        let text = b"x\nconst OWNED_GET_PATHS = Object.freeze([\n  '/api/instance',\n]);\n'/api/instance'\n";
        let r = sed_range(text, b"const OWNED_GET_PATHS = ");
        assert_eq!(r.len(), 3);
        // A one-line array ends on its own line only when a later line closes it (sed checks the end
        // address from the next line on).
        let text = b"const OWNED_GET_PATHS = Object.freeze(['/api/instance']);\n'/api/admin/web-address'\n]);\nz\n";
        assert_eq!(sed_range(text, b"const OWNED_GET_PATHS = ").len(), 3);
    }

    #[test]
    fn a_read_only_core_with_no_get_path_aborts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let t = dir.path();
        let w = |rel: &str, text: &str| {
            let p = t.join(rel);
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).ok();
            }
            std::fs::write(p, text).ok();
        };
        let lines = |get_paths: &str| {
            format!("{READ_OWNER}\nconst OWNED_GET_PATHS = Object.freeze([{get_paths}]);\n{GET_METHOD}\n{READ_EXPORT}\n")
        };
        w("core/server/index.cjs", &format!("{READ_WIRING}\n"));
        w("core/server/rust-web-address.cjs", &lines(""));
        assert_eq!(routes_core(t), Err(()));
        assert_eq!(web_address_no_routes_pairing(t), Err(CORE_ABORT.to_string()));
        // With the three paths the no-routes pairing refuses with its own text.
        w(
            "core/server/rust-web-address.cjs",
            &lines("'/api/instance', '/api/admin/web-address', '/.well-known/webauthn'"),
        );
        assert_eq!(routes_core(t), Ok(expected_get()));
        assert_eq!(
            web_address_no_routes_pairing(t),
            Err(format!("{GET_PAIR}: core refuses GETs but Rust routes.toml is missing"))
        );
        // No Core module at all: nothing to pair.
        std::fs::remove_file(t.join("core/server/rust-web-address.cjs")).ok();
        assert_eq!(web_address_no_routes_pairing(t), Ok(()));
    }

    fn route(path: &str, owner: &str, switch: &str, methods: &str) -> Route {
        Route {
            path: path.as_bytes().to_vec(),
            owner: owner.as_bytes().to_vec(),
            switch: switch.as_bytes().to_vec(),
            methods: methods.as_bytes().to_vec(),
        }
    }

    #[test]
    fn rust_rows_print_methods_or_invalid() {
        let rows = [
            route("/api/instance", "rust", "-", "GET"),
            route("/.well-known/webauthn", "rust", "-", " GET "),
            route("/api/admin/web-address", "rust", "-", "GET,POST"),
            route("/api/other", "rust", "-", "GET"),
            route("/api/admin/web-address/remove", "node", "-", "POST"),
        ];
        let got = routes_rs(&rows);
        let mut want = expected_get();
        want.insert(b"POST /api/admin/web-address".to_vec());
        assert_eq!(got, want);
        let got = routes_rs(&[route("/api/instance", "rust", "-", "GET,HEAD,POST")]);
        assert_eq!(
            got,
            BTreeSet::from([b"GET /api/instance".to_vec(), b"invalid /api/instance".to_vec()])
        );
        assert_eq!(routes_rs(&[route("/api/instance", "rust", "NOEVIA_X", "GET")]).len(), 1);
        assert!(routes_rs(&[route("/api/instance", "rust", "-", "-")]).contains(b"invalid /api/instance".as_slice()));
    }
}
