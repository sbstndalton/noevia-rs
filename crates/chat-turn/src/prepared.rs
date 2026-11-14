//! The `prepared` frame noevia-core sends when it hands a turn to the native executor
//! (`server/rust-chat-native.cjs` `preparedTurn`, v1): everything the turn needs after its
//! preparation. Read strictly: a frame of another version, or one missing a field the turn uses, is
//! refused, and the executor then has nothing to run (the front never asks for a hand-off it cannot
//! read: the version is checked before the front's switch sends a turn natively).

use js_json::JValue;

use crate::effort::Provider;
use crate::host::Skill;

pub const VERSION: f64 = 1.0;

/// The frame's `machine` fact (core chat-machines.cjs `provider(t).machine` plus the target's address and the
/// measured context the row was built with): which machine, role and model the turn was moved to, so the front
/// can check it against the machine settings as they are now and rebuild the same row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineFrame {
    pub id: String,
    pub name: String,
    pub role: String,
    pub port: u32,
    pub model: String,
    /// `t.baseUrl`: `http(s)://host:port`, without `/v1`.
    pub base_url: String,
    /// The row's `contextTokens` (the machine's /props measurement, else the floor); absent: none stated.
    pub context_tokens: Option<u32>,
    /// The row's `machine.thinkingSwitch` (`true` only).
    pub thinking_switch: bool,
    /// #1849: a Manual pick of a model the machine serves (the role's assignment may name another model).
    pub manual: bool,
}

