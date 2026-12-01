//! The native preparation beside core's, in shadow (track R8, slices P7a and P7b): for a turn core
//! handed to the native executor, the front builds the frame's `messages`, `chat` and `turn` itself
//! from the same request and the account's own files, and says whether they are core's, byte for
//! byte. Nothing uses the
//! native messages yet; the verdict is only logged (the front's `NOEVIA_CHAT_PREPARE` switch).
//!
//! Covered: a free-chat turn (no project, so the system message is the account, time and memory
//! parts) whose chat has no confirmed frame in the free list, whose history needs no toolbox
//! catalogue to replay (or the caller has the catalogue), on the local default provider (core
//! hands off nothing else). A confirmed chat frame in the free list gives its block when chat
//! framing is on ([`crate::frame::frame_part`]). Everything else is a [`Verdict::Skip`] with its
//! reason, read from core's frame and the request, before anything is built: a project turn
//! (`turn.projectId`, which is also a free chat's attachments project), a compaction, instruction
//! skills, a turn routed to the Code role (its route note), a stored frame when the flags are
//! unknown, a free list that could not be read.
//!
//! The clock is core's `startedAt` (the time part states only the day, so the two differ only for a
//! turn that started within milliseconds of midnight in the zone); the zone is the caller's
//! (`serverTimeZone()`: core's process zone, which the front reads the same way).
//!
//! Known source of a false `diff` (not detected yet): a file uploaded to a covered project that is
//! still processing when the turn starts gets core's not-ready line (chat.cjs ~649), which is not
//! built here (the source jobs are core's).
//!
//! Recorded in `tests/fixtures/node-shadow.v1.json`, written by `tests/record_shadow.cjs` (whole
//! free-chat turns through `createChatHandler` with the hand-off asked for).

use std::sync::atomic::{AtomicBool, Ordering};

use js_json::{wtf16, JValue};

use crate::frame::{self, FrameTurn, Lookup};
use crate::{account, js, memory, prepare, PartKind, PrepareError, ProjectTurn, Turn};

/// What the shadow is built from.
pub struct ShadowTurn<'a> {
    /// The client's request body, as core read it.
    pub body: &'a JValue,
    /// Core's `prepared` frame for that request.
    pub frame: &'a JValue,
    /// The bytes of the account's `account-instructions.json` and `account-memory.json` (`None`:
    /// no file).
    pub instructions: Option<&'a [u8]>,
    pub memory: Option<&'a [u8]>,
    /// The account's free chat list (`free-chats.json`); `None` when it could not be read (the
    /// turn is skipped unless chat framing is off: Node's copy in memory may hold a frame).
    pub free_chats: Option<&'a JValue>,
    /// The stored record of `body.projectId` (`getProject(id)`, the account's `projects.json`), when
    /// the request names one and the caller found it; a project turn without it is skipped.
    pub project: Option<&'a JValue>,
    /// `autoRoles()`: the account's `auto-roles.json` (`None`: not read; an Automatic turn's model
    /// is then not compared).
    pub roles: Option<&'a JValue>,
    /// The model a Manual turn without a project model answers with in native preparation: the
    /// front's own last-loaded model (chat.cjs: `lastLoadedModel()`, core's in-process copy; the two
    /// copies are kept apart, so a difference shows as a `model` diff). `None`: none known.
    pub last_loaded: Option<&'a str>,
    /// `serverTimeZone()`.
    pub time_zone: &'a str,
    /// `features.enabled('chatFraming')`, `None` when the caller could not read it: a turn whose
    /// chat has a stored frame is then skipped.
    pub chat_framing: Option<bool>,
    /// `HISTORY_CAP`.
    pub history_cap: usize,
    /// `!!chatTitles` (the chat title store is wired) and `!!chatWorkspace` (the turn has the
    /// account's workspace): both true on a server.
    pub titles: bool,
    pub workspace: bool,
    /// The settings rows chat.cjs reads for the effort and the sampling presets, when the caller
    /// could read them; without them those three fields are not compared, and a turn whose other
    /// fields are core's is `skip settings`, not a match.
    pub settings: Option<Settings<'a>>,
    /// The history replay's `knownTool` and `carryOrphanTool` over the server's toolboxes, when the
    /// caller has them; without them a history that asks either is skipped.
    pub catalogue: Option<Catalogue<'a>>,
}

