//! The native turn's [`Host`] for a turn moved to one of the owner's Inference machines (#1840, #1849, #1854;
//! council p16-1, the p13-3/p11-1 CONTINUE 2): it wraps the front's own host and changes only what chat.cjs does
//! differently once `provider` is a machine's row (`chatMachines.provider(t)`, `machine:<id>`), so the turn loop in
//! `chat_turn::native` runs unchanged.
//!
//! What it changes, each as Node does it (chat.cjs, lines as of the oracle core):
//! - every engine request (each round, its retries, the fallback, the context summary and the title) goes to the
//!   machine's address only (`${t.baseUrl}/v1/chat/completions`, ~1412), with the keyless row's headers
//!   (`providerHeaders` of `apiKey: ''`: Content-Type alone) and never the local engine's lease headers;
//!   the front's client for the turn is the on-this-network one (`chatMachines.fetch`: the address checked at
//!   connect time, no proxy, `redirect: 'error'`);
//! - a request that fails before any answer ends the turn with the machine's own event, `{type: 'error', code:
//!   'machineUnreachable', text: chatMachines.connectError(machineTarget, err)}` (~2196), not the provider text; a
//!   redirect answer is that failure too ("it answered with a redirect, which is never followed");
//! - no lease and no local model manager (`provider.id !== DEFAULT_PROVIDER_ID`); no draft evidence;
//! - the template tools gate is the machine's (`templateSource = chatMachines.propsSource(machineTarget)`,
//!   `templateScope = provider.id`, ~2083), and so is the #1015 mark (`markUnsupported(model, templateScope)`);
//! - the prefill sample is recorded in the machine's scope (`recordSample(model, prompt, ms, provider.id)`, ~2053);
//! - the stream keeps the local idle limit (`provider.id === DEFAULT_PROVIDER_ID || provider.machine ?
//!   streamIdleMs : 0`, ~2170), unlike a provider row's;
//! - the title does not wait for the local engine (`provider.machine || !engineBusy()`, ~2804).
//!
//! What it adds, fail closed (a named difference: Node keeps the target it captured at the cut): before each
//! request the binding is re-checked ([`Machine::now`]: the bound role's assignment is still that machine at that
//! address) and its expiry read, and the request must name the bound address and model. A failed check sends
//! nothing and ends the turn with `${label} unreachable: <reason>`, as a provider row's does.
//!
//! What it leaves to the inner host: the client's stream, the stores, the tool bridges, usage (not
//! provider-gated), the tool gate's log, supervision and the reasoner. The turn's count on its machine (#1880,
//! `holdMachine`) is the front's, around the whole run.

use std::future::Future;
use std::sync::Mutex;

use chat_turn::host::{
    Answer, EditTarget, EngineRequest, GateRefusal, Host, Ran, Read, Scrub, Skill,
    Target as ToolTarget, ToolRun,
};
use js_json::JValue;

pub use crate::host::{EXPIRED, WRONG_ADDRESS, WRONG_MODEL};

/// The error a request ends with when the bound role is no longer on that machine at that address.
pub const MACHINE_CHANGED: &str = "the Inference machine settings changed during this reply";
/// The event code of a machine that did not answer (chat.cjs ~2196; chat-admission.cjs logs it as
/// `machine-unreachable`).
pub const UNREACHABLE_CODE: &str = "machineUnreachable";

/// The redirect statuses fetch acts on (`redirect: 'error'` rejects each).
const REDIRECTS: [u16; 5] = [301, 302, 303, 307, 308];

/// What a machine turn is bound to at the cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineBinding {
    /// The machine's id (`t.machine.id`; the row is `machine:<id>`).
    pub machine_id: String,
    /// The chat role whose assignment put the turn there (`t.role`).
    pub role: String,
    /// `t.baseUrl`: `http(s)://host:port`.
    pub base_url: String,
    /// The one address every request must name: [`chat_url`] of `base_url`.
    pub url: String,
    /// The model as the machine serves it (`t.model`; the body's `model`).
    pub model: String,
    /// Not at or after this time (ms since the epoch; NaN never passes).
    pub expires_ms: f64,
}

/// chat.cjs's upstream address for a row (`${baseUrl.replace(/\/+$/, '').replace(/\/v1$/, '')}/v1/chat/completions`,
/// ~1412) of the machine row, whose `baseUrl` is `${t.baseUrl}/v1`.
pub fn chat_url(base_url: &str) -> String {
    let row = format!("{base_url}/v1");
    let trimmed = row.trim_end_matches('/');
    let trimmed = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    format!("{trimmed}/v1/chat/completions")
}