/// `machine`: absent, or an object with text `id`, `name`, `role`, `model`, `baseUrl`, a whole `port` in
/// 1..=65535, an optional whole `contextTokens` in [2048, 2e6] and optional `true` flags; anything else refuses
/// the frame (a half-read machine fact must never run as the local engine).
fn machine_frame(v: &JValue) -> Result<Option<MachineFrame>, Unreadable> {
    let bad = |what: &str| Unreadable(format!("prepared.machine.{what} is not readable"));
    match v {
        JValue::Undefined => Ok(None),
        JValue::Obj(_) => {
            let word = |k: &str| {
                v.get(k)
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| bad(k))
            };
            let port = v.get("port").as_num().ok_or_else(|| bad("port"))?;
            if !(port.fract() == 0.0 && (1.0..=65_535.0).contains(&port)) {
                return Err(bad("port"));
            }
            let context_tokens = match v.get("contextTokens") {
                JValue::Undefined => None,
                n => {
                    let n = n.as_num().ok_or_else(|| bad("contextTokens"))?;
                    if !(n.fract() == 0.0 && (RUNTIME_LIMIT_MIN..=RUNTIME_LIMIT_MAX).contains(&n)) {
                        return Err(bad("contextTokens"));
                    }
                    // Whole and in [2048, 2e6].
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let n = n as u32;
                    Some(n)
                }
            };
            let only_true = |k: &str| match v.get(k) {
                JValue::Undefined => Ok(false),
                JValue::Bool(true) => Ok(true),
                _ => Err(bad(k)),
            };
            // Whole and in 1..=65535.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let port = port as u32;
            Ok(Some(MachineFrame {
                id: word("id")?,
                name: word("name")?,
                role: word("role")?,
                port,
                model: word("model")?,
                base_url: word("baseUrl")?,
                context_tokens,
                thinking_switch: only_true("thinkingSwitch")?,
                manual: only_true("manual")?,
            }))
        }
        _ => Err(Unreadable("prepared.machine is not an object".into())),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Title {
    pub chat_id: String,
    pub list_id: Option<String>,
    pub first_message: String,
    pub first_reply: bool,
    pub enabled: bool,
}

/// A project turn's instruction skills (#272, #546) as core settled them before the cut.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Skills {
    /// The skills the prompt carries (pinned or picked automatically), in chat.cjs `loadedSkills` order.
    pub loaded: Vec<Skill>,
    /// The turn's snapshot's enabled skills, in the project's list order: what a tool call may still load.
    pub enabled: Vec<Skill>,
    /// The skill names already taken out of the history (chat.cjs `revokedInHistory`).
    pub revoked_in_history: Vec<String>,
    /// The reply warning's other parts (chat.cjs `replyWarning`): the image warning and the coverage warning.
    pub image_warning: String,
    pub coverage_warning: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub started_at: f64,
    pub model: String,
    pub role: Option<String>,
    pub auto: bool,
    pub effort: String,
    pub thinking_off: bool,
    /// The sampling parameters, merged into every request (`...sampling.params`).
    pub sampling: JValue,
    pub provider: Provider,
    pub provider_label: String,
    pub upstream_url: String,
    pub limit_scope: String,
    pub messages: Vec<JValue>,
    pub tools: Vec<JValue>,
    pub routes: Vec<(String, String)>,
    pub writes: Vec<String>,
    pub public: Vec<String>,
    pub automatic_only_writes: Vec<String>,
    /// The offered project file edit tools (chat.cjs `projectEditTool`; absent from an older core: none,
    /// as an older core never hands off a turn that offers one).
    pub edit_tools: Vec<String>,
    /// #2446: the offered tools asked about on every call and never under a chat-wide grant (the coworker page
    /// save; `onceTools`, present only when there are any; a core that offers one hands the turn off only to a
    /// front naming the `once` capability).
    pub once_tools: Vec<String>,
    /// #769: the provenance policy is on for this turn (`provenance: true`, present only then; a core that has it
    /// on hands the turn off only to a front naming the `provenance` capability).
    pub provenance: bool,
    /// Roadmap E: what the routed list's `more_tools` widens to, on a turn whose tools routing narrowed (`widen`,
    /// present only then; a core that narrowed hands the turn off only to a front naming `more-tools`).
    pub widen: Option<Widen>,
    /// Step supervision is on (`supervise: true`, present only then; a core that has it on hands the turn off
    /// only to a front naming `supervise`).
    pub supervise: bool,
    /// The tool gate's required tool (features.toolGate, `require` mode; chat.cjs `forcedTool`): `gate: {tool}`,
    /// present only then (a core whose gate decided hands the turn off only to a front naming `tool-gate`).
    pub gate_tool: Option<String>,
    /// A `prefetch` decision's arguments (`gate.prefetch`): the read is run before the model (chat.cjs `prefetchTool`).
    pub gate_prefetch: Option<JValue>,
    /// #740: the chat frame's kind when the framing reasoner may condense the gate's prefetch (`reasoner: {kind}`,
    /// present only then; a core that has one hands the turn off only to a front naming `reasoner`).
    pub reasoner: Option<String>,
    pub route_note: String,
    pub template_gate: bool,
    /// The local model manager answers health and load; else the runtime limit is the fallback.
    pub manager_enabled: bool,
    /// The local model manager grants the model's lease.
    pub model_lease: bool,
    /// A provider row's runtime limit and its source text (chat-context.cjs `hostedLimit`: the row's stated
    /// context, else the hosted default): `runtimeLimit: {tokens, source}`, present only on a turn without the
    /// local model manager (chat.cjs passes `manager: null` for every row but the default). Absent: the local
    /// fallback, as before. Core sends it only to a front naming the `providers` capability.
    pub runtime_limit: Option<(u64, String)>,
    /// #1840: the Inference machine the turn runs on (`machine: {...}`, present only on a turn whose provider is
    /// that machine's row, `machine:<id>`; a core that moved the turn there hands it off only to a front naming
    /// the `machines` capability). Absent on every other turn.
    pub machine: Option<MachineFrame>,
    pub chat_id: Option<String>,
    pub context_id: Option<String>,
    pub chat_key: Option<String>,
    pub grant_scope: String,
    pub grant_holder: JValue,
    pub recent_writes: Vec<String>,
    pub title: Title,
    pub message: String,
    pub space_id: Option<String>,
    pub project_id: Option<String>,
    pub decline_ends_reply: bool,
    pub record: bool,
    pub stream_idle_ms: f64,
    /// The turn only compacts the chat's context (the Compact action): the fit is forced, then `done`.
    pub compact_only: bool,
    /// #1793: the reply's sources and the injected files the close may add to them (absent: none).
    pub sources: crate::sources::Sources,
    /// The project's instruction skills; `None` without a project (and from an older core, which hands off no
    /// turn whose project has skills).
    pub skills: Option<Skills>,
}

