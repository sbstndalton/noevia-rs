//! The body core publishes as `auto-roles-snapshot.json` (sbstndalton/noevia#2989, port queue 14a),
//! as a pure builder over its inputs: core `server/rust-auto-roles.cjs` `autoRolesState` in the
//! envelope `server/published-snapshot.cjs` `writeSnapshot` writes, byte for byte
//! `JSON.stringify({ ...header, ...state, ...header })`.
//!
//! - `catalogue`: the served model catalogue, each model's `name` and `missingFile` (rows that are
//!   not objects with a string `name` are dropped), or `null` when the engine read gave no array.
//! - `machineRoles`: the chat roles other machines serve (`Object.keys` of the read, #1840).
//! - `machineModels`: the models those machines serve that this catalogue does not list (#1849);
//!   a name the catalogue lists, even with its file missing, is answered here, so it is left out
//!   (#1855).
//!
//! The reader is noevia-rs `bins/noevia-server` (`snapshot.rs` for the envelope, staleness after
//! two `everyMs`; `auto_roles_routes.rs` for the fields). The timer, the demand marker, the atomic
//! file write and the republish on a model write are the publisher's, not this crate's.
//!
//! The inputs are what core's three reads return, as [`JValue`]s (`Undefined` for a read that
//! returned nothing), or a [`Failure`] for one that threw. As in core, a catalogue read that throws
//! fails the build, a machine read that throws is read as nothing unless its error's code is
//! `machinesUnavailable`, and a failed build writes nothing: the file ages out.
//!
//! One JavaScript identity is not modelled: a machine row is never the same object as a catalogue
//! name (core compares with a `Set`, so two objects match only when they are one object, which two
//! separately read values never are).

use js_json::{wtf16, JValue};

/// The file's name in the data directory (core `SNAPSHOT_FILE`).
pub const SNAPSHOT_FILE: &str = "auto-roles-snapshot.json";
/// The envelope's `kind` (core `KIND`).
pub const KIND: &str = "auto-roles";
/// The envelope's `version` (core published-snapshot.cjs `VERSION`).
pub const VERSION: u32 = 1;
/// The publishing interval when `AUTO_ROLES_PUBLISH_MS` is unset or out of range (core `DEFAULT_EVERY_MS`).
pub const DEFAULT_EVERY_MS: i64 = 15_000;
/// The error code that a machine read throws to fail the build (core `machinesUnavailable`).
pub const MACHINES_UNAVAILABLE: &str = "machinesUnavailable";

/// A read that threw; `code` is its error's `code` when that is a string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Failure {
    pub code: Option<String>,
}

/// What one of core's reads gave: its value, or the error it threw.
pub type Read = Result<JValue, Failure>;

/// The three reads `autoRolesState` makes.
#[derive(Debug, Clone)]
pub struct Inputs {
    /// `servedCatalogue()`: the engine's rows, `Null` when it cannot be read.
    pub catalogue: Read,
    /// `remoteRoles()`: the roles other machines serve, keyed by role.
    pub remote_roles: Read,
    /// `machineModels()`: the rows of the models other machines serve.
    pub machine_models: Read,
}

/// Why a build wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// The catalogue read threw (core: the rejected `await`).
    Catalogue(Failure),
    /// A machine read threw `machinesUnavailable`.
    MachinesUnavailable,
    /// The machine models read was a truthy non-array with a truthy `length` (core: a
    /// `TypeError`, `filter` is not a function).
    NotAnArray,
}

impl BuildError {
    /// The name core's error goes by: its `code`, `TypeError`, or `Error` when it has no code.
    pub fn name(&self) -> &str {
        match self {
            BuildError::Catalogue(f) => f.code.as_deref().unwrap_or("Error"),
            BuildError::MachinesUnavailable => MACHINES_UNAVAILABLE,
            BuildError::NotAnArray => "TypeError",
        }
    }
}

