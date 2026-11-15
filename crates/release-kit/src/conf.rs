//! `kit_conf <file>`: a kit.conf read as `KEY=VALUE` lines, never sourced.

use std::collections::BTreeMap;

/// Every key a kit.conf may hold (`KIT_CONF_KEYS`, in the script's order).
pub const KIT_CONF_KEYS: &[&str] = &[
    "APPDATA",
    "COMPOSE_DIR",
    "PROJECT",
    "FLIPS_DIR",
    "GATE",
    "WEB",
    "EGRESS",
    "WEB_URL",
    "WEB_ANCHOR_KEY",
    "WEB_VERSION",
    "WEB_IMAGE",
    "RELEASE_ID",
    "RELEASE_VERSION",
    "ROLLBACK_VERSION",
    "ROLLBACK_IMAGE",
    "RELEASE_KEYS",
    "PREFLIGHT_FILES",
    "TARGET_TREE",
    "DIARY",
    "DIARY_VERSION",
    "DIARY_IMAGE",
    "DIARY_OLD_TAG",
    "DIARY_OLD_IMAGE",
    "DIARY_STATE",
    "DIARY_FLIPS_DIR",
    "BACKUP_ROOT",
    "DIARY_BACKUP_PREFIX",
    "DIARY_HEALTH_URL",
];

/// The configuration read: the `CONF_<KEY>` variables the shell sets (a key that is absent is
/// unset, never inherited from the caller's environment).
pub type Conf = BTreeMap<String, String>;

fn value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_./:@+,-".contains(&b)
}

/// Parses kit.conf text. On refusal returns the line the shell prints (`kit_error=...`).
/// Blank lines and lines starting with `#` are skipped; every other line must be
/// `^[A-Z][A-Z0-9_]*=[A-Za-z0-9_./:@+,-]*$`, its key one of [`KIT_CONF_KEYS`], once.
/// A last line without its newline is read too (`|| [ -n "$line" ]`).
pub fn parse(text: &[u8]) -> Result<Conf, String> {
    let mut conf = Conf::new();
    for line in crate::records(text) {
        if line.is_empty() || line.first() == Some(&b'#') {
            continue;
        }
        let eq = line.iter().position(|b| *b == b'=');
        let (k, v) = match eq {
            Some(i) => (
                line.get(..i).unwrap_or_default(),
                line.get(i + 1..).unwrap_or_default(),
            ),
            None => return Err("kit_error=conf_line_unreadable".into()),
        };
        if !crate::is_switch_key(k) || !v.iter().all(|b| value_byte(*b)) {
            return Err("kit_error=conf_line_unreadable".into());
        }
        // both are ASCII now
        let k = String::from_utf8_lossy(k).into_owned();
        let v = String::from_utf8_lossy(v).into_owned();
        if !KIT_CONF_KEYS.contains(&k.as_str()) {
            return Err(format!("kit_error=conf_key_unknown:{k}"));
        }
        if conf.contains_key(&k) {
            return Err(format!("kit_error=conf_key_repeated:{k}"));
        }
        conf.insert(k, v);
    }
    Ok(conf)
}

/// Reads a kit.conf file; a missing one (or one that is not a regular file) is
/// `kit_error=conf_missing:<file>`.
pub fn read(path: &std::path::Path) -> Result<Conf, String> {
    if !path.is_file() {
        return Err(format!("kit_error=conf_missing:{}", path.display()));
    }
    let text = std::fs::read(path).map_err(|_| format!("kit_error=conf_missing:{}", path.display()))?;
    parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_keys_and_refuses_the_rest() {
        let c = parse(b"# c\n\nAPPDATA=/a/b\nWEB=cowork-web-1\nGATE=").unwrap_or_default();
        assert_eq!(c.get("APPDATA").map(String::as_str), Some("/a/b"));
        assert_eq!(c.get("GATE").map(String::as_str), Some(""));
        assert_eq!(parse(b"WEB=a b\n"), Err("kit_error=conf_line_unreadable".into()));
        assert_eq!(parse(b" WEB=a\n"), Err("kit_error=conf_line_unreadable".into()));
        assert_eq!(parse(b"WEB=$(x)\n"), Err("kit_error=conf_line_unreadable".into()));
        assert_eq!(parse(b"NOPE=1\n"), Err("kit_error=conf_key_unknown:NOPE".into()));
        assert_eq!(parse(b"WEB=1\nWEB=2\n"), Err("kit_error=conf_key_repeated:WEB".into()));
    }
}