/// The project's whole tool selection, as chat.cjs resolves it when the model calls `more_tools`.
#[derive(Debug, Clone, PartialEq)]
pub struct Widen {
    pub tools: Vec<JValue>,
    pub routes: Vec<(String, String)>,
    pub writes: Vec<String>,
    pub public: Vec<String>,
    pub edit_tools: Vec<String>,
    pub once_tools: Vec<String>,
    /// The policy reads core's resolution made (chat.cjs `blocked`), in order: (name, write, blocked).
    pub asked: Vec<(String, bool, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable(pub String);

fn need<'a>(v: &'a JValue, key: &str) -> Result<&'a JValue, Unreadable> {
    match v.get(key) {
        JValue::Undefined => Err(Unreadable(format!("prepared.{key} is missing"))),
        found => Ok(found),
    }
}

fn text(v: &JValue, key: &str) -> Result<String, Unreadable> {
    need(v, key)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Unreadable(format!("prepared.{key} is not text")))
}

fn opt_text(v: &JValue, key: &str) -> Option<String> {
    v.get(key).as_str().map(str::to_string)
}

/// Text or absent (`null`/missing); anything else refuses the frame. A chat id Node would carry as a
/// number makes its permission checks throw, which the native gate cannot reproduce.
fn id_text(v: &JValue, key: &str) -> Result<Option<String>, Unreadable> {
    match v.get(key) {
        JValue::Undefined | JValue::Null => Ok(None),
        JValue::Str(s) => Ok(Some(s.clone())),
        _ => Err(Unreadable(format!("prepared.{key} is not text"))),
    }
}

fn list(v: &JValue, key: &str) -> Result<Vec<JValue>, Unreadable> {
    match need(v, key)? {
        JValue::Arr(items) => Ok(items.clone()),
        _ => Err(Unreadable(format!("prepared.{key} is not a list"))),
    }
}

fn names(v: &JValue, key: &str) -> Result<Vec<String>, Unreadable> {
    list(v, key)?
        .iter()
        .map(|n| {
            n.as_str()
                .map(str::to_string)
                .ok_or_else(|| Unreadable(format!("prepared.{key} holds a non-name")))
        })
        .collect()
}

fn skill_list(v: &JValue, key: &str) -> Result<Vec<Skill>, Unreadable> {
    list(v, key)?
        .iter()
        .map(|k| match (k.get("file"), k.get("hash"), k.get("name")) {
            (JValue::Str(file), JValue::Str(hash), JValue::Str(name)) => Ok(Skill {
                file: file.clone(),
                hash: hash.clone(),
                name: name.clone(),
            }),
            _ => Err(Unreadable(format!(
                "prepared.skills.{key} holds a bad skill"
            ))),
        })
        .collect()
}

fn skills(v: &JValue) -> Result<Option<Skills>, Unreadable> {
    match v {
        JValue::Undefined | JValue::Null => Ok(None),
        JValue::Obj(_) => Ok(Some(Skills {
            loaded: skill_list(v, "loaded")?,
            enabled: skill_list(v, "enabled")?,
            revoked_in_history: names(v, "revokedInHistory")?,
            image_warning: opt_text(v, "imageWarning").unwrap_or_default(),
            coverage_warning: opt_text(v, "coverageWarning").unwrap_or_default(),
        })),
        _ => Err(Unreadable("prepared.skills is not an object".into())),
    }
}

/// The smallest and largest context a provider row may state (providers.cjs `CONTEXT_TOKENS_MIN`/`_MAX`).
const RUNTIME_LIMIT_MIN: f64 = 2_048.0;
const RUNTIME_LIMIT_MAX: f64 = 2_000_000.0;

