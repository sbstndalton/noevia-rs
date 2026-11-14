//! The front's host for the `tool-router` crate's two per-message pickers: core `index.cjs`'s
//! `chatToolRouter` (`createChatToolRouter({ enabled: features.toolRouter, boxes: allToolboxes,
//! embed: rag.embed, embedModel: rag.embeddingIdentity })`) and `chatSkillRouter` (the same switch
//! and embedding identity). One host per process, so the vector caches live as long as the process,
//! as Node's two module-level routers do.
//!
//! What the front supplies (the routers' `Ports`):
//! - `enabled`: `features.toolRouter`, read per call as features.cjs reads it
//!   ([`crate::code_routes::feature`]);
//! - `boxes`: core `allToolboxes()`, which is this front's MCP catalogue
//!   ([`crate::mcp_discovery::read`]: the chat process's built-in boxes, then the discovered boxes
//!   this deployment offers), mapped by [`boxes_from_catalogue`];
//! - `embed` and the embedding identity: an [`Embedder`]; the process host's is
//!   [`crate::tool_select_embed::TargetEmbedder`] (the active embedding target with its own address,
//!   refreshed before each selection; a call it cannot make fails open with Node's
//!   `embeddings unavailable: <message>`). [`NoEmbedder`] is the one for a host without a target.
//!
//! Internal operations (the store listener, after the store secret; see `mcp_routes::internal_op`):
//! - `POST /v1/mcp/tool-select { selected: [id], message }` -> `select`'s object
//!   (`{ ids, routed, reason }` or `{ ids, routed, narrowed, reasons }`);
//! - `POST /v1/mcp/skill-select { skills: [row], message }` -> `{ loaded, reason, scores? }`, the
//!   loaded rows being the caller's own objects, as Node returns them.
//!
//! Switch: `NOEVIA_RUST_TOOL_SELECT=1` (off by default). Off, both operations are 404s and Node picks
//! itself. Nothing in Node asks yet: this is the host a native chat preparation (or a Node client)
//! calls once it exists; production behaviour does not change.
//!
//! Named differences (besides the `tool-router` crate's own):
//! - the boxes' tool descriptions are the catalogue's, which the chat process publishes cut at 240
//!   characters (core `computePermittedTools`); Node's `allToolboxes()` hands the router the full
//!   descriptions, so a box whose tool descriptions are longer can embed to a different text here;
//! - the catalogue also cuts a box's label at 200, its description at 1000 and a tool name at 128
//!   characters, and leaves out tools without a name (Node's `boxText` prints `undefined: ...` for one);
//! - the operations take only an array of string ids and a string message (400 otherwise); Node's
//!   `select` coerces (`[]`, `String(message || '')`), which core's client does before it asks;
//! - a target without its own address reads `shared engine target` even when the service is off
//!   (Node: `Embedding is turned off.`);
//! - selections run one at a time in the process (the routers read the boxes and the switch through
//!   their ports, which this host sets per call); Node's run concurrently. The routers' own
//!   deadlines (5 s per embed call) bound each call, not the queue: with a hung embedder, queued
//!   callers wait about 10 s each in turn.
//! - an unready catalogue (no chat facts, discovery not answered) is a 503, so the caller picks as
//!   before; Node's `allToolboxes()` always answers.
use crate::App;
use axum::body::Body;
use axum::http::Response;
use js_json::JValue;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use tool_router::{
    BoxRow, ChatSkillRouter, ChatToolRouter, EmbedKind, Options, Ports, Selection, SkillOptions,
    SkillPick, SkillPorts, SkillRow, ToolRow,
};

/// The switch.
pub const SWITCH: &str = "NOEVIA_RUST_TOOL_SELECT";
/// What [`NoEmbedder`] answers; the router turns it into `embeddings unavailable: <this>`.
pub const NO_EMBEDDER: &str = "no native embedding target";
/// The most ids a selection may carry (a project's toolbox list is far shorter).
const MAX_SELECTED: usize = 256;
/// The most skill rows one call may carry.
const MAX_SKILLS: usize = 1024;

/// `NOEVIA_RUST_TOOL_SELECT=1`, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(std::env::var(SWITCH).ok().as_deref()))
}

/// Only the exact value `1` turns the switch on.
pub fn switch_on(value: Option<&str>) -> bool {
    value == Some("1")
}

/// One embed call's future.
pub type EmbedFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Vec<f64>>, String>> + Send + 'a>>;

