//! Core's halves of the marker pairings: the `*_core_version` and `auto_roles_core_owner` functions of
//! assemble-release.sh. Each shell copy evaluates a Core module in `node:vm` (every `require` stubbed, a 2 s
//! evaluation limit, the whole node run under `timeout -k 2 10`) and reads one exported string marker.
//!
//! The ten shell copies differ only in the export name, the literal test that turns an absent export into
//! `invalid`, and the accepted values; they are one [`Spec`] each here. The Rust starts no node (planning
//! decision 2026-11-14 22:18Z, noevia#2836): the export is read by [`crate::static_marker`], which is never
//! looser than the shell and refuses (`invalid`) what it cannot decide, such as a computed value — the
//! accepted, owner-visible tightening. The shell's node evaluation survives only as the tests' oracle
//! (tests/support/node_vm.rs).
//!
//! Verdicts are the script's words: `none`, `invalid`, a version (`v1`, …) or, for the auto-roles write
//! owner, `rust`.

use std::path::Path;

/// What an absent export (`undefined`) means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Absent {
    /// `literal ? "invalid" : "none"`: absence unless the file spells the literal.
    NoneUnlessLiteral(&'static str),
    /// Always `invalid` (the auto-roles write owner).
    Invalid,
}

/// How a string value maps to a verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Values {
    /// Exact values and the verdict each gives; anything else is `invalid`.
    Table(&'static [(&'static str, &'static str)]),
    /// `value === "rust-auto-roles-write" && markers.length === 1 ? "rust" : "invalid"`, where markers are
    /// the quoted literals `["']rust-auto-roles-write[^"'\r\n]*["']` in the source.
    AutoRoles,
}

/// One Core marker reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    /// The shell function this replaces.
    pub shell_name: &'static str,
    /// CLI name.
    pub name: &'static str,
    /// The `module.exports` property read.
    pub export: &'static str,
    /// The Core file, relative to the assembled tree.
    pub file: &'static str,
    pub absent: Absent,
    pub values: Values,
}

pub const LEASE: Spec = Spec {
    shell_name: "lease_core_version",
    name: "lease",
    export: "LEASE_CLIENT_MARKER",
    file: "core/server/model-maintenance-lease.cjs",
    absent: Absent::NoneUnlessLiteral("noevia-maintenance-lease-client/"),
    values: Values::Table(&[
        ("noevia-maintenance-lease-client/1", "v1"),
        ("noevia-maintenance-lease-client/2", "v2"),
    ]),
};

pub const ADMISSION: Spec = Spec {
    shell_name: "admission_core_version",
    name: "admission",
    export: "LATCH_MARKER",
    file: "core/server/inference-admission-lease.cjs",
    absent: Absent::NoneUnlessLiteral("noevia-inference-admission-latch/"),
    values: Values::Table(&[("noevia-inference-admission-latch/1", "v1")]),
};

pub const RERANKER: Spec = Spec {
    shell_name: "reranker_core_version",
    name: "reranker",
    export: "RERANKER_SETTINGS_OWNER",
    file: "core/server/rerank-settings.cjs",
    absent: Absent::NoneUnlessLiteral("reranker-settings-v"),
    values: Values::Table(&[("reranker-settings-v1", "v1")]),
};

pub const CHAT_MIRROR: Spec = Spec {
    shell_name: "chat_mirror_core_version",
    name: "chat-mirror",
    export: "RUST_CHAT_MIRROR_OWNED",
    file: "core/server/rust-chat-mirror.cjs",
    absent: Absent::NoneUnlessLiteral("rust-chat-mirror-v"),
    values: Values::Table(&[("rust-chat-mirror-v1", "v1")]),
};

pub const RESIDUAL: Spec = Spec {
    shell_name: "residual_core_version",
    name: "residual",
    export: "RUST_RESIDUAL_FALLBACKS_OWNED",
    file: "core/server/rust-residual-fallbacks.cjs",
    absent: Absent::NoneUnlessLiteral("rust-residual-fallbacks-v"),
    values: Values::Table(&[("rust-residual-fallbacks-v1", "v1")]),
};

pub const SOURCE_STARTUP: Spec = Spec {
    shell_name: "source_startup_core_version",
    name: "source-startup",
    export: "RUST_SOURCE_STARTUP_OWNED",
    file: "core/server/rust-source-startup.cjs",
    absent: Absent::NoneUnlessLiteral("rust-source-startup-v"),
    values: Values::Table(&[("rust-source-startup-v1", "v1")]),
};

pub const DAV_LISTENER: Spec = Spec {
    shell_name: "dav_listener_core_version",
    name: "dav-listener",
    export: "RUST_DAV_LISTENER_OWNED",
    file: "core/server/rust-dav-listener.cjs",
    absent: Absent::NoneUnlessLiteral("rust-dav-listener-v"),
    values: Values::Table(&[("rust-dav-listener-v1", "v1")]),
};

