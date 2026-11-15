//! rollback-web.sh's planning block, without docker: the new `.env` (the live one with the
//! release keys put back from the cutover backup, every later change kept and named), the web
//! switches the target release tree cannot run (#2638, #2639, #2686), `--drop-unsupported`,
//! stale override lines, and the checks that nothing else changed. The image, lock, resume,
//! preflight and recreate steps stay with the caller.
//!
//! Named differences (stricter only): a release key value or a table key holding a backslash is
//! refused as `rollback_error=value_unsupported:<key>` (the shell's `awk -v` would rewrite it); a
//! file whose last byte is a NUL is `file_without_final_newline`.

use crate::reads::{reads, row_holds, Side};
use crate::{env, ovr};
use std::path::Path;

/// What the block reads.
#[derive(Debug, Clone)]
pub struct Inputs<'a> {
    /// The live `.env`.
    pub live_env: &'a [u8],
    /// The cutover backup's `.env` (`<backup-dir>/.env`).
    pub backup_env: &'a [u8],
    /// The live override.
    pub override_yml: &'a [u8],
    /// web-switches.txt and switch-code.txt texts.
    pub web_switches: &'a [u8],
    pub switch_code: &'a [u8],
    /// The target release tree (`TARGET_TREE`).
    pub target_tree: &'a Path,
    /// `RELEASE_KEYS` as configured (default `COWORK_VERSION`).
    pub release_keys: &'a str,
    pub drop_unsupported: bool,
    /// `ROLLBACK_VERSION` (only its first 7 characters are printed).
    pub rollback_version: &'a str,
}

/// The planned files and the lines the block prints on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub env: Vec<u8>,
    pub override_yml: Vec<u8>,
    pub lines: Vec<String>,
}

/// A refusal: the lines printed before it, then `rollback_error=...` (exit 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub lines: Vec<String>,
}

fn ends_cleanly(t: &[u8]) -> bool {
    matches!(t.last(), None | Some(b'\n'))
}

fn s(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// `${RKEYS//,/ }` word-split (no glob character can reach it: kit.conf values have none).
fn release_keys(rkeys: &str) -> Vec<&str> {
    rkeys
        .split([',', ' ', '\t', '\n'])
        .filter(|k| !k.is_empty())
        .collect()
}

/// Runs the block. Order and texts are the script's.
pub fn plan(i: &Inputs<'_>) -> Result<Plan, Refusal> {
    let mut lines: Vec<String> = Vec::new();
    let die = |mut lines: Vec<String>, e: String| {
        lines.push(format!("rollback_error={e}"));
        Refusal { lines }
    };
    let tt = i.target_tree;
    if !(tt.join("rs").is_dir() && tt.join("core/server").is_dir()) {
        return Err(die(lines, format!("target_tree_unreadable:{}", tt.display())));
    }
    if !(ends_cleanly(i.live_env) && ends_cleanly(i.override_yml)) {
        return Err(die(lines, "file_without_final_newline".into()));
    }
    let ov7 = i.rollback_version.get(..7).unwrap_or(i.rollback_version);
    // ---- the new .env: the live one with the release keys put back ----
    let mut w_env = i.live_env.to_vec();
    for k in release_keys(i.release_keys) {
        if !crate::is_switch_key(k.as_bytes()) {
            return Err(die(lines, "release_key_unreadable".into()));
        }
        let v = env::get(i.backup_env, k.as_bytes());
        // env_get prints '-' for a missing key, and env_put reads '-' as "remove"
        let v = v.filter(|v| v.as_slice() != b"-");
        w_env = env::put(&w_env, k.as_bytes(), v.as_deref())
            .map_err(|_| die(lines.clone(), format!("value_unsupported:{k}")))?;
    }
    let later: Vec<String> = env::keys_differing(i.backup_env, &w_env)
        .iter()
        .map(|k| format!("{} ", s(k)))
        .collect();
    let later = later.concat();
    if !later.is_empty() {
        lines.push(format!(
            "rollback_env_keeps_later_changes=[{later}] (set or changed after the cutover; kept as live)"
        ));
    } else if w_env != i.backup_env {
        return Err(die(lines, "env_differs_from_backup".into()));
    }
    // ---- switches the target cannot run ----
    let mut unsup: Vec<Vec<u8>> = Vec::new();
    let mut stale = String::new();
    let mut w_ovr = i.override_yml.to_vec();
    let web_block = ovr::block(i.override_yml, b"web");
    for rec in crate::records(i.web_switches) {
        let f = crate::read_fields(rec, 4);
        let [k, _, side, _] = f.as_slice() else {
            continue;
        };
        if k.is_empty() || k.first() == Some(&b'#') {
            continue;
        }
        let v = env::get(&w_env, k);
        if v.as_ref().is_none_or(|v| v.is_empty() || v.as_slice() == b"-") {
            if web_block.contains(&ovr::line(k)) {
                stale.push_str(&s(k));
                stale.push(' ');
            }
            continue;
        }
        let side = Side::parse(side).unwrap_or(Side::None);
        if reads(tt, k, side) && row_holds(tt, i.switch_code, k) {
            continue;
        }
        unsup.push(k.clone());
        if i.drop_unsupported {
            w_env = env::put(&w_env, k, None)
                .map_err(|_| die(lines.clone(), format!("value_unsupported:{}", s(k))))?;
            w_ovr = ovr::drop(&w_ovr, b"web", k);
        }
    }
    if !stale.is_empty() {
        lines.push(format!("stale_override_lines=[{stale}] (no .env line: they resolve to empty = off; rollback-switch.sh cannot remove them, edit by hand only with the owner)"));
    }
    let unsup_s: String = unsup.iter().map(|k| format!("{} ", s(k))).collect();
    if !unsup.is_empty() {
        if i.drop_unsupported {
            lines.push(format!("rollback_drops_unsupported_switches=[{unsup_s}] (.env line and web override line removed: off on {ov7}; update LIVE-SWITCHES.md)"));
        } else {
            return Err(die(lines, format!("target_cannot_run_switches=[{unsup_s}] (the target {ov7} has no code for them: roll them back first with rollback-switch.sh, or pass --drop-unsupported)")));
        }
    }
    // Only the release keys and the dropped switches may differ from the live .env; the override
    // only by the dropped lines.
    let rk = format!(",{},", i.release_keys);
    for k in env::keys_differing(i.live_env, &w_env) {
        let ks = s(&k);
        if !(rk.contains(&format!(",{ks},")) || unsup.contains(&k)) {
            return Err(die(lines, format!("env_edit_beyond_release_keys:{ks}")));
        }
    }
    if !is_subsequence(&crate::records(&w_ovr), &crate::records(i.override_yml)) {
        return Err(die(lines, "override_edit_adds_lines".into()));
    }
    Ok(Plan {
        env: w_env,
        override_yml: w_ovr,
        lines,
    })
}

/// `diff A B` shows only `<` lines exactly when B is a subsequence of A.
fn is_subsequence(sub: &[&[u8]], of: &[&[u8]]) -> bool {
    let mut it = of.iter();
    sub.iter().all(|l| it.any(|x| x == l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence() {
        let a: Vec<&[u8]> = vec![b"a", b"b", b"c"];
        assert!(is_subsequence(&[b"a".as_slice(), b"c"], &a));
        assert!(!is_subsequence(&[b"c".as_slice(), b"a"], &a));
        assert!(is_subsequence(&[], &a));
    }

    #[test]
    fn keys_split_like_words() {
        assert_eq!(release_keys("COWORK_VERSION,,A B"), vec!["COWORK_VERSION", "A", "B"]);
    }
}
