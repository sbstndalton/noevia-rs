#![allow(clippy::indexing_slicing, clippy::expect_used)]

use super::*;

fn d(src: &str, cap: &str) -> String {
    detect(src, "FEATURES", cap, None)
}

#[test]
fn literal_alias_and_absence() {
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["cap"];"#, "cap"), "v1");
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["cap"];"#, "absent"), "legacy");
    assert_eq!(d(r#"const ALIAS: &str = "cap"; pub const FEATURES: &[&str] = &[ALIAS];"#, "cap"), "legacy");
    assert_eq!(d("", "cap"), "legacy");
    assert_eq!(
        d(r#"pub static FEATURES: &'static [&'static str] = &["a", "cap",];"#, "cap"),
        "v1"
    );
}

#[test]
fn escapes_decode_before_comparison() {
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["c\x61p"];"#, "cap"), "v1");
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["c\u{6_1}p"];"#, "cap"), "v1");
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"ca\\\n   p\"];", "cap"), "v1");
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"c\r\nap\"];", "c\nap"), "v1");
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"c\rap\"];", "cap"), "invalid(bare-carriage-return)");
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["c\x80p"];"#, "cap"), "invalid(escape)");
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["\u{d800}"];"#, "cap"), "invalid(escape)");
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &["\q"];"#, "cap"), "invalid(escape)");
}

#[test]
fn literal_kinds_other_than_ordinary_strings_refuse() {
    for src in [
        r#"pub const FEATURES: &[&str] = &[r"cap"];"#,
        r##"pub const FEATURES: &[&str] = &[r#"cap"#];"##,
        r#"pub const FEATURES: &[&str] = &[b"cap"];"#,
        r#"pub const FEATURES: &[&str] = &[c"cap"];"#,
        r#"pub const FEATURES: &[&str] = &['c'];"#,
        r#"pub const FEATURES: &[&str] = &[concat!("c", "ap")];"#,
    ] {
        assert!(d(src, "cap").starts_with("invalid("), "{src}: {}", d(src, "cap"));
    }
}

#[test]
fn scope_and_attributes() {
    assert_eq!(
        d("mod unrelated { #![cfg(test)] fn helper() {} }\npub const FEATURES: &[&str] = &[\"cap\"];", "cap"),
        "v1"
    );
    assert_eq!(
        d("#[cfg(test)]\npub const FEATURES: &[&str] = &[\"cap\"];", "cap"),
        "invalid(conditional-or-nested-declaration)"
    );
    assert_eq!(d("#[doc = \"x\"]\npub const FEATURES: &[&str] = &[\"cap\"];", "cap"), "v1");
    assert_eq!(
        d("#![cfg(unix)]\npub const FEATURES: &[&str] = &[\"cap\"];", "cap"),
        "invalid(conditional-or-nested-declaration)"
    );
    assert_eq!(
        d("pub const FEATURES: &[&str] = &[\"cap\"];\n#![cfg(unix)]", "cap"),
        "invalid(conditional-crate)"
    );
    assert_eq!(
        d("mod m { pub const FEATURES: &[&str] = &[\"cap\"]; }", "cap"),
        "invalid(conditional-or-nested-declaration)"
    );
    assert_eq!(d("const FEATURES: &[&str] = &[\"cap\"];", "cap"), "invalid(visibility)");
    assert_eq!(d("pub(crate) const FEATURES: &[&str] = &[\"cap\"];", "cap"), "invalid(visibility)");
    assert_eq!(
        d("pub const FEATURES: &[&str] = &[];\npub const FEATURES: &[&str] = &[];", "cap"),
        "invalid(multiple-declarations)"
    );
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"cap\", \"cap\"];", "cap"), "invalid(duplicate-queried-literal)");
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"x\", \"x\", \"cap\"];", "cap"), "v1");
    assert_eq!(d("pub const FEATURES: &[&str] = &[\"cap\"]", "cap"), "invalid(declaration-tail)");
    assert_eq!(d("pub const FEATURES: &str = \"cap\";", "cap"), "invalid(declaration-shape)");
    assert_eq!(d("fn f() { (] }", "cap"), "invalid(unbalanced)");
    assert_eq!(d("/* open", "cap"), "invalid(unterminated-comment)");
    assert_eq!(d("fn f() { let x = 'a; }", "cap"), "legacy");
    assert_eq!(d("fn é() {}", "cap"), "invalid(unsupported-token)");
}

