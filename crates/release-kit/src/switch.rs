//! switch.sh's own decisions and file edits, without docker: argument rules, the file checks
//! before the edit, the one-line `.env` and override edits, and the DRY digest. The container,
//! clock, gate, egress and Compose checks stay with the caller (they read the live host); this
//! takes their one input it needs (the container's value of KEY) as an argument.
//!
//! Named differences (stricter only): a KEY that is not `^[A-Z][A-Z0-9_]*$` is `key_refused` (the
//! shell would use it as a grep pattern); an anchor key with `.` or `+` is `conf_anchor_key`
//! (ERE operators in the shell's regex); a value pattern the regex crate cannot compile is
//! `value_refused`; a file whose last byte is a NUL is `file_without_final_newline`.

use crate::{env, ovr};

/// A switch value: `None` is the shell's `-` (absent).
pub type Value<'a> = Option<&'a [u8]>;

/// What the edit needs.
#[derive(Debug, Clone)]
pub struct Inputs<'a> {
    /// web-switches.txt text.
    pub table: &'a [u8],
    pub key: &'a [u8],
    pub new: Value<'a>,
    pub old: Value<'a>,
    /// `ROLLBACK` as set (`R=${ROLLBACK:-0}`): only `1` is a rollback, but the digest carries it.
    pub r: &'a [u8],
    /// The anchor key (`CONF_WEB_ANCHOR_KEY`, default `NOEVIA_RUST_STATS`).
    pub anchor_key: &'a [u8],
}

/// The edit: what both files become, how many override lines change, and the DRY digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub env: Vec<u8>,
    pub override_yml: Vec<u8>,
    pub override_lines: usize,
    pub digest: String,
}

/// A refusal: the `switch_error=` text and the exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub error: String,
    pub code: u8,
}

fn refuse(e: &str, code: u8) -> Refusal {
    Refusal {
        error: format!("switch_error={e}"),
        code,
    }
}

/// `-` or the value.
pub fn shown(v: Value<'_>) -> &[u8] {
    v.unwrap_or(b"-")
}

/// `awk -v k="$KEY" '$1 == k { print $2; exit }' web-switches.txt`
pub fn value_pattern<'t>(table: &'t [u8], key: &[u8]) -> Option<&'t [u8]> {
    crate::records(table).into_iter().find_map(|l| {
        let mut f = l
            .split(|b| *b == b' ' || *b == b'\t')
            .filter(|x| !x.is_empty());
        (f.next() == Some(key)).then(|| f.next().unwrap_or_default())
    })
}

/// The argument rules, in the script's order: `key_refused`, `value_refused`,
/// `rollback_only_removes`, `removal_needs_rollback` (all exit 64). A value of `-` must be passed
/// as `None`.
pub fn check_arguments(i: &Inputs<'_>) -> Result<(), Refusal> {
    let pattern = if crate::is_switch_key(i.key) {
        value_pattern(i.table, i.key).filter(|p| !p.is_empty())
    } else {
        None
    };
    let Some(pattern) = pattern else {
        return Err(refuse("key_refused", 64));
    };
    let re = std::str::from_utf8(pattern)
        .ok()
        .and_then(|p| regex::bytes::Regex::new(p).ok());
    let valid = |v: Value<'_>| match v {
        None => true,
        Some(v) => re.as_ref().is_some_and(|r| r.is_match(v)),
    };
    if !(valid(i.new) && valid(i.old) && i.new != i.old) {
        return Err(refuse("value_refused", 64));
    }
    if i.r == b"1" {
        if i.new.is_some() {
            return Err(refuse(
                "rollback_only_removes (to step back to a value run a forward flip with its DRY)",
                64,
            ));
        }
    } else if i.new.is_none() {
        return Err(refuse("removal_needs_rollback", 64));
    }
    Ok(())
}

fn ends_cleanly(t: &[u8]) -> bool {
    matches!(t.last(), None | Some(b'\n'))
}

