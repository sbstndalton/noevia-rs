//! Owner order 2026-12-01: the system-one model is whatever model has the system routing role; no
//! model or model-file name is keyed in the role checks. This test reads the role-check sources
//! (Rust and core's Node twin) and refuses a model-family name outside their test modules. The only
//! allowed `laya` is the persisted legacy role value, spelled once per module as
//! `LEGACY_SYSTEM_ROUTING_ROLE` (or core's `LEGACY_SYSTEM_ROUTING_ROLES`).
#![allow(clippy::unwrap_used, clippy::panic)]

const SOURCES: [(&str, &str); 5] = [
    ("model_kind.rs", include_str!("../src/model_kind.rs")),
    (
        "role-engine lib.rs",
        include_str!("../../../crates/role-engine/src/lib.rs"),
    ),
    (
        "chat-prepare roles.rs",
        include_str!("../../../crates/chat-prepare/src/roles.rs"),
    ),
    (
        "core model-system.cjs",
        include_str!("../../../../core/server/model-system.cjs"),
    ),
    (
        "core chat-model-kind.cjs",
        include_str!("../../../../core/server/chat-model-kind.cjs"),
    ),
];

/// Model families whose names must not decide anything here (lower case).
const NAMES: [&str; 16] = [
    "laya",
    "qwen",
    "gemma",
    "llama-",
    "llama3",
    "mistral",
    "phi-",
    "kev-",
    "deepseek",
    "granite",
    "smollm",
    "bonsai",
    "inkling",
    "ornith",
    "flash-next",
    "gpt-oss",
];

/// The source without its `#[cfg(test)]` module (Rust) and without comments.
fn code_lines(src: &str) -> Vec<String> {
    let body = src.split("#[cfg(test)]").next().unwrap_or(src);
    body.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && !l.starts_with('*') && !l.starts_with("/*"))
        .map(|l| l.split(" //").next().unwrap_or(l).to_ascii_lowercase())
        .collect()
}

#[test]
fn role_checks_name_no_model() {
    let mut found = Vec::new();
    for (file, src) in SOURCES {
        for line in code_lines(src) {
            let legacy_role = line.contains("legacy_system_routing_role");
            for name in NAMES {
                if line.contains(name) && !(name == "laya" && legacy_role) {
                    found.push(format!("{file}: {name}: {line}"));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "model names in role checks:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_guard_sees_a_name_rule() {
    let planted = "fn is_system(id: &str) -> bool { id.starts_with(\"laya\") }";
    assert!(code_lines(planted).iter().any(|l| l.contains("laya")));
    let ok = "const LEGACY_SYSTEM_ROUTING_ROLE: &str = \"laya\";";
    assert!(code_lines(ok)
        .iter()
        .all(|l| l.contains("legacy_system_routing_role")));
}
