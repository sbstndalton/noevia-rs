//! The marker pairings of assemble-release.sh: Core's exported marker ([`crate::core_marker`]) against the
//! front's FEATURES entry ([`crate::features_reader`]), refusing when either is `invalid` or the two differ,
//! plus the DAV listener's files once it moved. Ported: maintenance lease (row J), inference admission
//! (row H), residual fallbacks, source startup, DAV listener, index outbox and native media.
//!
//! Each pairing is standalone; the script's order between them (strict readers after the guards they must
//! not pre-empt) is the caller's. Refusal texts are the script's `die` arguments, without the
//! `assemble-release: ` prefix that `die` adds.

use crate::core_marker::{self, Eval, Spec};
use crate::features_reader::{self, Reader};
use crate::guard::{code_lines, read_file};
use std::path::Path;

const LIB_RS: &str = "rs/bins/noevia-server/src/lib.rs";

/// One pairing.
#[derive(Clone, Copy, Debug)]
pub struct MarkerPairing {
    /// CLI name (`pairing NAME TREE`).
    pub name: &'static str,
    pub core: Spec,
    pub reader: Reader,
    /// Refusal when either side is `invalid`; `{core}` and `{rust}` are replaced by the verdicts.
    pub ambiguous: &'static str,
    /// Refusal when the two differ.
    pub mismatch: &'static str,
    /// Extra checks once Core reports this version (the DAV listener's moved files).
    pub moved: Option<fn(&Path) -> Result<(), String>>,
}

pub const LEASE: MarkerPairing = MarkerPairing {
    name: "lease",
    core: core_marker::LEASE,
    reader: Reader::MaintenanceLease,
    ambiguous: "maintenance lease pairing: ambiguous or unrecognized lease marker (core={core} rust={rust})",
    mismatch: "maintenance lease pairing: Core's lease client and the front's lease authority must move together (core={core} rust={rust})",
    moved: None,
};

pub const ADMISSION: MarkerPairing = MarkerPairing {
    name: "admission",
    core: core_marker::ADMISSION,
    reader: Reader::InferenceAdmission,
    ambiguous: "inference admission pairing: ambiguous or unrecognized lease marker (core={core} rust={rust})",
    mismatch: "inference admission pairing: Core's admission latch and the front's admission authority must move together (core={core} rust={rust})",
    moved: None,
};

pub const RESIDUAL: MarkerPairing = MarkerPairing {
    name: "residual",
    core: core_marker::RESIDUAL,
    reader: Reader::Residual,
    ambiguous: "residual fallback pairing: ambiguous capability marker",
    mismatch: "residual fallback pairing: Core and Rust must move together",
    moved: None,
};

pub const SOURCE_STARTUP: MarkerPairing = MarkerPairing {
    name: "source-startup",
    core: core_marker::SOURCE_STARTUP,
    reader: Reader::SourceStartup,
    ambiguous: "source startup ownership pairing: ambiguous capability marker",
    mismatch: "source startup ownership pairing: Core and Rust must move together",
    moved: None,
};

pub const DAV_LISTENER: MarkerPairing = MarkerPairing {
    name: "dav-listener",
    core: core_marker::DAV_LISTENER,
    reader: Reader::DavListener,
    ambiguous: "DAV listener ownership pairing: ambiguous capability marker",
    mismatch: "DAV listener ownership pairing: Core and Rust must move together",
    moved: Some(dav_listener_moved),
};

pub const OUTBOX: MarkerPairing = MarkerPairing {
    name: "index-outbox",
    core: core_marker::OUTBOX,
    reader: Reader::IndexOutbox,
    ambiguous: "index outbox ownership pairing: ambiguous or unrecognized capability marker (core={core} rust={rust})",
    mismatch: "index outbox ownership pairing: Core and Rust capability versions must match",
    moved: None,
};

pub const MEDIA: MarkerPairing = MarkerPairing {
    name: "media",
    core: core_marker::MEDIA,
    reader: Reader::MediaBackground,
    ambiguous: "media worker pairing: ambiguous or unrecognized media worker marker (core={core} rust={rust})",
    mismatch: "media worker pairing: Core's media hints and the front's workers must move together (core={core} rust={rust})",
    moved: None,
};

