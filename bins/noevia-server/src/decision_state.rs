//! The decision service's runtime state, read in process (port queue 10): core
//! decision-settings.cjs `describe()` / `backend()` / `sensitivityBackend()` (the read half),
//! decision-models.cjs `profileFor` / `PROFILES`, and decision-endpoint.cjs `configuration()` and
//! `healthHeaders`, as plain functions over the store. Behind `NOEVIA_RUST_DECISION_STATE`
//! (`1`; unset = Node's own reads, as today); no route, no flip: later rows (04a/04b, 05 machines
//! half, 24/27/29) call [`DecisionState`] directly.
//!
//! The `decision:configuration` row is read on every use (the front is its single writer, so
//! Node's fingerprint re-read has nothing to cache here), and the address an Inference machine
//! gives the decision or the sensitivity service (`inference:machines`) wins over the saved URL,
//! which wins over the deployment's `COWORK_DECISION_URL`. Core's per-URL backend cache and its
//! request lane belong to the request path and are not part of this read.
//!
//! A [`Backend`] carries the bearer key only inside its health headers; its `Debug` redacts them.

use crate::decision_settings_routes::{
    js_trim, machine_url_for, parse_service_url, saved, view, Deployment,
};
use js_json::JValue;
use server_store::{Reader, StoreError};

pub const ENV: &str = "NOEVIA_RUST_DECISION_STATE";

/// Whether the switch is on (only `1`).
pub fn enabled(value: Option<&str>) -> bool {
    value == Some("1")
}

/// core decision-settings.cjs `DECISION_MODELS`: the profile ids an administrator can choose. Owner order
/// 2026-12-01: profiles are keyed by the decision protocol a service speaks, never by a model name.
pub const DECISION_MODELS: &[&str] = &["system-one", "typesafe"];

/// core decision-models.cjs `LEGACY_PROFILE_IDS`: ids saved before the rename, read here and nowhere
/// else (phase 1: read old, write new).
pub const LEGACY_PROFILE_IDS: &[(&str, &str)] = &[("laya", "system-one"), ("kev-0.8b", "typesafe")];

/// core decision-models.cjs `LEGACY_TYPESAFE_SERVED_MODEL`: what the old TypeSafe setting sent, only
/// while a deployment still names that old id and sets no served model.
const LEGACY_TYPESAFE_SERVED_MODEL: &str = "ollaya.dev/library/kev:0.8b";

pub const STANDARD: &str = "standard";
pub const COMPACT: &str = "compact";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// `POST /v1/decisions { state, question, options }` (the system-one service contract).
    Decisions,
    TypeSafe,
}

/// core decision-models.cjs PROFILES entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Profile {
    pub id: &'static str,
    pub protocol: Protocol,
    pub wording: &'static str,
    pub temperature: f64,
}

const SYSTEM_ONE: Profile = Profile {
    id: "system-one",
    protocol: Protocol::Decisions,
    wording: STANDARD,
    temperature: 1.0,
};
const TYPESAFE: Profile = Profile {
    id: "typesafe",
    protocol: Protocol::TypeSafe,
    wording: COMPACT,
    temperature: 0.45,
};

/// core `normalizeProfileId(id)`: a profile id, an old id mapped to its profile, or `None`.
pub fn normalize_profile_id(id: &str) -> Option<&'static str> {
    let key = js_trim(id).to_lowercase();
    DECISION_MODELS
        .iter()
        .copied()
        .find(|p| *p == key)
        .or_else(|| {
            LEGACY_PROFILE_IDS
                .iter()
                .find(|(old, _)| *old == key)
                .map(|(_, new)| *new)
        })
}

/// core `legacyIdOf(profileId)`: the old id that named a profile (the one-release `legacyModel`).
pub fn legacy_id_of(profile_id: &str) -> Option<&'static str> {
    LEGACY_PROFILE_IDS
        .iter()
        .find(|(_, new)| *new == profile_id)
        .map(|(old, _)| *old)
}

/// core `profileFor(id)`: an operator-set id (profile id or old id); unset or unknown: system-one.
pub fn profile_for(id: &str) -> Profile {
    match normalize_profile_id(id) {
        Some("typesafe") => TYPESAFE,
        _ => SYSTEM_ONE,
    }
}

