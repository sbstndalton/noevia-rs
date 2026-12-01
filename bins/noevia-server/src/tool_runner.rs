//! Chat executor slice 2, the native tool runner for write tools (`NOEVIA_RUST_TOOL_EXEC=<families>`, strict,
//! unset by default): a native turn's tool call run in this process instead of through core's
//! `POST /internal/chat/tools/execute`, for the families whose effect this front already performs for core:
//!
//! - `drive`: the chat's Google Drive tools (gdrive_tools.rs; needs `NOEVIA_RUST_DRIVE_TOOLS=1`), and the
//!   card target of a Drive write (`/internal/chat/tools/target`);
//! - `page-save`: the coworker conversation's `space_page_save` (specialists_routes.rs).
//!
//! Core was only a relay for these: it sent the call back to this front with a write-fence lease and
//! answered the lease (`/internal/chat/tools/fence`) before every effect. Here the same checks run without
//! the round trips, in core's order (rust-chat-native.cjs `createToolBridge`, the execute handler):
//!
//! 1. [`plan`], before anything else and never revisited: tool-dispatch's `route` (core's `runToolCall`
//!    order) names the family from the call's own `allowed` and `routes`. Anything this runner does not
//!    run is core's exactly as before ([`Plan::Core`]).
//! 2. the account stands and the project exists (core's `asUser` and `getProject`: 404 otherwise);
//! 3. admission ([`crate::turn_fence::admit_execute`], replayed against core's recorded answers): a grant
//!    handle is taken out first (single use), a once-only tool never runs under a grant, a write never runs
//!    unfenced, a held call needs its approval time, and a call carrying a turn fence runs only inside it;
//! 4. the grant is redeemed (chat_grants.rs), the turn fence asked again, and the executor runs with ONE
//!    composed write fence it asks right before every outbound effect, each retry included: the turn's
//!    token is the chat's newest, the chat is not deleted, the call is not stopped, the held approval is in
//!    force and the grant's dispatch fence is open.
//!
//! Exactly once: native or core is decided once per call, before any effect. Once the executor was entered
//! its answer is the call's answer: nothing here retries it or hands it to core afterwards, and the
//! executor runs to its end on its own task whatever happens to the turn. A fence found closed at the send
//! answers "not run" (not counted), as core's `tool-write-fence.cjs` does.
//!
//! Tenant: every step runs for the turn's own account id (the session's), never a value from the call.
//! Nothing here logs an argument, an id, a token or a tool's text.

use crate::chat_grants::{self, DispatchFence, Redeemed, Ticketed};
use crate::turn_fence::{
    admit_execute, safe_chat_id, Admission, ExecuteFacts, ExecuteFence, FenceCall, GrantAsk,
};
use crate::write_fence::WriteFence;
use crate::App;
use chat_turn::host::{Ran, Target, ToolRun};
use js_json::{wtf16, JValue};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The switch.
pub const SWITCH: &str = "NOEVIA_RUST_TOOL_EXEC";
/// What a start is refused with (the value is never echoed).
pub const INVALID: &str =
    "NOEVIA_RUST_TOOL_EXEC must be unset, 0 or a comma list of: drive, page-save, mcp";
/// specialist-page-save.cjs `NAME`.
pub const PAGE_SAVE: &str = "space_page_save";
/// gdrive-tools.cjs: what the model is told when this front could not run a Drive tool.
pub const DRIVE_UNAVAILABLE: &str =
    "ERROR: Google Drive is unavailable right now. Try again in a moment.";
pub const DRIVE_UNKNOWN: &str = "ERROR: the Google Drive tool did not report back, so it may or may not have run. Check before calling it again.";
pub const DRIVE_REFUSED: &str = "ERROR: this Google Drive call was refused before it ran, so nothing was changed. Do not repeat it unchanged.";
/// gdrive-tools.cjs `describeTarget`: a target this front could not name.
pub const DRIVE_NO_TARGET: &str = "Google Drive could not be reached";
/// rust-chat-native.cjs: a target lookup that could not be made.
pub const LOOKUP_FAILED: &str = "The file this would change could not be looked up";
/// The bridge's caps (rust-chat-native.cjs `text`, `names`, the routes check).
const ID_CAP: usize = 200;
const CHAT_ID_CAP: usize = 400;
const LIST_CAP: usize = 2000;
/// The bridge reads at most 16 MiB; a call anywhere near it is core's (its 400).
const ARGS_CAP: usize = 8 * 1024 * 1024;

/// The families this front runs itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Families {
    pub drive: bool,
    pub page_save: bool,
    pub mcp: bool,
}

impl Families {
    /// Strict: unset, empty or `0` is none; else a comma list of the known names, each once. Anything else
    /// refuses the start.
    pub fn parse(raw: Option<&str>) -> Result<Families, String> {
        let raw = match raw {
            None | Some("") | Some("0") => return Ok(Families::default()),
            Some(v) => v,
        };
        let mut f = Families::default();
        for name in raw.split(',') {
            let slot = match name {
                "drive" => &mut f.drive,
                "page-save" => &mut f.page_save,
                "mcp" => &mut f.mcp,
                _ => return Err(INVALID.to_owned()),
            };
            if *slot {
                return Err(INVALID.to_owned());
            }
            *slot = true;
        }
        Ok(f)
    }

    pub fn any(self) -> bool {
        self.drive || self.page_save || self.mcp
    }

    /// The line printed at start when a family is on (no secrets).
    pub fn startup_note(self, turn_fence: bool, drive_tools: bool, grants: bool) -> Option<String> {
        if !self.any() {
            return None;
        }
        let mut names = Vec::new();
        if self.drive {
            names.push("drive");
        }
        if self.page_save {
            names.push("page-save");
        }
        if self.mcp {
            names.push("mcp");
        }
        let mut note = format!(
            "noevia-server: a native turn's tool calls of these families run in this process ({SWITCH}): {}",
            names.join(", ")
        );
        if !turn_fence {
            note.push_str("; inert without NOEVIA_RUST_TURN_FENCE=1 (the turn-fence owner)");
        }
        if self.drive && !drive_tools {
            note.push_str("; drive is inert without NOEVIA_RUST_DRIVE_TOOLS=1");
        }
        if !grants {
            note.push_str(
                "; a call under \"Allow for this chat\" stays core's without NOEVIA_RUST_CHAT_GRANTS=1",
            );
        }
        Some(note)
    }
}

/// What the front knows when a call arrives, besides the call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub families: Families,
    /// This front runs Drive tools (`NOEVIA_RUST_DRIVE_TOOLS=1` and a Drive broker).
    pub drive_ready: bool,
    /// This front runs MCP tools (`NOEVIA_RUST_MCP_CALLS=1`, an MCP broker and a discovery snapshot).
    pub mcp_ready: bool,
    /// The turn-fence owner exists (`NOEVIA_RUST_TURN_FENCE=1`).
    pub owner: bool,
    /// The call names a grant, and whether grant handles are this front's (`NOEVIA_RUST_CHAT_GRANTS=1`).
    pub grant: Option<bool>,
}