#[test]
fn queried_cfg_needs_the_feature_set() {
    let src = r#"pub const FEATURES: &[&str] = &[#[cfg(feature = "on")] "cap"];"#;
    assert_eq!(d(src, "cap"), "invalid(production-features-underivable)");
    let mut on = BTreeSet::new();
    assert_eq!(detect(src, "FEATURES", "cap", Some(&on)), "legacy");
    on.insert("on".to_string());
    assert_eq!(detect(src, "FEATURES", "cap", Some(&on)), "v1");
    // cfg on another element is not read.
    assert_eq!(d(r#"pub const FEATURES: &[&str] = &[#[cfg(feature = "on")] "x", "cap"];"#, "cap"), "v1");
    assert_eq!(
        d(r#"pub const FEATURES: &[&str] = &[#[cfg(not(feature = "on"))] "cap"];"#, "cap"),
        "invalid(queried-element-cfg)"
    );
    assert_eq!(
        detect(
            r#"pub const FEATURES: &[&str] = &[#[cfg(feature = "a")] #[cfg(feature = "a")] "cap"];"#,
            "FEATURES",
            "cap",
            Some(&on)
        ),
        "invalid(queried-element-cfg)"
    );
}

#[test]
fn input_bounds() {
    assert_eq!(detect("", "1X", "cap", None), "invalid(input)");
    assert_eq!(detect("", "FEATURES", "", None), "invalid(input)");
    let deep = format!("{}{}", "fn f() {".repeat(MAX_DEPTH + 2), "}".repeat(MAX_DEPTH + 2));
    assert_eq!(d(&deep, "cap"), "invalid(depth)");
}

#[test]
fn feature_graph_reads_one_table() {
    let g = feature_graph("[package]\nname = \"x\"\n\n[features]\ndefault = [\"a\"] # c\na = [\"dep:z\", \"b/c\", \"b\",]\nb = []\n\n[dependencies]\nz = \"1\"\n")
        .expect("graph");
    assert_eq!(g.len(), 3);
    assert_eq!(g[1], ("a".to_string(), vec!["dep:z".to_string(), "b/c".to_string(), "b".to_string()]));
    assert_eq!(feature_graph("[features]\ndefault=[]\n[features]\na=[]\n"), None);
    assert_eq!(feature_graph("[features]\ndefault = [broken]"), None);
    assert_eq!(feature_graph(""), None);
    assert_eq!(feature_graph("[features] x\n"), None);
    assert_eq!(feature_graph("[features]\na = [\"x\"]\na = []\n"), None);
    assert_eq!(feature_graph("[features]\na = [1]\n"), None);
    assert_eq!(feature_graph("[features]\n").map(|g| g.len()), Some(0));
    let quoted = feature_graph("[features]\na = [\"#not-a-comment\"]\n").expect("graph");
    assert_eq!(quoted[0].1, vec!["#not-a-comment".to_string()]);
}

#[test]
fn closure_follows_defaults_and_refuses_unknown_features() {
    let g = feature_graph("[features]\ndefault = [\"via-default\"]\nvia-default = [\"transitive\"]\ntransitive = []\nx = []\n")
        .expect("graph");
    let on = closure(&g, &["x".to_string()], false).expect("closure");
    assert!(on.contains("transitive") && on.contains("default") && on.contains("x"));
    let off = closure(&g, &["x".to_string()], true).expect("closure");
    assert!(!off.contains("default") && !off.contains("transitive"));
    assert_eq!(closure(&g, &["undeclared".to_string()], false), None);
    let minimal = feature_graph("[features]\nx = []\n").expect("graph");
    assert!(!closure(&minimal, &[], false).expect("closure").contains("default"));
    // The Dockerfile proof is not ported: nothing is ever derived.
    assert_eq!(derive_features("FROM x", "[features]\nx = []\n"), None);
}