pub const MACHINES: Spec = Spec {
    shell_name: "machines_core_version",
    name: "machines",
    export: "MACHINES_CLIENT_MARKER",
    file: "core/server/rust-inference-machines.cjs",
    absent: Absent::NoneUnlessLiteral("noevia-inference-machines-client/"),
    // /^noevia-inference-machines-(client)\/(1)$/ printed as "v" + the version.
    values: Values::Table(&[("noevia-inference-machines-client/1", "v1")]),
};

pub const OUTBOX: Spec = Spec {
    shell_name: "outbox_core_version",
    name: "index-outbox",
    export: "RUST_INDEX_OUTBOX_OWNED",
    file: "core/server/rust-index-outbox.cjs",
    absent: Absent::NoneUnlessLiteral("rust-index-outbox-v"),
    values: Values::Table(&[
        ("rust-index-outbox-v1", "v1"),
        ("rust-index-outbox-v2", "v2"),
        ("rust-index-outbox-v3", "v3"),
    ]),
};

pub const MEDIA: Spec = Spec {
    shell_name: "media_core_version",
    name: "media",
    export: "RUST_MEDIA_BACKGROUND_OWNED",
    file: "core/server/rust-media-background.cjs",
    absent: Absent::NoneUnlessLiteral("rust-media-background-v"),
    values: Values::Table(&[("rust-media-background-v1", "v1")]),
};

pub const AUTO_ROLES_WRITE: Spec = Spec {
    shell_name: "auto_roles_core_owner",
    name: "auto-roles-write",
    export: "RUST_AUTO_ROLES_WRITE_OWNED",
    file: "core/server/rust-auto-roles-write.cjs",
    absent: Absent::Invalid,
    values: Values::AutoRoles,
};

/// Every Core marker reader, in the order the script defines them.
pub const ALL: &[Spec] = &[
    AUTO_ROLES_WRITE,
    LEASE,
    ADMISSION,
    RERANKER,
    CHAT_MIRROR,
    RESIDUAL,
    SOURCE_STARTUP,
    DAV_LISTENER,
    MACHINES,
    OUTBOX,
    MEDIA,
];

/// A reader by its CLI name or its shell function name.
pub fn by_name(name: &str) -> Option<Spec> {
    ALL.iter()
        .copied()
        .find(|s| s.name == name || s.shell_name == name)
}

/// What the evaluation of the export gives (as the shell's node:vm would; read statically by
/// [`crate::static_marker`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Eval {
    Threw,
    Undefined,
    NotString,
    Str(String),
    /// No node, a timeout, a crash, or output in no known shape: the script's `|| echo invalid`.
    Failed,
}

/// The export as the node-free reader reads it: what it cannot decide is `Failed` (`invalid`, a refusal).
pub fn static_eval(file: &Path, export: &str) -> Eval {
    let Ok(bytes) = std::fs::read(file) else {
        return Eval::Failed;
    };
    match crate::static_marker::read(&String::from_utf8_lossy(&bytes), export) {
        crate::static_marker::Read::Decided(e) => e,
        crate::static_marker::Read::Refused(_) => Eval::Failed,
    }
}

/// The verdict for an evaluation of `src` (the file's bytes, as node read them in UTF-8).
pub fn decide(spec: &Spec, src: &str, eval: &Eval) -> &'static str {
    match eval {
        Eval::Failed | Eval::Threw | Eval::NotString => "invalid",
        Eval::Undefined => match spec.absent {
            Absent::NoneUnlessLiteral(lit) if !src.contains(lit) => "none",
            _ => "invalid",
        },
        Eval::Str(v) => match spec.values {
            Values::Table(table) => table
                .iter()
                .find(|&&(value, _)| value == v.as_str())
                .map_or("invalid", |&(_, verdict)| verdict),
            Values::AutoRoles => {
                if v == "rust-auto-roles-write" && auto_roles_markers(src) == 1 {
                    "rust"
                } else {
                    "invalid"
                }
            }
        },
    }
}