/// Every pairing, in the script's order.
pub const ALL: &[MarkerPairing] = &[
    LEASE,
    ADMISSION,
    RESIDUAL,
    SOURCE_STARTUP,
    DAV_LISTENER,
    OUTBOX,
    MEDIA,
];

pub fn by_name(name: &str) -> Option<MarkerPairing> {
    ALL.iter().copied().find(|p| p.name == name)
}

fn text(template: &str, core: &str, rust: &str) -> String {
    template.replace("{core}", core).replace("{rust}", rust)
}

/// The pairing on an assembled tree, Core's export evaluated by node.
pub fn pairing(tree: &Path, p: &MarkerPairing) -> Result<(), String> {
    pairing_with(tree, p, &core_marker::evaluate)
}

/// [`pairing`] with a chosen evaluator for Core's export (tests).
pub fn pairing_with(
    tree: &Path,
    p: &MarkerPairing,
    eval: &dyn Fn(&Path, &str) -> Eval,
) -> Result<(), String> {
    let core = core_marker::version_with(&p.core, &tree.join(p.core.file), eval);
    let rust = features_reader::read(p.reader, &tree.join(LIB_RS));
    decide(tree, p, core, rust)
}

/// The refusals for a pair of verdicts.
pub fn decide(tree: &Path, p: &MarkerPairing, core: &str, rust: &str) -> Result<(), String> {
    if core == "invalid" || rust == "invalid" {
        return Err(text(p.ambiguous, core, rust));
    }
    if core != rust {
        return Err(text(p.mismatch, core, rust));
    }
    match p.moved {
        Some(check) if core == "v1" => check(tree),
        _ => Ok(()),
    }
}

/// `code_lines FILE | grep -q…`: one line of the comment-free text matches.
fn lines_have(tree: &Path, rel: &str, any: &[&str]) -> bool {
    let body = code_lines(read_file(&tree.join(rel)).as_deref());
    body.split(|b| *b == b'\n').any(|line| {
        any.iter()
            .any(|needle| line.windows(needle.len()).any(|w| w == needle.as_bytes()))
    })
}

