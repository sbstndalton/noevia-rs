//! Owner order 2026-12-01 (phase 1 of the rename): every deployment setting has a Noevia name. The
//! old `COWORK_*` / `LAYA_*` name keeps working; when both are set the new one wins. Code keeps
//! reading the old name: a process start (web supervisor, core, the system-one service) copies each
//! new name that is set onto its old name, and logs, by name only, the settings still set only under
//! their old name.
//!
//! The same table lives in build/web-supervisor.sh, core/server/env-compat.cjs and
//! services/laya/server.py; core/tests/server/env-compat-table-2026-12-01.test.cjs keeps them equal.

/// `(old, new)`, sorted by old name.
pub const RENAMED: &[(&str, &str)] = &[
    ("COWORK_CODE_NET_ADDR", "NOEVIA_CODE_NET_ADDR"),
    ("COWORK_DAV_HOST", "NOEVIA_DAV_HOST"),
    ("COWORK_DAV_ORIGIN", "NOEVIA_DAV_ORIGIN"),
    ("COWORK_DAV_PORT", "NOEVIA_DAV_PORT"),
    ("COWORK_DAV_PROXY_TOKEN", "NOEVIA_DAV_PROXY_TOKEN"),
    ("COWORK_DAV_SCOPE", "NOEVIA_DAV_SCOPE"),
    ("COWORK_DECISION_API_KEY", "NOEVIA_DECISION_API_KEY"),
    ("COWORK_DECISION_MODEL", "NOEVIA_DECISION_MODEL"),
    (
        "COWORK_DECISION_SERVED_MODEL",
        "NOEVIA_DECISION_SERVED_MODEL",
    ),
    ("COWORK_DECISION_URL", "NOEVIA_DECISION_URL"),
    ("COWORK_DIARY_STORAGE", "NOEVIA_DIARY_STORAGE"),
    ("COWORK_LAYA_MODEL_DIR", "NOEVIA_SYSTEM_ONE_MODEL_DIR"),
    ("COWORK_PORT", "NOEVIA_PORT"),
    ("COWORK_PROJECT_DIR", "NOEVIA_PROJECT_DIR"),
    (
        "COWORK_SENSITIVITY_DECISION_API_KEY",
        "NOEVIA_SENSITIVITY_DECISION_API_KEY",
    ),
    (
        "COWORK_SENSITIVITY_DECISION_MODEL",
        "NOEVIA_SENSITIVITY_DECISION_MODEL",
    ),
    (
        "COWORK_SENSITIVITY_DECISION_URL",
        "NOEVIA_SENSITIVITY_DECISION_URL",
    ),
    ("COWORK_SOURCE_DIR", "NOEVIA_SOURCE_DIR"),
    ("COWORK_STATE_DIR", "NOEVIA_STATE_DIR"),
    ("COWORK_SYSTEM_ONE_URL", "NOEVIA_SYSTEM_ONE_URL"),
    ("COWORK_VERSION", "NOEVIA_VERSION"),
    ("COWORK_WEB_STORAGE", "NOEVIA_WEB_STORAGE"),
    ("LAYA_ALLOWED_HOSTS", "NOEVIA_SYSTEM_ONE_ALLOWED_HOSTS"),
    ("LAYA_API_KEY", "NOEVIA_SYSTEM_ONE_API_KEY"),
    (
        "LAYA_DECISION_TIMEOUT_S",
        "NOEVIA_SYSTEM_ONE_DECISION_TIMEOUT_S",
    ),
    ("LAYA_KEEP_WARM_S", "NOEVIA_SYSTEM_ONE_KEEP_WARM_S"),
    ("LAYA_MAX_CONCURRENCY", "NOEVIA_SYSTEM_ONE_MAX_CONCURRENCY"),
    (
        "LAYA_QUEUE_TIMEOUT_MS",
        "NOEVIA_SYSTEM_ONE_QUEUE_TIMEOUT_MS",
    ),
    ("NOEVIA_LAYA_IMPL", "NOEVIA_SYSTEM_ONE_IMPL"),
];

/// The new name of an old setting, if it has one.
pub fn new_name(old: &str) -> Option<&'static str> {
    RENAMED.iter().find(|(o, _)| *o == old).map(|(_, n)| *n)
}

/// Whether a value counts as set: present and not blank. A blank new name counts as unset, so it
/// never hides a real old value (review of noevia#3525, the same rule as the system-one key).
pub fn has_value(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
}

