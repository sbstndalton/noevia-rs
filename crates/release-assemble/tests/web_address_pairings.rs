//! The web-address pairings (council p23) on assembled trees: the GET-only pair, the write pair, a split
//! between Rust and Node, the compiled FEATURES declarations, the supervisor's prelaunch comparison, and the
//! silent abort of a read-only Core that lists no GET path. Core's lines are the script's exact `grep -qxF`
//! lines (assemble-release.sh 516-537 at noevia df816a8a).
#![allow(clippy::expect_used, clippy::indexing_slicing)]
use release_assemble::web_address_pairings::{web_address_pairing, CORE_ABORT};
use std::path::Path;

const PAIR: &str = "web-address ownership pairing";
const GET_PAIR: &str = "web-address GET ownership pairing";
const POST_PAIR: &str = "web-address POST ownership pairing";

const READ_CORE: &str = "'use strict';
const WEB_ADDRESS_READ_OWNER = 'noevia-web-address-read-rust/1';
const OWNED_GET_PATHS = Object.freeze([
  '/api/instance',
  '/api/admin/web-address',
  '/.well-known/webauthn',
]);
function ownedRead(method, pathname) {
  return method === 'GET' && OWNED_GET_PATHS.includes(pathname);
}
module.exports = { WEB_ADDRESS_READ_OWNER, OWNED_GET_PATHS, ROUTE_REFUSAL, ownedRead, refuseOwnedRead };
";

const WRITE_CORE: &str = "'use strict';
const WEB_ADDRESS_READ_OWNER = 'noevia-web-address-read-rust/1';
const WEB_ADDRESS_WRITE_OWNER = 'noevia-web-address-write-rust/1';
const OWNED_GET_PATHS = Object.freeze([
  '/api/instance',
  '/api/admin/web-address',
  '/.well-known/webauthn',
]);
const OWNED_POST_PATHS = Object.freeze(['/api/admin/web-address', '/api/admin/web-address/remove']);
function ownedRead(method, pathname) {
  return method === 'GET' && OWNED_GET_PATHS.includes(pathname);
}
function ownedWrite(method, pathname) {
  return method === 'POST' && OWNED_POST_PATHS.includes(pathname);
}
function refuseOwned(req, res, pathname, json) {
  return refuseOwnedRead(req, res, pathname, json) || refuseOwnedWrite(req, res, pathname, json);
}
module.exports = { WEB_ADDRESS_READ_OWNER, WEB_ADDRESS_WRITE_OWNER, OWNED_GET_PATHS, OWNED_POST_PATHS, ROUTE_REFUSAL, WRITE_REFUSAL, ownedRead, ownedWrite, refuseOwnedRead, refuseOwnedWrite, refuseOwned };
";

fn write(path: &Path, text: &str) {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    std::fs::write(path, text).expect("write");
}

fn routes(rows: &[(&str, &str)]) -> String {
    rows.iter()
        .map(|(p, m)| format!("[[route]]\npath = \"{p}\"\nowner = \"rust\"\nmethods = [{m}]\n\n"))
        .collect()
}

fn features(t: &Path, names: &[&str]) {
    let body: String = names.iter().map(|n| format!("    \"{n}\",\n")).collect();
    write(&t.join("rs/bins/noevia-server/src/lib.rs"), &format!("//! front\npub const FEATURES: &[&str] = &[\n{body}];\n"));
}

const GETS: [(&str, &str); 3] =
    [("/api/instance", "\"GET\""), ("/api/admin/web-address", "\"GET\""), ("/.well-known/webauthn", "\"GET\"")];

fn read_tree(t: &Path) {
    write(&t.join("rs/contracts/http/routes.toml"), &routes(&GETS));
    write(&t.join("core/server/rust-web-address.cjs"), READ_CORE);
    write(
        &t.join("core/server/index.cjs"),
        "    if (require('./rust-web-address.cjs').refuseOwnedRead(req, res, p, json)) return;\n",
    );
    features(t, &["rust-web-address-read"]);
    write(&t.join("noevia/build/web-supervisor.sh"), "# WEB_ADDRESS_READ_OWNER rust-web-address-read\n");
}

#[test]
fn nothing_moved_passes() {
    let d = tempfile::tempdir().expect("tempdir");
    let t = d.path();
    assert_eq!(web_address_pairing(t), Ok(()));
    write(&t.join("rs/contracts/http/routes.toml"), "[[route]]\npath = \"/api/other\"\nowner = \"rust\"\n");
    assert_eq!(web_address_pairing(t), Ok(()));
}