/// The bound role's assignment as the machine settings say now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assigned {
    pub machine_id: String,
    pub base_url: String,
}

/// Why a request to the machine failed before any answer (core `connectError`'s cases).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// `EPUBLICADDR`: the on-this-network rule refused the address.
    NotOnThisNetwork,
    /// The machine answered with a redirect.
    Redirect,
    /// `TimeoutError`: a request deadline passed.
    Timeout,
    /// Anything else (refused, reset, unknown name): no detail.
    Other,
}

/// What the host reads and asks of the front for a machine turn. Implemented by the front over its machine
/// settings, its on-this-network client and its machine-scoped tools gate; the tests implement it from a script.
pub trait Machine: Sync {
    /// The bound role's assignment as of now (`None`: moved back to this machine, removed, or unreadable).
    fn now(&self, binding: &MachineBinding) -> Option<Assigned>;
    /// Why the inner host's request failed, read from its error text (the front's machine client writes it).
    fn why(&self, error: &str) -> Why;
    /// core `connectError(t, err)` for the bound target.
    fn connect_error(&self, why: Why) -> String;
    /// `templateToolsGate.allowsTools(chatMachines.propsSource(t), model, signal, 'machine:<id>')`: unknown is yes.
    fn template_allows_tools(&self, model: &str) -> impl Future<Output = bool> + Send;
    /// `templateToolsGate.markUnsupported(model, 'machine:<id>')`.
    fn mark_tools_unsupported(&self, model: &str);
    /// `prefill.recordSample(model, prompt, ms, 'machine:<id>')`.
    fn prefill_sample(&self, model: &str, prompt: f64, first_token_ms: f64);
}

/// The native turn's host for a turn on an Inference machine. `H` is the front's host, built with the
/// on-this-network client (no proxy, no redirect followed: a 3xx comes back here as an answer and is refused).
pub struct MachineHost<'a, H, M> {
    inner: &'a H,
    machine: &'a M,
    binding: MachineBinding,
    /// The last machine failure text [`Host::request`] returned, so [`Host::unreachable`] answers it with the
    /// machine's event (any other error keeps the provider text).
    failed: Mutex<Option<String>>,
}

/// Why a binding cannot be wrapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotBound {
    /// The address is not the binding's base address's chat address.
    Address,
    /// A binding without a machine, role or model.
    Empty,
}

impl<'a, H: Host, M: Machine> MachineHost<'a, H, M> {
    /// The wrapper for `binding` (made by the front at the cut from the frame's machine fact, checked against the
    /// machine settings).
    pub fn new(inner: &'a H, machine: &'a M, binding: MachineBinding) -> Result<Self, NotBound> {
        if binding.machine_id.is_empty() || binding.role.is_empty() || binding.model.is_empty() {
            return Err(NotBound::Empty);
        }
        if binding.url != chat_url(&binding.base_url) {
            return Err(NotBound::Address);
        }
        Ok(MachineHost {
            inner,
            machine,
            binding,
            failed: Mutex::new(None),
        })
    }

    /// The binding.
    pub fn binding(&self) -> &MachineBinding {
        &self.binding
    }

    /// The request as it goes out, or the error it ends with before anything is sent.
    pub fn outgoing(&self, request: &EngineRequest) -> Result<EngineRequest, &'static str> {
        if self.inner.now_ms().partial_cmp(&self.binding.expires_ms)
            != Some(std::cmp::Ordering::Less)
        {
            return Err(EXPIRED);
        }
        match self.machine.now(&self.binding) {
            Some(a)
                if a.machine_id == self.binding.machine_id
                    && a.base_url == self.binding.base_url => {}
            _ => return Err(MACHINE_CHANGED),
        }
        if request.url != self.binding.url {
            return Err(WRONG_ADDRESS);
        }
        let model = js_json::wtf16::parse(&request.body)
            .ok()
            .and_then(|v| match &v {
                JValue::Obj(_) => v.get("model").as_str().map(str::to_string),
                _ => None,
            });
        if model.as_deref() != Some(self.binding.model.as_str()) {
            return Err(WRONG_MODEL);
        }
        Ok(EngineRequest {
            url: self.binding.url.clone(),
            // providerHeaders of the keyless machine row: Content-Type alone (no bearer, no lease).
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: request.body.clone(),
            stream: request.stream,
            timeout_ms: request.timeout_ms,
        })
    }

    fn machine_failure(&self, why: Why) -> String {
        let text = self.machine.connect_error(why);
        if let Ok(mut f) = self.failed.lock() {
            *f = Some(text.clone());
        }
        text
    }
}