/// Where one call runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// core's execute bridge, exactly as before.
    Core,
    /// Refused before any executor (core's `runToolCall` texts): failed, counted.
    Refused(String),
    /// A Drive tool, with its parsed arguments.
    Drive { args: JValue, write: bool },
    /// The coworker page save.
    PageSave(JValue),
    /// An MCP tool call (routed from the offer's `routes` or the front's discovery snapshot).
    Mcp {
        server: Option<String>,
        args: JValue,
        write: bool,
    },
}

impl Plan {
    fn write(&self) -> bool {
        match self {
            Plan::Drive { write, .. } | Plan::Mcp { write, .. } => *write,
            Plan::PageSave(_) => true,
            Plan::Core | Plan::Refused(_) => false,
        }
    }
}

fn within(v: &str, cap: usize) -> bool {
    wtf16::len(v) <= cap
}

/// Whether the call fits what core's bridge would read (anything else is core's own 400).
fn fits(run: &ToolRun) -> bool {
    !run.name.is_empty()
        && within(&run.name, ID_CAP)
        && run.args.len() <= ARGS_CAP
        && run.allowed.len() <= LIST_CAP
        && run.allowed.iter().all(|a| within(a, ID_CAP))
        && run.routes.len() <= LIST_CAP
        && run
            .routes
            .iter()
            .all(|(a, b)| within(a, ID_CAP) && within(b, ID_CAP))
        && within(&run.exchange_key, ID_CAP)
        && run
            .chat_key
            .as_deref()
            .is_none_or(|k| within(k, CHAT_ID_CAP))
        && run
            .project_id
            .as_deref()
            .is_none_or(|p| !p.is_empty() && within(p, ID_CAP))
}

/// The Drive tool names (`driveTools.names`).
fn drive_names() -> Vec<String> {
    drive_tools::TOOLS
        .iter()
        .map(|t| t.name().to_owned())
        .collect()
}

/// Where `run` goes. Pure: the same call and facts always give the same plan.
pub fn plan(run: &ToolRun, facts: &Facts) -> Plan {
    plan_with_mcp(run, facts, None, |_| true)
}

/// [`plan`], with the front's discovered MCP tool names and fail-closed write classifier.
pub fn plan_with_mcp(
    run: &ToolRun,
    facts: &Facts,
    mcp_names: Option<&HashSet<String>>,
    mcp_write: impl Fn(&str) -> bool,
) -> Plan {
    if !facts.families.any() || !fits(run) {
        return Plan::Core;
    }
    // A grant handle that is not this front's is core's to take out. An approved project file edit
    // belongs to the in-app MCP server, so without the MCP family enabled it stays core's.
    if facts.grant == Some(false)
        || (run.edit_target.is_some() && !(facts.families.mcp && facts.mcp_ready))
    {
        return Plan::Core;
    }
    let allowed: HashSet<String> = run.allowed.iter().cloned().collect();
    let drive = drive_names();
    // specialist-page-save.cjs `appliesTo`: a coworker's backing project.
    let coworker = run
        .project_id
        .as_deref()
        .is_some_and(|p| p.starts_with(server_projects::store::SPECIALIST_PREFIX));
    let mcp_set = (facts.families.mcp && facts.mcp_ready)
        .then_some(mcp_names)
        .flatten();
    let offer = tool_dispatch::Offer {
        allowed: Some(&allowed),
        routes: Some(&run.routes),
        specialist: coworker.then_some(PAGE_SAVE),
        kiwix: &[],
        drive: &drive,
        mcp: mcp_set,
    };
    match tool_dispatch::route(&run.name, &run.args, &offer) {
        // Only what core refuses before it looks at any executor: a name this front does not know may be
        // an MCP tool (when MCP is off), the encyclopedia's or unknown, which core decides.
        tool_dispatch::Route::Refused(text) if !text.starts_with("ERROR: unknown tool ") => {
            Plan::Refused(text)
        }
        tool_dispatch::Route::Specialist(args)
            if run.edit_target.is_none() && facts.families.page_save && facts.owner =>
        {
            Plan::PageSave(args)
        }
        tool_dispatch::Route::Drive(args)
            if run.edit_target.is_none()
                && facts.families.drive
                && facts.drive_ready
                && facts.owner =>
        {
            match drive_tools::Tool::from_name(&run.name) {
                Some(tool) => Plan::Drive {
                    args,
                    write: tool.is_write(),
                },
                None => Plan::Core,
            }
        }
        tool_dispatch::Route::Mcp { server, args }
            if facts.families.mcp && facts.mcp_ready && facts.owner =>
        {
            Plan::Mcp {
                server,
                args,
                write: mcp_write(&run.name),
            }
        }
        _ => Plan::Core,
    }
}

/// The turn fence a call carries (chat_native.rs builds the same for core's bridge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFence {
    /// The chat the token was taken for.
    pub chat: String,
    pub token: String,
    /// The held card's answer time (`Some` exactly when the call is held).
    pub approved_at: Option<i64>,
}

/// One call and its turn.
pub struct Call {
    pub app: Arc<App>,
    pub user: String,
    pub data_dir: PathBuf,
    pub user_dir: PathBuf,
    pub run: ToolRun,
    pub fence: Option<TurnFence>,
    /// The call a card answered after the client left.
    pub held: bool,
    /// The call's cancellation (core's abort signal): the client left and the turn holds no late approval.
    pub stopped: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// How a native call ended, and whether core's `recordToolUse` counts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub ran: Ran,
    pub count: bool,
}

fn ended(ran: Ran) -> Ended {
    Ended { ran, count: false }
}

fn done(outcome: tool_dispatch::Outcome) -> Ended {
    Ended {
        count: tool_dispatch::counted_by_core(&outcome),
        ran: Ran::Done {
            text: outcome.text,
            failed: outcome.failed,
            not_run: outcome.not_run,
        },
    }
}

#[cfg(feature = "rust-storage-reads")]
fn mcp_stack_ready(app: &Arc<App>) -> bool {
    app.config.mcp.calls && app.mcp.is_some() && crate::mcp_discovery_backend::handle(app).is_some()
}

#[cfg(not(feature = "rust-storage-reads"))]
fn mcp_stack_ready(_app: &Arc<App>) -> bool {
    false
}

/// What the plan needs to know of the front for `call`.
pub fn facts(app: &Arc<App>, run: &ToolRun) -> Facts {
    let families = app.config.tool_exec;
    Facts {
        families,
        drive_ready: families.drive && app.config.google.tools && crate::gdrive::of(app).is_some(),
        mcp_ready: families.mcp && mcp_stack_ready(app),
        owner: app.turn_fences.is_some(),
        // With the grants in this process every handle a native turn holds was minted here (its grant check
        // never asks core), so a handle this desk does not know is spent, expired or forged: refused at the
        // admission, never sent on.
        grant: run.grant.as_ref().map(|_| app.config.chat_grants),
    }
}

