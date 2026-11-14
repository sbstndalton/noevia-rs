//! The built web client for the URL forms the front used to leave to Node (council p17,
//! platform): with `NOEVIA_RUST_STATIC_RESIDUAL=1` a GET or HEAD whose raw path is not
//! [`canonical`](crate::static_files::canonical) (dot segments, `%2e` segments, backslashes,
//! `//`, characters WHATWG URL percent-encodes) is answered by [`StaticFiles`] at Node's own
//! pathname, `new URL(req.url, base).pathname`, instead of being forwarded to Node. Unset
//! (anything but `1`): those requests stay Node's, as before.
//!
//! **Why it is the same answer.** core index.cjs routes on the WHATWG pathname only: every
//! Node mount, then `serveStatic(req, res, p)` (spa-routes.cjs createStaticFallback) as the last
//! one. So a raw path whose pathname is a page no route names reaches the static fallback with
//! that pathname, whatever its raw spelling. The front takes such a request only when the
//! pathname itself dispatches to the bundle (the routes file's `catch_all` row): any route of
//! the routes file, Rust's or Node's, and every `/api/` path keep their owner. On that pathname
//! the front's static answer is already Node's (tests/front.rs
//! `static_bundle_like_static_files_cjs`).
//!
//! **Node's resolve on a pathname.** static-files.cjs `resolve` joins the pathname onto the build
//! directory with `path.normalize`: repeated slashes collapse (`/assets//a.js` is `assets/a.js`,
//! and is still a hashed `/assets/` file by its URL path), no percent escape is decoded (a file
//! named `a%41.js` is looked up literally), and a WHATWG pathname has no `.` or `..` segment left,
//! so the `forbidden` (403) branch cannot be reached through it. [`StaticFiles::resolve`] does the
//! same on a pathname: a leading `//` is trimmed, inner `//` is one separator for the file system,
//! and a trailing slash never names a file.
//!
//! **Kept with Node** (each tested below): a pathname that is not printable ASCII, has a
//! backslash or still has a dot segment (WHATWG output never does; this is a second guard so a
//! parser difference can never walk the build directory), an unparseable target (Node's 400), and
//! any method other than GET and HEAD (the catch-all row's methods).
//!
//! **Fixed on purpose against Node** (static_files.rs): `/.//version.json` (pathname
//! `//version.json`) is no-store like `/version.json`; static-files.cjs made it no-cache, so the
//! stale-shell guard's poll could be cached. A `//assets/...` pathname stays no-cache, as in Node
//! (not hashed by its URL path).
//!
//! **Named difference.** A request answered here does not run the front's session upkeep, the
//! same as every canonical bundle request (lib.rs `served_bundle`): a page load carries no API
//! call to keep alive.
//!
//! [`StaticFiles`]: crate::static_files::StaticFiles
//! [`StaticFiles::resolve`]: crate::static_files::StaticFiles::resolve

use crate::routes::{self, Native, Switches};
use crate::static_files;

/// The deployment switch (`1` = on; anything else, or unset, = off).
pub const SWITCH: &str = "NOEVIA_RUST_STATIC_RESIDUAL";

/// The pathname the front serves the bundle at for `method raw`, given Node's WHATWG pathname of
/// the request target, or `None` when the request is not one this module takes (a canonical raw
/// path is the existing static route's; everything else stays with its owner).
pub fn bundle_path(
    method: &str,
    raw: &str,
    whatwg: Option<&str>,
    switches: Switches,
) -> Option<String> {
    if static_files::canonical(raw) {
        return None;
    }
    let at = whatwg?;
    if !servable(at) {
        return None;
    }
    (routes::dispatch_under(method, at, switches) == Some(Native::Static))
        .then(|| at.to_string())
}