/// The machine's error event (chat.cjs ~2196), keys in Node's order.
pub fn unreachable_event(text: &str) -> JValue {
    JValue::Obj(vec![
        ("type".to_string(), JValue::from("error")),
        ("code".to_string(), JValue::from(UNREACHABLE_CODE)),
        ("text".to_string(), JValue::from(text)),
    ])
}

impl<H: Host, M: Machine> Host for MachineHost<'_, H, M> {
    type Body = H::Body;

    fn emit(&self, event: &JValue) {
        self.inner.emit(event);
    }
    fn left(&self) -> bool {
        self.inner.left()
    }
    fn now_ms(&self) -> f64 {
        self.inner.now_ms()
    }

    /// No lease: the machine is not this server's engine (`provider.id === DEFAULT_PROVIDER_ID` gates it).
    fn lease(
        &self,
        _model: &str,
    ) -> impl Future<Output = Result<Option<Vec<(String, String)>>, GateRefusal>> + Send {
        std::future::ready(Ok(None))
    }
    fn release_lease(&self) {
        self.inner.release_lease();
    }
    /// The local model manager is not the machine's (`manager: null`): no health …
    fn health(&self) -> impl Future<Output = Option<JValue>> + Send {
        std::future::ready(None)
    }
    /// … and no load.
    fn load(&self, _model: &str) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }
    /// The machine's own template, through its /props, kept per machine (#1850).
    fn template_allows_tools(&self, model: &str) -> impl Future<Output = bool> + Send {
        self.machine.template_allows_tools(model)
    }

    async fn request(&self, request: &EngineRequest) -> Result<Answer<Self::Body>, String> {
        let outgoing = self.outgoing(request).map_err(str::to_string)?;
        let answer = match self.inner.request(&outgoing).await {
            Ok(a) => a,
            Err(e) => {
                // The client gone is not the machine's failure (the turn stops quietly, chat.cjs ~2193).
                if self.inner.left() {
                    return Err(e);
                }
                return Err(self.machine_failure(self.machine.why(&e)));
            }
        };
        if REDIRECTS.contains(&answer.status) {
            // Dropping the body cancels it.
            return Err(self.machine_failure(Why::Redirect));
        }
        Ok(answer)
    }
    /// The local idle limit applies to a machine's stream (chat.cjs ~2170).
    fn read(
        &self,
        body: &mut Self::Body,
        idle_ms: Option<u64>,
    ) -> impl Future<Output = Read> + Send {
        self.inner.read(body, idle_ms)
    }
    fn text(&self, body: Self::Body, cap: usize) -> impl Future<Output = (String, bool)> + Send {
        self.inner.text(body, cap)
    }

    fn read_state(&self, id: &str) -> JValue {
        self.inner.read_state(id)
    }
    fn save_state(&self, id: &str, state: &JValue) -> Result<(), String> {
        self.inner.save_state(id, state)
    }
    /// #1015 in the machine's scope.
    fn mark_tools_unsupported(&self, model: &str) {
        self.machine.mark_tools_unsupported(model);
    }
    /// The title does not wait for this server's engine (`provider.machine || !engineBusy()`).
    fn engine_busy(&self) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }
    fn title_auto_named(
        &self,
        list: Option<&str>,
        chat: &str,
        first_message: &str,
    ) -> impl Future<Output = bool> + Send {
        self.inner.title_auto_named(list, chat, first_message)
    }
    fn title_save(&self, list: Option<&str>, chat: &str, title: &str, first_message: &str) {
        self.inner.title_save(list, chat, title, first_message);
    }
    fn record_usage(&self, model: &str, reported: &JValue) {
        self.inner.record_usage(model, reported);
    }
    fn user_id(&self) -> String {
        self.inner.user_id()
    }
    fn uuid(&self) -> String {
        self.inner.uuid()
    }
    fn tool_policy(&self, name: &str, write: bool) -> String {
        self.inner.tool_policy(name, write)
    }
    fn write_target(
        &self,
        name: &str,
        args: &str,
        chat_key: Option<&str>,
    ) -> impl Future<Output = ToolTarget> + Send {
        self.inner.write_target(name, args, chat_key)
    }
    fn edit_target(
        &self,
        project_id: Option<&str>,
        name: &str,
        args: &str,
    ) -> impl Future<Output = EditTarget> + Send {
        self.inner.edit_target(project_id, name, args)
    }
    fn permission_binding(
        &self,
        chat_id: Option<&str>,
        scope: &str,
        holder: &JValue,
    ) -> impl Future<Output = Result<JValue, ()>> + Send {
        self.inner.permission_binding(chat_id, scope, holder)
    }
    fn chat_wide_approved(
        &self,
        chat_id: Option<&str>,
        scope: &str,
        binding: &JValue,
        exchange_key: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        self.inner
            .chat_wide_approved(chat_id, scope, binding, exchange_key)
    }
    fn open_approval(&self, request: &JValue) -> impl Future<Output = bool> + Send {
        self.inner.open_approval(request)
    }
    fn await_approval(&self, request: &JValue) -> impl Future<Output = String> + Send {
        self.inner.await_approval(request)
    }
    fn revoke_grant(&self, chat_id: Option<&str>) -> impl Future<Output = ()> + Send {
        self.inner.revoke_grant(chat_id)
    }
    fn audit(&self, event: &str, details: &JValue) {
        self.inner.audit(event, details);
    }
    fn execute_tool(&self, run: &ToolRun) -> impl Future<Output = Ran> + Send {
        self.inner.execute_tool(run)
    }
    fn skills_revoked(
        &self,
        project_id: &str,
        loaded: &[Skill],
    ) -> impl Future<Output = Option<Vec<(String, String)>>> + Send {
        self.inner.skills_revoked(project_id, loaded)
    }
    fn skills_read(
        &self,
        project_id: &str,
        chat_id: Option<&str>,
        candidates: &[Skill],
        args: &str,
        result: &str,
    ) -> impl Future<Output = Option<Vec<Skill>>> + Send {
        self.inner
            .skills_read(project_id, chat_id, candidates, args, result)
    }
    fn skills_scrub(
        &self,
        project_id: &str,
        chat_id: Option<&str>,
        messages: &[JValue],
    ) -> impl Future<Output = Option<Scrub>> + Send {
        self.inner.skills_scrub(project_id, chat_id, messages)
    }
    /// In the machine's scope (#1854: a machine's prefill never budgets this server's engine).
    fn prefill_sample(&self, model: &str, prompt: f64, first_token_ms: f64) {
        self.machine.prefill_sample(model, prompt, first_token_ms);
    }
    /// Draft acceptance is the local model manager's evidence: not recorded for a machine.
    fn mtp_evidence(&self, _model: &str, _drafted: f64, _accepted: f64) {}
    /// A failure [`Host::request`] returned for the machine is the machine's event; any other (a failed
    /// re-check) is the provider text with the row's label.
    fn unreachable(&self, label: &str, error: &str) -> JValue {
        let machine = self
            .failed
            .lock()
            .ok()
            .and_then(|f| f.clone())
            .is_some_and(|t| t == error);
        if machine {
            unreachable_event(error)
        } else {
            self.inner.unreachable(label, error)
        }
    }
    fn gate_record(&self, event: &str, tool: &str) {
        self.inner.gate_record(event, tool);
    }
    fn supervise(
        &self,
        round: i32,
        outputs: &[JValue],
        goal: &str,
        wrote: bool,
    ) -> impl Future<Output = String> + Send {
        self.inner.supervise(round, outputs, goal, wrote)
    }
    fn condense(
        &self,
        kind: &str,
        message: &str,
        tool: &str,
        result_text: &str,
        model: &str,
    ) -> impl Future<Output = Option<(String, JValue)>> + Send {
        self.inner.condense(kind, message, tool, result_text, model)
    }
    fn reasoner_trace(
        &self,
        trace: &JValue,
        answer_chars: f64,
        answer_ms: f64,
    ) -> impl Future<Output = ()> + Send {
        self.inner.reasoner_trace(trace, answer_chars, answer_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chat_address_is_chat_cjs_upstream_url_of_the_machine_row() {
        assert_eq!(
            chat_url("http://10.0.0.7:8080"),
            "http://10.0.0.7:8080/v1/chat/completions"
        );
        assert_eq!(
            chat_url("http://qa-box.lan:1"),
            "http://qa-box.lan:1/v1/chat/completions"
        );
        // Node strips trailing slashes of the row's `${t.baseUrl}/v1` (none), then one /v1: a base address's own
        // trailing slash stays (chat_target never writes one).
        assert_eq!(
            chat_url("http://qa-box.lan:1/"),
            "http://qa-box.lan:1//v1/chat/completions"
        );
    }

    #[test]
    fn the_machine_event_is_nodes() {
        assert_eq!(
            js_json::stringify(&unreachable_event("QA text")).as_deref(),
            Some(r#"{"type":"error","code":"machineUnreachable","text":"QA text"}"#)
        );
    }
}