/// `src.match(/["\x27]rust-auto-roles-write[^"\x27\r\n]*["\x27]/g).length`: global, non-overlapping, left to
/// right, on UTF-16 text (the matched characters are all BMP, so chars give the same count).
pub fn auto_roles_markers(src: &str) -> usize {
    const WORD: &str = "rust-auto-roles-write";
    let quote = |c: char| c == '"' || c == '\'';
    let chars: Vec<char> = src.chars().collect();
    let word: Vec<char> = WORD.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i < chars.len() {
        let opens = chars.get(i).copied().is_some_and(quote)
            && chars.get(i + 1..i + 1 + word.len()) == Some(word.as_slice());
        if opens {
            // `[^"'\r\n]*` is greedy, but it cannot cross a quote, so the first quote ends the match.
            let mut j = i + 1 + word.len();
            let mut end = None;
            while let Some(c) = chars.get(j).copied() {
                if quote(c) {
                    end = Some(j);
                    break;
                }
                if c == '\r' || c == '\n' {
                    break;
                }
                j += 1;
            }
            if let Some(e) = end {
                count += 1;
                i = e + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

/// The shell function for one file: `[ -f "$1" ] || { echo none; return; }`, then the evaluation.
pub fn version(spec: &Spec, file: &Path) -> &'static str {
    version_with(spec, file, &static_eval)
}

/// [`version`] with a chosen evaluator.
pub fn version_with(spec: &Spec, file: &Path, eval: &dyn Fn(&Path, &str) -> Eval) -> &'static str {
    if !file.is_file() {
        return "none";
    }
    let Ok(bytes) = std::fs::read(file) else {
        return "invalid";
    };
    let src = String::from_utf8_lossy(&bytes);
    decide(spec, &src, &eval(file, spec.export))
}

/// The verdict for the spec's file in an assembled tree.
pub fn tree_version(spec: &Spec, tree: &Path) -> &'static str {
    version(spec, &tree.join(spec.file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_values() {
        let s = |v: &str| Eval::Str(v.into());
        assert_eq!(
            decide(&LEASE, "", &s("noevia-maintenance-lease-client/1")),
            "v1"
        );
        assert_eq!(
            decide(&LEASE, "", &s("noevia-maintenance-lease-client/2")),
            "v2"
        );
        assert_eq!(
            decide(&LEASE, "", &s("noevia-maintenance-lease-client/3")),
            "invalid"
        );
        assert_eq!(
            decide(&LEASE, "", &s("noevia-maintenance-lease-client/1 ")),
            "invalid"
        );
        assert_eq!(decide(&OUTBOX, "", &s("rust-index-outbox-v3")), "v3");
        assert_eq!(decide(&RERANKER, "", &s("reranker-settings-v1")), "v1");
        assert_eq!(
            decide(&MEDIA, "", &s("rust-media-background-v2")),
            "invalid"
        );
        for e in [Eval::Threw, Eval::NotString, Eval::Failed] {
            for spec in ALL {
                assert_eq!(decide(spec, "", &e), "invalid", "{}", spec.name);
            }
        }
    }

    #[test]
    fn absence_and_the_literal() {
        assert_eq!(decide(&LEASE, "const x = 1;", &Eval::Undefined), "none");
        assert_eq!(
            decide(
                &LEASE,
                "// noevia-maintenance-lease-client/1",
                &Eval::Undefined
            ),
            "invalid"
        );
        assert_eq!(
            decide(&DAV_LISTENER, "rust-dav-listener-", &Eval::Undefined),
            "none"
        );
        assert_eq!(
            decide(&DAV_LISTENER, "rust-dav-listener-v", &Eval::Undefined),
            "invalid"
        );
        assert_eq!(decide(&AUTO_ROLES_WRITE, "", &Eval::Undefined), "invalid");
    }

    #[test]
    fn auto_roles_marker_count() {
        let ok = "exports.RUST_AUTO_ROLES_WRITE_OWNED = 'rust-auto-roles-write';";
        assert_eq!(auto_roles_markers(ok), 1);
        let v = Eval::Str("rust-auto-roles-write".into());
        assert_eq!(decide(&AUTO_ROLES_WRITE, ok, &v), "rust");
        let twice = format!("{ok}\n// \"rust-auto-roles-write-x\"");
        assert_eq!(auto_roles_markers(&twice), 2);
        assert_eq!(decide(&AUTO_ROLES_WRITE, &twice, &v), "invalid");
        // No quoted literal at all (a computed value) is not one marker.
        assert_eq!(auto_roles_markers("'rust-' + 'auto-roles-write'"), 0);
        assert_eq!(decide(&AUTO_ROLES_WRITE, "x", &v), "invalid");
        // A line break ends the class; the next quote may open a new match.
        assert_eq!(auto_roles_markers("'rust-auto-roles-write\n'"), 0);
        assert_eq!(
            auto_roles_markers("\"rust-auto-roles-write\"rust-auto-roles-write'"),
            2
        );
        assert_eq!(auto_roles_markers("'rust-auto-roles-write"), 0);
        assert_eq!(
            decide(
                &AUTO_ROLES_WRITE,
                ok,
                &Eval::Str("rust-auto-roles-write ".into())
            ),
            "invalid"
        );
    }

    #[test]
    fn missing_file_is_none_without_evaluating() {
        let never = |_: &Path, _: &str| -> Eval { Eval::Str("rust-dav-listener-v1".into()) };
        let dir = std::env::temp_dir().join("release-assemble-core-marker-missing-xyz");
        assert_eq!(
            version_with(&DAV_LISTENER, &dir.join("nope.cjs"), &never),
            "none"
        );
        assert_eq!(
            version_with(&DAV_LISTENER, &std::env::temp_dir(), &never),
            "none"
        );
    }

    #[test]
    fn names_are_unique_and_found() {
        for (i, a) in ALL.iter().enumerate() {
            assert_eq!(by_name(a.name), Some(*a));
            assert_eq!(by_name(a.shell_name), Some(*a));
            for b in ALL.iter().skip(i + 1) {
                assert_ne!(a.name, b.name);
                assert_ne!(a.export, b.export);
            }
        }
        assert_eq!(by_name("nope"), None);
    }
}
