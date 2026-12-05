//! The native chat preparation in shadow (track R8, slice P7a). For an account the switch names,
//! a turn core handed to the native executor (chat_native.rs) is prepared a second time here, from
//! the same request and the account's own files, with `chat_prepare::shadow`; the native messages
//! are compared with core's `prepared` frame and one line says whether they are the same. Nothing
//! uses them: the turn runs from core's frame as before, and the shadow never delays it (it runs on
//! a blocking thread after the turn has started, at most [`MAX_RUNNING`] at a time, the rest skipped).
//! Its memory and time are bounded: a turn whose account has a file over [`MAX_FILE_BYTES`] is
//! skipped (`skip size`) before any file is read, and a shadow not done within [`DEADLINE`] is
//! reported as `failed deadline` (its thread keeps its place among the [`MAX_RUNNING`] until it
//! ends, so a stuck one is never joined by more than one other). A shadow that panics is reported
//! as `failed panic`.
//!
//! The line holds no text of the turn: `chat prepare shadow: match`, `skip <reason>`,
//! `failed <reason>` or `diff field=<f> message=<i> unit=<u> ours=<n> core=<n>`, `f` one of `messages`,
//! `chat`, `turn`, `effort`, `thinkingOff`, `sampling`, `model`, `writes`, `public`, `editTools`
//! and `onceTools` (see `chat_prepare::shadow`); `skip catalogue` when the per-tool facts could not
//! be compared (the front's toolbox catalogue not current, or a build without it).
//!
//! Switch: `NOEVIA_CHAT_PREPARE` (config.rs): unset, empty or `node` is off (the default);
//! `shadow` every account the executor runs; `shadow:<account id>,...` those. It only matters for
//! turns `NOEVIA_CHAT_EXECUTOR` sends to the native executor. A bad value refuses startup.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chat_prepare::shadow::{
    compare, compare_with, Catalogue, Settings, ShadowExtras, ShadowTurn, Verdict,
};
use chat_prepare::toolboxes::Toolbox;
use chat_prepare::tools_mode::{is_public_tool_name, PRIVATE_CORE_TOOLS};
use js_json::{wtf16, JValue};
use server_features::Feature;

use crate::App;

/// index.cjs HISTORY_CAP.
const HISTORY_CAP: usize = 1000;
/// Shadows running at once; one more is skipped (`skip busy`).
pub const MAX_RUNNING: usize = 2;
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// The largest account file a shadow reads; a turn of an account with a larger one is skipped
/// (`skip size`). Core's own stores stay far below it (settings, instructions, memory, the
/// project and chat lists), so a larger file is damage or abuse, not a turn to compare.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// How long one shadow may take before it is reported as `failed deadline`.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// Which accounts' turns are prepared in shadow.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Switch {
    /// Off (the default).
    #[default]
    Node,
    Accounts(Vec<String>),
    All,
}