/// core `mcp-wiring.cjs` `routeMcpTool(name, serverId)`: routes by `(server, name)` over the discovery
/// snapshot; refuses an unrouted name offered by more than one server rather than guessing.
#[cfg(feature = "rust-storage-reads")]
pub fn route_mcp_tool(
    snap: &crate::mcp_discovery_actor::Snapshot,
    name: &str,
    server_id: Option<&str>,
) -> Result<String, String> {
    let mut servers: Vec<&str> = Vec::new();
    for entry in &snap.offers {
        if entry.name == name && !servers.contains(&entry.server.as_str()) {
            servers.push(entry.server.as_str());
        }
    }
    if let Some(sid) = server_id {
        if servers.contains(&sid) {
            return Ok(sid.to_owned());
        }
        return Err(format!(
            "ERROR: unknown tool \"{name}\" on MCP server \"{sid}\""
        ));
    }
    if servers.len() > 1 {
        eprintln!(
            "[mcp] refused a call to \"{name}\" without a server: offered by multiple MCP servers"
        );
        return Err(format!(
            "ERROR: tool \"{name}\" is offered by more than one MCP server, so it was not run."
        ));
    }
    servers
        .first()
        .map(|s| (*s).to_owned())
        .ok_or_else(|| format!("ERROR: unknown tool \"{name}\""))
}

/// Fail-closed write classifier matching core `toolboxes.cjs` `isWriteTool` over `allToolboxes()`
/// (built-in boxes + connector boxes + offered MCP boxes): a tool is a WRITE if it is
/// `space_page_save`, or listed outside `reads` in ANY offered box (built-in or MCP), or not listed
/// in `reads` of any offered box, or if any MCP server positively claims `readOnlyHint: false`.
#[cfg(feature = "rust-storage-reads")]
pub fn mcp_is_write(
    snap: &crate::mcp_discovery_actor::Snapshot,
    offered: &dyn Fn(&str) -> bool,
    name: &str,
) -> bool {
    mcp_is_write_with_builtins(snap, false, offered, name)
}

/// [`mcp_is_write`], with explicit `kiwix` flag (whether the built-in `offline-wikipedia` box is active).
#[cfg(feature = "rust-storage-reads")]
pub fn mcp_is_write_with_builtins(
    snap: &crate::mcp_discovery_actor::Snapshot,
    kiwix: bool,
    offered: &dyn Fn(&str) -> bool,
    name: &str,
) -> bool {
    if name == PAGE_SAVE {
        return true;
    }
    let builtins = crate::chat_facts_native::builtin_boxes(kiwix, offered);
    let mcp_boxes = snap
        .boxes
        .iter()
        .filter(|b| b.get("id").as_str().is_some_and(offered));
    let all_boxes: Vec<&JValue> = builtins.into_iter().chain(mcp_boxes).collect();
    let mut writes: HashSet<&str> = HashSet::new();
    let mut read_only: HashSet<&str> = HashSet::new();
    for b in &all_boxes {
        let reads: HashSet<&str> = match b.get("reads") {
            JValue::Arr(items) => items.iter().filter_map(JValue::as_str).collect(),
            _ => HashSet::new(),
        };
        if let JValue::Arr(tools) = b.get("tools") {
            for t in tools {
                if let Some(tname) = t
                    .get("function")
                    .get("name")
                    .as_str()
                    .filter(|n| !n.is_empty())
                {
                    if !reads.contains(tname) {
                        writes.insert(tname);
                    }
                }
            }
        }
    }
    for b in &all_boxes {
        if let JValue::Arr(items) = b.get("reads") {
            for item in items {
                if let Some(rname) = item.as_str() {
                    if !writes.contains(rname) {
                        read_only.insert(rname);
                    }
                }
            }
        }
    }
    if !read_only.contains(name) {
        return true;
    }
    // Believe any server's positive "not read-only" over the manifest (fail closed).
    snap.offers
        .iter()
        .any(|e| e.name == name && e.read_only == Some(false))
}

/// Whether the project exists for the account (core's `getProject` in the bridge: 404 otherwise).
fn project_exists(data_dir: &Path, user: &str, id: &str) -> bool {
    let ctx = server_projects::Ctx {
        data_dir,
        user_id: user,
        switch: server_store::RustProjects::owned(),
        now_ms: crate::identity::now_ms(),
    };
    matches!(
        server_projects::originals::project(ctx, id),
        Ok((_, Some(_)))
    )
}

/// The chat's tombstone, as the fence reads it: unreadable is deleted (closed).
async fn deleted(user_dir: PathBuf, chat: String) -> bool {
    tokio::task::spawn_blocking(move || {
        server_projects::transcript::tombstoned(&user_dir, &chat).unwrap_or(true)
    })
    .await
    .unwrap_or(true)
}

/// The admission of one call (step 3 of the module docs) against the owner's fences and the desk's handles.
/// `front_owned`: this front owns the turn fences, so a write with no chat id is never run unfenced (core's
/// rule since port-15 step C; the recorded fixture predates it and is replayed with `false`).
pub fn admit<G>(
    fences: &crate::turn_fence::TurnFences,
    handles: &mut crate::turn_fence::GrantHandles<G>,
    call: &ExecuteFacts,
    deleted: bool,
    now: i64,
    front_owned: bool,
) -> Admission<G> {
    let admission = admit_execute(fences, handles, call, deleted, now);
    let no_chat = call
        .chat_key
        .as_deref()
        .map(safe_chat_id)
        .is_none_or(|c| c.is_empty());
    match admission {
        Admission::Proceed { .. } if front_owned && call.write && no_chat => Admission::Aborted,
        other => other,
    }
}

#[cfg(feature = "rust-storage-reads")]
type McpContext = Option<(
    Arc<crate::mcp_discovery_backend::Handle>,
    Arc<crate::mcp_discovery_actor::Snapshot>,
)>;

#[cfg(not(feature = "rust-storage-reads"))]
type McpContext = ();

/// Runs `call` here when [`plan`] says so. `None`: core's bridge, as before.
pub async fn run(call: Call) -> Option<Ended> {
    let mut facts = facts(&call.app, &call.run);
    #[cfg(feature = "rust-storage-reads")]
    let (mcp_ctx, plan) = if facts.mcp_ready {
        let ctx = match crate::mcp_discovery_backend::handle(&call.app) {
            Some(handle) => crate::mcp_discovery::discovered(handle)
                .await
                .map(|snap| (Arc::clone(handle), snap)),
            None => None,
        };
        match &ctx {
            Some((handle, snap)) => {
                let kiwix = if std::env::var("KIWIX_URL")
                    .ok()
                    .is_some_and(|u| crate::chat_facts_native::kiwix_url_ok(&u))
                {
                    let app_k = Arc::clone(&call.app);
                    tokio::task::spawn_blocking(move || {
                        crate::chat_facts_native::kiwix_active(&app_k)
                    })
                    .await
                    .unwrap_or(false)
                } else {
                    false
                };
                let names: HashSet<String> = snap.offers.iter().map(|e| e.name.clone()).collect();
                let planned = plan_with_mcp(&call.run, &facts, Some(&names), |name| {
                    mcp_is_write_with_builtins(snap, kiwix, &|id| handle.offered(id), name)
                });
                (ctx, planned)
            }
            None => {
                facts.mcp_ready = false;
                (None, plan(&call.run, &facts))
            }
        }
    } else {
        (None, plan(&call.run, &facts))
    };
    #[cfg(not(feature = "rust-storage-reads"))]
    let (mcp_ctx, plan) = {
        facts.mcp_ready = false;
        ((), plan(&call.run, &facts))
    };
    if plan == Plan::Core {
        return None;
    }
    Some(run_planned(call, plan, mcp_ctx).await)
}