/// The DAV listener's moved files (Core reports `v1`).
fn dav_listener_moved(tree: &Path) -> Result<(), String> {
    const D: &str = "DAV listener ownership pairing";
    // grep -qE 'davServer|createDavHandler|davConfig\.available': three fixed alternatives.
    if lines_have(
        tree,
        "core/server/index.cjs",
        &["davServer", "createDavHandler", "davConfig.available"],
    ) {
        return Err(format!("{D}: Node listener remains"));
    }
    if tree.join("core/server/dav.cjs").is_file() || tree.join("core/server/dav-ops.cjs").is_file()
    {
        return Err(format!("{D}: live Node handlers remain"));
    }
    if !lines_have(tree, "rs/bins/noevia-server/src/main.rs", &["dav::start("]) {
        return Err(format!("{D}: native startup hook absent"));
    }
    if !lines_have(
        tree,
        "noevia/build/web-supervisor.sh",
        &["rust-dav-listener-v1"],
    ) {
        return Err(format!("{D}: supervisor comparison absent"));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::fs;

    fn tree() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn put(t: &Path, rel: &str, body: &str) {
        let p = t.join(rel);
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        let _ = fs::write(p, body);
    }

    fn lib(entries: &str) -> String {
        format!("pub const FEATURES: &[&str] = &[{entries}];\n")
    }

    #[test]
    fn verdict_rules() {
        let t = tree();
        let p = LEASE;
        assert_eq!(decide(t.path(), &p, "none", "none"), Ok(()));
        assert_eq!(decide(t.path(), &p, "v2", "v2"), Ok(()));
        assert_eq!(
            decide(t.path(), &p, "invalid", "v1"),
            Err("maintenance lease pairing: ambiguous or unrecognized lease marker (core=invalid rust=v1)".into())
        );
        assert_eq!(
            decide(t.path(), &p, "v1", "none"),
            Err("maintenance lease pairing: Core's lease client and the front's lease authority must move together (core=v1 rust=none)".into())
        );
        assert_eq!(
            decide(t.path(), &RESIDUAL, "none", "invalid"),
            Err("residual fallback pairing: ambiguous capability marker".into())
        );
        assert_eq!(
            decide(t.path(), &OUTBOX, "v2", "v3"),
            Err(
                "index outbox ownership pairing: Core and Rust capability versions must match"
                    .into()
            )
        );
    }

    #[test]
    fn evaluated_pairs() {
        let t = tree();
        let v1 = |_: &Path, _: &str| Eval::Str("rust-media-background-v1".into());
        put(t.path(), core_marker::MEDIA.file, "module.exports = {};");
        put(t.path(), LIB_RS, &lib("\"rust-media-background-v1\""));
        assert_eq!(pairing_with(t.path(), &MEDIA, &v1), Ok(()));
        put(t.path(), LIB_RS, &lib("\"other\""));
        assert!(
            pairing_with(t.path(), &MEDIA, &v1).is_err_and(|e| e.ends_with("(core=v1 rust=none)"))
        );
        // No Core file: none, whatever node would say.
        let _ = fs::remove_file(t.path().join(core_marker::MEDIA.file));
        assert_eq!(pairing_with(t.path(), &MEDIA, &v1), Ok(()));
    }

    #[test]
    fn dav_listener_moved_files() {
        let t = tree();
        let v1 = |_: &Path, _: &str| Eval::Str("rust-dav-listener-v1".into());
        put(t.path(), core_marker::DAV_LISTENER.file, "x");
        put(t.path(), LIB_RS, &lib("\"rust-dav-listener-v1\""));
        put(
            t.path(),
            "core/server/index.cjs",
            "// davServer\nconst a = 1;\n",
        );
        put(
            t.path(),
            "rs/bins/noevia-server/src/main.rs",
            "fn main() { dav::start(x); }\n",
        );
        put(
            t.path(),
            "noevia/build/web-supervisor.sh",
            "want=rust-dav-listener-v1\n",
        );
        assert_eq!(pairing_with(t.path(), &DAV_LISTENER, &v1), Ok(()));
        put(
            t.path(),
            "core/server/index.cjs",
            "const s = davConfig.available;\n",
        );
        assert_eq!(
            pairing_with(t.path(), &DAV_LISTENER, &v1),
            Err("DAV listener ownership pairing: Node listener remains".into())
        );
        put(t.path(), "core/server/index.cjs", "");
        put(t.path(), "core/server/dav-ops.cjs", "");
        assert_eq!(
            pairing_with(t.path(), &DAV_LISTENER, &v1),
            Err("DAV listener ownership pairing: live Node handlers remain".into())
        );
        let _ = fs::remove_file(t.path().join("core/server/dav-ops.cjs"));
        put(
            t.path(),
            "rs/bins/noevia-server/src/main.rs",
            "// dav::start(x)\n",
        );
        assert_eq!(
            pairing_with(t.path(), &DAV_LISTENER, &v1),
            Err("DAV listener ownership pairing: native startup hook absent".into())
        );
        put(
            t.path(),
            "rs/bins/noevia-server/src/main.rs",
            "dav::start(x)\n",
        );
        put(
            t.path(),
            "noevia/build/web-supervisor.sh",
            "# rust-dav-listener-v1\n",
        );
        assert_eq!(
            pairing_with(t.path(), &DAV_LISTENER, &v1),
            Err("DAV listener ownership pairing: supervisor comparison absent".into())
        );
        // Legacy pair: no moved-file checks.
        let none = |_: &Path, _: &str| Eval::Undefined;
        put(t.path(), LIB_RS, &lib(""));
        assert_eq!(pairing_with(t.path(), &DAV_LISTENER, &none), Ok(()));
    }

    #[test]
    fn names() {
        for p in ALL {
            assert_eq!(by_name(p.name).map(|q| q.name), Some(p.name));
        }
        assert!(by_name("feature").is_none());
    }
}
