//! Track R11: the front answers for itself what core used to say on `POST /internal/code/engine`
//! for one Code start (crates/engine-facts, recorded from core). This is the only source now (area
//! cw): `NOEVIA_RUST_ENGINE_FACTS` is no longer read ([`SWITCH`] is kept as the retired key's name
//! for the release kit). Two inputs are still core's, read from its answer on the same bridge,
//! asked only when the Code role is on this machine (core unreachable is the same 503 as before):
//! the tune state (`paused`, core's `modelManager.tuningActive()`: the maintenance hold,
//! calibration and auto-tune) until the model engine's track publishes it in the front, and, when
//! the account's roles name neither a Code nor a Smart model, the last loaded model (core's
//! `lastLoadedModel()`, which core also adopts on its own installed reads, so the front's copy can
//! lag it) until the chat path is the front's.
//!
//! What the front reads for its answer: the deployment's default provider row from the environment
//! (it always leads the provider view, so no provider file is read), the account's
//! `auto-roles.json`, the no-model-selected default the front keeps (model_maint `last_loaded`, which
//! the front adopts on its own installed reads while core also adopts on its own: a known source
//! of shadow differences when no Code or Smart role is set; `rust` takes core's), the inference machines registry
//! (`chatTarget` for Code, then Smart), the features codePipeline and plannerReview, and the
//! project's stored record (its chats for the shared context).
use crate::{auto_roles_routes, inference_machines as registry, machine_service, App};
use engine_facts::code::{self, Answer, CodeEnv, Deployment, Inputs};
use engine_facts::provider;
use js_json::{wtf16, JValue};
use std::sync::Arc;

/// The success marker header (name, value).
pub const MARKER: (&str, &str) = ("x-noevia-native", "engine-facts");

/// Adds the marker to a start's success answer when the front's own facts produced it.
pub fn mark(mut response: axum::response::Response, native: bool) -> axum::response::Response {
    if native {
        response.headers_mut().insert(
            axum::http::HeaderName::from_static(MARKER.0),
            axum::http::HeaderValue::from_static(MARKER.1),
        );
    }
    response
}

/// The retired switch's name (any value, or none, is the front's own answer).
pub const SWITCH: &str = "NOEVIA_RUST_ENGINE_FACTS";

/// What the front's answer reads of the environment (read once, as core reads it at its start).
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub deployment: Option<Deployment>,
    pub env: CodeEnv,
}

impl Settings {
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Settings {
        Settings {
            deployment: Some(Deployment::from_lookup(get)),
            env: CodeEnv::from_lookup(get),
        }
    }

    /// The default provider's key, for the Planner's leak guard (Node's Planner gives it the default
    /// provider's key). The `role` fact holds the key back when that provider counts as external,
    /// so the guard never reads it from there (sbstndalton/noevia#2631). `None` without a key.
    pub fn guard_key(&self) -> Option<String> {
        self.deployment
            .as_ref()?
            .provider()
            .get("apiKey")
            .as_str()
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
    }
}

/// core's native machines client: a target is `null` or an object whose machine id, address and
/// model are text and whose port is an integer; anything else (and a registry that cannot be read)
/// is core's `machinesUnavailable`.
fn checked(target: serde_json::Value) -> Result<JValue, ()> {
    if target.is_null() {
        return Ok(JValue::Null);
    }
    let text = |at: &str| target.pointer(at).is_some_and(serde_json::Value::is_string);
    let ok = text("/machine/id")
        && text("/baseUrl")
        && text("/model")
        && target.get("port").is_some_and(|p| {
            p.is_i64() || p.is_u64() || p.as_f64().is_some_and(|p| p.fract() == 0.0)
        });
    if !ok {
        return Err(());
    }
    wtf16::parse(&target.to_string()).map_err(|_| ())
}

/// The account's roles file, `null` when it does not read (core's `readJson(file, null)`), with a
/// gone Code or Smart model replaced by the served chat model a chat turn would use (#3505).
async fn roles(app: &Arc<App>, user: &str) -> JValue {
    let Some(data_dir) = app.config.data_dir.clone() else {
        return JValue::Null;
    };
    let user = user.to_string();
    let saved = tokio::task::spawn_blocking(move || {
        server_projects::store::user_dir(&data_dir, &user)
            .map(|dir| auto_roles_routes::read_effective_roles(&dir))
            .unwrap_or(JValue::Null)
    })
    .await
    .unwrap_or(JValue::Null);
    served_roles(app, saved).await
}

/// #3505: the roles file's Code or Smart model, as the Code engine's target is computed from them
/// (`code || smart || lastLoaded`), must be one the local engine serves: a gone one is replaced the
/// same way the Automatic chat does it (chat_prepare::roles::fall_back_stale_roles, with the served
/// catalogue), so a gone model never reaches the Code pipeline. The roles file is not touched. The
/// saved roles stand when neither role is set (nothing to replace, and the engine is not asked),
/// when the engine's catalogue is not known, or when no served chat model can stand in.
async fn served_roles(app: &Arc<App>, saved: JValue) -> JValue {
    if !saved.get("code").truthy() && !saved.get("smart").truthy() {
        return saved;
    }
    let Some(catalogue) = crate::chat_prepare_native::served_catalogue_and_loaded(app).await else {
        return saved;
    };
    match crate::chat_prepare_native::substitute_gone_roles(app, &saved, &catalogue.as_jvalue())
        .await
    {
        Ok(crate::chat_prepare_native::Substitution::Roles { roles, .. }) => roles,
        _ => saved,
    }
}

