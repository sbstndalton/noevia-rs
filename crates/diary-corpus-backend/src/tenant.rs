//! app.py `_build_tenant_state_locked`: the corpus configuration of a tenant that is not
//! app-managed (a dedicated volume, the account's storage connection, the legacy owner's
//! deployment corpus, or the tenant's own local folder), and whether it is a fresh account the
//! build activates in the app instead. `factory::backend_spec` then names the backend.

use crate::error::ignorable;
use crate::py::{scalar_str, strip, truthy};
use crate::Error;
use serde_json::{json, Map, Value};
use std::path::Path;

/// The tenant's configuration (the base configuration with the corpus keys this tenant
/// overrides) and the fresh-account decision.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantCorpus {
    pub cfg: Value,
    pub fresh: bool,
}

/// `_set_cfg(cfg, dotted, value)`: missing objects on the way are created; a non-object on the
/// way is Python's `TypeError` (item assignment on a non-dict).
fn set(cfg: &mut Value, dotted: &str, value: Value) -> Result<(), Error> {
    let parts: Vec<&str> = dotted.split('.').collect();
    let (last, path) = parts
        .split_last()
        .ok_or_else(|| Error::Type("empty key".into()))?;
    let mut node = cfg;
    for part in path {
        node = match node {
            Value::Object(map) => map
                .entry((*part).to_owned())
                .or_insert_with(|| Value::Object(Map::new())),
            other => {
                return Err(Error::Attribute(format!(
                    "'{}' object has no attribute 'setdefault'",
                    type_name(other)
                )))
            }
        };
    }
    match node {
        Value::Object(map) => {
            map.insert((*last).to_owned(), value);
            Ok(())
        }
        Value::Array(_) => Err(Error::Type(
            "list indices must be integers or slices, not str".into(),
        )),
        other => Err(Error::Type(format!(
            "'{}' object does not support item assignment",
            type_name(other)
        ))),
    }
}

fn get_or<'a>(map: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    map.get(key).unwrap_or(default)
}

/// The S3 region rule: `str(region or "").strip().lower()` when it is 1-32 of `[a-z0-9-]`,
/// otherwise `us-east-1`.
fn s3_region(value: Option<&Value>) -> String {
    let text = match value {
        Some(v) if truthy(v) => scalar_str(v).unwrap_or_default(),
        _ => String::new(),
    };
    let region = strip(&text).to_lowercase();
    let ok = (1..=32).contains(&region.len())
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        region
    } else {
        "us-east-1".into()
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn exists(path: &Path) -> Result<bool, Error> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if ignorable(&e) => Ok(false),
        Err(e) => Err(Error::io(
            &e,
            std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()),
        )),
    }
}

/// The corpus choice for `user_id` (its tenant folder `tenant_root`), given the decoded
/// X-Cowork-Storage descriptor (`None` when absent or not decodable), the tenant's dedicated
/// volume (`dedicated_storage::tenant_volume`) and whether it is the legacy owner.
pub fn tenant_corpus(
    base: &Value,
    user_id: &str,
    descriptor: Option<&Value>,
    volume: Option<&Map<String, Value>>,
    legacy_owner: bool,
    tenant_root: &Path,
) -> Result<TenantCorpus, Error> {
    let mut cfg = base.clone();
    let empty = json!("");
    let null = Value::Null;
    let volume = volume.filter(|v| !v.is_empty());
    // A falsy descriptor counts as none; a truthy one that is not an object fails the build as
    // Python's `storage.get` does (unless a dedicated volume decides first).
    let storage = match descriptor.filter(|d| truthy(d)) {
        None => None,
        Some(Value::Object(map)) => Some(map),
        Some(other) if volume.is_none() => {
            return Err(Error::Attribute(format!(
                "'{}' object has no attribute 'get'",
                type_name(other)
            )))
        }
        Some(_) => None,
    };
    let kind = storage.and_then(|s| s.get("kind"));
    if let Some(volume) = volume {
        set(&mut cfg, "corpus.backend", json!("local"))?;
        set(
            &mut cfg,
            "corpus.local.root",
            get_or(volume, "root", &null).clone(),
        )?;
        set(&mut cfg, "corpus.local.volume_identity", json!(user_id))?;
        set(
            &mut cfg,
            "corpus.local.reader_uid",
            get_or(volume, "reader_uid", &null).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.root",
            get_or(volume, "prefix", &null).clone(),
        )?;
    } else if let (Some(s), Some(true)) = (storage, kind.map(|k| k == "nextcloud" || k == "webdav"))
    {
        set(&mut cfg, "corpus.backend", json!("webdav"))?;
        set(
            &mut cfg,
            "corpus.webdav.base_url",
            get_or(s, "baseUrl", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.webdav.username",
            get_or(s, "username", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.webdav.password",
            get_or(s, "secret", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.root",
            get_or(s, "corpusRoot", &empty).clone(),
        )?;
    } else if let (Some(s), Some(true)) = (storage, kind.map(|k| k == "s3")) {
        set(&mut cfg, "corpus.backend", json!("s3"))?;
        set(
            &mut cfg,
            "corpus.s3.endpoint_url",
            get_or(s, "baseUrl", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.s3.bucket",
            get_or(s, "bucket", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.s3.access_key",
            get_or(s, "username", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.s3.secret_key",
            get_or(s, "secret", &empty).clone(),
        )?;
        set(
            &mut cfg,
            "corpus.s3.region",
            json!(s3_region(s.get("region"))),
        )?;
        // The chosen folder inside the bucket is a key prefix; corpus paths stay bare keys.
        set(
            &mut cfg,
            "corpus.s3.prefix",
            get_or(s, "corpusRoot", &empty).clone(),
        )?;
        set(&mut cfg, "corpus.root", json!(""))?;
        set(&mut cfg, "corpus.monthly_prefix", json!(""))?;
    } else if !legacy_owner {
        let corpus = tenant_root.join("corpus");
        set(&mut cfg, "corpus.backend", json!("local"))?;
        set(
            &mut cfg,
            "corpus.local.root",
            json!(corpus.to_string_lossy()),
        )?;
        set(&mut cfg, "corpus.root", json!(""))?;
    }
    // Fresh accounts start inside the app; an existing index, corpus or remote connection
    // always needs the explicit copy-and-verify import.
    let remote = storage.is_some() && kind.and_then(Value::as_str) != Some("local");
    let mut fresh =
        !legacy_owner && volume.is_none() && !exists(&tenant_root.join("index.db"))? && !remote;
    // `Path(cfg.get("corpus.local.root") or str(tenant_root / "corpus"))` runs whether or not the
    // account is fresh, so a root of the wrong type fails every build.
    let local_root =
        match crate::factory::config_get(&cfg, "corpus.local.root").filter(|v| truthy(v)) {
            None => tenant_root.join("corpus"),
            Some(Value::String(s)) => Path::new(s).to_path_buf(),
            Some(other) => {
                return Err(Error::Type(format!(
                    "argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",
                    type_name(other)
                )))
            }
        };
    if fresh && exists(&local_root)? {
        let mut entries = std::fs::read_dir(&local_root)
            .map_err(|e| Error::io(&e, local_root.to_string_lossy().as_bytes()))?;
        fresh = entries.next().is_none();
    }
    Ok(TenantCorpus { cfg, fresh })
}
