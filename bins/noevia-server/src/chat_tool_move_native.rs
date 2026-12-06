//! port-20: the #1550 tool-capable move for native chat prepare (NOEVIA_RUST_CHAT_PREPARE=1).
//!
//! noevia-core `server/chat.cjs` (~1356-1410) moves an Automatic turn on Tools: Automatic whose tool
//! gate picked a tool to the first of Smart, Code and Fast whose model's chat template can take tools,
//! when the routed model's cannot (`tools-mode.cjs` `toolCapableRoute`). The verdict per model is
//! `chat-template-caps.cjs` `createToolsGate().allowsTools(modelManager, model, signal)`: the engine's
//! `/props?model=<id>&autoload=false` (`llamacpp-manager.cjs` `props`, 8 s), its `chat_template`
//! analysed by the `chat-template-caps` crate (the code dav-parse.wasm runs for core). Unknown (props
//! unreachable or not ok, no template text, an analysis that fails) means yes, cached 30 s; a known
//! verdict is cached 10 min; at most 64 models, oldest written first out; concurrent misses for one
//! model share one lookup (#1018). The move's order and outcome are `chat_prepare::reroute::ToolMove`.
//!
//! Scope: this machine's engine only (native prepare defers any turn with a role on an Inference
//! machine, so `chatMachines.localRoles(autoRoles())` is `autoRoles()`). Core's chat signal ends a
//! caller's wait as "allowed"; native has no client signal here, so a wait is bounded by the 8 s
//! request. The cache is this process's own (core's is its own too); the native executor's reactive
//! "template refused tools" mark writes it as core's `markUnsupported` does.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use chat_prepare::reroute::{Moved, ToolMove};
use chat_prepare::roles::Role;
use js_json::JValue;
use tokio::sync::OnceCell;

use crate::model_maint::router::Router;

/// `createToolsGate` defaults.
pub const TTL: Duration = Duration::from_secs(10 * 60);
pub const UNKNOWN_TTL: Duration = Duration::from_secs(30);
pub const MAX_MODELS: usize = 64;
/// `rawRequest`'s default timeout.
pub const PROPS_TIMEOUT: Duration = Duration::from_millis(8000);

/// One tools gate (core keeps one per process: `templateCaps.toolsGate`).
#[derive(Default)]
pub struct ToolsGate {
    /// Insertion order is the eviction order (a JS Map's delete + set).
    cache: Mutex<Vec<(String, bool, Instant)>>,
    inflight: Mutex<HashMap<String, Arc<OnceCell<bool>>>>,
}

impl ToolsGate {
    pub fn new() -> ToolsGate {
        ToolsGate::default()
    }

    /// `remember(model, sendTools, ttl)`.
    pub fn remember(&self, model: &str, send_tools: bool, ttl: Duration) {
        let Ok(mut c) = self.cache.lock() else {
            return;
        };
        c.retain(|(m, _, _)| m != model);
        c.push((model.to_owned(), send_tools, Instant::now() + ttl));
        while c.len() > MAX_MODELS {
            c.remove(0);
        }
    }

    /// `markUnsupported(model)`.
    pub fn mark_unsupported(&self, model: &str) {
        self.remember(model, false, TTL);
    }

    pub fn size(&self) -> usize {
        self.cache.lock().map_or(0, |c| c.len())
    }

    fn hit(&self, model: &str) -> Option<bool> {
        let c = self.cache.lock().ok()?;
        c.iter()
            .find(|(m, _, _)| m == model)
            .filter(|(_, _, until)| Instant::now() < *until)
            .map(|(_, v, _)| *v)
    }

    /// `allowsTools(modelManager, model)`: the cached verdict, else one shared `/props` lookup.
    pub async fn allows_tools(&self, router: Option<&Router>, model: &str) -> bool {
        if let Some(v) = self.hit(model) {
            return v;
        }
        let cell = match self.inflight.lock() {
            Ok(mut m) => Arc::clone(m.entry(model.to_owned()).or_default()),
            Err(_) => Arc::new(OnceCell::new()),
        };
        let v = *cell
            .get_or_init(|| async {
                let (v, ttl) = lookup(router, model).await;
                self.remember(model, v, ttl);
                v
            })
            .await;
        if let Ok(mut m) = self.inflight.lock() {
            if m.get(model).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
                m.remove(model);
            }
        }
        v
    }
}

/// The process's gate.
pub fn gate() -> &'static ToolsGate {
    static GATE: OnceLock<ToolsGate> = OnceLock::new();
    GATE.get_or_init(ToolsGate::new)
}