/// `rag.embed(texts, { kind })` and `rag.embeddingIdentity()`, as the host needs them.
pub trait Embedder: Send + Sync {
    /// `rag.embeddingIdentity()` (the model with its profile; the cache key's prefix).
    fn identity(&self) -> String;
    /// One vector per text, in order; `Err` carries the message.
    fn embed(&self, texts: Vec<String>, kind: EmbedKind) -> EmbedFuture<'_>;
}

/// The embedder of a front without a native embedding target: every call fails with
/// [`NO_EMBEDDER`], so every selection that would embed keeps the whole selection.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoEmbedder;

impl Embedder for NoEmbedder {
    fn identity(&self) -> String {
        String::new()
    }

    fn embed(&self, _texts: Vec<String>, _kind: EmbedKind) -> EmbedFuture<'_> {
        Box::pin(async { Err(NO_EMBEDDER.to_owned()) })
    }
}

/// What the two routers read through their ports, set by the host before each call.
struct HostState {
    enabled: AtomicBool,
    boxes: Mutex<Vec<BoxRow>>,
    embedder: Arc<dyn Embedder>,
}

/// The ports both routers share (a local type: the traits and `Arc` are both foreign).
#[derive(Clone)]
pub struct Shared(Arc<HostState>);

impl Ports for Shared {
    fn enabled(&self) -> bool {
        self.0.enabled.load(Ordering::SeqCst)
    }

    fn boxes(&self) -> Vec<BoxRow> {
        self.0
            .boxes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn embed_model(&self) -> String {
        self.0.embedder.identity()
    }

    fn embed(
        &self,
        texts: Vec<String>,
        kind: EmbedKind,
    ) -> impl Future<Output = Result<Vec<Vec<f64>>, String>> + Send {
        self.0.embedder.embed(texts, kind)
    }
}

impl SkillPorts for Shared {
    fn enabled(&self) -> bool {
        self.0.enabled.load(Ordering::SeqCst)
    }

    fn embed_identity(&self) -> String {
        self.0.embedder.identity()
    }

    fn embed(
        &self,
        texts: Vec<String>,
        kind: EmbedKind,
    ) -> impl Future<Output = Result<Vec<Vec<f64>>, String>> + Send {
        self.0.embedder.embed(texts, kind)
    }
}

/// The two routers over one set of ports, with one caller at a time.
pub struct ToolSelect {
    state: Arc<HostState>,
    tools: ChatToolRouter<Shared>,
    skills: ChatSkillRouter<Shared>,
    turn: tokio::sync::Mutex<()>,
}

impl ToolSelect {
    /// Both routers with core's options (`topK` 3, threshold 0.35, cache 200, 5 s; skills: 0.5,
    /// margin 0.03, cache 200).
    pub fn new(embedder: Arc<dyn Embedder>) -> Self {
        Self::with_options(embedder, Options::default(), SkillOptions::default())
    }