/// core `servedModelFor(env, chosenId)`: the model a TypeSafe server is asked to run.
pub fn served_model_for(
    get: &impl Fn(&str) -> Option<String>,
    chosen_id: Option<&str>,
) -> Option<String> {
    for k in [
        "NOEVIA_DECISION_SERVED_MODEL",
        "COWORK_DECISION_SERVED_MODEL",
    ] {
        if let Some(v) = get(k) {
            let v = js_trim(&v);
            if !v.is_empty() && js_json::js_len(v) <= 200 {
                return Some(v.to_owned());
            }
        }
    }
    // A Settings save writes `typesafe` for the old id, so the deployment's own old id
    // (COWORK_DECISION_MODEL) keeps the old served model too (review of #3525, B1).
    let deployment = get("COWORK_DECISION_MODEL");
    (is_legacy_typesafe(chosen_id) || is_legacy_typesafe(deployment.as_deref()))
        .then(|| LEGACY_TYPESAFE_SERVED_MODEL.to_owned())
}

fn is_legacy_typesafe(id: Option<&str>) -> bool {
    let raw = js_trim(id.unwrap_or("")).to_lowercase();
    LEGACY_PROFILE_IDS
        .iter()
        .any(|(old, new)| *old == raw && *new == "typesafe")
}

/// The deployment's decision environment, as Node reads it from `process.env`; an unset variable
/// is `None`.
#[derive(Clone, Default)]
pub struct DecisionEnv {
    pub url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    /// `NOEVIA_DECISION_SERVED_MODEL`, else `COWORK_DECISION_SERVED_MODEL` (the old-id fallback is
    /// applied per backend, from the id that backend was chosen with).
    pub served_model: Option<String>,
    pub sensitivity_url: Option<String>,
    pub sensitivity_model: Option<String>,
    pub sensitivity_api_key: Option<String>,
}