impl Switch {
    /// `NOEVIA_CHAT_PREPARE`: unset, empty or `node`; `shadow`; `shadow:<id>,<id>`.
    pub fn parse(value: Option<&str>) -> Result<Switch, String> {
        let v = value.map(str::trim).unwrap_or("");
        match v {
            "" | "node" => Ok(Switch::Node),
            "shadow" => Ok(Switch::All),
            _ => match v.strip_prefix("shadow:") {
                Some(list) => {
                    let ids: Vec<String> = list
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if ids.is_empty()
                        || ids.iter().any(|id| {
                            id.len() > 64
                                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                    {
                        Err("NOEVIA_CHAT_PREPARE: shadow:<account id>,... needs account ids".into())
                    } else {
                        Ok(Switch::Accounts(ids))
                    }
                }
                None => Err(
                    "NOEVIA_CHAT_PREPARE must be node, shadow or shadow:<account id>,...".into(),
                ),
            },
        }
    }

    pub fn names(&self, user: &str) -> bool {
        match self {
            Switch::Node => false,
            Switch::All => true,
            Switch::Accounts(ids) => ids.iter().any(|id| id == user),
        }
    }
}

/// Whether this account's handed-off turns are prepared in shadow.
pub(crate) fn wanted(app: &Arc<App>, user: &str) -> bool {
    app.config.chat_prepare.names(user)
}

/// Prepares the turn in shadow and logs the verdict, on a blocking thread; returns at once.
/// `body` is the request body core was sent, `frame` core's `prepared` frame.
pub(crate) fn spawn(app: Arc<App>, user_dir: PathBuf, body: Bytes, frame: JValue) {
    /// One running shadow, counted until it is dropped (also when the blocking task never runs).
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let slot = Slot;
    if RUNNING.fetch_add(1, Ordering::AcqRel) >= MAX_RUNNING {
        drop(slot);
        eprintln!("chat prepare shadow: skip busy");
        return;
    }
    drop(tokio::spawn(async move {
        // Resolve last_loaded from the front's maint cache, adopting from `/v1/models` on fresh
        // boot so Manual-default turns are compared rather than skipped.
        let cat_engine = if app.config.maint.last_loaded().is_none()
            || frame.get("turn").get("projectId").as_str().is_some()
        {
            crate::chat_prepare_native::served_catalogue_and_loaded(&app).await
        } else {
            None
        };
        let last_loaded = app
            .config
            .maint
            .last_loaded()
            .or_else(|| cat_engine.as_ref().and_then(|c| c.first_loaded.clone()));
        let long_pairs = cat_engine
            .as_ref()
            .map(crate::chat_prepare_native::EngineCatalogue::long_pairs);
        let code_tasks = if let Some(pid) = frame.get("turn").get("projectId").as_str() {
            let fake_proj = JValue::obj([("id", JValue::Str(pid.to_owned()))]);
            crate::chat_prepare_native::load_project_code_tasks(&app, &user_dir, &fake_proj).await
        } else {
            None
        };
        let work = tokio::task::spawn_blocking(move || {
            // allToolboxes(), as the front's catalogue stands (None: not current).
            let tools = quiet_tools(&app);
            // index.cjs: chatFramingEnabled() and brainContext.enabled() (brainContext and chatFraming).
            let framing = crate::code_routes::feature(&app, Feature::ChatFraming);
            let flags = Flags {
                chat_framing: Some(framing),
                brain_context: Some(
                    framing && crate::code_routes::feature(&app, Feature::BrainContext),
                ),
            };
            let settings = settings_rows(&app);
            let zone = server_time_zone();
            let facts = Facts {
                time_zone: &zone,
                flags,
                tools: tools.as_ref(),
                settings: settings.as_ref(),
                last_loaded: last_loaded.as_deref(),
            };
            let verdict = run_extended(
                &user_dir,
                &body,
                &frame,
                facts,
                code_tasks.as_deref(),
                long_pairs.as_deref(),
            );
            drop(slot);
            verdict
        });
        eprintln!(
            "chat prepare shadow: {}",
            outcome(work, DEADLINE).await.line()
        );
    }));
}

/// The one verdict of a shadow: its own, `failed panic` when its thread panicked (or was never
/// run), `failed deadline` when it is not done in `deadline` (the thread is left to end by itself;
/// what it finds then is dropped).
async fn outcome(work: tokio::task::JoinHandle<Verdict>, deadline: Duration) -> Verdict {
    match tokio::time::timeout(deadline, work).await {
        Ok(Ok(verdict)) => verdict,
        Ok(Err(_)) => Verdict::Failed("panic"),
        Err(_) => Verdict::Failed("deadline"),
    }
}

/// The account files one shadow reads (`project`: the turn names a project, so the project list
/// is read too).
fn account_files(project: bool) -> impl Iterator<Item = &'static str> {
    [
        "account-instructions.json",
        "account-memory.json",
        server_projects::chats::FREE_CHATS_FILE,
        crate::auto_roles_routes::FILE,
    ]
    .into_iter()
    .chain(project.then_some(server_projects::store::PROJECTS_FILE))
}

/// Whether one of `files` in `user_dir` is larger than `cap` (a missing or unreadable one is not:
/// its read says so itself).
fn over_cap(user_dir: &Path, files: impl Iterator<Item = &'static str>, cap: u64) -> bool {
    files
        .into_iter()
        .any(|name| std::fs::metadata(user_dir.join(name)).is_ok_and(|m| m.len() > cap))
}

/// The file's bytes, never more than `cap` + 1 of them read (an error: missing, unreadable, or
/// longer than `cap`, as when it grew after [`over_cap`] looked).
fn read_capped(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "over the cap",
        ));
    }
    Ok(bytes)
}

/// The catalogue as the turn's tool questions read it; a build without the front's MCP discovery
/// (`rust-storage-reads`) has no catalogue: a history or a tool list that needs one is then skipped.
#[cfg(feature = "rust-storage-reads")]
fn quiet_tools(app: &Arc<App>) -> Option<Tools> {
    let c = quiet_catalogue(app)?;
    let writes = c
        .boxes
        .iter()
        .flat_map(|b| b.tools.iter().filter(|t| t.write).map(|t| t.name.clone()))
        .collect();
    Some(Tools {
        boxes: toolboxes(&c.boxes),
        writes,
        in_app: in_app_names(&c.servers, &c.offers),
    })
}

/// The tool names the in-process MCP server holds: index.cjs `MCP_INTERNAL_SERVER` is the first
/// configured server with `internal` auth, and a name is held by the first configured server
/// offering it (`mcpState.tools`; `offers` lists each name's servers in configured order).
#[cfg(feature = "rust-storage-reads")]
fn in_app_names(
    servers: &[crate::mcp_discovery::ServerInfo],
    offers: &std::collections::HashMap<String, Vec<String>>,
) -> std::collections::HashSet<String> {
    let Some(internal) = servers.iter().find(|s| s.auth == "internal") else {
        return Default::default();
    };
    offers
        .iter()
        .filter(|(_, ids)| ids.first() == Some(&internal.id))
        .map(|(name, _)| name.clone())
        .collect()
}

#[cfg(not(feature = "rust-storage-reads"))]
fn quiet_tools(_app: &Arc<App>) -> Option<Tools> {
    None
}