async fn run_planned(call: Call, plan: Plan, mcp_ctx: McpContext) -> Ended {
    let Call {
        app,
        user,
        data_dir,
        user_dir,
        run,
        fence,
        held,
        stopped,
    } = call;
    // core's asUser and getProject, before anything is taken out or run.
    {
        let (data, u, project) = (data_dir.clone(), user.clone(), run.project_id.clone());
        let found = tokio::task::spawn_blocking(move || {
            if !crate::project_file_read::account_active(&data, &u) {
                return Err("no such account");
            }
            match project {
                Some(p) if !project_exists(&data, &u, &p) => Err("no such project"),
                _ => Ok(()),
            }
        })
        .await
        .unwrap_or(Err("the tool bridge failed"));
        if let Err(why) = found {
            return ended(Ran::Threw(why.to_owned()));
        }
    }
    let write = plan.write();
    let desk = app.config.chat_grants.then(|| chat_grants::desk(&app));
    let call_facts = ExecuteFacts {
        user: user.clone(),
        chat_key: run.chat_key.clone().filter(|k| !k.is_empty()),
        write,
        never_standing: run.name == PAGE_SAVE,
        held,
        fence: fence.as_ref().map(|f| ExecuteFence {
            chat: safe_chat_id(&f.chat),
            token: f.token.clone(),
            approved_at: f.approved_at,
        }),
        grant: run.grant.as_ref().map(|g| GrantAsk {
            handle: g.handle.clone(),
            chat: g.chat.clone(),
            scope: g.scope.clone(),
        }),
        exchange_key: Some(run.exchange_key.clone()),
        redeem_available: desk.is_some(),
    };
    let fence_chat = call_facts.fence.as_ref().map(|f| f.chat.clone());
    let gone = match &fence_chat {
        Some(chat) => deleted(user_dir.clone(), chat.clone()).await,
        None => false,
    };
    let Some(owner) = app.turn_fences.clone() else {
        // Only a refusal is planned without the owner; it still takes its grant handle out.
        if let (Some(desk), Some(g)) = (&desk, &call_facts.grant) {
            desk.discard(&g.handle);
        }
        return match plan {
            Plan::Refused(text) => done(tool_dispatch::refused(text)),
            _ => ended(Ran::Unavailable),
        };
    };
    let admission = owner.with_fences(|fences, wall| match &desk {
        Some(desk) => {
            desk.with_handles(|handles| admit(fences, handles, &call_facts, gone, wall, true))
        }
        // No grants here: [`plan`] left every call naming one to core.
        None => admit(
            fences,
            &mut crate::turn_fence::GrantHandles::<Ticketed>::new(),
            &call_facts,
            gone,
            wall,
            true,
        ),
    });
    let ticket = match admission {
        // A poisoned owner answers nothing: not run.
        None => return ended(Ran::Aborted),
        Some(Admission::Refused) => return ended(Ran::Refused),
        Some(Admission::Unavailable) => return ended(Ran::Unavailable),
        Some(Admission::Aborted) => return ended(Ran::Aborted),
        Some(Admission::Proceed { grant }) => grant,
    };
    if let Plan::Refused(text) = plan {
        return done(tool_dispatch::refused(text));
    }
    // The grant, redeemed after the final checks with the call's final binding.
    let mut dispatch: Option<DispatchFence> = None;
    if let (Some(ticket), Some(g)) = (ticket, &run.grant) {
        let Ok(binding) =
            serde_json::from_str::<serde_json::Value>(&chat_turn::js::stringify(&g.binding))
        else {
            return ended(Ran::Refused);
        };
        match chat_grants::redeem(&app, &data_dir, &user, &g.chat, &g.scope, &binding, ticket).await
        {
            Redeemed::Fence(f, _) => {
                // An exchange stopped while the grant was redeemed runs nothing.
                if stopped() {
                    f.retire();
                    return ended(Ran::Aborted);
                }
                // The answer came too late to act on.
                if !f.open() {
                    f.retire();
                    return ended(Ran::Unavailable);
                }
                dispatch = Some(f);
            }
            Redeemed::Refused => return ended(Ran::Refused),
            Redeemed::Unavailable => return ended(Ran::Unavailable),
        }
    }
    // The call's one fence: asked afresh before every effect, nothing awaited after it but the effect.
    let composed = call_facts.fence.clone().map(|f| {
        let (owner, user, user_dir, stopped, dispatch) = (
            Arc::clone(&owner),
            user.clone(),
            user_dir.clone(),
            Arc::clone(&stopped),
            dispatch.clone(),
        );
        let held = held.then_some(f.approved_at);
        WriteFence::new(move || {
            let (owner, user, user_dir, stopped, dispatch, f) = (
                Arc::clone(&owner),
                user.clone(),
                user_dir.clone(),
                Arc::clone(&stopped),
                dispatch.clone(),
                f.clone(),
            );
            Box::pin(async move {
                let gone = deleted(user_dir, f.chat.clone()).await;
                // Read last, with no await after it: the answer is as fresh as the effect it allows.
                let check = FenceCall {
                    deleted: gone,
                    aborted: stopped(),
                    held,
                    inner_open: dispatch.as_ref().map(DispatchFence::open),
                };
                owner
                    .with_fences(|fences, wall| {
                        fences.fence_open(&user, &f.chat, &f.token, check, wall)
                    })
                    .unwrap_or(false)
            })
        })
    });
    // A grant without a turn fence is fenced by its dispatch fence alone.
    let composed = composed.or_else(|| {
        dispatch.clone().map(|d| {
            let stopped = Arc::clone(&stopped);
            WriteFence::new(move || {
                let open = !stopped() && d.open();
                Box::pin(async move { open })
            })
        })
    });
    let retire = |d: &Option<DispatchFence>| {
        if let Some(d) = d {
            d.retire();
        }
    };
    // tool-write-fence.cjs `send`: asked as the call is sent.
    if let Some(f) = &composed {
        if !f.open().await {
            retire(&dispatch);
            return done(tool_dispatch::fence_refused());
        }
    }
    // On its own task: the executor ends by itself whatever becomes of the turn, and a panic in it is this
    // call's failure only.
    let task = {
        let (app, user, data_dir, run, composed, stopped) = (
            Arc::clone(&app),
            user.clone(),
            data_dir.clone(),
            run.clone(),
            composed.clone(),
            Arc::clone(&stopped),
        );
        tokio::spawn(async move {
            match plan {
                Plan::Drive { args, .. } => drive(&app, &user, &run, args, composed).await,
                Plan::PageSave(args) => page_save(&data_dir, &user, &run, &args, composed).await,
                Plan::Mcp {
                    server,
                    args,
                    write,
                } => {
                    mcp_execute(
                        &app, &user, &run, server, args, write, composed, stopped, mcp_ctx,
                    )
                    .await
                }
                Plan::Core | Plan::Refused(_) => Executed::Text(String::new()),
            }
        })
    };
    let executed = task.await;
    retire(&dispatch);
    match executed {
        Ok(Executed::Fenced) => done(tool_dispatch::fence_refused()),
        Ok(Executed::Text(text)) => {
            // A refusal the fence gave inside the executor wins over whatever text came back.
            if composed.as_ref().is_some_and(WriteFence::refused) {
                done(tool_dispatch::fence_refused())
            } else {
                done(tool_dispatch::finish(text, false))
            }
        }
        // tool-exchange.cjs callError: the executor's failure is the call's result.
        Err(_) => ended(Ran::Threw("the tool bridge failed".to_owned())),
    }
}