/// `chat.cjs` `CODE_ROUTE_NOTE` (#1604): appended to the system message of a non-compaction turn
/// routed to the `code` role.
pub const CODE_ROUTE_NOTE: &str = "For commands and code: before answering, check that it does exactly what was asked and nothing more (for example, when files are asked for, directories must not appear in the output). When asked why something can mislead or fail, name the concrete mechanism in one sentence.";

/// Retrieval facts supplied to [`compare_with`] for a project with knowledge files.
#[derive(Clone, Copy)]
pub struct ShadowRetrieval<'a> {
    pub files_block: Option<&'a str>,
    pub not_ready: &'a [crate::sources::NotReady],
    pub partial_reads: &'a [crate::sources::Partial],
    pub reply_sources: &'a [JValue],
    pub injected_sources: &'a [JValue],
}

/// Optional inputs that lift the corresponding [`Verdict::Skip`] reasons in [`compare_with`] while
/// keeping [`compare`] unchanged for callers that only pass [`ShadowTurn`].
#[derive(Default, Clone, Copy)]
pub struct ShadowExtras<'a> {
    /// When true, a turn routed to `code` appends [`CODE_ROUTE_NOTE`] instead of skipping `code-route`.
    pub code_route: bool,
    /// Project Code tasks for a project with `sharedContext` enabled (`None`: skip `shared-context`).
    pub code_tasks: Option<&'a [JValue]>,
    /// Free chat attachments project (`getProject(chatProjectId(body.chatId))`; `None`: skip `context-project`).
    pub context_project: Option<&'a JValue>,
    /// Pre-computed retrieval facts for a project with knowledge files (`None`: skip `files`).
    pub retrieval: Option<ShadowRetrieval<'a>>,
    /// Served `(base, longVariant)` pairs for `Context: High` (`None`: skip `context-profile`).
    pub long_pairs: Option<&'a [(String, String)]>,
}

/// The settings table's `reasoning_effort_default` and `auto_sampling_presets_enabled` values
/// (`undefined`: no row; `null`: SQL NULL), see [`crate::route::RouteTurn`].
#[derive(Debug, Clone, Copy)]
pub struct Settings<'a> {
    pub effort_default: &'a JValue,
    pub sampling_presets: &'a JValue,
}

/// One of the replay's questions about a tool name.
pub type ToolQuestion<'a> = &'a (dyn Fn(&str) -> bool + Sync);

/// The server's toolboxes (`allToolboxes()`): the replay's two questions about a tool name (see
/// [`crate::ReplayOptions`]), and (P7f) the boxes and chat.cjs's `isWriteTool` for the per-tool facts
/// of the frame.
pub struct Catalogue<'a> {
    pub known_tool: ToolQuestion<'a>,
    pub carry_orphan_tool: ToolQuestion<'a>,
    pub boxes: &'a [crate::toolboxes::Toolbox],
    pub is_write: ToolQuestion<'a>,
    /// Whether the in-process MCP server holds the name (index.cjs `projectEditTool`:
    /// `mcpState.tools.get(name)?.serverId === MCP_INTERNAL_SERVER.id`, the first configured server
    /// offering a name holding it).
    pub in_app: ToolQuestion<'a>,
}

/// Where the native frame first differs from core's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Diff {
    /// The frame field: `messages`, `chat`, `turn`, `effort`, `thinkingOff`, `sampling`, `model`,
    /// `writes`, `public`, `editTools` or `onceTools`.
    pub field: &'static str,
    /// The message index (`messages.len()` of the shorter list when one is a prefix of the other;
    /// 0 for `chat` and `turn`).
    pub message: usize,
    /// The first UTF-16 unit at which the two messages' JSON texts differ.
    pub unit: usize,
    /// How many messages each side has.
    pub ours: usize,
    pub core: usize,
}