/// The toolbox catalogue as it stands, read without the side effects of
/// [`crate::mcp_discovery::read`]: no touch of the demand marker (which wakes core's publishers),
/// no discovery refresh and no wait. The facts file as published (a stale one is refused), then
/// discovery's current snapshot (no older than its refresh age). `None` when either is not current:
/// a history that needs the catalogue is then skipped.
#[cfg(feature = "rust-storage-reads")]
fn quiet_catalogue(app: &Arc<App>) -> Option<crate::mcp_discovery::Catalogue> {
    let dir = app.config.data_dir.clone()?;
    let file = dir.join(crate::mcp_discovery::FACTS_FILE);
    let snap = crate::snapshot::read(
        &file,
        crate::mcp_discovery::FACTS_KIND,
        crate::identity::now_ms(),
    )
    .ok()?;
    let facts = wtf16::parse(std::str::from_utf8(&snap.raw).ok()?).ok()?;
    let handle = crate::mcp_discovery_backend::handle(app)?;
    let discovered = handle.source.current();
    // Never answered, or (with MCP servers to ask) older than `read` would use without a refresh.
    let now = crate::identity::now_ms();
    if discovered.generation == 0
        || (discovered.enabled
            && now.saturating_sub(discovered.discovered_at) >= crate::mcp_discovery_actor::TTL_MS)
    {
        return None;
    }
    crate::mcp_discovery::compose(
        &facts,
        &discovered,
        &|id| handle.offered(id),
        &handle.nextcloud_origins,
    )
}