/// A pathname the bundle may be looked up at: absolute, printable ASCII, no backslash, no `.` or
/// `..` segment in any spelling (`%2e` in either case).
pub fn servable(at: &str) -> bool {
    at.starts_with('/')
        && at.bytes().all(|b| b.is_ascii_graphic())
        && !at.contains('\\')
        && at.split('/').all(|seg| {
            let s = seg.to_ascii_lowercase().replace("%2e", ".");
            s != "." && s != ".."
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn whatwg(target: &str) -> Option<String> {
        let uri: axum::http::Uri = target.parse().ok()?;
        crate::identity::whatwg_pathname_of(&uri)
    }

    fn at(method: &str, target: &str) -> Option<String> {
        let uri: axum::http::Uri = target.parse().unwrap();
        bundle_path(
            method,
            uri.path(),
            whatwg(target).as_deref(),
            Switches::default(),
        )
    }

    #[test]
    fn whatwg_pathnames_are_nodes() {
        // `new URL(target, 'http://localhost').pathname` in Node 22, by hand.
        for (target, pathname) in [
            ("/assets/../index.html", "/index.html"),
            ("/a/%2e%2E/index.html", "/index.html"),
            ("/a/./c/x", "/a/c/x"),
            ("/a//b", "/a//b"),
            ("/c/.%2e/c/abc", "/c/abc"),
            ("/x/..", "/"),
            ("/a%20b", "/a%20b"),
            ("/.//index.html", "//index.html"),
            ("/x/..//assets/a.js", "//assets/a.js"),
            ("/.//", "//"),
        ] {
            assert_eq!(whatwg(target).as_deref(), Some(pathname), "{target}");
        }
    }

    #[test]
    fn non_canonical_pages_are_served_at_nodes_pathname() {
        for (target, pathname) in [
            ("/assets/../index.html", "/index.html"),
            ("/a/%2e%2E/index.html", "/index.html"),
            ("/x/../assets/app-abc123.js", "/assets/app-abc123.js"),
            ("/c/./abc", "/c/abc"),
            ("/a//b", "/a//b"),
            ("/assets//app-abc123.js", "/assets//app-abc123.js"),
            ("/x/..", "/"),
            ("/settings/x/../models", "/settings/models"),
            ("/nope/../nothing", "/nothing"),
            ("/.//index.html", "//index.html"),
            ("/x/..//assets/app-abc123.js", "//assets/app-abc123.js"),
            ("/.//version.json", "//version.json"),
            ("/.//", "//"),
        ] {
            assert_eq!(at("GET", target).as_deref(), Some(pathname), "{target}");
            assert_eq!(at("HEAD", target).as_deref(), Some(pathname), "{target}");
        }
    }

    #[test]
    fn canonical_paths_are_the_existing_routes() {
        for target in ["/", "/c/abc", "/assets/app-abc123.js", "/nope"] {
            assert_eq!(at("GET", target), None, "{target}");
        }
    }

    #[test]
    fn other_owners_keep_their_requests() {
        for target in [
            // An /api/ pathname is Node's gate (401 signed out) or a Rust route.
            "/x/../api/projects",
            "/x/../api/nothing-here",
            "/api/../api/ready",
            "/x/../api",
            // The routes file's pages have their own handlers.
            "/x/../privacy",
            "/x/../about",
            "/x/../device",
            "/x/../.well-known/webauthn",
        ] {
            assert_eq!(at("GET", target), None, "{target}");
        }
        // The catch-all row is GET and HEAD only.
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            assert_eq!(at(method, "/assets/../index.html"), None, "{method}");
        }
        // No pathname (Node's 400): Node's.
        assert_eq!(
            bundle_path("GET", "/a/../b", None, Switches::default()),
            None
        );
    }

    #[test]
    fn only_printable_dot_free_pathnames_are_servable() {
        for p in [
            "/",
            "/a//b",
            "/a%2Fb",
            "/assets/a.js",
            "/models/a%20b",
            "/...",
        ] {
            assert!(servable(p), "{p}");
        }
        for p in [
            "",
            "x",
            "/a/../b",
            "/a/./b",
            "/a/%2e%2e/b",
            "/a/%2E",
            "/a/.%2E",
            "/a\\b",
            "/a b",
            "/é",
            "/a\u{0}b",
        ] {
            assert!(!servable(p), "{p:?}");
        }
        // A pathname with a dot segment never dispatches, whatever the raw path.
        assert_eq!(
            bundle_path("GET", "/a/../b", Some("/a/../b"), Switches::default()),
            None
        );
    }
}