    pub fn with_options(
        embedder: Arc<dyn Embedder>,
        options: Options,
        skill_options: SkillOptions,
    ) -> Self {
        let state = Arc::new(HostState {
            enabled: AtomicBool::new(false),
            boxes: Mutex::new(vec![]),
            embedder,
        });
        ToolSelect {
            tools: ChatToolRouter::new(Shared(Arc::clone(&state)), options),
            skills: ChatSkillRouter::new(Shared(Arc::clone(&state)), skill_options),
            state,
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// `chatToolRouter.select(selected, message)` with `features.toolRouter` = `on` and
    /// `allToolboxes()` = `boxes`.
    pub async fn select_tools(
        &self,
        on: bool,
        boxes: Vec<BoxRow>,
        selected: &[String],
        message: &str,
    ) -> Selection {
        let _turn = self.turn.lock().await;
        self.state.enabled.store(on, Ordering::SeqCst);
        *self
            .state
            .boxes
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = boxes;
        self.tools.select(selected, message).await
    }

    /// `chatSkillRouter.select(skills, message)` with `features.toolRouter` = `on`.
    pub async fn select_skills(&self, on: bool, skills: &[SkillRow], message: &str) -> SkillPick {
        let _turn = self.turn.lock().await;
        self.state.enabled.store(on, Ordering::SeqCst);
        self.skills.select(skills, message).await
    }
}

/// The process's host and its embedder.
pub struct Process {
    pub host: ToolSelect,
    pub embedder: Arc<crate::tool_select_embed::TargetEmbedder>,
}

/// The process's host (built on first use from this process's environment and configuration).
pub fn process(app: &App) -> &'static Process {
    static HOST: OnceLock<Process> = OnceLock::new();
    HOST.get_or_init(|| {
        let embedder = Arc::new(crate::tool_select_embed::TargetEmbedder::from_lookup(
            &|k| std::env::var(k).ok(),
            app.config.data_dir.clone(),
            app.config.start_id.clone(),
        ));
        Process {
            host: ToolSelect::new(Arc::clone(&embedder) as Arc<dyn Embedder>),
            embedder,
        }
    })
}

/// core `allToolboxes()` as the router reads it: `{ id, label, description, tools: [{ function:
/// { name, description } }] }` per box, in the catalogue's order.
pub fn boxes_from_catalogue(boxes: &[crate::mcp_discovery::BoxInfo]) -> Vec<BoxRow> {
    boxes
        .iter()
        .map(|b| BoxRow {
            id: b.id.clone(),
            label: Some(b.label.clone()),
            description: Some(b.description.clone()),
            tools: b
                .tools
                .iter()
                .map(|t| ToolRow {
                    name: Some(t.name.clone()),
                    description: Some(t.description.clone()),
                })
                .collect(),
        })
        .collect()
}

/// A request that cannot be answered, with its status and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub u16, pub &'static str);

/// `{ selected: [id], message }` of `tool-select`.
pub fn parse_tool_select(body: &JValue) -> Result<(Vec<String>, String), Refused> {
    let JValue::Arr(items) = body.get("selected") else {
        return Err(Refused(400, "invalid selected"));
    };
    if items.len() > MAX_SELECTED {
        return Err(Refused(400, "too many toolboxes"));
    }
    let selected = items
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or(Refused(400, "invalid selected"))?;
    Ok((selected, message(body)?))
}

/// `{ skills: [row], message }` of `skill-select`: the rows (falsy entries dropped, as `s && ...`
/// drops them) beside the caller's own objects.
pub fn parse_skill_select(body: &JValue) -> Result<(Vec<(SkillRow, JValue)>, String), Refused> {
    let JValue::Arr(items) = body.get("skills") else {
        return Err(Refused(400, "invalid skills"));
    };
    if items.len() > MAX_SKILLS {
        return Err(Refused(400, "too many skills"));
    }
    let rows = items
        .iter()
        .filter_map(|v| SkillRow::from_json(v).map(|r| (r, v.clone())))
        .collect();
    Ok((rows, message(body)?))
}

fn message(body: &JValue) -> Result<String, Refused> {
    body.get("message")
        .as_str()
        .map(str::to_owned)
        .ok_or(Refused(400, "invalid message"))
}

/// The skill answer with each loaded row given back as the caller sent it.
pub fn skill_reply(pick: &SkillPick, rows: &[(SkillRow, JValue)]) -> JValue {
    pick.to_json(|loaded| {
        rows.iter()
            .find(|(row, _)| row == loaded)
            .map(|(_, original)| original.clone())
            .unwrap_or(JValue::Null)
    })
}

/// `POST /v1/mcp/tool-select` and `/v1/mcp/skill-select` (after the store secret). `op` is the part
/// after `/v1/mcp/`; any other op is not this module's (`None`).
pub async fn op(app: &Arc<App>, op: &str, body: &JValue) -> Option<Response<Body>> {
    use crate::mcp_routes::{internal, internal_error};
    if op != "tool-select" && op != "skill-select" {
        return None;
    }
    if !enabled() {
        return Some(internal_error(404, "not found"));
    }
    let on = crate::code_routes::feature(app, server_features::Feature::ToolRouter);
    let process = process(app);
    let host = &process.host;
    if on {
        process
            .embedder
            .refresh(crate::identity::now_ms() as f64)
            .await;
    }
    Some(if op == "tool-select" {
        let (selected, message) = match parse_tool_select(body) {
            Ok(p) => p,
            Err(Refused(status, text)) => return Some(internal_error(status, text)),
        };
        // An off switch never reads the boxes (Node's select answers before `boxes()` then too).
        let boxes = if on {
            match crate::mcp_discovery::read(app).await {
                Some(catalogue) => boxes_from_catalogue(&catalogue.boxes),
                None => return Some(internal_error(503, "unavailable")),
            }
        } else {
            vec![]
        };
        let pick = host.select_tools(on, boxes, &selected, &message).await;
        internal(200, &pick.to_json())
    } else {
        let (rows, message) = match parse_skill_select(body) {
            Ok(p) => p,
            Err(Refused(status, text)) => return Some(internal_error(status, text)),
        };
        let skills: Vec<SkillRow> = rows.iter().map(|(r, _)| r.clone()).collect();
        let pick = host.select_skills(on, &skills, &message).await;
        internal(200, &skill_reply(&pick, &rows))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::mcp_discovery::{BoxInfo, ToolInfo};
    use std::sync::atomic::AtomicUsize;

    const AXES: [&str; 3] = ["file", "calendar", "wiki"];

    /// One axis per keyword, then 0.01 (the crate's test embedding).
    fn vec_of(text: &str) -> Vec<f64> {
        let t = text.to_ascii_lowercase();
        AXES.iter()
            .map(|k| if t.contains(k) { 1.0 } else { 0.0 })
            .chain([0.01])
            .collect()
    }

    #[derive(Default)]
    struct Keywords {
        calls: AtomicUsize,
        log: Mutex<Vec<(Vec<String>, EmbedKind)>>,
    }

    impl Embedder for Keywords {
        fn identity(&self) -> String {
            "test-identity".to_owned()
        }

        fn embed(&self, texts: Vec<String>, kind: EmbedKind) -> EmbedFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.log.lock().unwrap().push((texts.clone(), kind));
            Box::pin(async move { Ok(texts.iter().map(|t| vec_of(t)).collect()) })
        }
    }

    fn info(id: &str, label: &str, description: &str, tools: &[(&str, &str)]) -> BoxInfo {
        BoxInfo {
            id: id.to_owned(),
            label: label.to_owned(),
            description: description.to_owned(),
            source: "mcp".to_owned(),
            in_app: false,
            server: Some("srv".to_owned()),
            tools: tools
                .iter()
                .map(|(n, d)| ToolInfo {
                    name: (*n).to_owned(),
                    description: (*d).to_owned(),
                    write: false,
                })
                .collect(),
        }
    }

    fn catalogue() -> Vec<BoxInfo> {
        vec![
            info(
                "files",
                "Files",
                "List and read file contents",
                &[("files_list", "list file")],
            ),
            info(
                "calendar",
                "Calendar",
                "Calendar events",
                &[("cal_list", "calendar events")],
            ),
            info(
                "reference",
                "Reference",
                "Search the offline wiki",
                &[("wiki_search", "wiki search")],
            ),
        ]
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn json(v: &JValue) -> String {
        js_json::stringify(v).unwrap()
    }

    #[test]
    fn only_the_exact_value_one_turns_the_switch_on() {
        assert!(switch_on(Some("1")));
        for v in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some(" 1"),
            Some("1 "),
        ] {
            assert!(!switch_on(v), "{v:?}");
        }
    }

    #[test]
    fn the_catalogue_becomes_all_toolboxes_in_its_order_and_box_text_reads_it_as_node_does() {
        let rows = boxes_from_catalogue(&catalogue());
        assert_eq!(
            rows.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
            ["files", "calendar", "reference"]
        );
        assert_eq!(
            tool_router::box_text(&rows[0]),
            "Files: List and read file contents\nfiles_list: list file"
        );
        // An empty label reads as missing (`label || id`), as the catalogue's empty label does in Node.
        let blank = boxes_from_catalogue(&[info("gdrive", "", "", &[])]);
        assert_eq!(tool_router::box_text(&blank[0]), "gdrive: \n");
    }

    #[tokio::test]
    async fn narrows_through_the_host_with_the_embedders_identity() {
        let embedder = Arc::new(Keywords::default());
        let host = ToolSelect::new(embedder.clone());
        let out = host
            .select_tools(
                true,
                boxes_from_catalogue(&catalogue()),
                &ids(&["files", "calendar", "reference"]),
                "Search the wiki for a mathematician",
            )
            .await;
        assert_eq!(
            json(&out.to_json()),
            r#"{"ids":["reference"],"routed":true,"narrowed":true,"reasons":{"reference":"matched this task (1.00)"}}"#
        );
        let log = embedder.log.lock().unwrap().clone();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].1, EmbedKind::Document);
        assert_eq!(log[1].1, EmbedKind::Query);
        // The cache key carries the identity: the same boxes again embed only the message.
        let again = host
            .select_tools(
                true,
                boxes_from_catalogue(&catalogue()),
                &ids(&["files", "calendar", "reference"]),
                "open the file",
            )
            .await;
        assert_eq!(again.ids(), ids(&["files"]));
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn the_switch_off_keeps_the_selection_and_embeds_nothing() {
        let embedder = Arc::new(Keywords::default());
        let host = ToolSelect::new(embedder.clone());
        let out = host
            .select_tools(
                false,
                boxes_from_catalogue(&catalogue()),
                &ids(&["files", "calendar"]),
                "open the file",
            )
            .await;
        assert!(!out.routed());
        assert_eq!(out.ids(), ids(&["files", "calendar"]));
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn without_an_embedder_every_selection_fails_open_in_nodes_words() {
        let host = ToolSelect::new(Arc::new(NoEmbedder));
        let out = host
            .select_tools(
                true,
                boxes_from_catalogue(&catalogue()),
                &ids(&["files", "calendar"]),
                "open the file",
            )
            .await;
        assert_eq!(
            json(&out.to_json()),
            r#"{"ids":["files","calendar"],"routed":false,"reason":"embeddings unavailable: no native embedding target"}"#
        );
    }

    #[tokio::test]
    async fn the_boxes_of_one_call_never_leak_into_the_next() {
        let host = Arc::new(ToolSelect::new(Arc::new(Keywords::default())));
        let only_files = vec![catalogue().remove(0)];
        let selected = ids(&["files", "reference"]);
        let (a, b) = tokio::join!(
            host.select_tools(
                true,
                boxes_from_catalogue(&catalogue()),
                &selected,
                "search the wiki",
            ),
            host.select_tools(
                true,
                boxes_from_catalogue(&only_files),
                &selected,
                "search the wiki",
            ),
        );
        assert_eq!(a.ids(), ids(&["reference"]));
        // The second call's boxes hold no `reference`: it cannot be ranked, nothing else matches.
        assert!(!b.routed());
        assert_eq!(b.ids(), ids(&["files", "reference"]));
    }

    #[test]
    fn tool_select_bodies_are_checked() {
        let ok = js_json::parse(r#"{"selected":["a","b"],"message":"hi"}"#).unwrap();
        assert_eq!(
            parse_tool_select(&ok).unwrap(),
            (ids(&["a", "b"]), "hi".to_owned())
        );
        for (body, text) in [
            (r#"{"message":"hi"}"#, "invalid selected"),
            (r#"{"selected":"a","message":"hi"}"#, "invalid selected"),
            (r#"{"selected":["a",1],"message":"hi"}"#, "invalid selected"),
            (r#"{"selected":["a"]}"#, "invalid message"),
            (r#"{"selected":["a"],"message":7}"#, "invalid message"),
        ] {
            let v = js_json::parse(body).unwrap();
            assert_eq!(parse_tool_select(&v), Err(Refused(400, text)), "{body}");
        }
        let many = JValue::obj([
            (
                "selected",
                JValue::Arr((0..=MAX_SELECTED).map(|_| JValue::from("x")).collect()),
            ),
            ("message", JValue::from("hi")),
        ]);
        assert_eq!(
            parse_tool_select(&many),
            Err(Refused(400, "too many toolboxes"))
        );
    }

    #[tokio::test]
    async fn skills_come_back_as_the_callers_own_objects() {
        let body = js_json::parse(
            r#"{"skills":[null,{"file":"cal.md","name":"cal","description":"calendar events","content":"Use the calendar.","extra":1},{"file":"wiki.md","name":"wiki","description":"wiki search","content":"Search the wiki."}],"message":"what is on my calendar"}"#,
        )
        .unwrap();
        let (rows, message) = parse_skill_select(&body).unwrap();
        assert_eq!(rows.len(), 2);
        let host = ToolSelect::new(Arc::new(Keywords::default()));
        let skills: Vec<SkillRow> = rows.iter().map(|(r, _)| r.clone()).collect();
        let pick = host.select_skills(true, &skills, &message).await;
        let reply = skill_reply(&pick, &rows);
        assert_eq!(reply.get("reason").as_str(), Some("matched"));
        let JValue::Arr(loaded) = reply.get("loaded") else {
            panic!("loaded is not an array: {}", json(&reply));
        };
        assert_eq!(loaded.len(), 1);
        // The unknown key the caller sent is kept: the row is the caller's object.
        assert_eq!(loaded[0].get("extra").as_num(), Some(1.0));
        assert_eq!(loaded[0].get("file").as_str(), Some("cal.md"));
    }

    #[tokio::test]
    async fn skills_with_the_switch_off_load_nothing() {
        let embedder = Arc::new(Keywords::default());
        let host = ToolSelect::new(embedder.clone());
        let row = SkillRow {
            file: Some("a.md".to_owned()),
            name: Some("a".to_owned()),
            description: Some("file".to_owned()),
            content: Some("x".to_owned()),
            invalid: false,
        };
        let pick = host.select_skills(false, &[row], "open the file").await;
        assert!(pick.loaded.is_empty());
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn skill_select_bodies_are_checked() {
        for (body, text) in [
            (r#"{"message":"hi"}"#, "invalid skills"),
            (r#"{"skills":{},"message":"hi"}"#, "invalid skills"),
            (r#"{"skills":[]}"#, "invalid message"),
        ] {
            let v = js_json::parse(body).unwrap();
            assert_eq!(
                parse_skill_select(&v).err(),
                Some(Refused(400, text)),
                "{body}"
            );
        }
    }
}
