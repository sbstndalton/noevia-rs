//! A tiny JSON builder for the tests (the crate has no dependencies) and a temporary directory.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub enum J {
    Null,
    B(bool),
    N(String),
    S(String),
    A(Vec<J>),
    O(Vec<(String, J)>),
}

pub fn s(v: &str) -> J {
    J::S(v.to_string())
}

pub fn n(v: &str) -> J {
    J::N(v.to_string())
}

pub fn a(items: Vec<J>) -> J {
    J::A(items)
}

pub fn o(pairs: Vec<(&str, J)>) -> J {
    J::O(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl J {
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::B(b) => out.push_str(if *b { "true" } else { "false" }),
            J::N(n) => out.push_str(n),
            J::S(s) => quote(s, out),
            J::A(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            J::O(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    quote(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }

    fn child(&mut self, key: &str) -> Option<&mut J> {
        match self {
            J::O(pairs) => pairs.iter_mut().find(|(k, _)| *k == key).map(|(_, v)| v),
            J::A(items) => key.parse::<usize>().ok().and_then(|i| items.get_mut(i)),
            _ => None,
        }
    }

    /// `$c[p0][p1]… = v` (PHP creates missing levels as arrays).
    pub fn set(mut self, path: &[&str], v: J) -> J {
        set_at(&mut self, path, v);
        self
    }

    /// `unset($c[p0][p1]…)`.
    pub fn unset(mut self, path: &[&str]) -> J {
        unset_at(&mut self, path);
        self
    }

    pub fn val(&self) -> compose_preflight::php::Val {
        compose_preflight::json::decode(self.text().as_bytes()).expect("test JSON decodes")
    }
}

/// A fresh directory under the system temporary directory, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("noevia-preflight-{tag}-{}-{}-{nanos}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir(&dir).unwrap();
        TempDir(dir)
    }

    pub fn path(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.0.to_str().unwrap().to_string()
        } else {
            self.0.join(rel).to_str().unwrap().to_string()
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn set_at(j: &mut J, path: &[&str], v: J) {
    let Some((first, rest)) = path.split_first() else {
        *j = v;
        return;
    };
    if !matches!(j, J::O(_) | J::A(_)) {
        *j = J::O(vec![]);
    }
    match j {
        J::O(pairs) => match pairs.iter().position(|(k, _)| k == *first) {
            Some(i) => set_at(&mut pairs[i].1, rest, v),
            None => {
                let mut child = J::O(vec![]);
                set_at(&mut child, rest, v);
                pairs.push((first.to_string(), child));
            }
        },
        J::A(items) => match first.parse::<usize>().ok().filter(|i| *i < items.len()) {
            Some(i) => set_at(&mut items[i], rest, v),
            None => {
                let mut child = J::O(vec![]);
                set_at(&mut child, rest, v);
                items.push(child);
            }
        },
        _ => {}
    }
}

fn unset_at(j: &mut J, path: &[&str]) {
    match path {
        [] => {}
        [last] => {
            if let J::O(pairs) = j {
                pairs.retain(|(k, _)| k != *last);
            }
        }
        [first, rest @ ..] => {
            if let Some(c) = j.child(first) {
                unset_at(c, rest);
            }
        }
    }
}

/// test_check.php's $tok.
pub fn tok() -> String {
    "a".repeat(64)
}

/// test_check.php's $good.
pub fn good_boundary() -> J {
    o(vec![(
        "services",
        o(vec![
            ("model-loader", o(vec![("environment", o(vec![("MODEL_LOADER_TOKEN", s(&tok()))])), ("networks", o(vec![("models", J::Null)]))])),
            ("web", o(vec![("environment", o(vec![("MODEL_LOADER_TOKEN", s(&tok()))])), ("networks", o(vec![("default", J::Null), ("models", J::Null)]))])),
            ("diary", o(vec![("networks", o(vec![("default", J::Null)]))])),
        ]),
    )])
}

/// test_check.php's $egress.
pub fn egress() -> J {
    let k = "/run/noevia-egress-control";
    let file = format!("{k}/current.key");
    o(vec![(
        "services",
        o(vec![
            (
                "web",
                o(vec![
                    ("networks", o(vec![("code", J::Null)])),
                    (
                        "environment",
                        o(vec![
                            ("CODE_EGRESS_PORT", s("8040")),
                            ("CODE_EGRESS_RUST_HOST", s("egress-rs-code")),
                            ("CODE_EGRESS_KEY_UID", s("0")),
                            ("CODE_EGRESS_KEY_GID", s("1006")),
                            ("CODE_EGRESS_CONTROL_KEY_FILE", s(&file)),
                        ]),
                    ),
                    ("volumes", a(vec![o(vec![("type", s("bind")), ("source", s("/keys")), ("target", s(k)), ("bind", o(vec![("create_host_path", J::B(false))]))])])),
                ]),
            ),
            (
                "egress-rs",
                o(vec![
                    (
                        "environment",
                        o(vec![
                            ("CODE_EGRESS_PORT", s("8040")),
                            ("CODE_EGRESS_BIND", s("egress-rs-code")),
                            ("CODE_EGRESS_CONTROL_KEY_UID", s("0")),
                            ("CODE_EGRESS_CONTROL_KEY_GID", s("1006")),
                            ("CODE_EGRESS_CONTROL_KEY_FILE", s(&file)),
                        ]),
                    ),
                    ("group_add", a(vec![s("1006")])),
                    ("networks", o(vec![("code", o(vec![("aliases", a(vec![s("egress-rs-code")]))]))])),
                    (
                        "volumes",
                        a(vec![o(vec![
                            ("type", s("bind")),
                            ("source", s("/keys")),
                            ("target", s(k)),
                            ("read_only", J::B(true)),
                            ("bind", o(vec![("create_host_path", J::B(false))])),
                        ])]),
                    ),
                ]),
            ),
        ]),
    )])
}