/// The shadow's answer. Nothing in it holds the turn's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The native messages are core's.
    Match,
    /// Not covered yet, with the reason.
    Skip(&'static str),
    /// The native preparation refused what core prepared: [`PrepareError`] as a reason.
    Failed(&'static str),
    Diff(Diff),
}

impl Verdict {
    /// The log words: `match`, `skip <reason>`, `failed <reason>`,
    /// `diff field=<messages|chat|turn> message=<i> unit=<u> ours=<n> core=<n>`.
    pub fn line(&self) -> String {
        match self {
            Verdict::Match => "match".into(),
            Verdict::Skip(r) => format!("skip {r}"),
            Verdict::Failed(r) => format!("failed {r}"),
            Verdict::Diff(d) => format!(
                "diff field={} message={} unit={} ours={} core={}",
                d.field, d.message, d.unit, d.ours, d.core
            ),
        }
    }
}

/// Why a turn is not covered, read from core's frame and the request, or the trailing parts it
/// carries (the confirmed chat frame block, and when enabled `CODE_ROUTE_NOTE`).
fn covered(
    t: &ShadowTurn<'_>,
    extras: &ShadowExtras<'_>,
) -> Result<Vec<(PartKind, String)>, &'static str> {
    let (body, frame) = (t.body, t.frame);
    let turn = frame.get("turn");
    if !turn.is_object() || !matches!(frame.get("messages"), JValue::Arr(_)) {
        return Err("frame");
    }
    // port-18: a compaction (the Compact action) is covered when core marks it (`body.compactOnly ===
    // true`, the frame's `turn.compactOnly`) on a chat with no knowledge files: its replay gets no new
    // user turn, no frame or brain block and no Code route note (chat.cjs). Files would be read for an
    // empty query and placed in the system message; that stays core's.
    let compact = compact_only(t);
    if !compact
        && (turn.get("compactOnly") == &JValue::Bool(true) || body.get("compactOnly").truthy())
    {
        return Err("compact");
    }
    let project = project_of(t, extras)?;
    if compact && project.is_some_and(|p| matches!(p.get("files"), JValue::Arr(f) if !f.is_empty()))
    {
        return Err("compact-files");
    }
    match project {
        // P7c: a project with no skills (frame.skills as chat.cjs builds it for none).
        Some(_) if text(frame.get("skills")) != NO_SKILLS => return Err("skills"),
        None if !frame.get("skills").is_nullish() => return Err("skills"),
        _ => {}
    }
    let is_code_route = frame.get("role").as_str() == Some("code");
    if is_code_route && !extras.code_route {
        return Err("code-route");
    }
    let space = body.get("spaceId");
    if space.as_str().is_some_and(|s| s.starts_with("diary")) {
        return Err("diary");
    }
    // `spaceId?.startsWith(...)` throws for a truthy value that is not text (core refuses it first).
    if !space.is_nullish() && space.as_str().is_none() {
        return Err("space");
    }
    let Some(message) = body.get("message").as_str() else {
        return Err("message");
    };
    if turn.get("message").as_str() != Some(message) {
        return Err("message");
    }
    if compact {
        // chat.cjs: no stored frame and no Code route note on a compaction.
        return Ok(Vec::new());
    }
    // chat.cjs reads the stored frame only with chat framing on; a confirmed one gives the frame block.
    let chat_id = body.get("chatId").as_str();
    // Node reads its list from memory; a list the caller could not read may hold a frame.
    if t.free_chats.is_none() && t.chat_framing != Some(false) {
        return Err("free-list");
    }
    let stored = frame::chat_frame(&FrameTurn {
        compact_only: false,
        diary_space: space.as_str() == Some("diary"),
        lookup: t.free_chats.map(|free| Lookup {
            enabled: t.chat_framing != Some(false),
            chat_id,
            project_id: project.and_then(|p| p.get("id").as_str()),
            project: project.unwrap_or(&JValue::Null),
            free_chats: free,
        }),
    });
    let mut trailing = Vec::new();
    match (stored, t.chat_framing) {
        (None, _) => {}
        (Some(f), Some(true)) => {
            if let Some(p) = frame::frame_part(Some(&f)) {
                trailing.push(p);
            }
        }
        _ => return Err("frame"),
    }
    if is_code_route {
        trailing.push((PartKind::Other("codeRoute"), CODE_ROUTE_NOTE.to_string()));
    }
    Ok(trailing)
}