/// The file checks before the edit, in the script's order, all `exit 1`:
/// `file_without_final_newline`, `container_value_not_old`, `env_value_not_old`,
/// `override_anchor`, `override_line_outside_web`, `override_line_present`/`_missing`,
/// `key_in_base_compose`. `container` is `cenv` (an empty value reads as absent).
pub fn check_files(
    i: &Inputs<'_>,
    env_text: &[u8],
    override_text: &[u8],
    base_text: &[u8],
    container: Value<'_>,
) -> Result<(), Refusal> {
    if !(ends_cleanly(env_text) && ends_cleanly(override_text)) {
        return Err(refuse("file_without_final_newline", 1));
    }
    if container.filter(|v| !v.is_empty()) != i.old {
        return Err(refuse("container_value_not_old", 1));
    }
    if env::get(env_text, i.key).as_deref() != i.old {
        return Err(refuse("env_value_not_old", 1));
    }
    let Some(prefix) = ovr::anchor_prefix(i.anchor_key) else {
        return Err(refuse("conf_anchor_key", 64));
    };
    if ovr::anchor_count(override_text, b"web", &prefix) != 1 {
        return Err(refuse("override_anchor", 1));
    }
    let cl = ovr::line(i.key);
    let oc = ovr::block(override_text, b"web")
        .iter()
        .filter(|l| **l == cl)
        .count();
    let all = crate::records(override_text)
        .into_iter()
        .filter(|l| *l == cl.as_slice())
        .count();
    if all != oc {
        return Err(refuse("override_line_outside_web", 1));
    }
    match (i.old, oc) {
        (None, 0) | (Some(_), 1) => {}
        (None, _) => return Err(refuse("override_line_present", 1)),
        (Some(_), _) => return Err(refuse("override_line_missing", 1)),
    }
    let in_base = crate::records(base_text)
        .into_iter()
        .any(|l| crate::code_lines::contains(l, i.key));
    if in_base {
        return Err(refuse("key_in_base_compose", 1));
    }
    Ok(())
}

/// Non-KEY lines of an .env, in order.
fn other_lines<'t>(text: &'t [u8], key: &[u8]) -> Vec<&'t [u8]> {
    let mut p = key.to_vec();
    p.push(b'=');
    crate::records(text)
        .into_iter()
        .filter(|l| !l.starts_with(&p))
        .collect()
}

