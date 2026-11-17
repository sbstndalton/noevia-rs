//! The image recipe's check of `code-verify-native --capabilities` (noevia-core `code-sandbox/Dockerfile`,
//! the `node -e` line after the verifier is copied into the runtime stage).
//!
//! The reference reads stdin to the end, `JSON.parse`s it and exits 1 unless every one of these holds:
//! `probe === "source-capability"`, `nativeVerifier === true`, `oneShot === true`,
//! `readiness === "requires-isolated-namespace-init"`, `requestMaxBytes === 65536` and
//! `capabilities.includes("noevia-code-verify/1")`. Anything that throws (a syntax error, a document that is
//! `null`, a `capabilities` without an `includes` method) also exits 1.
//!
//! One fix: `includes` on a string is a substring test, so the reference accepts
//! `"capabilities": "not-noevia-code-verify/1-at-all"`. Here `capabilities` must be an array holding that
//! exact string (noevia#2846). Every other input gets the reference's verdict (see `tests/image_check.rs`,
//! which runs the reference itself when `CODE_SANDBOX_IMAGE_CHECK_ORACLE` is set).

use super::json::{self, Value};

/// The capability the shipped verifier must announce.
pub const CAPABILITY: &str = "noevia-code-verify/1";
/// The request bound the shipped verifier must announce.
pub const REQUEST_MAX_BYTES: f64 = 65536.0;

/// Why a capabilities document was refused (the reference only exits 1; the reason is for the one line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not JSON, or JSON nested deeper than the scanner accepts.
    Syntax,
    /// The document is not an object.
    NotObject,
    /// A field is missing or has another value; the name is the first such field in the reference's order.
    Field(&'static str),
    /// `capabilities` is a string: the reference's substring match, refused here (noevia#2846).
    CapabilitiesString,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Syntax => f.write_str("capabilities are not JSON"),
            Refusal::NotObject => f.write_str("capabilities are not an object"),
            Refusal::Field(name) => write!(f, "capabilities field {name} does not match"),
            Refusal::CapabilitiesString => {
                f.write_str("capabilities field capabilities is not a list")
            }
        }
    }
}

/// Check one capabilities document, as text (stdin decoded as UTF-8, invalid bytes replaced).
pub fn check(text: &str) -> Result<(), Refusal> {
    let document = json::parse(text).map_err(|_| Refusal::Syntax)?;
    // `c.probe` on null throws; on any other non-object it is undefined, so the first comparison fails.
    if !matches!(document, Value::Object(_)) {
        return Err(Refusal::NotObject);
    }
    let field = |name| document.get(name);
    if !field("probe").is_some_and(|v| v.is_str("source-capability")) {
        return Err(Refusal::Field("probe"));
    }
    if field("nativeVerifier") != Some(&Value::Bool(true)) {
        return Err(Refusal::Field("nativeVerifier"));
    }
    if field("oneShot") != Some(&Value::Bool(true)) {
        return Err(Refusal::Field("oneShot"));
    }
    if !field("readiness").is_some_and(|v| v.is_str("requires-isolated-namespace-init")) {
        return Err(Refusal::Field("readiness"));
    }
    if !matches!(field("requestMaxBytes"), Some(Value::Number(n)) if *n == REQUEST_MAX_BYTES) {
        return Err(Refusal::Field("requestMaxBytes"));
    }
    match field("capabilities") {
        // Array.prototype.includes is SameValueZero: for a string needle, string equality.
        Some(Value::Array(items)) if items.iter().any(|item| item.is_str(CAPABILITY)) => Ok(()),
        Some(Value::String(_)) => Err(Refusal::CapabilitiesString),
        _ => Err(Refusal::Field("capabilities")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"probe":"source-capability","nativeVerifier":true,"oneShot":true,"readiness":"requires-isolated-namespace-init","requestMaxBytes":65536,"capabilities":["noevia-code-verify/1"]}"#;

    fn with(field: &str, value: &str) -> String {
        let mut members: Vec<String> = Vec::new();
        for (name, original) in [
            ("probe", "\"source-capability\""),
            ("nativeVerifier", "true"),
            ("oneShot", "true"),
            ("readiness", "\"requires-isolated-namespace-init\""),
            ("requestMaxBytes", "65536"),
            ("capabilities", "[\"noevia-code-verify/1\"]"),
        ] {
            let text = if name == field { value } else { original };
            if !text.is_empty() {
                members.push(format!("\"{name}\":{text}"));
            }
        }
        format!("{{{}}}", members.join(","))
    }

    #[test]
    fn the_shipped_shape_passes() {
        assert_eq!(check(GOOD), Ok(()));
        assert_eq!(check(&format!("\n{GOOD}\n")), Ok(()));
        assert_eq!(check(&with("requestMaxBytes", "6.5536e4")), Ok(()));
        assert_eq!(check(&with("requestMaxBytes", "65536.0")), Ok(()));
        assert_eq!(
            check(&with(
                "capabilities",
                "[1,null,\"noevia-code-verify/1\",{}]"
            )),
            Ok(())
        );
        assert_eq!(check(&with("probe", "\"source\\u002dcapability\"")), Ok(()));
        // Extra fields, a duplicate whose last value is right, and a lone surrogate elsewhere all pass.
        assert_eq!(
            check(&GOOD.replace(
                "{\"probe\"",
                "{\"x\":\"\\udc00\",\"oneShot\":false,\"probe\""
            )),
            Ok(())
        );
    }

    #[test]
    fn each_field_is_required_exactly() {
        for (field, value) in [
            ("probe", ""),
            ("probe", "\"Source-capability\""),
            ("nativeVerifier", "1"),
            ("nativeVerifier", "\"true\""),
            ("oneShot", ""),
            ("oneShot", "false"),
            ("readiness", "\"ready\""),
            ("requestMaxBytes", "\"65536\""),
            ("requestMaxBytes", "65535"),
            ("requestMaxBytes", "65536.5"),
            ("capabilities", ""),
            ("capabilities", "null"),
            ("capabilities", "[]"),
            ("capabilities", "[\"noevia-code-verify/2\"]"),
            ("capabilities", "[[\"noevia-code-verify/1\"]]"),
            ("capabilities", "{\"0\":\"noevia-code-verify/1\"}"),
        ] {
            assert_eq!(
                check(&with(field, value)),
                Err(Refusal::Field(field)),
                "{field}={value}"
            );
        }
    }

    #[test]
    fn non_objects_and_syntax_errors_fail() {
        for text in ["null", "[]", "1", "\"x\"", "true"] {
            assert_eq!(check(text), Err(Refusal::NotObject), "{text}");
        }
        for text in ["", "{", "\u{feff}{}", "{} {}"] {
            assert_eq!(check(text), Err(Refusal::Syntax), "{text:?}");
        }
    }

    #[test]
    fn a_capabilities_string_is_refused_not_substring_matched() {
        assert_eq!(
            check(&with("capabilities", "\"xx-noevia-code-verify/1-xx\"")),
            Err(Refusal::CapabilitiesString)
        );
    }
}