/// A compaction as chat.cjs reads one: `body.compactOnly === true` (the frame's `turn.compactOnly`),
/// on a chat id (core refuses one without). A truthy `compactOnly` that is not `true` is not covered.
pub fn compact_only(t: &ShadowTurn<'_>) -> bool {
    t.body.get("compactOnly") == &JValue::Bool(true)
        && t.frame.get("turn").get("compactOnly") == &JValue::Bool(true)
        && t.body.get("chatId").truthy()
}

/// `frame.skills` of a project turn with no instruction skills.
const NO_SKILLS: &str =
    r#"{"loaded":[],"enabled":[],"revokedInHistory":[],"imageWarning":"","coverageWarning":""}"#;

fn text(v: &JValue) -> String {
    wtf16::stringify(v).unwrap_or_default()
}

/// The turn's project (P7c), or why it is not covered: core's frame names the project the turn
/// ran in (`turn.projectId`); covered is the request's own stored project (not a free chat's
/// attachments project) with no knowledge files (no retrieval, no source waits or notes), no
/// sharing into Chat (no Code tasks part), no attached images (no vision step).
fn project_of<'a>(
    t: &ShadowTurn<'a>,
    extras: &ShadowExtras<'a>,
) -> Result<Option<&'a JValue>, &'static str> {
    let id = t.frame.get("turn").get("projectId");
    if id.is_nullish() {
        return if t.body.get("projectId").truthy() {
            Err("project")
        } else {
            Ok(None)
        };
    }
    let project = if t.body.get("projectId").truthy() {
        t.project
            .filter(|p| p.get("id") == id && t.body.get("projectId") == id)
            .ok_or("project-store")?
    } else {
        extras
            .context_project
            .filter(|p| p.get("id") == id)
            .ok_or("context-project")?
    };
    if matches!(project.get("files"), JValue::Arr(f) if !f.is_empty()) && extras.retrieval.is_none()
    {
        return Err("files");
    }
    if crate::shared::read(project).0 && extras.code_tasks.is_none() {
        return Err("shared-context");
    }
    if matches!(project.get("assets"), JValue::Arr(a) if !a.is_empty()) {
        return Err("assets");
    }
    Ok(Some(project))
}

/// The first UTF-16 unit at which `a` and `b` differ (the shorter one's length when it is a prefix).
fn first_difference(a: &str, b: &str) -> usize {
    let (a, b) = (js::to_units(a), js::to_units(b));
    a.iter()
        .zip(&b)
        .position(|(x, y)| x != y)
        .unwrap_or(a.len().min(b.len()))
}

/// Builds the messages natively and compares them with core's frame.
pub fn compare(t: &ShadowTurn<'_>) -> Verdict {
    compare_with(t, &ShadowExtras::default())
}