/// `codeTargetFrom(chatMachines, autoRoles)` for `user` now: the Code role's machine target, else the
/// Smart role's when the roles name no Code model; `None` for this machine or a registry that does
/// not read (the relay then refuses). Used by the Code engine relay (code_relay.rs).
pub async fn machine_target(app: &Arc<App>, user: &str) -> Option<JValue> {
    let machines = machine_service::read(app).await.ok()?;
    let roles = roles(app, user).await;
    code::code_target(|r| checked(registry::target(&machines, r)), || Some(roles))
        .ok()
        .filter(JValue::truthy)
}

/// What the front's answer was built from, besides the project and the tune state.
struct Read {
    machines: Option<serde_json::Value>,
    roles: JValue,
    last_loaded: JValue,
    role_wanted: bool,
}

/// `None`: the stored settings could not be read in time (task_routes.rs `bounded_read`), a 503.
async fn read(app: &Arc<App>, user: &str) -> Option<Read> {
    use server_features::Feature;
    let role_wanted = {
        let app = Arc::clone(app);
        crate::task_routes::bounded_read(move || {
            crate::code_routes::feature(&app, Feature::CodePipeline)
                || crate::code_routes::feature(&app, Feature::PlannerReview)
        })
        .await?
    };
    Some(Read {
        machines: machine_service::read(app).await.ok(),
        roles: roles(app, user).await,
        last_loaded: app
            .config
            .maint
            .last_loaded()
            .map_or(JValue::Null, JValue::Str),
        role_wanted,
    })
}

impl Read {
    fn target(&self, role: &str) -> Result<JValue, ()> {
        checked(registry::target(self.machines.as_ref().ok_or(())?, role))
    }

    /// Whether the Code role is on another machine (`Err`: the registry cannot say).
    fn remote(&self) -> Result<bool, ()> {
        code::code_target(|r| self.target(r), || Some(self.roles.clone())).map(|t| t.truthy())
    }

    fn answer(&self, settings: &Settings, record: &JValue, paused: JValue) -> Answer {
        let Some(deployment) = settings.deployment.as_ref() else {
            return Answer::Unavailable("unconfigured");
        };
        let row = deployment.provider();
        let inputs = Inputs {
            env: &settings.env,
            provider: &row,
            external: provider::is_external(Some(&row)),
            roles: &self.roles,
            last_loaded: &self.last_loaded,
            role_wanted: self.role_wanted,
        };
        code::answer(Some(record), &inputs, |r| self.target(r), || paused)
    }
}

/// Why the front's own answer could not be given (the start answers core's 503).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// core was asked for the tune state and the last loaded model and did not answer.
    Core,
    /// the answer itself is core's 503 (logged with core's reason).
    Unavailable,
}

/// The front's answer. `core` asks core's bridge for its whole answer, which gives the tune
/// state and (when no Code or Smart role is set) the last loaded model; it is asked only when the
/// Code role is on this machine.
pub async fn native<F, Fut>(
    app: &Arc<App>,
    user: &str,
    record: &JValue,
    core: F,
) -> Result<JValue, Failed>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<JValue>>,
{
    let settings = &app.config.code.facts;
    let mut r = read(app, user).await.ok_or(Failed::Unavailable)?;
    let paused = match r.remote() {
        Ok(false) => {
            let answer = core().await.ok_or(Failed::Core)?;
            if !r.roles.get("code").truthy() && !r.roles.get("smart").truthy() {
                let node_model = match answer.get("engine").get("model") {
                    JValue::Undefined => JValue::Null,
                    model => model.clone(),
                };
                // #3261: with NOEVIA_RUST_MODEL_FACTS=1 the front never sends firstLoaded to Node,
                // so Node's LAST_LOADED_MODEL stays null while the front's maint.last_loaded() is
                // populated. Keep the front's copy instead of letting Node's null clobber it.
                if !app.config.model_facts_native
                    || (!r.last_loaded.truthy() && node_model.truthy())
                {
                    r.last_loaded = node_model;
                }
            }
            answer.get("paused").clone()
        }
        _ => JValue::Bool(false),
    };
    match r.answer(settings, record, paused) {
        Answer::Facts(f) => Ok(f),
        Answer::NotFound => Err(Failed::Unavailable),
        Answer::Unavailable(reason) => {
            // core's own line (rust-code-executor.cjs): the reason, never an input.
            println!("[code] engine facts failed: {reason}");
            Err(Failed::Unavailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_is_added_only_for_the_front_s_own_success() {
        use axum::response::IntoResponse;
        let on = mark("{}".into_response(), true);
        assert_eq!(on.headers()[MARKER.0], MARKER.1);
        assert!(mark("{}".into_response(), false)
            .headers()
            .get(MARKER.0)
            .is_none());
    }

    #[test]
    fn a_target_must_have_core_s_shape() {
        use serde_json::json;
        assert_eq!(checked(json!(null)), Ok(JValue::Null));
        let good = json!({"role":"code","machine":{"id":"qa-m"},"port":8080,"model":"qa","baseUrl":"http://qa.invalid:8080"});
        assert!(checked(good.clone()).is_ok_and(|t| t.truthy()));
        for broken in [
            json!({"machine":{"id":"qa-m"},"port":8080,"model":null,"baseUrl":"http://qa.invalid:8080"}),
            json!({"machine":{"id":"qa-m"},"port":"8080","model":"qa","baseUrl":"http://qa.invalid:8080"}),
            json!({"machine":{"id":"qa-m"},"port":80.5,"model":"qa","baseUrl":"http://qa.invalid:8080"}),
            json!({"machine":{},"port":8080,"model":"qa","baseUrl":"http://qa.invalid:8080"}),
            json!("qa"),
        ] {
            assert_eq!(checked(broken), Err(()));
        }
    }
}