#[test]
fn the_get_only_pair() {
    let d = tempfile::tempdir().expect("tempdir");
    let t = d.path();
    read_tree(t);
    assert_eq!(web_address_pairing(t), Ok(()));
    // The supervisor comparison and the compiled declaration are required.
    write(&t.join("noevia/build/web-supervisor.sh"), "# rust-web-address-read\n");
    assert_eq!(
        web_address_pairing(t),
        Err(format!("{GET_PAIR}: web supervisor lacks a prelaunch capability comparison"))
    );
    read_tree(t);
    features(t, &["something-else"]);
    assert_eq!(
        web_address_pairing(t),
        Err(format!("{GET_PAIR}: Rust route table lacks a compiled --features declaration"))
    );
    // Rust with one GET fewer, or with HEAD: no pair.
    let split = format!(
        "{PAIR}: Rust and Node must agree on three GETs and both POST writers together; preserve HEAD/other methods"
    );
    read_tree(t);
    write(&t.join("rs/contracts/http/routes.toml"), &routes(&GETS[..2]));
    assert_eq!(web_address_pairing(t), Err(split.clone()));
    write(
        &t.join("rs/contracts/http/routes.toml"),
        &routes(&[GETS[0], GETS[1], ("/.well-known/webauthn", "\"GET\", \"HEAD\"")]),
    );
    assert_eq!(web_address_pairing(t), Err(split.clone()));
    // Rust took the writers, Core did not.
    write(
        &t.join("rs/contracts/http/routes.toml"),
        &routes(&[
            GETS[0],
            ("/api/admin/web-address", "\"GET\", \"POST\""),
            GETS[2],
            ("/api/admin/web-address/remove", "\"POST\""),
        ]),
    );
    assert_eq!(web_address_pairing(t), Err(split.clone()));
    // Core that refuses GETs, Rust that kept them.
    write(&t.join("rs/contracts/http/routes.toml"), "[[route]]\npath = \"/api/other\"\nowner = \"rust\"\n");
    assert_eq!(web_address_pairing(t), Err(split));
    // A read-only Core with an empty path list: the script's silent exit.
    write(&t.join("core/server/rust-web-address.cjs"), &READ_CORE.replace("  '/api/instance',\n  '/api/admin/web-address',\n  '/.well-known/webauthn',\n", ""));
    assert_eq!(web_address_pairing(t), Err(CORE_ABORT.to_string()));
}

fn write_tree(t: &Path) {
    write(
        &t.join("rs/contracts/http/routes.toml"),
        &routes(&[
            GETS[0],
            ("/api/admin/web-address", "\"GET\", \"POST\""),
            GETS[2],
            ("/api/admin/web-address/remove", "\"POST\""),
        ]),
    );
    write(&t.join("core/server/rust-web-address.cjs"), WRITE_CORE);
    write(
        &t.join("core/server/index.cjs"),
        "    if (require('./rust-web-address.cjs').refuseOwned(req, res, p, json)) return;\n",
    );
    write(
        &t.join("core/server/rust-auth.cjs"),
        "  previous_origins: ['Web address changes are owned by the Rust front.', 'RUST_WEB_ADDRESS_WRITE_OWNED'],\n",
    );
    features(t, &["rust-web-address-read", "rust-web-address-write"]);
    write(
        &t.join("noevia/build/web-supervisor.sh"),
        "# WEB_ADDRESS_READ_OWNER rust-web-address-read rust-web-address-write\n",
    );
}

#[test]
fn the_write_pair() {
    let d = tempfile::tempdir().expect("tempdir");
    let t = d.path();
    write_tree(t);
    assert_eq!(web_address_pairing(t), Ok(()));
    features(t, &["rust-web-address-read"]);
    assert_eq!(
        web_address_pairing(t),
        Err(format!("{POST_PAIR}: Rust route table lacks a compiled --features declaration"))
    );
    write_tree(t);
    write(&t.join("noevia/build/web-supervisor.sh"), "# WEB_ADDRESS_READ_OWNER rust-web-address-read\n");
    assert_eq!(
        web_address_pairing(t),
        Err(format!("{POST_PAIR}: web supervisor lacks a prelaunch capability comparison"))
    );
    // A writer-capable Core missing its auth guard prints one token: no pair.
    write_tree(t);
    write(&t.join("core/server/rust-auth.cjs"), "// nothing\n");
    assert!(web_address_pairing(t).is_err_and(|e| e.starts_with(PAIR)));
    // Core wired for reads only (refuseOwnedRead) while exporting the writer.
    write_tree(t);
    write(
        &t.join("core/server/index.cjs"),
        "    if (require('./rust-web-address.cjs').refuseOwnedRead(req, res, p, json)) return;\n",
    );
    assert!(web_address_pairing(t).is_err_and(|e| e.starts_with(PAIR)));
}