/// `lookup`: the verdict and how long it holds.
async fn lookup(router: Option<&Router>, model: &str) -> (bool, Duration) {
    let Some(router) = router else {
        return (true, UNKNOWN_TTL);
    };
    verdict(template(router, model).await.as_deref())
}

/// The engine's `/props` `chat_template` for `model` (`None`: not text, or no answer).
async fn template(router: &Router, model: &str) -> Option<String> {
    let q = format!(
        "/props?model={}&autoload=false",
        crate::gdrive::encode_uri_component(model)
    );
    let reply = router.get(&q, None, PROPS_TIMEOUT).await.ok();
    reply.filter(|r| r.ok).and_then(|r| r.body).and_then(|b| {
        b.get("chat_template")
            .and_then(|t| t.as_str().map(str::to_owned))
    })
}

/// noevia-rs#948: the tool-call markers of `model`'s chat template (chat-template-caps `markup`), from the same
/// `/props` as the verdict and kept as long (an unknown template: none, for [`UNKNOWN_TTL`]); at most
/// [`MAX_MODELS`], oldest written first out.
pub async fn markers(router: Option<&Router>, model: &str) -> Vec<String> {
    type Cache = Mutex<Vec<(String, Vec<String>, Instant)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Cache::default);
    let hit = cache.lock().ok().and_then(|c| {
        c.iter()
            .find(|(m, _, until)| m == model && Instant::now() < *until)
            .map(|(_, v, _)| v.clone())
    });
    if let Some(v) = hit {
        return v;
    }
    let Some(router) = router else {
        return Vec::new();
    };
    let found = template(router, model).await;
    let ttl = if found.is_some() { TTL } else { UNKNOWN_TTL };
    let v = found
        .as_deref()
        .map(chat_template_caps::markup::tool_call_markers)
        .unwrap_or_default();
    if let Ok(mut c) = cache.lock() {
        c.retain(|(m, _, _)| m != model);
        c.push((model.to_owned(), v.clone(), Instant::now() + ttl));
        while c.len() > MAX_MODELS {
            c.remove(0);
        }
    }
    v
}

/// The verdict for a `/props` `chat_template` (`None`: not text, or no answer).
pub fn verdict(template: Option<&str>) -> (bool, Duration) {
    let Some(t) = template else {
        return (true, UNKNOWN_TTL);
    };
    match chat_template_caps::analyze(t) {
        Ok(c) => (c.send_tools, TTL),
        Err(_) => (true, UNKNOWN_TTL),
    }
}

/// Why the move could not run natively (the turn goes to core).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unported(pub &'static str);

/// `toolCapableRoute({ model, routedRole, roles: autoRoles(), allowsTools })` for this machine's
/// engine. `roles` is the fresh `autoRoles()` read core makes at this point.
pub async fn route(
    gate: &ToolsGate,
    router: Option<&Router>,
    model: &str,
    routed: Role,
    roles: &JValue,
) -> Result<Moved, Unported> {
    let mv = ToolMove::new(&JValue::from(model), routed, roles);
    let mut first = None;
    for (k, c) in mv.candidates().iter().enumerate() {
        // A role saved as something other than text: core would key and query it as JS does.
        let Some(m) = c.model.as_str() else {
            return Err(Unported("tool-move-input"));
        };
        if gate.allows_tools(router, m).await {
            first = Some(k);
            break;
        }
    }
    // A `null` roles read with a refused routed model throws in core.
    mv.settle(first).map_err(|_| Unported("tool-move-roles"))
}

/// `autoRoles()` read again (chat.cjs reads it at the move).
pub async fn fresh_roles(user_dir: &Path) -> Option<JValue> {
    let ud = user_dir.to_path_buf();
    tokio::task::spawn_blocking(move || crate::auto_roles_routes::read_effective_roles(&ud))
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_follow_core() {
        assert_eq!(verdict(None), (true, UNKNOWN_TTL));
        assert_eq!(verdict(Some("")), (true, TTL));
        assert_eq!(
            verdict(Some(
                "{{ raise_exception('Conversation roles must alternate') }}"
            )),
            (false, TTL)
        );
        let big = "x".repeat(chat_template_caps::MAX_TEMPLATE_BYTES + 1);
        assert_eq!(verdict(Some(&big)), (true, UNKNOWN_TTL));
    }

    #[test]
    fn cache_is_bounded_and_marks() {
        let g = ToolsGate::new();
        for k in 0..70 {
            g.remember(&format!("qa-{k}"), true, TTL);
        }
        assert_eq!(g.size(), MAX_MODELS);
        assert_eq!(g.hit("qa-0"), None);
        g.mark_unsupported("qa-69");
        assert_eq!(g.hit("qa-69"), Some(false));
    }
}