/// chat.cjs's two settings reads (`SELECT value FROM settings WHERE key=...`, then `?.value`):
/// `reasoning_effort_default` and `auto_sampling_presets_enabled`, each `undefined` without a row,
/// `null` for SQL NULL. `None` when either cannot be read (the shadow then leaves those fields out).
fn settings_rows(app: &App) -> Option<(JValue, JValue)> {
    // better-sqlite3's `.get()?.value`: a string for TEXT, a number for INTEGER or REAL, null for
    // NULL (a BLOB is a Buffer: unknown here).
    let read = |key: &str| -> Option<JValue> {
        let row = app
            .writes
            .writer()
            .ok()?
            .read(|r| {
                r.row(
                    "SELECT typeof(value), CAST(value AS TEXT) FROM settings WHERE key=?1",
                    [key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
            })
            .ok()?;
        match row {
            None => Some(JValue::Undefined),
            Some((kind, text)) => match (kind.as_str(), text) {
                ("null", _) => Some(JValue::Null),
                ("text", Some(t)) => Some(JValue::from(t)),
                ("integer" | "real", Some(t)) => t.parse::<f64>().ok().map(JValue::Num),
                _ => None,
            },
        }
    };
    Some((
        read("reasoning_effort_default")?,
        read("auto_sampling_presets_enabled")?,
    ))
}

/// The catalogue's boxes as the replay's tool questions read them: each box's id and its tools
/// (`{ type: 'function', function: { name } }`). The catalogue keeps at most 500 tools of a box and
/// 128 units of a name; past that a tool is missed, which can only show as a diff.
#[cfg(feature = "rust-storage-reads")]
fn toolboxes(boxes: &[crate::mcp_discovery::BoxInfo]) -> Vec<Toolbox> {
    boxes
        .iter()
        .map(|b| Toolbox {
            id: b.id.clone(),
            label: String::new(),
            source: String::new(),
            in_app: false,
            server: None,
            tools: b
                .tools
                .iter()
                .map(|t| {
                    js_json::JValue::Obj(vec![
                        ("type".into(), JValue::from("function")),
                        (
                            "function".into(),
                            JValue::Obj(vec![("name".into(), JValue::from(t.name.as_str()))]),
                        ),
                    ])
                })
                .collect(),
            reads: Vec::new(),
        })
        .collect()
}

/// The toolbox catalogue as the turn's tool questions read it.
#[derive(Debug, Clone, Default)]
pub struct Tools {
    /// `allToolboxes()`.
    pub boxes: Vec<Toolbox>,
    /// The tool names the catalogue classifies as writes (`isWriteTool`).
    pub writes: std::collections::HashSet<String>,
    /// The tool names the in-process MCP server holds (index.cjs `projectEditTool`'s server check).
    pub in_app: std::collections::HashSet<String>,
}

/// The feature flags the preparation reads (`None`: unknown).
#[derive(Debug, Clone, Copy, Default)]
pub struct Flags {
    pub chat_framing: Option<bool>,
    pub brain_context: Option<bool>,
}

/// What the server knows beside the account's files (each `None`: unknown).
#[derive(Clone, Copy)]
pub struct Facts<'a> {
    /// `serverTimeZone()`.
    pub time_zone: &'a str,
    pub flags: Flags,
    /// The catalogue: without it a history that needs it is skipped, and the tool facts too.
    pub tools: Option<&'a Tools>,
    /// The settings rows `reasoning_effort_default` and `auto_sampling_presets_enabled`.
    pub settings: Option<&'a (JValue, JValue)>,
    /// The front's last-loaded model.
    pub last_loaded: Option<&'a str>,
}

/// One shadow preparation: the account's files read as core reads them, none over
/// [`MAX_FILE_BYTES`].
pub fn run(user_dir: &Path, body: &[u8], frame: &JValue, facts: Facts<'_>) -> Verdict {
    run_capped(user_dir, body, frame, facts, MAX_FILE_BYTES)
}

/// [`run`] with the file cap given.
fn run_capped(user_dir: &Path, body: &[u8], frame: &JValue, facts: Facts<'_>, cap: u64) -> Verdict {
    let Facts {
        time_zone,
        flags,
        tools,
        settings,
        last_loaded,
    } = facts;
    let boxes = tools.map(|t| t.boxes.as_slice());
    let Some(body) = std::str::from_utf8(body)
        .ok()
        .and_then(|t| wtf16::parse(t).ok())
    else {
        return Verdict::Skip("body");
    };
    if over_cap(
        user_dir,
        account_files(body.get("projectId").as_str().is_some()),
        cap,
    ) {
        return Verdict::Skip("size");
    }
    let read = |name: &str| read_capped(&user_dir.join(name), cap).ok();
    let instructions = read("account-instructions.json");
    let memory = read("account-memory.json");
    // freeChats(): the list as stored (read as core reads a JSON file); no file is the empty list,
    // an unreadable one `None` (the shadow then skips a turn with chat framing on).
    let free_chats = match read_capped(&user_dir.join(server_projects::chats::FREE_CHATS_FILE), cap)
    {
        Ok(bytes) => chat_prepare::js::parse_file(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(JValue::Arr(Vec::new())),
        Err(_) => None,
    };
    // chat.cjs replayOptions: knownTool (a tool some box registers, the project reader always) and
    // carryOrphanTool (tools-mode.cjs isPublicToolName).
    let known = |name: &str| {
        PRIVATE_CORE_TOOLS.contains(&name)
            || boxes.is_some_and(|b| b.iter().any(|b| b.offers(name)))
    };
    let carry = |name: &str| is_public_tool_name(Some(name), boxes.unwrap_or_default());
    // isWriteTool, as the catalogue classified each tool (a name no box offers is a write).
    // chat.cjs: `specialistPageSave.neverStanding(name) || injectedIsWriteTool(name)`.
    let is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || tools.is_some_and(|t| t.writes.contains(name))
            || !boxes.is_some_and(|b| b.iter().any(|b| b.offers(name)))
    };
    // projectEditTool's server check: the in-process MCP server holds the name.
    let in_app = |name: &str| tools.is_some_and(|t| t.in_app.contains(name));
    // getProject(body.projectId): the account's projects.json as the store reads it.
    let project_id = body.get("projectId").as_str();
    let projects = project_id.and_then(|_| {
        server_projects::store::read_json(&user_dir.join(server_projects::store::PROJECTS_FILE))
            .ok()
            .flatten()
    });
    let project = match (project_id, projects.as_ref().map(|p| p.get("projects"))) {
        (Some(id), Some(JValue::Arr(list))) => {
            list.iter().find(|p| p.get("id").as_str() == Some(id))
        }
        _ => None,
    };
    // autoRoles(): the account's auto-roles.json as core's workspace reads it.
    let roles = crate::auto_roles_routes::read_roles(user_dir);
    compare(&ShadowTurn {
        body: &body,
        project,
        roles: Some(&roles),
        last_loaded,
        frame,
        instructions: instructions.as_deref(),
        memory: memory.as_deref(),
        free_chats: free_chats.as_ref(),
        time_zone,
        chat_framing: flags.chat_framing,
        brain_context: flags.brain_context,
        history_cap: HISTORY_CAP,
        titles: true,
        workspace: true,
        settings: settings.map(|(effort_default, sampling_presets)| Settings {
            effort_default,
            sampling_presets,
        }),
        catalogue: boxes.map(|boxes| Catalogue {
            known_tool: &known,
            carry_orphan_tool: &carry,
            boxes,
            is_write: &is_write,
            in_app: &in_app,
        }),
    })
}

/// Extended shadow comparison: lifts `code-route`, `shared-context`, `context-project`,
/// readable `files` (verbatim/non-indexed), and `context-profile` skips when inputs are available.
pub fn run_extended(
    user_dir: &Path,
    body: &[u8],
    frame: &JValue,
    facts: Facts<'_>,
    code_tasks: Option<&[JValue]>,
    long_pairs: Option<&[(String, String)]>,
) -> Verdict {
    run_extended_capped(
        user_dir,
        body,
        frame,
        facts,
        code_tasks,
        long_pairs,
        MAX_FILE_BYTES,
    )
}

/// [`run_extended`] with the file cap given (noevia#2980: no account file is read past `cap`, and
/// a turn whose account has a larger one is skipped as `skip size` before any read).
fn run_extended_capped(
    user_dir: &Path,
    body: &[u8],
    frame: &JValue,
    facts: Facts<'_>,
    code_tasks: Option<&[JValue]>,
    long_pairs: Option<&[(String, String)]>,
    cap: u64,
) -> Verdict {
    let Facts {
        time_zone,
        flags,
        tools,
        settings,
        last_loaded,
    } = facts;
    let boxes = tools.map(|t| t.boxes.as_slice());
    let Some(body) = std::str::from_utf8(body)
        .ok()
        .and_then(|t| wtf16::parse(t).ok())
    else {
        return Verdict::Skip("body");
    };
    let project_id = body.get("projectId").as_str();
    let ctx_id = if project_id.is_none() {
        chat_prepare::retrieval::chat_project_id(body.get("chatId"))
    } else {
        None
    };
    if over_cap(
        user_dir,
        account_files(project_id.is_some() || ctx_id.is_some()),
        cap,
    ) {
        return Verdict::Skip("size");
    }
    let read = |name: &str| read_capped(&user_dir.join(name), cap).ok();
    let instructions = read("account-instructions.json");
    let memory = read("account-memory.json");
    let free_chats = match read_capped(&user_dir.join(server_projects::chats::FREE_CHATS_FILE), cap)
    {
        Ok(bytes) => chat_prepare::js::parse_file(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(JValue::Arr(Vec::new())),
        Err(_) => None,
    };
    let known = |name: &str| {
        PRIVATE_CORE_TOOLS.contains(&name)
            || boxes.is_some_and(|b| b.iter().any(|b| b.offers(name)))
    };
    let carry = |name: &str| is_public_tool_name(Some(name), boxes.unwrap_or_default());
    let is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || tools.is_some_and(|t| t.writes.contains(name))
            || !boxes.is_some_and(|b| b.iter().any(|b| b.offers(name)))
    };
    let in_app = |name: &str| tools.is_some_and(|t| t.in_app.contains(name));
    let projects = if project_id.is_some() || ctx_id.is_some() {
        server_projects::store::read_json(&user_dir.join(server_projects::store::PROJECTS_FILE))
            .ok()
            .flatten()
    } else {
        None
    };
    let find = |id: &str| -> Option<&JValue> {
        let JValue::Arr(list) = projects.as_ref()?.get("projects") else {
            return None;
        };
        list.iter().find(|p| p.get("id").as_str() == Some(id))
    };
    let project = project_id.and_then(find);
    let context_project = ctx_id.as_deref().and_then(find);
    let active_project = project.or(context_project);
    let prepared_ret = active_project.and_then(|p| {
        if matches!(p.get("files"), JValue::Arr(f) if !f.is_empty()) {
            let msg = body.get("message").as_str()?;
            crate::chat_prepare_native::prepare_project_files(user_dir, p, msg, "", false)
                .ok()
                .flatten()
        } else {
            None
        }
    });
    let effective_project = match (project, &prepared_ret) {
        (Some(_), Some(r)) => Some(&r.loaded.project),
        (Some(p), None) => Some(p),
        (None, _) => None,
    };
    let effective_context_project = match (context_project, &prepared_ret) {
        (Some(_), Some(r)) => Some(&r.loaded.project),
        (Some(p), None) => Some(p),
        (None, _) => None,
    };
    let roles = crate::auto_roles_routes::read_roles(user_dir);
    let extras = ShadowExtras {
        code_route: true,
        code_tasks,
        context_project: effective_context_project,
        retrieval: prepared_ret.as_ref().map(|r| r.as_shadow()),
        long_pairs,
    };
    compare_with(
        &ShadowTurn {
            body: &body,
            project: effective_project,
            roles: Some(&roles),
            last_loaded,
            frame,
            instructions: instructions.as_deref(),
            memory: memory.as_deref(),
            free_chats: free_chats.as_ref(),
            time_zone,
            chat_framing: flags.chat_framing,
            brain_context: flags.brain_context,
            history_cap: HISTORY_CAP,
            titles: true,
            workspace: true,
            settings: settings.map(|(effort_default, sampling_presets)| Settings {
                effort_default,
                sampling_presets,
            }),
            catalogue: boxes.map(|boxes| Catalogue {
                known_tool: &known,
                carry_orphan_tool: &carry,
                boxes,
                is_write: &is_write,
                in_app: &in_app,
            }),
        },
        &extras,
    )
}

/// `serverTimeZone()`: what Node's ICU resolves for the process, as measured with Node 22 (the N5
/// builder, 2026-11-14): a set `TZ` alone decides (a leading `:` and a `posix/` or `right/` prefix
/// dropped; an absolute path or an unknown name gives `undefined`, so `UTC`; an empty one
/// `Etc/Unknown`, which the time part states as `UTC`); unset, where the `/etc/localtime` link
/// finally points, else `/etc/timezone`, else `UTC`. Then V8's canonical `UTC` for the UTC and GMT
/// aliases. A link zone ICU maps to its canonical name (`US/Eastern` to `America/New_York`) is not
/// mapped here: the shadow then reports a diff in the system message.
pub fn server_time_zone() -> String {
    let tz = std::env::var_os("TZ").map(|v| v.to_string_lossy().into_owned());
    let localtime = std::fs::canonicalize("/etc/localtime")
        .ok()
        .and_then(|p| p.to_str().map(str::to_string));
    let timezone = std::fs::read_to_string("/etc/timezone").ok();
    let zone = zone_from(tz.as_deref(), localtime.as_deref(), timezone.as_deref());
    if chat_prepare::time::zone(&zone).is_some() {
        zone
    } else {
        "UTC".into()
    }
}

/// The names V8 resolves to `UTC` (ICU's `Etc/UTC` and `Etc/GMT` and their links).
const UTC_ALIASES: [&str; 18] = [
    "UTC",
    "Etc/UTC",
    "GMT",
    "Etc/GMT",
    "UCT",
    "Etc/UCT",
    "Universal",
    "Etc/Universal",
    "Zulu",
    "Etc/Zulu",
    "GMT0",
    "Etc/GMT0",
    "GMT+0",
    "Etc/GMT+0",
    "GMT-0",
    "Etc/GMT-0",
    "Greenwich",
    "Etc/Greenwich",
];

fn zone_from(tz: Option<&str>, localtime: Option<&str>, timezone: Option<&str>) -> String {
    let zone = match tz {
        Some(tz) => {
            let name = tz.strip_prefix(':').unwrap_or(tz);
            let name = name
                .strip_prefix("posix/")
                .or_else(|| name.strip_prefix("right/"))
                .unwrap_or(name);
            if name.is_empty() || name.starts_with('/') {
                "UTC".to_string()
            } else {
                name.to_string()
            }
        }
        None => localtime
            .and_then(|l| l.rsplit_once("zoneinfo/").map(|(_, z)| z.to_string()))
            .or_else(|| {
                timezone
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "UTC".into()),
    };
    if UTC_ALIASES.iter().any(|a| a.eq_ignore_ascii_case(&zone)) {
        "UTC".into()
    } else {
        zone
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_off_shadow_and_accounts() {
        assert_eq!(Switch::parse(None), Ok(Switch::Node));
        assert_eq!(Switch::parse(Some(" node ")), Ok(Switch::Node));
        assert_eq!(Switch::parse(Some("shadow")), Ok(Switch::All));
        assert_eq!(
            Switch::parse(Some("shadow:qa-1, qa-2")),
            Ok(Switch::Accounts(vec!["qa-1".into(), "qa-2".into()]))
        );
        for bad in ["native", "shadow:", "shadow:qa 1", "shadow:qa/1", "on"] {
            assert!(Switch::parse(Some(bad)).is_err(), "{bad}");
        }
        let s = Switch::parse(Some("shadow:qa-1")).unwrap();
        assert!(s.names("qa-1") && !s.names("qa-2"));
        assert!(!Switch::Node.names("qa-1"));
    }

    #[test]
    fn the_zone_is_read_as_icu_reads_it() {
        // Node 22 on the N5 builder (TZ=<value> node -p "Intl.DateTimeFormat().resolvedOptions().timeZone").
        assert_eq!(
            zone_from(Some("Europe/Berlin"), None, None),
            "Europe/Berlin"
        );
        assert_eq!(zone_from(Some(":Asia/Tokyo"), None, None), "Asia/Tokyo");
        assert_eq!(
            zone_from(Some("posix/Europe/Berlin"), None, None),
            "Europe/Berlin"
        );
        assert_eq!(
            zone_from(Some("right/Europe/Berlin"), None, None),
            "Europe/Berlin"
        );
        // undefined, then serverTimeZone's 'UTC'; an empty TZ is Etc/Unknown, stated as UTC.
        assert_eq!(
            zone_from(Some("/usr/share/zoneinfo/America/New_York"), None, None),
            "UTC"
        );
        assert_eq!(
            zone_from(Some(""), Some("/usr/share/zoneinfo/Europe/Paris"), None),
            "UTC"
        );
        assert_eq!(zone_from(Some("Etc/GMT+5"), None, None), "Etc/GMT+5");
        // TZ unset: the stock image links /etc/localtime to Etc/UTC, which V8 calls UTC.
        assert_eq!(
            zone_from(None, Some("/usr/share/zoneinfo/Etc/UTC"), None),
            "UTC"
        );
        assert_eq!(
            zone_from(
                None,
                Some("/usr/share/zoneinfo/Europe/Paris"),
                Some("Etc/UTC")
            ),
            "Europe/Paris"
        );
        assert_eq!(
            zone_from(None, None, Some("Australia/Adelaide\n")),
            "Australia/Adelaide"
        );
        assert_eq!(zone_from(None, Some("/etc/elsewhere"), None), "UTC");
        assert_eq!(zone_from(None, None, None), "UTC");
        for alias in [
            "Etc/GMT",
            "GMT",
            "UCT",
            "Etc/Universal",
            "Zulu",
            "GMT0",
            "Greenwich",
            "etc/utc",
        ] {
            assert_eq!(zone_from(Some(alias), None, None), "UTC", "{alias}");
        }
    }

    #[test]
    fn an_unreadable_body_is_skipped() {
        let dir = std::env::temp_dir();
        let frame = JValue::Null;
        let unknown = Facts {
            time_zone: "UTC",
            flags: Flags::default(),
            tools: None,
            settings: None,
            last_loaded: None,
        };
        assert_eq!(
            run(&dir, b"{not json", &frame, unknown),
            Verdict::Skip("body")
        );
        assert_eq!(run(&dir, b"{}", &frame, unknown), Verdict::Skip("frame"));
    }

    /// noevia#2980: no file of the account is read when one of those the shadow would read is over
    /// the cap; the project list only counts for a turn that names a project.
    #[test]
    fn an_account_file_over_the_cap_is_skipped_before_any_read() {
        let frame = JValue::Null;
        let unknown = Facts {
            time_zone: "UTC",
            flags: Flags::default(),
            tools: None,
            settings: None,
            last_loaded: None,
        };
        for name in account_files(false) {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(name), vec![b' '; 65]).unwrap();
            assert_eq!(
                run_capped(dir.path(), b"{}", &frame, unknown, 64),
                Verdict::Skip("size"),
                "{name}"
            );
            // At the cap it is read as before (this frame is then the reason).
            assert_eq!(
                run_capped(dir.path(), b"{}", &frame, unknown, 65),
                Verdict::Skip("frame"),
                "{name}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(server_projects::store::PROJECTS_FILE),
            vec![b' '; 65],
        )
        .unwrap();
        assert_eq!(
            run_capped(dir.path(), b"{}", &frame, unknown, 64),
            Verdict::Skip("frame"),
            "a free chat reads no project list"
        );
        assert_eq!(
            run_capped(
                dir.path(),
                br#"{"projectId":"qa-project"}"#,
                &frame,
                unknown,
                64
            ),
            Verdict::Skip("size")
        );
        // A file that grew after the size was looked at is not read past the cap either.
        let path = dir.path().join("account-memory.json");
        std::fs::write(&path, vec![b' '; 65]).unwrap();
        assert!(read_capped(&path, 64).is_err());
        assert_eq!(read_capped(&path, 65).unwrap().len(), 65);
    }

    /// noevia#2980 on the live path: the extended shadow (the one `spawn` runs) skips a turn whose
    /// account file is over the cap before any read, and reads one at the cap as before.
    #[test]
    fn the_extended_shadow_skips_an_account_file_over_the_cap() {
        let frame = JValue::Null;
        let unknown = Facts {
            time_zone: "UTC",
            flags: Flags::default(),
            tools: None,
            settings: None,
            last_loaded: None,
        };
        for name in account_files(false) {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(name), vec![b' '; 65]).unwrap();
            assert_eq!(
                run_extended_capped(dir.path(), b"{}", &frame, unknown, None, None, 64),
                Verdict::Skip("size"),
                "{name}"
            );
            assert_ne!(
                run_extended_capped(dir.path(), b"{}", &frame, unknown, None, None, 65),
                Verdict::Skip("size"),
                "{name}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(server_projects::store::PROJECTS_FILE),
            vec![b' '; 65],
        )
        .unwrap();
        assert_ne!(
            run_extended_capped(dir.path(), b"{}", &frame, unknown, None, None, 64),
            Verdict::Skip("size"),
            "a free chat reads no project list"
        );
        assert_eq!(
            run_extended_capped(
                dir.path(),
                br#"{"projectId":"qa-project"}"#,
                &frame,
                unknown,
                None,
                None,
                64
            ),
            Verdict::Skip("size")
        );
    }

    /// noevia#2980: a shadow that panics, and one that is not done in time, each leave their own
    /// verdict line; one that ends in time leaves its own.
    #[tokio::test]
    async fn a_panicked_and_a_late_shadow_are_each_reported() {
        let ok = tokio::task::spawn_blocking(|| Verdict::Match);
        assert_eq!(outcome(ok, Duration::from_secs(5)).await, Verdict::Match);
        let panicked = tokio::task::spawn_blocking(|| -> Verdict { panic!("qa shadow panic") });
        let verdict = outcome(panicked, Duration::from_secs(5)).await;
        assert_eq!(verdict, Verdict::Failed("panic"));
        assert_eq!(verdict.line(), "failed panic");
        let (release, held) = std::sync::mpsc::channel::<()>();
        let late = tokio::task::spawn_blocking(move || {
            let _ = held.recv();
            Verdict::Match
        });
        let verdict = outcome(late, Duration::from_millis(50)).await;
        assert_eq!(verdict, Verdict::Failed("deadline"));
        assert_eq!(verdict.line(), "failed deadline");
        drop(release);
    }

    /// Recorded free-chat hand-offs (crates/chat-prepare's node-shadow.v1.json) prepared from the files
    /// as core's workspace holds them: the account's instructions and memory and the free list.
    #[test]
    fn recorded_hand_offs_match_from_the_account_s_files() {
        let f = wtf16::parse(include_str!(
            "../../../crates/chat-prepare/tests/fixtures/node-shadow.v1.json"
        ))
        .unwrap();
        let JValue::Arr(turns) = f.get("turns") else {
            panic!("no turns")
        };
        let base = std::env::temp_dir().join(format!("qa-shadow-{}", std::process::id()));
        let (mut matched, mut framed) = (0, 0);
        for (i, t) in turns.iter().enumerate() {
            let frame = t.get("prepared");
            let input = t.get("input");
            if !frame.is_object() || t.get("threw").as_str().is_some() {
                continue;
            }
            let dir = base.join(i.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            // What Node's fs.writeFileSync wrote (a lone surrogate as U+FFFD).
            let write = |name: &str, v: &JValue| {
                if let Some(text) = v.as_str() {
                    let text: String = text
                        .chars()
                        .map(|c| {
                            if wtf16::lone_unit(c).is_some() {
                                '\u{FFFD}'
                            } else {
                                c
                            }
                        })
                        .collect();
                    std::fs::write(dir.join(name), text).unwrap();
                }
            };
            write("account-instructions.json", input.get("instructions"));
            if input.get("roles").is_object() {
                std::fs::write(
                    dir.join("auto-roles.json"),
                    wtf16::stringify(input.get("roles")).unwrap(),
                )
                .unwrap();
            }
            if let JValue::Arr(projects) = input.get("projects") {
                let file = JValue::Obj(vec![("projects".into(), JValue::Arr(projects.clone()))]);
                std::fs::write(
                    dir.join(server_projects::store::PROJECTS_FILE),
                    wtf16::stringify(&file).unwrap(),
                )
                .unwrap();
            }
            write("account-memory.json", input.get("memory"));
            if input.get("freeChats").is_object()
                || matches!(input.get("freeChats"), JValue::Arr(_))
            {
                let list = wtf16::stringify(input.get("freeChats")).unwrap();
                std::fs::write(dir.join(server_projects::chats::FREE_CHATS_FILE), list).unwrap();
            }
            let body = wtf16::stringify(input.get("body")).unwrap();
            let flags = Flags {
                chat_framing: input.get("chatFraming").as_bool(),
                brain_context: Some(false),
            };
            // The recorded allToolboxes() (ids and tool names), as the catalogue gives them.
            let names = |v: &JValue| -> Vec<String> {
                match v {
                    JValue::Arr(names) => names
                        .iter()
                        .filter_map(|n| n.as_str().map(str::to_string))
                        .collect(),
                    _ => Vec::new(),
                }
            };
            let boxes: Vec<Toolbox> = match input.get("toolboxes") {
                JValue::Arr(list) => list
                    .iter()
                    .map(|b| Toolbox {
                        id: b.get("id").as_str().unwrap().to_string(),
                        label: String::new(),
                        source: String::new(),
                        in_app: false,
                        server: None,
                        tools: match b.get("tools") {
                            JValue::Arr(names) => names
                                .iter()
                                .map(|n| {
                                    JValue::Obj(vec![
                                        ("type".into(), JValue::from("function")),
                                        (
                                            "function".into(),
                                            JValue::Obj(vec![("name".into(), n.clone())]),
                                        ),
                                    ])
                                })
                                .collect(),
                            _ => Vec::new(),
                        },
                        reads: Vec::new(),
                    })
                    .collect(),
                _ => Vec::new(),
            };
            // isWriteTool as core answered it per box.
            let writes: std::collections::HashSet<String> = match input.get("toolboxes") {
                JValue::Arr(list) => list.iter().flat_map(|b| names(b.get("writes"))).collect(),
                _ => Default::default(),
            };
            let tools = Tools {
                boxes,
                writes,
                // The names the recorded in-process server holds.
                in_app: names(input.get("inApp")).into_iter().collect(),
            };
            let tz = input.get("tz").as_str().unwrap();
            let rows = (
                input
                    .get("settings")
                    .get("reasoning_effort_default")
                    .clone(),
                input
                    .get("settings")
                    .get("auto_sampling_presets_enabled")
                    .clone(),
            );
            let known = Facts {
                time_zone: tz,
                flags,
                tools: Some(&tools),
                settings: Some(&rows),
                last_loaded: input.get("lastLoaded").as_str(),
            };
            let verdict = run(&dir, body.as_bytes(), frame, known);
            let name = t.get("name").as_str().unwrap_or_default();
            // The recorded turns made to be skipped (what is not ported yet) say why; all others match.
            let skipped = [
                ("project_files_skipped", "files"),
                ("project_shared_context_skipped", "shared-context"),
                ("project_assets_skipped", "assets"),
                ("free_chat_context_project_skipped", "context-project"),
                ("project_context_high_skipped", "context-profile"),
            ];
            if let Some((_, reason)) = skipped.iter().find(|(n, _)| *n == name) {
                assert_eq!(verdict, Verdict::Skip(reason), "{name}");
                continue;
            }
            // A Manual turn without a project model: everything but the model is compared (P7d).
            assert!(
                matches!(verdict, Verdict::Match | Verdict::Skip("manual-default")),
                "{name}: {}",
                verdict.line()
            );
            if name.starts_with("auto_") || name.starts_with("project_own_model") {
                assert_eq!(verdict, Verdict::Match, "{name}");
            }
            // Without the catalogue and the settings rows: a history that needs the catalogue is skipped, and
            // a turn whose compared fields are all core's says the settings were not read.
            let unknown = Facts {
                tools: None,
                settings: None,
                last_loaded: None,
                ..known
            };
            let without = run(&dir, body.as_bytes(), frame, unknown);
            assert!(
                matches!(without, Verdict::Skip("tool-history" | "settings")),
                "{}: {}",
                t.get("name").as_str().unwrap_or_default(),
                without.line()
            );
            if matches!(verdict, Verdict::Match | Verdict::Skip("manual-default")) {
                matched += 1;
                let system = wtf16::stringify(frame.get("messages")).unwrap_or_default();
                framed += usize::from(system.contains("Chat frame (set by the user)"));
            }
        }
        let _ = std::fs::remove_dir_all(&base);
        assert!(
            matched >= 150 && framed >= 5,
            "{matched} matched, {framed} framed"
        );
    }
}

#[cfg(all(test, feature = "rust-storage-reads"))]
mod holder_tests {
    use super::in_app_names;
    use crate::mcp_discovery::ServerInfo;

    fn server(id: &str, auth: &str) -> ServerInfo {
        ServerInfo {
            id: id.into(),
            auth: auth.into(),
            directory: false,
            error: None,
            tool_count: None,
            tools: Vec::new(),
            tools_truncated: false,
        }
    }

    fn offers(list: &[(&str, &[&str])]) -> std::collections::HashMap<String, Vec<String>> {
        list.iter()
            .map(|(n, ids)| (n.to_string(), ids.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    fn sorted(set: std::collections::HashSet<String>) -> Vec<String> {
        let mut v: Vec<String> = set.into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn the_first_configured_server_offering_a_name_holds_it() {
        // An outside server configured before the in-process one wins the name it shares.
        let servers = [server("qa-docs", "none"), server("noevia", "internal")];
        let o = offers(&[
            ("project_append_file", &["qa-docs", "noevia"]),
            ("project_replace_text", &["noevia", "qa-docs"]),
            ("project_list_files", &["noevia"]),
            ("qa_docs_read", &["qa-docs"]),
        ]);
        assert_eq!(
            sorted(in_app_names(&servers, &o)),
            ["project_list_files", "project_replace_text"]
        );
    }

    #[test]
    fn without_an_in_process_server_no_name_is_held_by_it() {
        let servers = [server("qa-docs", "none"), server("noevia", "oauth")];
        let o = offers(&[("project_append_file", &["noevia"])]);
        assert!(in_app_names(&servers, &o).is_empty());
    }

    #[test]
    fn the_first_internal_server_is_the_in_process_one() {
        let servers = [
            server("qa-search", "none"),
            server("noevia", "internal"),
            server("noevia-2", "internal"),
        ];
        let o = offers(&[
            ("project_append_file", &["noevia-2"]),
            ("project_replace_text", &["noevia"]),
        ]);
        assert_eq!(sorted(in_app_names(&servers, &o)), ["project_replace_text"]);
    }
}