/// `runtimeLimit`: absent, or `{tokens, source}` with a whole number of tokens in [2048, 2e6] and a text
/// source; anything else refuses the frame (never read as the fallback). It never comes with the manager on.
fn runtime_limit(v: &JValue, manager_enabled: bool) -> Result<Option<(u64, String)>, Unreadable> {
    let bad = || Unreadable("prepared.runtimeLimit is not a limit".into());
    match v {
        JValue::Undefined => Ok(None),
        JValue::Obj(_) => {
            if manager_enabled {
                return Err(Unreadable(
                    "prepared.runtimeLimit comes with managerEnabled".into(),
                ));
            }
            let n = v.get("tokens").as_num().ok_or_else(bad)?;
            if !(n.is_finite()
                && n.fract() == 0.0
                && (RUNTIME_LIMIT_MIN..=RUNTIME_LIMIT_MAX).contains(&n))
            {
                return Err(bad());
            }
            let source = v.get("source").as_str().ok_or_else(bad)?;
            // Whole and in [2048, 2e6]: exact as an integer.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let tokens = n as u64;
            Ok(Some((tokens, source.to_string())))
        }
        _ => Err(bad()),
    }
}

fn flag(v: &JValue, key: &str) -> bool {
    v.get(key) == &JValue::Bool(true)
}

/// `[[tool, server]]`: the MCP routes of a tool list.
fn route_pairs(v: &JValue, key: &str) -> Result<Vec<(String, String)>, Unreadable> {
    list(v, key)?
        .iter()
        .map(|r| match r {
            JValue::Arr(pair) => match (
                pair.first().and_then(JValue::as_str),
                pair.get(1).and_then(JValue::as_str),
                pair.len(),
            ) {
                (Some(a), Some(b), 2) => Ok((a.to_string(), b.to_string())),
                _ => Err(Unreadable(format!("prepared.{key} holds a bad pair"))),
            },
            _ => Err(Unreadable(format!("prepared.{key} holds a bad pair"))),
        })
        .collect()
}

fn widen(v: &JValue) -> Result<Option<Widen>, Unreadable> {
    match v {
        JValue::Undefined => Ok(None),
        JValue::Obj(_) => Ok(Some(Widen {
            tools: list(v, "tools")?,
            routes: route_pairs(v, "routes")?,
            writes: names(v, "writes")?,
            public: names(v, "public")?,
            edit_tools: names(v, "editTools")?,
            once_tools: names(v, "onceTools")?,
            asked: list(v, "asked")?
                .iter()
                .map(|a| match a {
                    JValue::Arr(t) => match t.as_slice() {
                        [JValue::Str(n), JValue::Bool(w), JValue::Bool(b)] => {
                            Ok((n.clone(), *w, *b))
                        }
                        _ => Err(Unreadable("prepared.widen.asked holds a bad read".into())),
                    },
                    _ => Err(Unreadable("prepared.widen.asked holds a bad read".into())),
                })
                .collect::<Result<_, _>>()?,
        })),
        _ => Err(Unreadable("prepared.widen is not an object".into())),
    }
}