/// Like [`compare`], with optional [`ShadowExtras`] for code-route, shared-context, context-project,
/// knowledge-file retrieval, and high-context profile turns.
pub fn compare_with(t: &ShadowTurn<'_>, extras: &ShadowExtras<'_>) -> Verdict {
    let trailing = match covered(t, extras) {
        Ok(parts) => parts,
        Err(reason) => return Verdict::Skip(reason),
    };
    let project = project_of(t, extras).ok().flatten();
    let Some(now) = t.frame.get("startedAt").as_num() else {
        return Verdict::Skip("frame");
    };
    let asked = AtomicBool::new(false);
    let unknown = |_: &str| {
        asked.store(true, Ordering::Relaxed);
        false
    };
    let (known_tool, carry_orphan_tool): (ToolQuestion<'_>, ToolQuestion<'_>) = match &t.catalogue {
        Some(c) => (c.known_tool, c.carry_orphan_tool),
        None => (&unknown, &unknown),
    };
    let instructions = account::read(t.instructions);
    let memory = memory::read(t.memory);
    let ret = extras.retrieval;
    let turn = Turn {
        instructions: &instructions,
        memory: &memory,
        now_ms: now as i64,
        time_zone: t.time_zone,
        history: t.body.get("history"),
        history_cap: t.history_cap,
        // A compaction's replay gets no new user turn.
        message: t.body.get("message").as_str().filter(|_| !compact_only(t)),
        carry_orphan_tool,
        known_tool,
        project: project.map(|project| ProjectTurn {
            project,
            code_tasks: extras.code_tasks.unwrap_or(&[]),
            files_block: ret.and_then(|r| r.files_block),
            not_ready: ret.map_or(&[], |r| r.not_ready),
            partial_reads: ret.map_or(&[], |r| r.partial_reads),
            skills: &[],
        }),
        trailing: &trailing,
    };
    let prepared = match prepare(&turn) {
        Ok(p) => p,
        Err(PrepareError::Thrown) => return Verdict::Failed("thrown"),
        Err(PrepareError::TimeOutOfRange) => return Verdict::Failed("time"),
    };
    if asked.load(Ordering::Relaxed) {
        return Verdict::Skip("tool-history");
    }
    let JValue::Arr(core) = t.frame.get("messages") else {
        return Verdict::Skip("frame");
    };
    let ours = &prepared.messages;
    let text = |v: &JValue| wtf16::stringify(v).unwrap_or_default();
    for (i, (a, b)) in ours.iter().zip(core).enumerate() {
        let (a, b) = (text(a), text(b));
        if a != b {
            return Verdict::Diff(Diff {
                field: "messages",
                message: i,
                unit: first_difference(&a, &b),
                ours: ours.len(),
                core: core.len(),
            });
        }
    }
    if ours.len() == core.len() {
        let (chat, turn) = chat_and_turn(t, project, extras);
        let mut fields = vec![("chat", chat), ("turn", turn)];
        if let Some(settings) = t.settings {
            fields.extend(route_fields(t, settings, project.unwrap_or(&JValue::Null)));
        }
        if let Ok(model) = model_field(t, project, extras) {
            fields.push(("model", model));
        }
        if let Some(c) = &t.catalogue {
            fields.extend(tool_facts(t.frame, c));
        }
        for (field, ours) in fields {
            let (a, b) = (text(&ours), text(t.frame.get(field)));
            if a != b {
                return Verdict::Diff(Diff {
                    field,
                    message: 0,
                    unit: first_difference(&a, &b),
                    ours: 1,
                    core: 1,
                });
            }
        }
    }
    if ours.len() == core.len() && t.settings.is_none() {
        // Everything compared is core's, but the effort and sampling fields could not be: not a match.
        return Verdict::Skip("settings");
    }
    if ours.len() == core.len() {
        if let Err(reason) = model_field(t, project, extras) {
            // The same for the model: everything compared is core's, the model was not.
            return Verdict::Skip(reason);
        }
    }
    if ours.len() == core.len()
        && t.catalogue.is_none()
        && matches!(t.frame.get("tools"), JValue::Arr(tools) if !tools.is_empty())
    {
        // The same for the per-tool facts: everything compared is core's, they were not.
        return Verdict::Skip("catalogue");
    }
    if ours.len() != core.len() {
        return Verdict::Diff(Diff {
            field: "messages",
            message: ours.len().min(core.len()),
            unit: 0,
            ours: ours.len(),
            core: core.len(),
        });
    }
    Verdict::Match
}