/// A machine read: a `machinesUnavailable` error fails the build, any other error is nothing.
fn machine_read(read: &Read) -> Result<Option<&JValue>, BuildError> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(f) if f.code.as_deref() == Some(MACHINES_UNAVAILABLE) => {
            Err(BuildError::MachinesUnavailable)
        }
        Err(_) => Ok(None),
    }
}

/// `Object.keys(value)` for a JSON value (an object's keys in JS property order, an array's or a
/// string's indices, nothing for the rest).
fn object_keys(v: &JValue) -> Vec<String> {
    match v {
        JValue::Obj(items) => {
            let mut keys: Vec<(String, JValue)> = items
                .iter()
                .map(|(k, _)| (k.clone(), JValue::Undefined))
                .collect();
            wtf16::order_keys(&mut keys);
            keys.into_iter().map(|(k, _)| k).collect()
        }
        JValue::Arr(items) => (0..items.len()).map(|i| i.to_string()).collect(),
        JValue::Str(s) => (0..wtf16::len(s)).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

/// `value.length` as far as truthiness goes.
fn length_truthy(v: &JValue) -> bool {
    match v {
        JValue::Arr(items) => !items.is_empty(),
        JValue::Str(s) => !s.is_empty(),
        JValue::Obj(_) => v.get("length").truthy(),
        _ => false,
    }
}

/// `value?.[key]`.
fn prop<'a>(v: &'a JValue, key: &str) -> &'a JValue {
    v.get(key)
}

/// `Set.prototype.has` (SameValueZero) between two values read separately: objects and arrays
/// are never the same object.
fn same_value_zero(a: &JValue, b: &JValue) -> bool {
    match (a, b) {
        (JValue::Undefined, JValue::Undefined) | (JValue::Null, JValue::Null) => true,
        (JValue::Bool(x), JValue::Bool(y)) => x == y,
        (JValue::Num(x), JValue::Num(y)) => x == y || (x.is_nan() && y.is_nan()),
        (JValue::Str(x), JValue::Str(y)) => x == y,
        _ => false,
    }
}

/// core `autoRolesState`: `{ catalogue, machineRoles, machineModels }`.
pub fn state(inputs: &Inputs) -> Result<JValue, BuildError> {
    state_fields(inputs).map(JValue::Obj)
}

fn state_fields(inputs: &Inputs) -> Result<Vec<(String, JValue)>, BuildError> {
    let rows = inputs
        .catalogue
        .as_ref()
        .map_err(|f| BuildError::Catalogue(f.clone()))?;
    let catalogue = match rows {
        JValue::Arr(items) => JValue::Arr(
            items
                .iter()
                .filter(|m| m.truthy() && m.get("name").as_str().is_some())
                .map(|m| {
                    JValue::obj([
                        ("name", m.get("name").clone()),
                        ("missingFile", JValue::Bool(m.get("missingFile").truthy())),
                    ])
                })
                .collect(),
        ),
        _ => JValue::Null,
    };
    // `Object.keys(remoteRoles() || {})`
    let machine_roles = match machine_read(&inputs.remote_roles)? {
        Some(v) if v.truthy() => object_keys(v),
        _ => Vec::new(),
    };
    // `machineModels() || []`
    let mut on_machines = match machine_read(&inputs.machine_models)? {
        Some(v) if v.truthy() => v.clone(),
        _ => JValue::Arr(Vec::new()),
    };
    if length_truthy(&on_machines) {
        let JValue::Arr(models) = &mut on_machines else {
            return Err(BuildError::NotAnArray);
        };
        // #1855: a name this machine's served catalogue lists is answered here.
        let served: Vec<&JValue> = match rows {
            JValue::Arr(items) => items.iter().map(|m| prop(m, "name")).collect(),
            _ => Vec::new(),
        };
        models.retain(|r| !served.iter().any(|n| same_value_zero(n, prop(r, "model"))));
    }
    Ok(vec![
        ("catalogue".to_owned(), catalogue),
        (
            "machineRoles".to_owned(),
            JValue::Arr(machine_roles.into_iter().map(JValue::Str).collect()),
        ),
        ("machineModels".to_owned(), on_machines),
    ])
}