/// An old setting read through its new name first: the new value when the new name is set and not
/// blank, else the old one.
pub fn lookup<T: AsRef<std::ffi::OsStr>>(old: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    new_name(old)
        .and_then(&get)
        .filter(|v| has_value(Some(v.as_ref())))
        .or_else(|| get(old))
}

/// [`lookup`] on the process environment.
pub fn var_os(old: &str) -> Option<std::ffi::OsString> {
    lookup(old, |k: &str| std::env::var_os(k))
}

/// [`lookup`] on the process environment, as `std::env::var` (`None` when unset or not UTF-8).
pub fn var(old: &str) -> Option<String> {
    var_os(old).and_then(|v| v.into_string().ok())
}

/// The old names set without their new name, in table order (`is_set`: [`has_value`] on the
/// name's value).
pub fn still_old(is_set: impl Fn(&str) -> bool) -> Vec<&'static str> {
    RENAMED
        .iter()
        .filter(|(old, new)| is_set(old) && !is_set(new))
        .map(|(old, _)| *old)
        .collect()
}

/// The one startup line naming the settings still set only under their old name (names only,
/// never a value); `None` when there are none.
pub fn startup_line(who: &str, still_old: &[&str]) -> Option<String> {
    (!still_old.is_empty()).then(|| {
        let pairs: Vec<String> = still_old
            .iter()
            .map(|old| format!("{old} (new name {})", new_name(old).unwrap_or(old)))
            .collect();
        format!(
            "{who}: these settings still use their old name (it keeps working; the new name wins when both are set): {}",
            pairs.join(", ")
        )
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn the_table_is_sorted_unique_and_every_new_name_is_a_noevia_name() {
        let olds: Vec<&str> = RENAMED.iter().map(|(o, _)| *o).collect();
        let mut sorted = olds.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(olds, sorted);
        for (old, new) in RENAMED {
            assert!(new.starts_with("NOEVIA_"), "{new}");
            assert!(!new.contains("COWORK") && !new.contains("LAYA"), "{new}");
            assert_ne!(old, new);
            assert!(new_name(new).is_none(), "{new} is itself renamed");
        }
    }

    #[test]
    fn old_only_new_only_and_both_where_the_new_name_wins() {
        let old = env(&[("COWORK_DAV_PORT", "8040")]);
        let new = env(&[("NOEVIA_DAV_PORT", "8041")]);
        let both = env(&[("COWORK_DAV_PORT", "8040"), ("NOEVIA_DAV_PORT", "8041")]);
        let empty_new = env(&[
            ("LAYA_API_KEY", "syn-old"),
            ("NOEVIA_SYSTEM_ONE_API_KEY", ""),
        ]);
        let get = |e: &HashMap<String, String>, k: &str| lookup(k, |n| e.get(n).cloned());
        assert_eq!(get(&old, "COWORK_DAV_PORT").as_deref(), Some("8040"));
        assert_eq!(get(&new, "COWORK_DAV_PORT").as_deref(), Some("8041"));
        assert_eq!(get(&both, "COWORK_DAV_PORT").as_deref(), Some("8041"));
        assert_eq!(
            get(&empty_new, "LAYA_API_KEY").as_deref(),
            Some("syn-old"),
            "a blank new name is unset"
        );
        let blank_new = env(&[("COWORK_DAV_PORT", "8040"), ("NOEVIA_DAV_PORT", "  ")]);
        assert_eq!(get(&blank_new, "COWORK_DAV_PORT").as_deref(), Some("8040"));
        assert!(
            !has_value(None) && !has_value(Some("".as_ref())) && !has_value(Some(" \t".as_ref()))
        );
        assert!(has_value(Some("0".as_ref())));
        assert_eq!(get(&old, "UNRELATED").as_deref(), None);
    }

    #[test]
    fn the_startup_line_names_only_settings_still_old_and_never_a_value() {
        let e = env(&[
            ("COWORK_DECISION_URL", "http://10.0.0.5:8040"),
            ("LAYA_API_KEY", "syn-secret"),
            ("NOEVIA_SYSTEM_ONE_API_KEY", "syn-secret-2"),
        ]);
        let old = still_old(|k| e.contains_key(k));
        assert_eq!(old, ["COWORK_DECISION_URL"]);
        let line = startup_line("qa", &old).unwrap();
        assert!(line.contains("COWORK_DECISION_URL (new name NOEVIA_DECISION_URL)"));
        assert!(!line.contains("10.0.0.5") && !line.contains("syn-secret"));
        assert_eq!(startup_line("qa", &[]), None);
    }
}
