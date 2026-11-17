//! `storage.create_backend(cfg)`: which backend a resolved Diary configuration names, with
//! the arguments Python passes to its constructor. Building the WebDAV and S3 clients is not
//! ported yet (they stay Python); the local backend opens through [`BackendSpec::open_local`].

use crate::py::{scalar_str, str_repr, strip, to_float, truthy};
use crate::{Error, LocalBackend};
use serde_json::{json, Value};

/// A configured corpus backend.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendSpec {
    Local {
        root: Value,
        volume_identity: Value,
        reader_uid: Value,
    },
    WebDav {
        base_url: Value,
        username: Value,
        password: Value,
        timeout_s: f64,
    },
    S3 {
        endpoint_url: Value,
        bucket: Value,
        access_key: Value,
        secret_key: Value,
        session_token: Value,
        region: Value,
        prefix: Value,
        timeout_s: f64,
    },
}

/// `Config.get(dotted, default)`: walk nested objects; a missing step gives the default.
pub fn config_get<'a>(cfg: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut node = cfg;
    for part in dotted.split('.') {
        node = node.as_object()?.get(part)?;
    }
    Some(node)
}

/// `cfg.get(key) or default`.
fn or(cfg: &Value, key: &str, default: &str) -> Value {
    match config_get(cfg, key) {
        Some(v) if truthy(v) => v.clone(),
        _ => json!(default),
    }
}

fn raw(cfg: &Value, key: &str) -> Value {
    config_get(cfg, key).cloned().unwrap_or(Value::Null)
}

fn timeout(cfg: &Value, key: &str) -> Result<f64, Error> {
    match config_get(cfg, key) {
        None => Ok(60.0),
        Some(v) => to_float(v),
    }
}

/// The backend `cfg` selects (`corpus.backend`, default `local`, compared stripped and lower
/// case). Named difference (README D6): a `corpus.backend` holding a list or object is
/// refused with a fixed message, not Python's repr of its `str()`.
pub fn backend_spec(cfg: &Value) -> Result<BackendSpec, Error> {
    let kind_value = config_get(cfg, "corpus.backend")
        .cloned()
        .unwrap_or_else(|| json!("local"));
    let Some(kind) = scalar_str(&kind_value) else {
        return Err(Error::Value(
            "unsupported corpus backend (expected 'local', 'webdav', or 's3')".into(),
        ));
    };
    let kind = strip(&kind).to_lowercase();
    match kind.as_str() {
        "local" => Ok(BackendSpec::Local {
            root: or(cfg, "corpus.local.root", "data/corpus"),
            volume_identity: raw(cfg, "corpus.local.volume_identity"),
            reader_uid: raw(cfg, "corpus.local.reader_uid"),
        }),
        "webdav" => Ok(BackendSpec::WebDav {
            base_url: raw(cfg, "corpus.webdav.base_url"),
            username: or(cfg, "corpus.webdav.username", ""),
            password: or(cfg, "corpus.webdav.password", ""),
            timeout_s: timeout(cfg, "corpus.webdav.timeout_s")?,
        }),
        "s3" => Ok(BackendSpec::S3 {
            endpoint_url: raw(cfg, "corpus.s3.endpoint_url"),
            bucket: or(cfg, "corpus.s3.bucket", ""),
            access_key: or(cfg, "corpus.s3.access_key", ""),
            secret_key: or(cfg, "corpus.s3.secret_key", ""),
            session_token: or(cfg, "corpus.s3.session_token", ""),
            region: or(cfg, "corpus.s3.region", "us-east-1"),
            prefix: or(cfg, "corpus.s3.prefix", ""),
            timeout_s: timeout(cfg, "corpus.s3.timeout_s")?,
        }),
        _ => Err(Error::Value(format!(
            "unsupported corpus backend: {} (expected 'local', 'webdav', or 's3')",
            str_repr(&kind)
        ))),
    }
}

impl BackendSpec {
    /// The constructor call Python makes, as the recorder writes it: the module, positional
    /// arguments and keyword arguments.
    pub fn as_call(&self) -> Value {
        match self {
            Self::Local {
                root,
                volume_identity,
                reader_uid,
            } => json!({
                "kind": "local_storage", "args": [root],
                "kwargs": {"volume_identity": volume_identity, "reader_uid": reader_uid},
            }),
            Self::WebDav {
                base_url,
                username,
                password,
                timeout_s,
            } => json!({
                "kind": "webdav", "args": [],
                "kwargs": {"base_url": base_url, "username": username, "password": password, "timeout_s": timeout_s},
            }),
            Self::S3 {
                endpoint_url,
                bucket,
                access_key,
                secret_key,
                session_token,
                region,
                prefix,
                timeout_s,
            } => json!({
                "kind": "s3_storage", "args": [],
                "kwargs": {
                    "endpoint_url": endpoint_url, "bucket": bucket, "access_key": access_key, "secret_key": secret_key,
                    "session_token": session_token, "region": region, "prefix": prefix, "timeout_s": timeout_s,
                },
            }),
        }
    }

    /// Open a local spec. Named difference (README D6): a non-string root or identity, or a
    /// reader uid that is not a non-negative 32-bit integer, is refused here; Python would pass
    /// it on and fail later (or, for a truthy non-string identity, report the volume missing).
    pub fn open_local(&self) -> Result<LocalBackend, Error> {
        let Self::Local {
            root,
            volume_identity,
            reader_uid,
        } = self
        else {
            return Err(Error::Value("not a local corpus backend".into()));
        };
        let root = root
            .as_str()
            .ok_or_else(|| Error::Type("corpus.local.root must be a string".into()))?;
        let identity = match volume_identity {
            v if !truthy(v) => None,
            Value::String(s) => Some(s.as_str()),
            _ => {
                return Err(Error::Type(
                    "corpus.local.volume_identity must be a string".into(),
                ))
            }
        };
        let uid = match reader_uid {
            Value::Null => None,
            v => Some(
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| {
                        Error::Type("corpus.local.reader_uid must be a non-negative integer".into())
                    })?,
            ),
        };
        LocalBackend::open(root, identity, uid)
    }
}