/// The edits and the digest (after [`check_arguments`] and [`check_files`] held). The shell's
/// `env_edit_not_one_key` (every diff line is a `KEY=` line, at least one) is checked as: the
/// non-KEY lines are the same sequence and the bytes differ; `override_edit_not_one_line` as the
/// record count changing by exactly the wanted number.
pub fn edit(i: &Inputs<'_>, env_text: &[u8], override_text: &[u8]) -> Result<Edit, Refusal> {
    let new_env =
        env::put(env_text, i.key, i.new).map_err(|_| refuse("env_edit_not_one_key", 1))?;
    if other_lines(env_text, i.key) != other_lines(&new_env, i.key) || new_env == env_text {
        return Err(refuse("env_edit_not_one_key", 1));
    }
    let cl = ovr::line(i.key);
    let new_ovr = match (i.old, i.new) {
        (None, _) => {
            let prefix =
                ovr::anchor_prefix(i.anchor_key).ok_or_else(|| refuse("conf_anchor_key", 64))?;
            ovr::insert_after_anchor(override_text, b"web", &prefix, &cl)
        }
        (Some(_), None) => ovr::drop(override_text, b"web", i.key),
        (Some(_), Some(_)) => override_text.to_vec(),
    };
    let want = usize::from(!(i.old.is_some() && i.new.is_some()));
    let before = crate::records(override_text).len();
    let after = crate::records(&new_ovr).len();
    if before.abs_diff(after) != want {
        return Err(refuse("override_edit_not_one_line", 1));
    }
    let mut head = b"switch ".to_vec();
    for (n, part) in [i.key, shown(i.new), shown(i.old), i.r].iter().enumerate() {
        if n > 0 {
            head.push(b' ');
        }
        head.extend_from_slice(part);
    }
    head.push(b'\n');
    let digest = crate::dry::digest(&[&head, env_text, override_text, &new_env, &new_ovr]);
    Ok(Edit {
        env: new_env,
        override_yml: new_ovr,
        override_lines: want,
        digest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[u8] = b"# c\nNOEVIA_RUST_RETRIEVAL ^(shadow|on)$ both\nNOEVIA_RUST_X ^1$ front\n";
    const OVR: &[u8] = b"services:\n  web:\n    environment:\n      NOEVIA_RUST_STATS: ${NOEVIA_RUST_STATS:-}\n  egress:\n    image: x\n";

    fn inputs<'a>(key: &'a [u8], new: Value<'a>, old: Value<'a>, r: &'a [u8]) -> Inputs<'a> {
        Inputs {
            table: TABLE,
            key,
            new,
            old,
            r,
            anchor_key: b"NOEVIA_RUST_STATS",
        }
    }

    #[test]
    fn argument_rules() {
        let e = |i: Inputs<'_>| check_arguments(&i).err().map(|r| r.error);
        assert_eq!(e(inputs(b"NOEVIA_NOPE", Some(b"1"), None, b"0")).as_deref(), Some("switch_error=key_refused"));
        assert_eq!(e(inputs(b"NOEVIA_RUST_X", Some(b"2"), None, b"0")).as_deref(), Some("switch_error=value_refused"));
        assert_eq!(e(inputs(b"NOEVIA_RUST_X", None, None, b"0")).as_deref(), Some("switch_error=value_refused"));
        assert_eq!(e(inputs(b"NOEVIA_RUST_X", None, Some(b"1"), b"0")).as_deref(), Some("switch_error=removal_needs_rollback"));
        assert!(e(inputs(b"NOEVIA_RUST_X", Some(b"1"), None, b"1")).is_some_and(|x| x.starts_with("switch_error=rollback_only_removes")));
        assert_eq!(e(inputs(b"NOEVIA_RUST_RETRIEVAL", Some(b"on"), Some(b"shadow"), b"0")), None);
        assert_eq!(e(inputs(b"NOEVIA_RUST_X", None, Some(b"1"), b"1")), None);
    }

    #[test]
    fn flip_and_back_is_byte_identical() {
        let env0 = b"A=1\nCOWORK_VERSION=x\n".as_slice();
        let on = inputs(b"NOEVIA_RUST_X", Some(b"1"), None, b"0");
        assert_eq!(check_files(&on, env0, OVR, b"services:\n", None), Ok(()));
        let e1 = edit(&on, env0, OVR);
        assert!(e1.is_ok(), "{e1:?}");
        let Ok(e1) = e1 else { return };
        assert_eq!(e1.override_lines, 1);
        assert!(crate::code_lines::contains(&e1.override_yml, b"${NOEVIA_RUST_STATS:-}\n      NOEVIA_RUST_X: ${NOEVIA_RUST_X:-}\n  egress:"));
        let back = inputs(b"NOEVIA_RUST_X", None, Some(b"1"), b"1");
        assert_eq!(check_files(&back, &e1.env, &e1.override_yml, b"", Some(b"1")), Ok(()));
        let e2 = edit(&back, &e1.env, &e1.override_yml);
        assert!(e2.is_ok(), "{e2:?}");
        let Ok(e2) = e2 else { return };
        assert_eq!(e2.env, env0);
        assert_eq!(e2.override_yml, OVR);
    }

    #[test]
    fn file_refusals() {
        let on = inputs(b"NOEVIA_RUST_X", Some(b"1"), None, b"0");
        let f = |env: &[u8], o: &[u8], b: &[u8], c: Value<'_>| check_files(&on, env, o, b, c).err().map(|r| r.error);
        assert_eq!(f(b"A=1", OVR, b"", None).as_deref(), Some("switch_error=file_without_final_newline"));
        assert_eq!(f(b"", OVR, b"", Some(b"1")).as_deref(), Some("switch_error=container_value_not_old"));
        assert_eq!(f(b"", OVR, b"", Some(b"")), None);
        assert_eq!(f(b"NOEVIA_RUST_X=1\n", OVR, b"", None).as_deref(), Some("switch_error=env_value_not_old"));
        assert_eq!(f(b"", b"  web:\n", b"", None).as_deref(), Some("switch_error=override_anchor"));
        let outside = [OVR, b"      NOEVIA_RUST_X: ${NOEVIA_RUST_X:-}\n"].concat();
        assert_eq!(f(b"", &outside, b"", None).as_deref(), Some("switch_error=override_line_outside_web"));
        assert_eq!(f(b"", OVR, b"x NOEVIA_RUST_X\n", None).as_deref(), Some("switch_error=key_in_base_compose"));
    }
}