/// The file's text: core `writeSnapshot(file, KIND, every_ms, state, now_ms)`'s body,
/// `{ version, kind, writtenAt, everyMs, ...state }`.
pub fn body(inputs: &Inputs, every_ms: i64, now_ms: i64) -> Result<String, BuildError> {
    let state = state_fields(inputs)?;
    // Lossless: `i64 as f64` is exact for every clock and interval core can hold (below 2^53).
    #[allow(clippy::cast_precision_loss)]
    let header = [
        ("version", JValue::Num(f64::from(VERSION))),
        ("kind", JValue::Str(KIND.to_owned())),
        ("writtenAt", JValue::Num(now_ms as f64)),
        ("everyMs", JValue::Num(every_ms as f64)),
    ];
    // `{ ...header, ...state, ...header }`: the header comes first and wins over a state key.
    let mut out: Vec<(String, JValue)> = Vec::new();
    for (k, v) in header.iter().cloned() {
        wtf16::set(&mut out, k, v);
    }
    for (k, v) in state {
        wtf16::set(&mut out, &k, v);
    }
    for (k, v) in header {
        wtf16::set(&mut out, k, v);
    }
    // An object is never `undefined`, so this is always `Some`.
    Ok(wtf16::stringify(&JValue::Obj(out)).unwrap_or_default())
}

/// `StrWhiteSpaceChar`: what `parseInt` skips first.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// core published-snapshot.cjs `intervalFrom(value, fallback, 1000, 300000)` for a setting
/// (`None`: unset): `Number.parseInt(value, 10)` when that is an integer in [1000, 300000],
/// else `fallback`. `AUTO_ROLES_PUBLISH_MS` with [`DEFAULT_EVERY_MS`] is the publisher's interval.
pub fn interval_from(value: Option<&str>, fallback: i64) -> i64 {
    const LO: i64 = 1_000;
    const HI: i64 = 300_000;
    let s = value.unwrap_or("").trim_start_matches(js_space);
    let (negative, rest) = match (s.strip_prefix('-'), s.strip_prefix('+')) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => (false, s),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || negative {
        // NaN, or a negative number (-0 too): never in range.
        return fallback;
    }
    // Past seven significant digits the number is above the range whatever it is.
    let significant = digits.trim_start_matches('0');
    if significant.len() > 7 {
        return fallback;
    }
    let n: i64 = significant.parse().unwrap_or(0);
    if (LO..=HI).contains(&n) {
        n
    } else {
        fallback
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Read {
        Ok(wtf16::parse(text).expect("test JSON"))
    }

    #[test]
    fn the_header_comes_first_and_the_state_follows() {
        let inputs = Inputs {
            catalogue: ok(r#"[{"name":"qa","missingFile":0}]"#),
            remote_roles: ok("{}"),
            machine_models: ok("[]"),
        };
        assert_eq!(
            body(&inputs, 15_000, 1_763_000_000_000).unwrap(),
            r#"{"version":1,"kind":"auto-roles","writtenAt":1763000000000,"everyMs":15000,"catalogue":[{"name":"qa","missingFile":false}],"machineRoles":[],"machineModels":[]}"#
        );
    }

    #[test]
    fn errors_are_named_as_core_names_them() {
        let threw = |code: Option<&str>| Failure {
            code: code.map(str::to_owned),
        };
        let base = || Inputs {
            catalogue: ok("[]"),
            remote_roles: ok("{}"),
            machine_models: ok("[]"),
        };
        let mut i = base();
        i.catalogue = Err(threw(None));
        assert_eq!(state(&i).unwrap_err().name(), "Error");
        let mut i = base();
        i.remote_roles = Err(threw(Some(MACHINES_UNAVAILABLE)));
        assert_eq!(state(&i).unwrap_err(), BuildError::MachinesUnavailable);
        let mut i = base();
        i.machine_models = ok(r#"{"length":1}"#);
        assert_eq!(state(&i).unwrap_err().name(), "TypeError");
    }
}