impl Prepared {
    /// Reads a `prepared` frame (the parsed `data:` object).
    pub fn read(frame: &JValue) -> Result<Prepared, Unreadable> {
        if frame.get("type").as_str() != Some("prepared")
            || frame.get("v").as_num() != Some(VERSION)
        {
            return Err(Unreadable("not a prepared frame of version 1".into()));
        }
        let provider = need(frame, "provider")?;
        let chat = need(frame, "chat")?;
        let turn = need(frame, "turn")?;
        let title = need(chat, "title")?;
        let routes = route_pairs(frame, "routes")?;
        let prepared = Prepared {
            started_at: need(frame, "startedAt")?
                .as_num()
                .ok_or_else(|| Unreadable("prepared.startedAt is not a number".into()))?,
            model: text(frame, "model")?,
            role: opt_text(frame, "role"),
            auto: flag(frame, "auto"),
            effort: text(frame, "effort")?,
            thinking_off: flag(frame, "thinkingOff"),
            sampling: match frame.get("sampling") {
                o @ JValue::Obj(_) => o.clone(),
                _ => JValue::Obj(Vec::new()),
            },
            provider: Provider {
                id: text(provider, "id")?,
                local_engine: flag(provider, "localEngine"),
                capabilities: match provider.get("capabilities") {
                    JValue::Null => JValue::Undefined,
                    c => c.clone(),
                },
            },
            provider_label: text(provider, "label")?,
            upstream_url: text(frame, "upstreamUrl")?,
            limit_scope: text(frame, "limitScope")?,
            messages: list(frame, "messages")?,
            tools: list(frame, "tools")?,
            routes,
            writes: names(frame, "writes")?,
            public: names(frame, "public")?,
            automatic_only_writes: names(frame, "automaticOnlyWrites")?,
            edit_tools: match frame.get("editTools") {
                JValue::Undefined => Vec::new(),
                _ => names(frame, "editTools")?,
            },
            once_tools: match frame.get("onceTools") {
                JValue::Undefined => Vec::new(),
                _ => names(frame, "onceTools")?,
            },
            route_note: opt_text(frame, "routeNote").unwrap_or_default(),
            // Present only as `true`; any other value refuses the frame (never read as off).
            provenance: match frame.get("provenance") {
                JValue::Undefined => false,
                JValue::Bool(true) => true,
                _ => return Err(Unreadable("prepared.provenance is not true".into())),
            },
            widen: widen(frame.get("widen"))?,
            gate_prefetch: match frame.get("gate").get("prefetch") {
                JValue::Undefined => None,
                a @ JValue::Obj(_) => Some(a.clone()),
                _ => return Err(Unreadable("prepared.gate.prefetch is not an object".into())),
            },
            gate_tool: match frame.get("gate") {
                JValue::Undefined => None,
                g @ JValue::Obj(_) => Some(text(g, "tool")?),
                _ => return Err(Unreadable("prepared.gate is not an object".into())),
            },
            reasoner: match frame.get("reasoner") {
                JValue::Undefined => None,
                r @ JValue::Obj(_) => Some(text(r, "kind")?),
                _ => return Err(Unreadable("prepared.reasoner is not an object".into())),
            },
            supervise: match frame.get("supervise") {
                JValue::Undefined => false,
                JValue::Bool(true) => true,
                _ => return Err(Unreadable("prepared.supervise is not true".into())),
            },
            template_gate: flag(frame, "templateGate"),
            manager_enabled: flag(frame, "managerEnabled"),
            model_lease: flag(frame, "modelLease"),
            runtime_limit: runtime_limit(frame.get("runtimeLimit"), flag(frame, "managerEnabled"))?,
            machine: machine_frame(frame.get("machine"))?,
            chat_id: id_text(chat, "id")?,
            context_id: id_text(chat, "contextId")?,
            chat_key: id_text(chat, "key")?,
            grant_scope: text(chat, "grantScope")?,
            grant_holder: need(chat, "grantHolder")?.clone(),
            recent_writes: names(chat, "recentWrites")?,
            title: Title {
                chat_id: text(title, "chatId")?,
                list_id: opt_text(title, "listId"),
                first_message: text(title, "firstMessage")?,
                first_reply: flag(title, "firstReply"),
                enabled: flag(title, "enabled"),
            },
            message: text(turn, "message")?,
            space_id: opt_text(turn, "spaceId"),
            project_id: opt_text(turn, "projectId"),
            decline_ends_reply: flag(turn, "declineEndsReply"),
            record: flag(turn, "record"),
            stream_idle_ms: need(turn, "streamIdleMs")?.as_num().unwrap_or(0.0),
            compact_only: flag(turn, "compactOnly"),
            sources: match turn.get("sources") {
                JValue::Undefined | JValue::Null => crate::sources::Sources::default(),
                v => crate::sources::Sources::read(v)
                    .ok_or_else(|| Unreadable("prepared.turn.sources is not readable".into()))?,
            },
            skills: skills(frame.get("skills"))?,
        };
        // chat.cjs never forces or prefetches a write (`forcedTool` is an offered read): a frame naming one, or the
        // once-only page save, is refused rather than run without its card (R15 review).
        if let Some(tool) = &prepared.gate_tool {
            if prepared.writes.contains(tool) || prepared.once_tools.contains(tool) {
                return Err(Unreadable("prepared.gate.tool is a write".into()));
            }
        }
        Ok(prepared)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn frame(extra: &str, manager: bool) -> JValue {
        js_json::parse(&format!(
            r#"{{"type":"prepared","v":1,"startedAt":1,"model":"qa-model","effort":"default",
"provider":{{"id":"qa-provider","label":"QA","localEngine":false,"capabilities":null}},
"upstreamUrl":"https://qa.example/v1/chat/completions","limitScope":"qa","messages":[],"tools":[],"routes":[],
"writes":[],"public":[],"automaticOnlyWrites":[],"managerEnabled":{manager},"modelLease":false,
"chat":{{"id":"qa-chat","grantScope":"chat","grantHolder":null,"recentWrites":[],
"title":{{"chatId":"qa-chat","firstMessage":"QA","enabled":false}}}},
"turn":{{"message":"QA","streamIdleMs":0}}{extra}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn the_runtime_limit_is_a_hosted_limit_or_absent() {
        assert_eq!(
            Prepared::read(&frame("", false)).unwrap().runtime_limit,
            None
        );
        for (tokens, source) in [
            (2048, "Provider setting"),
            (32_768, "Default for hosted providers"),
            (2_000_000, "x"),
        ] {
            let f = frame(
                &format!(r#","runtimeLimit":{{"tokens":{tokens},"source":"{source}"}}"#),
                false,
            );
            assert_eq!(
                Prepared::read(&f).unwrap().runtime_limit,
                Some((tokens, source.to_string()))
            );
        }
        for bad in [
            r#"null"#,
            r#"32768"#,
            r#"{"tokens":2047,"source":"x"}"#,
            r#"{"tokens":2000001,"source":"x"}"#,
            r#"{"tokens":4096.5,"source":"x"}"#,
            r#"{"tokens":"4096","source":"x"}"#,
            r#"{"tokens":4096}"#,
            r#"{"tokens":4096,"source":1}"#,
        ] {
            let f = frame(&format!(r#","runtimeLimit":{bad}"#), false);
            assert!(Prepared::read(&f).is_err(), "{bad}");
        }
        // The hosted limit is the no-manager branch only: with the manager on, the frame is refused.
        let f = frame(r#","runtimeLimit":{"tokens":4096,"source":"x"}"#, true);
        assert!(Prepared::read(&f).is_err());
        assert_eq!(
            Prepared::read(&frame("", true)).unwrap().runtime_limit,
            None
        );
    }

    #[test]
    fn the_machine_fact_is_whole_or_refuses_the_frame() {
        assert_eq!(Prepared::read(&frame("", false)).unwrap().machine, None);
        let full = r#","machine":{"id":"qa-m1","name":"QA box","role":"smart","port":8080,"model":"qa-model","baseUrl":"http://10.0.0.7:8080","contextTokens":32768,"thinkingSwitch":true,"manual":true}"#;
        assert_eq!(
            Prepared::read(&frame(full, false)).unwrap().machine,
            Some(MachineFrame {
                id: "qa-m1".into(),
                name: "QA box".into(),
                role: "smart".into(),
                port: 8080,
                model: "qa-model".into(),
                base_url: "http://10.0.0.7:8080".into(),
                context_tokens: Some(32_768),
                thinking_switch: true,
                manual: true,
            })
        );
        let bare = r#","machine":{"id":"qa-m1","name":"QA box","role":"fast","port":1,"model":"qa-model","baseUrl":"http://qa-box.lan:1"}"#;
        let m = Prepared::read(&frame(bare, false))
            .unwrap()
            .machine
            .unwrap();
        assert_eq!(
            (m.port, m.context_tokens, m.thinking_switch, m.manual),
            (1, None, false, false)
        );
        for bad in [
            r#"null"#,
            r#"true"#,
            r#"{"name":"QA box","role":"fast","port":1,"model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"","name":"QA box","role":"fast","port":1,"model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":0,"model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":65536,"model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80.5,"model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":"80","model":"qa-model","baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"baseUrl":"http://x:1"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"model":"qa-model"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"model":"qa-model","baseUrl":"http://x:1","contextTokens":2047}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"model":"qa-model","baseUrl":"http://x:1","contextTokens":"8192"}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"model":"qa-model","baseUrl":"http://x:1","thinkingSwitch":false}"#,
            r#"{"id":"m","name":"QA box","role":"fast","port":80,"model":"qa-model","baseUrl":"http://x:1","manual":1}"#,
        ] {
            let f = frame(&format!(r#","machine":{bad}"#), false);
            assert!(Prepared::read(&f).is_err(), "{bad}");
        }
    }
}