fn obj(pairs: Vec<(&str, JValue)>) -> JValue {
    JValue::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// `a || b` of two JSON values.
fn or<'v>(a: &'v JValue, b: &'v JValue) -> &'v JValue {
    if a.truthy() {
        a
    } else {
        b
    }
}

/// turn-fence.cjs token shape: 32 lowercase hex.
fn is_turn_fence(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// rust-chat-native.cjs `preparedTurn`'s `chat` and `turn` of a covered free-chat turn, from what
/// chat.cjs passes it: `chatId = body.chatId || null`, `contextId` and `key` `chatId || spaceId`,
/// the free space's grant scope and holder, the fingerprints of the history's applied writes
/// (recent-writes.cjs, in first-seen order), the title facts (chat-title.cjs), and the turn's
/// message, space, record flag (#679), idle limit (createChatHandler's default 120 s) and its
/// empty sources (no retrieval without a project).
fn chat_and_turn(
    t: &ShadowTurn<'_>,
    project: Option<&JValue>,
    extras: &ShadowExtras<'_>,
) -> (JValue, JValue) {
    let body = t.body;
    let null = JValue::Null;
    let explicit_project = body.get("projectId").truthy() && project.is_some();
    // A project turn without a chat id gets a new one (chat.cjs: `p-${Date.now()}-${Math.random()...}`):
    // core's, read from its frame (the random part cannot be made again here).
    let chat_id = match project {
        Some(_) if explicit_project && !body.get("chatId").truthy() => {
            let made = t.frame.get("chat").get("id");
            if new_chat_id(made, t.frame.get("startedAt")) {
                made
            } else {
                // Not one chat.cjs makes: compared as no id, so the frame's shows as a diff.
                &null
            }
        }
        _ => or(body.get("chatId"), &null),
    };
    let project_id = project.map_or(&null, |p| p.get("id"));
    let space = body.get("spaceId");
    let space_text = space.as_str().filter(|s| !s.is_empty());
    let mut writes: Vec<JValue> = Vec::new();
    for h in crate::history::map_history(body.get("history"), t.history_cap) {
        if h.applied {
            let fp = chat_turn::gate::fingerprint(
                h.name.as_deref().unwrap_or(""),
                h.target.as_deref(),
                h.args.as_deref().unwrap_or(""),
            );
            let fp = JValue::from(fp);
            if !writes.contains(&fp) {
                writes.push(fp);
            }
        }
    }
    let message = body.get("message").as_str().unwrap_or_default();
    let history = body.get("history");
    let diary = space.as_str().is_some_and(|s| s.starts_with("diary"));
    let chat = obj(vec![
        ("id", chat_id.clone()),
        ("contextId", or(or(chat_id, space), &null).clone()),
        ("key", or(or(chat_id, space), &null).clone()),
        (
            "grantScope",
            JValue::from(match project_id.as_str() {
                Some(id) if explicit_project => format!("project:{id}"),
                Some(id) => format!("context:{id}"),
                None => format!("space:{}", space_text.unwrap_or("free")),
            }),
        ),
        (
            "grantHolder",
            if explicit_project {
                obj(vec![
                    ("kind", JValue::from("project")),
                    ("id", project_id.clone()),
                ])
            } else {
                obj(vec![("kind", JValue::from("free"))])
            },
        ),
        ("recentWrites", JValue::Arr(writes)),
    ]);
    // noevia-rs#681: core's newest-turn token (turn-fence.cjs `start`: 32 random lowercase hex), present when
    // the front names `turn-fence`, right after `recentWrites`. Random, so it cannot be made again here: core's
    // is carried when it has that shape; any other value still shows as a diff.
    let mut chat = match chat {
        JValue::Obj(fields) => fields,
        _ => Vec::new(),
    };
    if let Some(fence) = t.frame.get("chat").get("turnFence").as_str() {
        if is_turn_fence(fence) {
            chat.push(("turnFence".to_string(), JValue::from(fence)));
        }
    }
    chat.push((
        "title".to_string(),
        obj(vec![
            (
                "chatId",
                JValue::from(body.get("chatId").as_str().unwrap_or("")),
            ),
            (
                "listId",
                if explicit_project {
                    project_id.clone()
                } else {
                    null.clone()
                },
            ),
            (
                "firstMessage",
                JValue::from(chat_turn::title::first_user_message(history, message)),
            ),
            (
                "firstReply",
                JValue::Bool(chat_turn::title::first_reply(history)),
            ),
            ("enabled", JValue::Bool(t.titles)),
        ]),
    ));
    let chat = JValue::Obj(chat);
    let record = body.get("chatId").as_str().is_some_and(|c| !c.is_empty())
        && !diary
        && !body.get("compactOnly").truthy()
        && t.workspace;
    let (reply_sources, injected_sources) = match extras.retrieval {
        Some(r) => (r.reply_sources.to_vec(), r.injected_sources.to_vec()),
        None => (Vec::new(), Vec::new()),
    };
    let turn = obj(vec![
        ("message", JValue::from(message)),
        ("spaceId", or(space, &null).clone()),
        ("projectId", project_id.clone()),
        ("declineEndsReply", JValue::Bool(!diary)),
        ("record", JValue::Bool(record)),
        ("streamIdleMs", JValue::Num(STREAM_IDLE_MS)),
        ("compactOnly", JValue::Bool(compact_only(t))),
        (
            "sources",
            obj(vec![
                ("reply", JValue::Arr(reply_sources)),
                ("injected", JValue::Arr(injected_sources)),
            ]),
        ),
    ]);
    (chat, turn)
}

/// Whether `id` is a chat id chat.cjs makes for a new project chat during this turn:
/// `p-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`, the time no earlier than the
/// turn's start and within ten minutes of it.
fn new_chat_id(id: &JValue, started_at: &JValue) -> bool {
    let (Some(id), Some(start)) = (id.as_str(), started_at.as_num()) else {
        return false;
    };
    let Some((ms, suffix)) = id.strip_prefix("p-").and_then(|r| r.split_once('-')) else {
        return false;
    };
    let in_turn = ms.len() <= 16
        && ms.bytes().all(|b| b.is_ascii_digit())
        && ms
            .parse::<f64>()
            .is_ok_and(|t| t >= start && t <= start + 600_000.0);
    in_turn
        && suffix.len() <= 6
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

/// The frame's `model` as chat.cjs picks it for a covered turn (P7d), or why it is not compared:
/// an Automatic turn answers with its role's model (`autoRoles()[routedRole]`, the role being core's:
/// the classification is a decision call); a Manual project turn with the project's own model
/// (a handed-off turn passed the chat-model check); a Manual turn without one the front's own
/// last-loaded model (P7d-2: what native preparation would use; core asks its own copy). Not
/// compared: such a turn when the front knows no loaded model (`manual-default`), a project
/// with Context: High (`context-profile`: the long-context pick), an Automatic turn whose roles
/// were not read or name no model for the role (`roles`). Known limit: auto-roles.json saved
/// between core's read and this one shows as a `model` diff.
fn model_field(
    t: &ShadowTurn<'_>,
    project: Option<&JValue>,
    extras: &ShadowExtras<'_>,
) -> Result<JValue, &'static str> {
    let high = project.is_some_and(crate::reroute::context_high);
    if high && extras.long_pairs.is_none() {
        return Err("context-profile");
    }
    let base = if t.frame.get("auto") == &JValue::Bool(true) {
        let role = t.frame.get("role").as_str().ok_or("roles")?;
        let model = t.roles.ok_or("roles")?.get(role);
        if model.truthy() {
            model.clone()
        } else {
            return Err("roles");
        }
    } else {
        match project.map(|p| p.get("model")) {
            Some(model) if model.truthy() => model.clone(),
            // chat.cjs: no project model on the local default provider: `lastLoadedModel()`.
            _ => t.last_loaded.map(JValue::from).ok_or("manual-default")?,
        }
    };
    if high {
        if let (Some(base_str), Some(pairs)) = (base.as_str(), extras.long_pairs) {
            let lp: Vec<long_profile::Pair> = pairs
                .iter()
                .map(|(b, l)| long_profile::Pair {
                    base: b.clone(),
                    long: l.clone(),
                })
                .collect();
            let picked = long_profile::pick(base_str, long_profile::Profile::High, &lp);
            return Ok(JValue::from(picked.model));
        }
    }
    Ok(base)
}

/// The frame's per-tool facts for the tools core offered (`tools`, in its order; P7f): `writes`
/// (`isWriteTool`), `public` (`isPublicTool`), `editTools` (index.cjs `projectEditTool`:
/// project-edit-target.cjs `EDIT_TOOLS` held by the in-process MCP server) and `onceTools` (present only when some tool is never standing). The tool list itself is core's
/// (the selection reads the tool router and prefill measurements of core's process).
fn tool_facts(frame: &JValue, c: &Catalogue<'_>) -> Vec<(&'static str, JValue)> {
    let names: Vec<&str> = match frame.get("tools") {
        JValue::Arr(tools) => tools
            .iter()
            .filter_map(|t| t.get("function").get("name").as_str())
            .collect(),
        _ => Vec::new(),
    };
    let pick = |f: &dyn Fn(&str) -> bool| {
        JValue::Arr(
            names
                .iter()
                .filter(|n| f(n))
                .map(|n| JValue::from(*n))
                .collect(),
        )
    };
    let once = pick(&|n| crate::toolboxes::never_standing(n));
    vec![
        ("writes", pick(&|n| (c.is_write)(n))),
        (
            "public",
            pick(&|n| crate::tools_mode::is_public_tool_name(Some(n), c.boxes)),
        ),
        (
            "editTools",
            pick(&|n| crate::offer::EDIT_TOOLS.contains(&n) && (c.in_app)(n)),
        ),
        (
            "onceTools",
            match once {
                JValue::Arr(ref l) if l.is_empty() => JValue::Undefined,
                other => other,
            },
        ),
    ]
}

/// chat.cjs `createChatHandler`'s `streamIdleMs` default (index.cjs passes none).
const STREAM_IDLE_MS: f64 = 120_000.0;

/// chat.cjs's effort, Fast thinking switch and sampling presets (~1405-1430, [`crate::route`]) of a
/// covered turn: the account default effort, lowered on an Automatic Fast route; thinking off on an
/// Automatic Fast route at the account default effort on the local engine; the presets from the
/// role and the message (no project, so no explicit sampling). Which role answers (`role`, `auto`)
/// is core's: the classification is a decision call; what follows from it is compared. The local
/// engine verdict is core's too (`provider.localEngine`: a handed-off turn is on the default
/// provider).
fn route_fields(
    t: &ShadowTurn<'_>,
    settings: Settings<'_>,
    project: &JValue,
) -> Vec<(&'static str, JValue)> {
    use crate::{effort, route, sampling};
    let frame = t.frame;
    let auto = frame.get("auto") == &JValue::Bool(true);
    let role = frame.get("role").as_str();
    // chat.cjs: the project's own effort is kept; the account default is lowered on a Fast route.
    let project_effort = project.get("reasoningEffort");
    let resolved = effort::resolve_effort(project, settings.effort_default);
    let chosen = if effort::valid_effort(project_effort) {
        resolved
    } else {
        effort::effort_for_route(resolved, role.filter(|_| auto))
    };
    let thinking_off = effort::fast_route_thinking_off(auto, role, project_effort)
        && frame.get("provider").get("localEngine") == &JValue::Bool(true);
    let presets = sampling::select(
        role,
        t.body.get("message").as_str().unwrap_or_default(),
        project.get("sampling"),
        route::sampling_auto_enabled(settings.sampling_presets),
    );
    vec![
        ("effort", JValue::from(chosen.as_str())),
        ("thinkingOff", JValue::Bool(thinking_off)),
        ("sampling", presets.params_value()),
    ]
}
