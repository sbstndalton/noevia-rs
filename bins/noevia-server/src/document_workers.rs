#![allow(clippy::indexing_slicing)]
//! Document workers, native (port queue 11; core server/document-workers.cjs, #1841): where the OCR
//! sidecar and the Docling sidecar are. Precedence as core: the machine Settings → Inference machines
//! assigned the service to (the `inference:machines` row, parsed by `inference_machines::state`), then
//! the environment (`OCR_BASE_URL`, `DOCLING_BASE_URL`), then nothing.
//!
//! Behind `NOEVIA_RUST_DOC_WORKERS=1` (read once; unset or any other value: core's file answers, as
//! today). [`native`] is the handle a caller takes; it is `None` while the switch is off. An unreadable
//! machine store is [`Unavailable`] where core throws `machinesUnavailable`: the caller fails closed and
//! never falls back to the environment's worker.
//!
//! Only the where is here. How a worker is connected to (the on-this-network fetch, the deadlines and
//! the caps) stays with extraction.rs.
use crate::inference_machines as registry;
use serde_json::Value;
use std::{path::Path, sync::OnceLock};

/// The switch: `NOEVIA_RUST_DOC_WORKERS=1`.
pub const SWITCH: &str = "NOEVIA_RUST_DOC_WORKERS";

/// `NOEVIA_RUST_DOC_WORKERS=1`, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(SWITCH).is_ok_and(|v| v == "1"))
}

/// document-workers.cjs `ENV` and the `kind` argument of `resolve` / `assigned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ocr,
    Documents,
}

impl Kind {
    /// `"ocr"` or `"documents"`; any other name is not a document worker.
    pub fn parse(kind: &str) -> Option<Kind> {
        match kind {
            "ocr" => Some(Kind::Ocr),
            "documents" => Some(Kind::Documents),
            _ => None,
        }
    }

    /// The service id core's `urlFor` takes: the same name as the kind.
    pub fn service(self) -> &'static str {
        match self {
            Kind::Ocr => "ocr",
            Kind::Documents => "documents",
        }
    }

    /// The environment variable that is the fallback.
    pub fn env(self) -> &'static str {
        match self {
            Kind::Ocr => "OCR_BASE_URL",
            Kind::Documents => "DOCLING_BASE_URL",
        }
    }
}

/// The machine store cannot be read (core: `machinesUnavailable`, 503 upstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

/// core `resolve(kind)`: the url (a machine's `address:port`, or the environment's value as it is set,
/// empty included), and whether it came from a machine (core then connects with serviceFetch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub url: Option<String>,
    pub machine: bool,
}

impl Resolved {
    /// core `configured(kind)`: `!!url`, so an empty environment value is not configured.
    pub fn configured(&self) -> bool {
        self.url.as_deref().is_some_and(|u| !u.is_empty())
    }
}

/// The machines row as the registry reads it (`inference_machines::state`: the machines that are valid,
/// the assignments that point at one of them).
#[derive(Debug, Clone)]
pub struct Workers {
    state: Value,
}

/// The handle a caller takes when the switch is on: `None` while it is off (core answers, as today).
pub fn native(data_dir: Option<&Path>) -> Option<Result<Workers, Unavailable>> {
    enabled().then(|| read(data_dir))
}

/// Reads the machines row from the store under `data_dir` (no store, or no `cowork.db` yet: nothing
/// assigned). `Err` when the store exists but cannot be read.
pub fn read(data_dir: Option<&Path>) -> Result<Workers, Unavailable> {
    let Some(dir) = data_dir else {
        return Ok(Workers::from_raw(None));
    };
    match std::fs::metadata(dir.join(server_store::DB_FILE)) {
        Ok(m) if m.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Workers::from_raw(None)),
        _ => return Err(Unavailable),
    }
    let store = server_store::Store::open(dir).map_err(|_| Unavailable)?;
    let raw: Option<String> = store
        .read(|r| {
            r.row(
                "SELECT CAST(value AS TEXT) FROM settings WHERE key=?1",
                [registry::KEY],
                |row| row.get(0),
            )
        })
        .map_err(|_| Unavailable)?;
    Ok(Workers::from_raw(raw.as_deref()))
}

impl Workers {
    /// The handle over a raw `inference:machines` value (`None`: no row).
    pub fn from_raw(raw: Option<&str>) -> Workers {
        Workers {
            state: registry::state(raw),
        }
    }

    /// core `assigned(kind)`: the assigned machine's `address:port` (the registry's `urlFor`), or
    /// `None` when nothing is assigned to a machine.
    pub fn assigned(&self, kind: Kind) -> Option<String> {
        let a = registry::assignment(&self.state, kind.service());
        let m = registry::machine(&self.state, &registry::text(&a["machine"]))?;
        Some(format!("{}:{}", registry::text(&m["address"]), a["port"]))
    }

    /// core `resolve(kind)` with the environment read through `env`.
    pub fn resolve_with(&self, kind: Kind, env: impl Fn(&str) -> Option<String>) -> Resolved {
        match self.assigned(kind) {
            Some(url) => Resolved {
                url: Some(url),
                machine: true,
            },
            None => Resolved {
                url: env(kind.env()),
                machine: false,
            },
        }
    }

    /// [`Self::resolve_with`] over the process environment.
    pub fn resolve(&self, kind: Kind) -> Resolved {
        self.resolve_with(kind, |key| std::env::var(key).ok())
    }
}