impl std::fmt::Debug for DecisionEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionEnv")
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("served_model", &self.served_model)
            .field("sensitivity_url", &self.sensitivity_url)
            .field("sensitivity_model", &self.sensitivity_model)
            .field(
                "sensitivity_api_key",
                &self.sensitivity_api_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl DecisionEnv {
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Self {
        DecisionEnv {
            url: get("COWORK_DECISION_URL"),
            model: get("COWORK_DECISION_MODEL"),
            api_key: get("COWORK_DECISION_API_KEY"),
            served_model: served_model_for(get, None),
            sensitivity_url: get("COWORK_SENSITIVITY_DECISION_URL"),
            sensitivity_model: get("COWORK_SENSITIVITY_DECISION_MODEL"),
            sensitivity_api_key: get("COWORK_SENSITIVITY_DECISION_API_KEY"),
        }
    }
}

/// core `hostOf(url)`: the lower-cased hostname of a service URL, or ''.
pub fn host_of(url: &str) -> String {
    url::Url::parse(js_trim(url))
        .ok()
        .and_then(|u| u.host_str().map(str::to_lowercase))
        .unwrap_or_default()
}

/// core decision-endpoint.cjs `configuration`: the base URL of a private decision-service URL.
fn configuration(url: &str, link_local: bool) -> Option<String> {
    parse_service_url(url, link_local).map(|u| u.base_url)
}

/// `String(raw ?? '')` of a stored value.
fn text(v: &JValue) -> String {
    if v.is_nullish() {
        String::new()
    } else {
        js_json::to_js_string(v).unwrap_or_default()
    }
}

/// A bearer key a TypeSafe server accepts: printable ASCII without spaces, 1 to 256 characters.
fn key_ok(k: &str) -> bool {
    (1..=256).contains(&k.len()) && k.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The effective decision backend: where it is, which model profile shapes its requests, and what
/// a health probe sends to its own host.
#[derive(Clone, PartialEq)]
pub struct Backend {
    pub base_url: String,
    /// The profile id (`endpoint.model`).
    pub model: &'static str,
    pub wording: &'static str,
    /// Whether link-local addresses count as this network (false for machine and sensitivity URLs).
    pub link_local: bool,
    /// The model a TypeSafe server is asked to run (core `servedModelFor`); `None` for system-one.
    pub served_model: Option<String>,
    health_headers: Vec<(String, String)>,
}

impl Backend {
    /// `endpoint.healthHeaders`: the bearer key the client itself sends (a TypeSafe model with a
    /// valid key), or nothing. Never log these.
    pub fn health_headers(&self) -> &[(String, String)] {
        &self.health_headers
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backend")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("wording", &self.wording)
            .field("link_local", &self.link_local)
            .field("served_model", &self.served_model)
            .field(
                "health_headers",
                &format_args!("<{} redacted>", self.health_headers.len()),
            )
            .finish()
    }
}

/// core `backendFor`: `None` when the URL is not a private decision-service URL.
fn backend_for(
    url: &str,
    model: Option<&str>,
    api_key: Option<&str>,
    served_model: Option<&str>,
    link_local: bool,
) -> Option<Backend> {
    let base_url = configuration(url, link_local)?;
    let profile = profile_for(model.unwrap_or(""));
    let served_model = (profile.protocol == Protocol::TypeSafe)
        .then(|| {
            let explicit = |k: &str| {
                (k == "NOEVIA_DECISION_SERVED_MODEL")
                    .then(|| served_model.map(str::to_owned))
                    .flatten()
            };
            served_model_for(&explicit, model)
        })
        .flatten();
    let key = api_key
        .map(js_trim)
        .filter(|k| profile.protocol == Protocol::TypeSafe && key_ok(k));
    Some(Backend {
        base_url,
        model: profile.id,
        wording: profile.wording,
        link_local,
        served_model,
        health_headers: key
            .map(|k| vec![("Authorization".to_string(), format!("Bearer {k}"))])
            .unwrap_or_default(),
    })
}

fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

fn trimmed(v: &Option<String>) -> &str {
    v.as_deref().map(js_trim).unwrap_or("")
}

/// The shared configuration core's `get()` answers.
struct Current {
    url: String,
    timeout_ms: JValue,
    model: Option<String>,
    source: &'static str,
}

/// The in-process handle: the deployment environment, read against the store on every call.
#[derive(Debug, Clone, Default)]
pub struct DecisionState {
    env: DecisionEnv,
}

impl DecisionState {
    pub fn new(env: DecisionEnv) -> Self {
        Self { env }
    }

    fn current(&self, reader: &Reader<'_>) -> Result<Current, StoreError> {
        let machine = machine_url_for(reader, "decision")?;
        let deployment = Deployment {
            url: self.env.url.clone().unwrap_or_default(),
            ..Default::default()
        };
        let v = view(&saved(reader)?, machine.as_deref(), &deployment);
        Ok(Current {
            url: text(v.get("url")),
            timeout_ms: v.get("timeoutMs").clone(),
            model: v.get("model").as_str().map(str::to_string),
            source: match v.get("source").as_str() {
                Some("machine") => "machine",
                Some("admin") => "admin",
                _ => "deployment",
            },
        })
    }

    /// The model behind `url` is the operator's `COWORK_DECISION_MODEL` only when `url` is the
    /// deployment's own (core `modelFor`, #1639).
    fn model_for(&self, base_url: &str) -> Option<&str> {
        let own = configuration(self.env.url.as_deref().unwrap_or(""), true)?;
        (own == base_url).then(|| self.env.model.as_deref().unwrap_or(""))
    }

    /// core `backend()`: every decision purpose except the sensitivity check.
    pub fn backend(&self, reader: &Reader<'_>) -> Result<Option<Backend>, StoreError> {
        let current = self.current(reader)?;
        let Some(base) = configuration(&current.url, true) else {
            return Ok(None);
        };
        let host = host_of(&base);
        let same_host = !host.is_empty() && host == host_of(self.env.url.as_deref().unwrap_or(""));
        let model = current
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .or_else(|| self.model_for(&base));
        let key = if same_host {
            non_empty(&self.env.api_key)
        } else {
            None
        };
        Ok(backend_for(
            &base,
            model,
            key,
            self.env.served_model.as_deref(),
            current.source != "machine",
        ))
    }

    /// core `get().timeoutMs`: the decision deadline every chat caller passes (port-6e).
    pub fn timeout_ms(&self, reader: &Reader<'_>) -> Result<JValue, StoreError> {
        Ok(self.current(reader)?.timeout_ms)
    }

    /// core `sensitivityBackend()`: its own service, else the shared one; never another service's
    /// fallback when its own URL is refused.
    pub fn sensitivity_backend(&self, reader: &Reader<'_>) -> Result<Option<Backend>, StoreError> {
        let env = &self.env;
        let shared_key = |host: &str| {
            let same = !host.is_empty() && host == host_of(env.url.as_deref().unwrap_or(""));
            if same {
                non_empty(&env.api_key)
            } else {
                None
            }
        };
        let model = non_empty(&env.sensitivity_model);
        let own_key = trimmed(&env.sensitivity_api_key);
        if let Some(machine) = machine_url_for(reader, "sensitivity")? {
            let Some(base) = configuration(&machine, false) else {
                return Ok(None);
            };
            let host = host_of(&base);
            let own_url = trimmed(&env.sensitivity_url);
            if !own_key.is_empty() && !own_url.is_empty() && host == host_of(own_url) {
                return Ok(backend_for(
                    &base,
                    model,
                    Some(own_key),
                    env.served_model.as_deref(),
                    false,
                ));
            }
            return Ok(backend_for(
                &base,
                model,
                shared_key(&host),
                env.served_model.as_deref(),
                false,
            ));
        }
        let url = trimmed(&env.sensitivity_url);
        if url.is_empty() {
            return self.backend(reader);
        }
        if !own_key.is_empty() {
            return Ok(backend_for(
                url,
                model,
                Some(own_key),
                env.served_model.as_deref(),
                false,
            ));
        }
        Ok(backend_for(
            url,
            model,
            shared_key(&host_of(url)),
            env.served_model.as_deref(),
            false,
        ))
    }

    /// core `describe()` (#1796): what Settings -> Models shows for the decision service and the
    /// sensitivity check. Never an address or a key.
    pub fn describe(&self, reader: &Reader<'_>) -> Result<JValue, StoreError> {
        let current = self.current(reader)?;
        let sensitivity_machine = machine_url_for(reader, "sensitivity")?;
        Ok(describe_decision(
            &self.env,
            &current,
            sensitivity_machine.as_deref(),
        ))
    }
}

/// core `describeDecision(env, current, sensitivityMachine)`.
fn describe_decision(
    env: &DecisionEnv,
    cur: &Current,
    sensitivity_machine: Option<&str>,
) -> JValue {
    let model_name = |id: Option<&str>| -> JValue {
        let raw = id.map(js_trim).unwrap_or("");
        JValue::Str(if let Some(p) = normalize_profile_id(raw) {
            p.to_string()
        } else if !raw.is_empty() && js_json::js_len(raw) <= 64 {
            raw.to_string()
        } else {
            profile_for(raw).id.to_string()
        })
    };
    let shared = configuration(&cur.url, true);
    let same_as_env = match (
        &shared,
        configuration(env.url.as_deref().unwrap_or(""), true),
    ) {
        (Some(a), Some(b)) => *a == b,
        _ => false,
    };
    let chosen = cur.model.as_deref().filter(|m| !m.is_empty());
    let source = JValue::Str(cur.source.into());
    let (decision_model, decision_state, decision) = if shared.is_none() {
        (
            JValue::Null,
            "off",
            JValue::obj([
                ("model", JValue::Null),
                ("state", JValue::Str("off".into())),
                ("source", source),
            ]),
        )
    } else {
        let model = match chosen {
            Some(c) => JValue::Str(profile_for(c).id.into()),
            None => model_name(if same_as_env {
                env.model.as_deref()
            } else {
                None
            }),
        };
        let mut items = vec![
            ("model", model.clone()),
            ("state", JValue::Str("active".into())),
            ("source", source),
        ];
        if chosen.is_some() {
            items.push(("modelSource", JValue::Str("admin".into())));
        }
        (model, "active", JValue::obj(items))
    };
    let own_url = trimmed(&env.sensitivity_url);
    let own = |url: &str| -> JValue {
        if configuration(url, false).is_none() {
            JValue::obj([
                ("model", JValue::Null),
                ("state", JValue::Str("off".into())),
                ("shared", JValue::Bool(false)),
            ])
        } else {
            JValue::obj([
                ("model", model_name(env.sensitivity_model.as_deref())),
                ("state", JValue::Str("active".into())),
                ("shared", JValue::Bool(false)),
            ])
        }
    };
    let sensitivity = if let Some(machine) = sensitivity_machine {
        own(machine)
    } else if own_url.is_empty() {
        JValue::obj([
            ("model", decision_model),
            ("state", JValue::Str(decision_state.into())),
            ("shared", JValue::Bool(true)),
        ])
    } else {
        own(own_url)
    };
    JValue::obj([
        ("decision", with_legacy(decision)),
        ("sensitivity", with_legacy(sensitivity)),
    ])
}

/// core describeDecision `withLegacy`: phase 1 of the rename, the old id beside the profile id for
/// one release (appended, as Node's `{...row, legacyModel}`).
fn with_legacy(row: JValue) -> JValue {
    let legacy = row.get("model").as_str().and_then(legacy_id_of);
    match (legacy, row) {
        (Some(old), JValue::Obj(mut items)) => {
            items.push(("legacyModel".into(), JValue::Str(old.into())));
            JValue::Obj(items)
        }
        (_, row) => row,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn profile_lookup_is_trimmed_and_case_folded() {
        assert_eq!(profile_for(" TypeSafe ").id, "typesafe");
        assert_eq!(profile_for("").id, "system-one");
        assert_eq!(profile_for("other").id, "system-one");
    }

    #[test]
    fn old_saved_ids_read_as_their_profile_and_new_ids_are_kept() {
        assert_eq!(profile_for(" Kev-0.8B ").id, "typesafe");
        assert_eq!(profile_for("LAYA").id, "system-one");
        assert_eq!(normalize_profile_id("laya"), Some("system-one"));
        assert_eq!(normalize_profile_id("system-one"), Some("system-one"));
        assert_eq!(normalize_profile_id("gpt"), None);
        assert_eq!(legacy_id_of("typesafe"), Some("kev-0.8b"));
        assert_eq!(legacy_id_of("other"), None);
    }

    #[test]
    fn the_served_model_comes_from_the_new_name_then_the_old() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_string())
            }
        };
        let both = env(&[
            ("NOEVIA_DECISION_SERVED_MODEL", " syn/new "),
            ("COWORK_DECISION_SERVED_MODEL", "syn/old"),
        ]);
        assert_eq!(
            served_model_for(&both, Some("typesafe")).as_deref(),
            Some("syn/new")
        );
        let old = env(&[("COWORK_DECISION_SERVED_MODEL", "syn/old")]);
        assert_eq!(served_model_for(&old, None).as_deref(), Some("syn/old"));
        let none = env(&[]);
        assert_eq!(served_model_for(&none, Some("typesafe")), None);
        assert_eq!(
            served_model_for(&none, Some(" KEV-0.8b ")).as_deref(),
            Some(LEGACY_TYPESAFE_SERVED_MODEL)
        );
        // Review of #3525 (B1): after a save to `typesafe` the deployment's old id keeps it.
        let deployed_old = env(&[("COWORK_DECISION_MODEL", "kev-0.8b")]);
        assert_eq!(
            served_model_for(&deployed_old, Some("typesafe")).as_deref(),
            Some(LEGACY_TYPESAFE_SERVED_MODEL)
        );
    }

    #[test]
    fn debug_never_prints_a_key() {
        let b = backend_for(
            "http://10.0.0.5:8040",
            Some("typesafe"),
            Some("synthetic-key-1"),
            None,
            true,
        )
        .unwrap();
        assert_eq!(b.health_headers().len(), 1);
        assert!(!format!("{b:?}").contains("synthetic-key-1"));
        let e = DecisionEnv {
            api_key: Some("synthetic-key-1".into()),
            ..Default::default()
        };
        assert!(!format!("{e:?}").contains("synthetic-key-1"));
    }
}