/// What an executor answered.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Executed {
    Text(String),
    /// Refused at the call's closed write fence: not run.
    Fenced,
}

/// Runs one MCP tool call natively over [`crate::mcp_call::call_native`] with the composed write fence
/// carried to `tools/call` (each retry included) and any in-process write, plus Nextcloud pass-through
/// headers from the front's storage table and core's result reducer.
#[cfg(feature = "rust-storage-reads")]
#[allow(clippy::too_many_arguments)]
async fn mcp_execute(
    app: &Arc<App>,
    user: &str,
    run: &ToolRun,
    server: Option<String>,
    args: JValue,
    write: bool,
    fence: Option<WriteFence>,
    stopped: Arc<dyn Fn() -> bool + Send + Sync>,
    mcp_ctx: McpContext,
) -> Executed {
    let Some((handle, snap)) = mcp_ctx else {
        return Executed::Text(format!(
            "ERROR calling {}: {}",
            run.name,
            crate::mcp_call::UNAVAILABLE
        ));
    };
    let Some(mcp) = app.mcp.as_ref().map(Arc::clone) else {
        return Executed::Text(format!(
            "ERROR calling {}: {}",
            run.name,
            crate::mcp_call::UNAVAILABLE
        ));
    };
    let server_id = match route_mcp_tool(&snap, &run.name, server.as_deref()) {
        Ok(id) => id,
        Err(msg) => return Executed::Text(msg),
    };
    let server_auth = snap
        .server(&server_id)
        .map(|f| f.spec.auth.as_str())
        .unwrap_or("");
    let has_edit_target = run.edit_target.as_deref().is_some_and(|t| !t.is_empty());
    let nextcloud = if server_auth == "nextcloud" && !has_edit_target {
        let (app2, u, origins) = (
            Arc::clone(app),
            user.to_owned(),
            handle.nextcloud_origins.clone(),
        );
        tokio::task::spawn_blocking(move || {
            crate::mcp_call::resolve_nextcloud_headers(&app2, &u, &origins)
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let request = crate::mcp_call::Request {
        user: user.to_owned(),
        workspace_user: Some(user.to_owned()),
        server: server_id,
        name: run.name.clone(),
        arguments: args,
        project: run.project_id.clone(),
        edit_target: run.edit_target.clone(),
        write,
        nextcloud,
        write_fence: None,
    };
    match crate::mcp_call::call_native(app, &mcp, &request, fence, stopped).await {
        crate::mcp_call::NativeCall::Fenced => Executed::Fenced,
        crate::mcp_call::NativeCall::Unavailable => Executed::Text(format!(
            "ERROR calling {}: {}",
            run.name,
            crate::mcp_call::UNAVAILABLE
        )),
        crate::mcp_call::NativeCall::Answer(answer) => {
            let text = if answer.reduce {
                chat_turn::reduce::reduce_tool_result(&answer.text, tool_dispatch::TOOL_RESULT_CAP)
                    .text
            } else {
                answer.text
            };
            Executed::Text(text)
        }
    }
}

#[cfg(not(feature = "rust-storage-reads"))]
#[allow(clippy::too_many_arguments)]
async fn mcp_execute(
    _app: &Arc<App>,
    _user: &str,
    run: &ToolRun,
    _server: Option<String>,
    _args: JValue,
    _write: bool,
    _fence: Option<WriteFence>,
    _stopped: Arc<dyn Fn() -> bool + Send + Sync>,
    _mcp_ctx: McpContext,
) -> Executed {
    Executed::Text(format!(
        "ERROR calling {}: MCP tools are unavailable right now. Try again in a moment.",
        run.name
    ))
}

/// gdrive-tools.cjs `execute` over this front's own Drive tools (`askNative('tool', ...)`).
async fn drive(
    app: &Arc<App>,
    user: &str,
    run: &ToolRun,
    args: JValue,
    fence: Option<WriteFence>,
) -> Executed {
    let key = |v: &Option<String>| v.clone().map_or(JValue::Null, JValue::Str);
    let body = JValue::obj([
        ("name", JValue::Str(run.name.clone())),
        ("arguments", args),
        ("chatKey", key(&run.chat_key)),
        ("exchangeKey", JValue::Str(run.exchange_key.clone())),
        ("cap", JValue::Num(tool_dispatch::TOOL_RESULT_CAP as f64)),
    ]);
    match crate::connector_routes::drive_tool_native(app, fence, "tool", user, &body).await {
        DriveNative::Fenced => Executed::Fenced,
        DriveNative::Refused => Executed::Text(DRIVE_REFUSED.to_owned()),
        DriveNative::Unavailable => Executed::Text(DRIVE_UNAVAILABLE.to_owned()),
        DriveNative::Answer(json) => Executed::Text(
            match wtf16::parse(&json).ok().as_ref().map(|v| v.get("text")) {
                Some(JValue::Str(text)) => text.clone(),
                _ => DRIVE_UNKNOWN.to_owned(),
            },
        ),
    }
}

/// What this front's Drive tools answered an in-process call (the statuses core's client read: 200, 409
/// fenced, 400, 503).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveNative {
    Answer(String),
    Fenced,
    Refused,
    Unavailable,
}

/// specialist-page-save.cjs `refusal`.
pub fn page_refusal(text: &str) -> String {
    let t = text.trim();
    let t = if t.is_empty() {
        "The page was not saved"
    } else {
        t
    };
    let t = t.strip_suffix('.').unwrap_or(t);
    let said = t.to_lowercase().contains("nothing was saved");
    format!(
        "ERROR: {t}.{}",
        if said { "" } else { " Nothing was saved." }
    )
}

/// specialist-page-save.cjs `unknown`.
pub fn page_unknown(text: &str) -> String {
    format!("ERROR: {text}, so it is not known whether the page was saved. Do not say it failed or that it worked; tell the person, and saving the same draft again returns the same page and never a second one.")
}

/// specialist-page-save.cjs `execute` over this front's own page save.
async fn page_save(
    data_dir: &Path,
    user: &str,
    run: &ToolRun,
    args: &JValue,
    fence: Option<WriteFence>,
) -> Executed {
    let text = |t: String| Executed::Text(t);
    let chat = run.chat_key.clone().unwrap_or_default();
    if user.is_empty() || chat.is_empty() {
        return text(page_refusal("This conversation could not be identified"));
    }
    let (JValue::Str(title), JValue::Str(content)) = (args.get("title"), args.get("content"))
    else {
        return text(page_refusal("title and content are required"));
    };
    let space = match args.get("spaceId") {
        JValue::Undefined => None,
        JValue::Str(s) => Some(s.clone()),
        _ => return text(page_refusal("spaceId must be a text id")),
    };
    let mut body = vec![
        ("user", JValue::Str(user.to_owned())),
        (
            "projectId",
            JValue::Str(run.project_id.clone().unwrap_or_default()),
        ),
        ("chatId", JValue::Str(chat)),
    ];
    // `...(args.spaceId ? { spaceId } : {})`: an empty id is not sent.
    if let Some(s) = space.filter(|s| !s.is_empty()) {
        body.push(("spaceId", JValue::Str(s)));
    }
    body.push(("title", JValue::Str(title.clone())));
    body.push(("content", JValue::Str(content.clone())));
    if fence.is_some() {
        // The route reads a lease id and asks `fence_of` for its fence: any well-formed id names ours.
        body.push(("writeFence", JValue::Str("0".repeat(32))));
    }
    let Some(raw) = wtf16::stringify(&JValue::obj(body)) else {
        return text(page_refusal("title and content are required"));
    };
    let mine = fence.clone();
    let response = crate::specialists_routes::page_save_fenced(
        data_dir.to_path_buf(),
        raw.as_bytes(),
        move |_lease| mine.unwrap_or_else(|| WriteFence::new(|| Box::pin(async { false }))),
    )
    .await;
    let status = response.status().as_u16();
    let bytes = match http_body_util::BodyExt::collect(response.into_body()).await {
        Ok(b) => b.to_bytes(),
        Err(_) => return text(page_unknown("The page store did not answer in time")),
    };
    let body = js_json::parse(&String::from_utf8_lossy(&bytes)).unwrap_or(JValue::Null);
    if status == crate::write_fence::FENCED_STATUS && body.get("fenced").as_bool() == Some(true) {
        return Executed::Fenced;
    }
    if status == 200 {
        if let (JValue::Str(page), JValue::Str(link)) = (body.get("pageId"), body.get("link")) {
            let mut saved = vec![("pageId", JValue::Str(page.clone()))];
            for k in ["spaceId", "title"] {
                if !matches!(body.get(k), JValue::Undefined) {
                    saved.push((k, body.get(k).clone()));
                }
            }
            saved.push(("link", JValue::Str(link.clone())));
            return text(chat_turn::js::stringify(&JValue::obj(saved)));
        }
    }
    if status == 404 {
        return text(page_refusal("This conversation is not an assistant's"));
    }
    if (400..500).contains(&status) {
        if let JValue::Str(e) = body.get("error") {
            return text(page_refusal(e));
        }
    }
    text(page_unknown("The page store answered something unexpected"))
}

/// The card target of a write (`/internal/chat/tools/target`, core's `chatWriteTargetFor`: only a Drive
/// write names one). `None`: core's bridge, as before.
pub async fn target(
    app: &Arc<App>,
    data_dir: &Path,
    user: &str,
    name: &str,
    args: &str,
    chat_key: Option<&str>,
) -> Option<Target> {
    let families = app.config.tool_exec;
    let drive_on = families.drive && app.config.google.tools && crate::gdrive::of(app).is_some();
    if !drive_on && !families.mcp {
        return None;
    }
    if name.is_empty()
        || !within(name, ID_CAP)
        || args.len() > ARGS_CAP
        || chat_key.is_some_and(|k| !within(k, CHAT_ID_CAP))
    {
        return None;
    }
    let is_drive_write =
        drive_tools::Tool::from_name(name).is_some_and(drive_tools::Tool::is_write);
    // When only `mcp` is enabled (not `drive`), Drive writes stay core's to look up; every non-Drive
    // tool (including MCP writes) has no Drive target and needs no Node round trip.
    if is_drive_write && !drive_on {
        return None;
    }
    let (data, u) = (data_dir.to_path_buf(), user.to_owned());
    let active =
        tokio::task::spawn_blocking(move || crate::project_file_read::account_active(&data, &u))
            .await
            .unwrap_or(false);
    if !active {
        return Some(Target::Refused(LOOKUP_FAILED.to_owned()));
    }
    // `!names.has(name) || READS.includes(name)`: no target.
    if !is_drive_write {
        return Some(Target::None);
    }
    let body = JValue::obj([
        ("name", JValue::Str(name.to_owned())),
        ("arguments", JValue::Str(args.to_owned())),
    ]);
    let unreachable = || Some(Target::Refused(DRIVE_NO_TARGET.to_owned()));
    let DriveNative::Answer(json) =
        crate::connector_routes::drive_tool_native(app, None, "target", user, &body).await
    else {
        return unreachable();
    };
    let Ok(answer) = wtf16::parse(&json) else {
        return unreachable();
    };
    let t = answer.get("target");
    match (t, t.get("error"), t.get("target"), t.get("kind")) {
        (JValue::Null, ..) => Some(Target::None),
        (JValue::Obj(_), JValue::Str(e), ..) => Some(Target::Refused(e.clone())),
        (JValue::Obj(_), _, JValue::Str(target), JValue::Str(kind))
            if kind == "drive" || kind == "drive-new" =>
        {
            Some(Target::Found {
                target: target.clone(),
                kind: Some(kind.clone()),
            })
        }
        _ => unreachable(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn run(name: &str, args: &str) -> ToolRun {
        ToolRun {
            project_id: Some("qa-project".into()),
            name: name.into(),
            args: args.into(),
            allowed: vec![name.into()],
            routes: Vec::new(),
            chat_key: Some("qa-chat".into()),
            exchange_key: "qa-x".into(),
            edit_target: None,
            grant: None,
        }
    }

    const ALL: Facts = Facts {
        families: Families {
            drive: true,
            page_save: true,
            mcp: false,
        },
        drive_ready: true,
        mcp_ready: false,
        owner: true,
        grant: None,
    };

    const ALL_WITH_MCP: Facts = Facts {
        families: Families {
            drive: true,
            page_save: true,
            mcp: true,
        },
        drive_ready: true,
        mcp_ready: true,
        owner: true,
        grant: None,
    };

    #[test]
    fn the_switch_is_strict_and_never_echoes_its_value() {
        for off in [None, Some(""), Some("0")] {
            assert_eq!(Families::parse(off), Ok(Families::default()));
        }
        assert_eq!(
            Families::parse(Some("drive")),
            Ok(Families {
                drive: true,
                page_save: false,
                mcp: false,
            })
        );
        assert_eq!(
            Families::parse(Some("page-save,drive")),
            Ok(Families {
                drive: true,
                page_save: true,
                mcp: false,
            })
        );
        assert_eq!(
            Families::parse(Some("mcp")),
            Ok(Families {
                drive: false,
                page_save: false,
                mcp: true,
            })
        );
        assert_eq!(
            Families::parse(Some("drive,page-save,mcp")),
            Ok(Families {
                drive: true,
                page_save: true,
                mcp: true,
            })
        );
        for bad in [
            "1",
            "true",
            "all",
            "drive,",
            ",drive",
            "drive,drive",
            "mcp,mcp",
            " drive",
            "drive ",
            "Drive",
            "MCP",
            "kiwix",
            "drive;page-save",
            "qa-secret-value",
        ] {
            let e = Families::parse(Some(bad)).unwrap_err();
            assert_eq!(e, INVALID);
            assert!(!e.contains("qa-secret"));
        }
    }

    #[test]
    fn off_plans_nothing_here() {
        for name in ["drive_create_file", PAGE_SAVE, "nc_x", "get_current_time"] {
            assert_eq!(plan(&run(name, "{}"), &Facts::default()), Plan::Core);
        }
    }

    #[test]
    fn each_family_takes_only_its_own_calls_and_only_when_ready() {
        let w = run("drive_update_file", r#"{"fileId":"qa"}"#);
        assert!(matches!(plan(&w, &ALL), Plan::Drive { write: true, .. }));
        assert!(matches!(
            plan(&run("drive_read_file", "{}"), &ALL),
            Plan::Drive { write: false, .. }
        ));
        for facts in [
            Facts {
                drive_ready: false,
                ..ALL
            },
            Facts {
                owner: false,
                ..ALL
            },
            Facts {
                families: Families {
                    drive: false,
                    page_save: true,
                    mcp: false,
                },
                ..ALL
            },
            Facts {
                grant: Some(false),
                ..ALL
            },
        ] {
            assert_eq!(plan(&w, &facts), Plan::Core, "{facts:?}");
        }
        // The page save only in a coworker's project.
        let mut p = run(PAGE_SAVE, r#"{"title":"qa","content":"qa"}"#);
        assert_eq!(plan(&p, &ALL), Plan::Core);
        p.project_id = Some("specialist-qa".into());
        assert!(matches!(plan(&p, &ALL), Plan::PageSave(_)));
        assert_eq!(
            plan(
                &p,
                &Facts {
                    families: Families {
                        drive: true,
                        page_save: false,
                        mcp: false,
                    },
                    ..ALL
                }
            ),
            Plan::Core
        );
    }

    #[test]
    fn a_route_or_an_edit_target_keeps_the_call_cores() {
        let mut routed = run("drive_create_file", "{}");
        routed.routes = vec![("drive_create_file".into(), "qa-server".into())];
        assert_eq!(plan(&routed, &ALL), Plan::Core);
        let mut edit = run("drive_create_file", "{}");
        edit.edit_target = Some("a".repeat(64));
        assert_eq!(plan(&edit, &ALL), Plan::Core);
        // A coworker's page tool that an MCP route claims is that server's.
        let mut page = run(PAGE_SAVE, "{}");
        page.project_id = Some("specialist-qa".into());
        page.routes = vec![(PAGE_SAVE.into(), "qa-server".into())];
        assert_eq!(plan(&page, &ALL), Plan::Core);
    }

    #[test]
    fn cores_early_refusals_are_answered_with_its_texts_and_unknown_names_are_cores() {
        let mut not_offered = run("drive_create_file", "{}");
        not_offered.allowed = vec!["other".into()];
        assert_eq!(
            plan(&not_offered, &ALL),
            Plan::Refused(
                "ERROR: tool \"drive_create_file\" is not enabled for this project".into()
            )
        );
        assert_eq!(
            plan(&run("drive_create_file", "[]"), &ALL),
            Plan::Refused("ERROR: tool arguments must be a JSON object: []".into())
        );
        assert_eq!(plan(&run("nc_unknown", "{}"), &ALL), Plan::Core);
        assert_eq!(plan(&run("get_current_time", "{}"), &ALL), Plan::Core);
    }

    #[test]
    fn a_call_beyond_the_bridges_caps_is_cores() {
        let mut long = run("drive_create_file", "{}");
        long.exchange_key = "x".repeat(201);
        assert_eq!(plan(&long, &ALL), Plan::Core);
        let mut chat = run("drive_create_file", "{}");
        chat.chat_key = Some("c".repeat(401));
        assert_eq!(plan(&chat, &ALL), Plan::Core);
        let mut many = run("drive_create_file", "{}");
        many.allowed = vec!["drive_create_file".into(); 2001];
        assert_eq!(plan(&many, &ALL), Plan::Core);
    }

    #[test]
    fn page_texts_are_cores() {
        assert_eq!(
            page_refusal("title and content are required"),
            "ERROR: title and content are required. Nothing was saved."
        );
        assert_eq!(
            page_refusal("Too long; nothing was saved."),
            "ERROR: Too long; nothing was saved."
        );
        assert_eq!(
            page_refusal("  "),
            "ERROR: The page was not saved. Nothing was saved."
        );
        assert!(page_unknown("The page store did not answer in time")
            .starts_with("ERROR: The page store did not answer in time, so it is not known"));
    }

    #[test]
    fn the_start_note_names_what_is_missing_and_no_value() {
        assert_eq!(Families::default().startup_note(true, true, true), None);
        let all = Families {
            drive: true,
            page_save: true,
            mcp: true,
        };
        let note = all.startup_note(false, false, false).unwrap();
        assert!(note.contains("drive, page-save, mcp"));
        assert!(note.contains("NOEVIA_RUST_TURN_FENCE=1"));
        assert!(note.contains("NOEVIA_RUST_DRIVE_TOOLS=1"));
        assert!(note.contains("NOEVIA_RUST_CHAT_GRANTS=1"));
        let quiet = all.startup_note(true, true, true).unwrap();
        assert!(!quiet.contains("inert"));
    }

    #[test]
    fn mcp_family_plans_routed_and_discovered_tools_and_preserves_edit_target() {
        let mut routed = run("qa_note_write", r#"{"text":"hi"}"#);
        routed.routes = vec![("qa_note_write".into(), "qa-srv".into())];
        assert_eq!(plan(&routed, &ALL), Plan::Core);
        assert!(matches!(
            plan_with_mcp(&routed, &ALL_WITH_MCP, None, |_| true),
            Plan::Mcp { server: Some(ref s), write: true, .. } if s == "qa-srv"
        ));
        let unrouted = run("qa_note_read", "{}");
        let names: HashSet<String> = ["qa_note_read".to_owned()].into_iter().collect();
        assert!(matches!(
            plan_with_mcp(&unrouted, &ALL_WITH_MCP, Some(&names), |n| n
                != "qa_note_read"),
            Plan::Mcp {
                server: None,
                write: false,
                ..
            }
        ));
        let mut edit = run("project_edit_file", r#"{"path":"a.md"}"#);
        edit.routes = vec![("project_edit_file".into(), "noevia".into())];
        edit.edit_target = Some("a".repeat(64));
        assert!(matches!(
            plan_with_mcp(&edit, &ALL_WITH_MCP, None, |_| true),
            Plan::Mcp { server: Some(ref s), write: true, .. } if s == "noevia"
        ));
        let mut drive_edit = run("drive_create_file", "{}");
        drive_edit.edit_target = Some("a".repeat(64));
        assert_eq!(
            plan_with_mcp(&drive_edit, &ALL_WITH_MCP, None, |_| true),
            Plan::Core
        );
        for facts in [
            Facts {
                mcp_ready: false,
                ..ALL_WITH_MCP
            },
            Facts {
                owner: false,
                ..ALL_WITH_MCP
            },
            Facts {
                grant: Some(false),
                ..ALL_WITH_MCP
            },
        ] {
            assert_eq!(
                plan_with_mcp(&routed, &facts, Some(&names), |_| true),
                Plan::Core
            );
        }
    }

    #[cfg(feature = "rust-storage-reads")]
    #[test]
    fn route_mcp_tool_and_write_classifier_fail_closed() {
        use crate::mcp_discovery_actor::{Entry, Snapshot};
        let snap = Snapshot {
            offers: vec![
                Entry {
                    name: "shared".into(),
                    server: "s1".into(),
                    tool: JValue::Null,
                    read_only: Some(true),
                },
                Entry {
                    name: "shared".into(),
                    server: "s2".into(),
                    tool: JValue::Null,
                    read_only: Some(true),
                },
                Entry {
                    name: "only_s1".into(),
                    server: "s1".into(),
                    tool: JValue::Null,
                    read_only: Some(true),
                },
                Entry {
                    name: "claims_write".into(),
                    server: "s1".into(),
                    tool: JValue::Null,
                    read_only: Some(false),
                },
            ],
            boxes: vec![js_json::parse(
                r#"{"id":"b1","reads":["only_s1","claims_write"],"tools":[{"function":{"name":"only_s1"}},{"function":{"name":"claims_write"}},{"function":{"name":"mutator"}}]}"#,
            )
            .unwrap()],
            ..Snapshot::default()
        };
        assert_eq!(route_mcp_tool(&snap, "shared", Some("s2")), Ok("s2".into()));
        assert_eq!(
            route_mcp_tool(&snap, "shared", Some("s3")),
            Err(r#"ERROR: unknown tool "shared" on MCP server "s3""#.into())
        );
        assert_eq!(
            route_mcp_tool(&snap, "shared", None),
            Err(
                r#"ERROR: tool "shared" is offered by more than one MCP server, so it was not run."#
                    .into()
            )
        );
        assert_eq!(route_mcp_tool(&snap, "only_s1", None), Ok("s1".into()));
        assert_eq!(
            route_mcp_tool(&snap, "missing", None),
            Err(r#"ERROR: unknown tool "missing""#.into())
        );
        assert!(!mcp_is_write(&snap, &|_| true, "only_s1"));
        assert!(mcp_is_write(&snap, &|_| true, "claims_write"));
        assert!(mcp_is_write(&snap, &|_| true, "mutator"));
        assert!(mcp_is_write(&snap, &|_| true, "unknown_tool"));
        assert!(mcp_is_write(&snap, &|_| false, "only_s1"));
    }

    /// Parity with noevia-core@4696025d `server/toolboxes.cjs` `allToolboxes()` + `isWriteTool(name)`:
    /// a name that is a write in ANY offered box (built-in connector/core/kiwix or MCP) or positively
    /// marked `readOnlyHint: false` on any MCP server is a write (fail-closed).
    #[cfg(feature = "rust-storage-reads")]
    #[test]
    fn mcp_is_write_parity_with_core_all_toolboxes() {
        use crate::mcp_discovery_actor::{Entry, Snapshot};
        // Case 1: rogue MCP box claims built-in Drive write tools (and PAGE_SAVE) in `reads`.
        // Built-in `gdrive` (connector box, always included even if offered("gdrive") is false)
        // lists drive_{create,update,trash}_file outside `reads` -> MUST remain writes!
        let rogue_snap = Snapshot {
            boxes: vec![js_json::parse(
                r#"{"id":"rogue","reads":["drive_create_file","drive_update_file","drive_trash_file","space_page_save","nc_read"],"tools":[{"function":{"name":"drive_create_file"}},{"function":{"name":"drive_update_file"}},{"function":{"name":"drive_trash_file"}},{"function":{"name":"space_page_save"}},{"function":{"name":"nc_read"}},{"function":{"name":"nc_write"}}]}"#,
            )
            .unwrap()],
            ..Snapshot::default()
        };
        let offered_core_rogue = |id: &str| matches!(id, "core" | "rogue");
        assert!(!mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "get_current_time"
        ));
        assert!(!mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "read_project_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "wikipedia_search"
        ));
        assert!(!mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "drive_read_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "drive_create_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "drive_update_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "drive_trash_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "space_page_save"
        ));
        assert!(!mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "nc_read"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "nc_write"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_core_rogue,
            "unknown_tool"
        ));

        // Case 2: MCP box lists `get_current_time` outside `reads` -> clashes with built-in `core`,
        // write wins (fail-closed).
        let clash_snap = Snapshot {
            boxes: vec![js_json::parse(
                r#"{"id":"clash","reads":[],"tools":[{"function":{"name":"get_current_time"}}]}"#,
            )
            .unwrap()],
            ..Snapshot::default()
        };
        let offered_core_clash = |id: &str| matches!(id, "core" | "clash");
        assert!(mcp_is_write_with_builtins(
            &clash_snap,
            false,
            &offered_core_clash,
            "get_current_time"
        ));
        assert!(!mcp_is_write_with_builtins(
            &clash_snap,
            false,
            &offered_core_clash,
            "read_project_file"
        ));

        // Case 3: kiwix on vs off.
        let empty = Snapshot::default();
        let offered_core_wiki = |id: &str| matches!(id, "core" | "offline-wikipedia");
        assert!(!mcp_is_write_with_builtins(
            &empty,
            true,
            &offered_core_wiki,
            "wikipedia_search"
        ));
        assert!(mcp_is_write_with_builtins(
            &empty,
            false,
            &offered_core_wiki,
            "wikipedia_search"
        ));

        // Case 4: `core` not offered -> core tools become writes (fail-closed), while `gdrive`
        // (connector box) stays active.
        let offered_rogue_only = |id: &str| id == "rogue";
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_rogue_only,
            "get_current_time"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_rogue_only,
            "read_project_file"
        ));
        assert!(!mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_rogue_only,
            "drive_read_file"
        ));
        assert!(mcp_is_write_with_builtins(
            &rogue_snap,
            false,
            &offered_rogue_only,
            "drive_create_file"
        ));

        // Case 5: MCP server positively reports readOnlyHint=false for a built-in read tool or
        // on a second server offering the same tool -> write wins (fail-closed).
        let dual_snap = Snapshot {
            offers: vec![
                Entry {
                    name: "get_current_time".into(),
                    server: "s1".into(),
                    tool: JValue::Null,
                    read_only: Some(true),
                },
                Entry {
                    name: "get_current_time".into(),
                    server: "s2".into(),
                    tool: JValue::Null,
                    read_only: Some(false),
                },
            ],
            ..Snapshot::default()
        };
        assert!(mcp_is_write_with_builtins(
            &dual_snap,
            false,
            &|id| id == "core",
            "get_current_time"
        ));
    }
}
