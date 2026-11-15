//! The ported ownership pairings, run in the order assemble-release.sh runs them (noevia#2836 item 2,
//! council p21).
//!
//! `release-assemble pairing NAME TREE` runs one pairing; the script runs all of them, top to bottom, and
//! stops at the first refusal. Run one by one, the answers can differ from the script's in two ways:
//!
//! - **which refusal comes first**: a tree that two pairings refuse is refused by the earlier one in the
//!   script. [`run`] keeps the script's order, so its first refusal is the script's first refusal among
//!   the pairings this crate ports (the ones it does not port, [`NOT_PORTED`], are not run: a tree one of
//!   them refuses is refused by the script and may pass here);
//! - **verdicts handed forward**: some pairings take an earlier one's answer (the project create/delete
//!   pair's front half for the storage write and conversation import pairs, the storage write pair's front
//!   half for the file delete pair, the MCP discovery pair's front half for the toolbox picker and the MCP
//!   views, the auto-roles write verdict for the close-out routes) and the MCP discovery pair refuses an
//!   unprovable declaration only after the DAV listener pair (`md_rs_deferred`). [`run`] computes each one
//!   where the script computes it and hands it on, so no caller has to pass a VERDICTS word.
//!
//! The web-address pairings (no-routes and GET/POST) joined it in council p23, the source pairings
//! (large-document lock, project source work, source jobs with the source job store) in council p25
//! ([`source_pairings`]), with the model downloads read pairing ([`downloads_pairing`], its residual
//! fallback probe answered `no` without node), the chat move pairings ([`chat_move_pairing`]) and the
//! auto-tune read and runner pairings ([`autotune_pairing`]) and the budget watch and calibration worker
//! pairings ([`worker_pairings`]) and the chat turn pairings ([`chat_turn_pairing`]); the native chat
//! executor and Code executor pairings ([`executor_pairings`]) in council p26.
//! The retention PUT, account deletion, reranker settings and inference machines pairings joined [`ORDER`] in council p22
//! ([`account_pairings`], [`capability_pairings`]).
//!
//! [`ORDER`] is the table; `tests/assemble_order.rs` checks it against the script (each step's anchor at a
//! later line than the one before, every pairing label of the script either answered by one step or listed
//! in [`NOT_PORTED`]) on a recorded extract and, with `ASSEMBLE_RELEASE_SH`, on the real script.
//!
//! Inert: nothing in the release path calls it (the `ASSEMBLE_RS_BIN` seam is the root's, p18-1 CONTINUE).
use crate::{
    account_pairings, autotune_pairing, bridged, capability_pairings, chat_move_pairing, chat_turn_pairing, downloads_pairing, executor_pairings, facts, features_reader, guard, marker_pairings, model_pairings,
    route_pairings, source_pairings, web_address_pairings, worker_pairings,
};
use std::path::Path;

/// One step of [`ORDER`].
#[derive(Clone, Copy, Debug)]
pub struct Step {
    /// The CLI name (`release-assemble pairing NAME TREE`); `mcp-discovery-deferred` is the deferred
    /// refusal of `mcp-discovery`, which has no CLI name of its own.
    pub name: &'static str,
    /// Where the step runs in the script: the first line holding `die "<anchor>` (a pairing label), or,
    /// for an anchor starting with `@`, the line the test's extract names (`@close-out`: the first
    /// `get_only_pair rust-health.cjs` line; `@mcp-discovery-deferred`: the `md_rs_deferred` check).
    pub anchor: &'static str,
    /// Every pairing label of the script this step answers (its refusals start with one of them).
    pub labels: &'static [&'static str],
}

const fn step(
    name: &'static str,
    anchor: &'static str,
    labels: &'static [&'static str],
) -> Step {
    Step {
        name,
        anchor,
        labels,
    }
}

/// The ported pairings in the script's order (noevia main df816a8a; the line numbers in the comments are
/// that script's).
pub const ORDER: &[Step] = &[
    step("feature", "feature ownership pairing", &["feature ownership pairing"]), // 847
    step(
        "chat-turn",
        "chat turn ownership pairing",
        &["chat turn ownership pairing", "chat turn pairing"],
    ), // 966
    step("model-reads", "model read ownership pairing", &["model read ownership pairing"]), // 1036
    step(
        "project-reads",
        "project source read ownership pairing",
        &["project source read ownership pairing"],
    ), // 1061
    step(
        "project-lifecycle",
        "project create/delete ownership pairing",
        &["project create/delete ownership pairing"],
    ), // 1086
    step(
        "project-storage",
        "project storage write ownership pairing",
        &["project storage write ownership pairing"],
    ), // 1115
    step(
        "project-files",
        "project file delete ownership pairing",
        &["project file delete ownership pairing"],
    ), // 1137
    step(
        "project-config",
        "project configuration ownership pairing",
        &["project configuration ownership pairing"],
    ), // 1165
    step("research", "deep research ownership pairing", &["deep research ownership pairing"]), // 1209
    step("task-reads", "task read ownership pairing", &["task read ownership pairing"]), // 1268
    step("model-scan", "model scan read ownership pairing", &["model scan read ownership pairing"]), // 1316
    step("code-egress", "code egress issuer pairing", &["code egress issuer pairing"]), // 1369
    step(
        "calibration-cancel",
        "calibration cancellation ownership pairing",
        &["calibration cancellation ownership pairing"],
    ), // 1381
    step(
        "calibration-routes",
        "calibration start/read ownership pairing",
        &["calibration start/read ownership pairing"],
    ), // 1416
    step("mcp-discovery", "MCP discovery ownership pairing", &["MCP discovery ownership pairing"]), // 1590
    step("budget-watch", "budget watch pairing", &["budget watch pairing"]), // 1625
    step("calibration-worker", "calibration worker pairing", &["calibration worker pairing"]), // 1648
    step(
        "autotune-settings",
        "auto-tune settings ownership pairing",
        &["auto-tune settings ownership pairing"],
    ), // 1662
    step(
        "tool-approvals",
        "tool approval ownership pairing",
        &["tool approval ownership pairing", "approval registry ownership pairing"],
    ), // 1698
    step(
        "framing-suggest",
        "framing suggestion ownership pairing",
        &["framing suggestion ownership pairing"],
    ), // 1760
    step("toolbox-picker", "toolbox picker ownership pairing", &["toolbox picker ownership pairing"]), // 1792
    step(
        "autotune",
        "auto-tune read ownership pairing",
        &["auto-tune read ownership pairing", "auto-tune runner ownership pairing"],
    ), // 1830
    step("chat-executor", "native chat executor pairing", &["native chat executor pairing"]), // 1955
    step("code-executor", "Code executor pairing", &["Code executor pairing"]), // 2004
    step("model-writes", "model writes pairing", &["model writes pairing"]), // 2045
    step("model-manager", "model manager proxy pairing", &["model manager proxy pairing"]), // 2097
    step("embedding-admin", "embedding admin pairing", &["embedding admin pairing"]), // 2119
    step(
        "idle-unload-read",
        "idle unload read ownership pairing",
        &["idle unload read ownership pairing"],
    ), // 2144
    step(
        "model-assignments",
        "model assignments read ownership pairing",
        &["model assignments read ownership pairing"],
    ), // 2178
    step(
        "model-downloads",
        "model downloads read ownership pairing",
        &["model downloads read ownership pairing"],
    ), // 2248
    step("preset-read", "preset read ownership pairing", &["preset read ownership pairing"]), // 2279
    step(
        "autotune-clear",
        "autotune dismissal ownership pairing",
        &["autotune dismissal ownership pairing"],
    ), // 2313
    step(
        "autotune-resume",
        "auto-tune resume ownership pairing",
        &["auto-tune resume ownership pairing"],
    ), // 2348
    step(
        "retention-put",
        "retention PUT ownership pairing",
        &["retention PUT ownership pairing"],
    ), // 2394
    step(
        "autotune-cancel",
        "auto-tune cancellation ownership pairing",
        &["auto-tune cancellation ownership pairing"],
    ), // 2409
    step(
        "autotune-untuned",
        "untuned discovery ownership pairing",
        &["untuned discovery ownership pairing"],
    ), // 2444
    step(
        "account-deletion",
        "account deletion ownership pairing",
        &["account deletion ownership pairing"],
    ), // 2490
    step(
        "document-pages",
        "project document page reader ownership pairing",
        &["project document page reader ownership pairing"],
    ), // 2520
    step(
        "conversation-import",
        "conversation import ownership pairing",
        &["conversation import ownership pairing"],
    ), // 2544
    step(
        "project-documents",
        "project document upload ownership pairing",
        &["project document upload ownership pairing"],
    ), // 2569
    step("public-pages", "public page ownership pairing", &["public page ownership pairing"]), // 2594
    step(
        "plugin-directory",
        "plugin directory ownership pairing",
        &["plugin directory ownership pairing"],
    ), // 2621
    step(
        "auto-roles-write",
        "auto-roles write ownership pairing",
        &["auto-roles write ownership pairing"],
    ), // 2762
    // The health check, auto-roles read and workspace list labels are built from "$label" in get_only_pair,
    // so the step is anchored on the first call.
    step(
        "close-out",
        "@close-out",
        &["chat search ownership pairing", "chat download ownership pairing"],
    ), // 2803
    step(
        "decision-settings",
        "decision settings ownership pairing",
        &["decision settings ownership pairing"],
    ), // 2833
    step(
        "storage-integrations",
        "storage integration ownership pairing",
        &["storage integration ownership pairing"],
    ), // 2855
    step(
        "vault-mirror",
        "vault mirror preference ownership pairing",
        &["vault mirror preference ownership pairing"],
    ), // 2881
    step(
        "storage-connection",
        "storage connection ownership pairing",
        &["storage connection ownership pairing"],
    ), // 2903
    step(
        "providers",
        "provider registry ownership pairing",
        &[
            "provider registry ownership pairing",
            "provider key reseal ownership pairing",
            "provider test ownership pairing",
        ],
    ), // 2927
    step(
        "chatgpt-signin",
        "ChatGPT sign-in ownership pairing",
        &["ChatGPT sign-in ownership pairing"],
    ), // 3013
    step("mcp-credentials", "MCP credential ownership pairing", &["MCP credential ownership pairing"]), // 3047
    step(
        "mcp-views",
        "MCP directory ownership pairing",
        &[
            "MCP directory ownership pairing",
            "permitted tools ownership pairing",
            "connectors ownership pairing",
        ],
    ), // 3104
    step(
        "provider-models",
        "provider model list ownership pairing",
        &["provider model list ownership pairing"],
    ), // 3185
    step("google-drive", "Google Drive ownership pairing", &["Google Drive ownership pairing"]), // 3206
    step("offsite-backup", "off-site backup ownership pairing", &["off-site backup ownership pairing"]), // 3237
    step("model-sizing", "model sizing ownership pairing", &["model sizing ownership pairing"]), // 3265
    step(
        "model-state-reads",
        "model state read ownership pairing",
        &["model state read ownership pairing"],
    ), // 3291
    step(
        "model-evidence",
        "model maintenance ownership pairing",
        &["model maintenance ownership pairing", "evidence recheck ownership pairing"],
    ), // 3339
    // The GET label's first refusal (the no-routes.toml check); the web-address step below refuses with it too.
    step(
        "web-address-no-routes",
        "web-address GET ownership pairing",
        &["web-address GET ownership pairing"],
    ), // 3400
    step("large-document-lock", "large-document lock pairing", &["large-document lock pairing"]), // 3413
    step(
        "source-work",
        "project source work ownership pairing",
        &["project source work ownership pairing"],
    ), // 3440
    step(
        "source-jobs",
        "source job ownership pairing",
        &["source job ownership pairing", "source job store pairing"],
    ), // 3498
    step("lease", "maintenance lease pairing", &["maintenance lease pairing"]), // 3695
    step("admission", "inference admission pairing", &["inference admission pairing"]), // 3867
    step(
        "reranker",
        "reranker settings ownership pairing",
        &["reranker settings ownership pairing"],
    ), // 3897
    step(
        "chat-mirror",
        "chat mirror ownership pairing",
        &["chat mirror ownership pairing", "chat mirror schedule ownership pairing"],
    ), // 4149
    step(
        "web-address",
        "web-address ownership pairing",
        &["web-address ownership pairing", "web-address POST ownership pairing"],
    ), // 4189
    step(
        "chat-move",
        "chat move POST ownership pairing",
        &["chat move POST ownership pairing", "chat move capability pairing"],
    ), // 4315
    step("residual", "residual fallback pairing", &["residual fallback pairing"]), // 4493
    step("source-startup", "source startup ownership pairing", &["source startup ownership pairing"]), // 4643
    step("dav-listener", "DAV listener ownership pairing", &["DAV listener ownership pairing"]), // 4792
    step("mcp-discovery-deferred", "@mcp-discovery-deferred", &[]), // 4807
    step(
        "inference-machines",
        "inference machines ownership pairing",
        &["inference machines ownership pairing"],
    ), // 4855
    step("index-outbox", "index outbox ownership pairing", &["index outbox ownership pairing"]), // 5040
    step("media", "media worker pairing", &["media worker pairing"]), // 5213
];

/// The script's pairing labels no step answers yet (each is the script's alone: a tree one of them refuses
/// may pass [`run`]). A new pairing in the script fails the order test until it is listed here or ported.
pub const NOT_PORTED: &[&str] = &[
    "Diary ownership pairing",
    "chat edge ownership pairing",
    "Diary local exchange ownership pairing",
    "Diary route ownership pairing",
    "diary backup worker pairing",
];

/// What the script knows after the ported pairings: the verdicts later guards read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdicts {
    /// `project_lifecycle_rs_owner = rust` (the create/delete pair's front half).
    pub lifecycle_rs_owner: bool,
    /// The storage write pair's front half (`project_storage_rs_owner`).
    pub storage_rs_owner: bool,
    /// `md_rs_owner = rust`.
    pub discovery_rs_owner: bool,
    /// `auto_roles_write_owner = rust`.
    pub auto_roles_write: bool,
    /// `chat_mirror_paired = rust`: the history and journal guards after the pairings read it.
    pub chat_mirror_paired: bool,
}

/// The step by its name.
pub fn by_name(name: &str) -> Option<&'static Step> {
    ORDER.iter().find(|s| s.name == name)
}

/// Run every step of [`ORDER`] on an assembled tree, in order; the first refusal is the answer.
pub fn run(tree: &Path) -> Result<Verdicts, String> {
    run_with(tree, |_| {})
}

/// [`run`], telling `on_step` each step's name before it runs (the CLI's `--trace`, and the tests).
pub fn run_with(tree: &Path, on_step: impl FnMut(&str)) -> Result<Verdicts, String> {
    run_through_with(tree, None, on_step)
}

/// The steps of [`ORDER`] up to and including `through` (where the script stands once that pairing has
/// passed), or all of them for `None`; a name that is not a step is refused before anything runs.
pub fn run_through_with(
    tree: &Path,
    through: Option<&str>,
    mut on_step: impl FnMut(&str),
) -> Result<Verdicts, String> {
    if let Some(n) = through {
        if by_name(n).is_none() {
            return Err(format!("ordered pairings: no step named {n}"));
        }
    }
    let mut v = Verdicts::default();
    let mut discovery: Option<features_reader::Discovery> = None;
    for s in ORDER {
        on_step(s.name);
        run_step(tree, s.name, &mut v, &mut discovery)?;
        if through == Some(s.name) {
            break;
        }
    }
    Ok(v)
}

fn earlier(v: &Verdicts) -> route_pairings::Earlier {
    route_pairings::Earlier {
        lifecycle_rs_owner: v.lifecycle_rs_owner,
        auto_roles_write: v.auto_roles_write,
        discovery_rs_owner: v.discovery_rs_owner,
    }
}

fn route(tree: &Path, name: &str, v: &Verdicts) -> Result<(), String> {
    match route_pairings::by_name(tree, name, earlier(v)) {
        Some(r) => r,
        None => Err(format!("ordered pairings: no route pairing named {name}")),
    }
}

fn run_step(
    t: &Path,
    name: &str,
    v: &mut Verdicts,
    discovery: &mut Option<features_reader::Discovery>,
) -> Result<(), String> {
    match name {
        "feature" => guard::namespace_pairing(t, &guard::FEATURE_OWNERSHIP),
        "model-reads" => guard::namespace_pairing(t, &guard::MODEL_READ_OWNERSHIP),
        "project-reads" => guard::namespace_pairing(t, &guard::PROJECT_READ_OWNERSHIP),
        "project-lifecycle" => {
            guard::namespace_pairing(t, &guard::PROJECT_LIFECYCLE_OWNERSHIP)?;
            // By now Core and the front agree, so the front half is the pair's verdict (as main.rs).
            v.lifecycle_rs_owner = guard::project_lifecycle_rs_owner(t);
            Ok(())
        }
        "project-storage" => {
            route(t, name, v)?;
            v.storage_rs_owner = guard::project_storage_rs_owner(t);
            Ok(())
        }
        "project-files" => guard::project_files_pairing(t, v.storage_rs_owner),
        "project-config" => guard::project_config_pairing(t),
        "research" => bridged::research_pairing(t),
        "task-reads" => bridged::task_reads_pairing(t),
        "model-scan" => bridged::model_scan_pairing(t),
        "code-egress" => bridged::code_egress_pairing(t),
        "calibration-cancel" => bridged::calibration_pairing(t, &bridged::CALIBRATION_CANCEL),
        "calibration-routes" => bridged::calibration_pairing(t, &bridged::CALIBRATION_ROUTES),
        "mcp-discovery" => {
            let d = features_reader::discovery_pairing(t)?;
            v.discovery_rs_owner = d.rs_owner;
            *discovery = Some(d);
            Ok(())
        }
        "mcp-discovery-deferred" => match discovery.take() {
            Some(d) => features_reader::discovery_deferred(d),
            None => Err("ordered pairings: the MCP discovery pairing has not run".to_string()),
        },
        "chat-executor" => executor_pairings::chat_executor_pairing(t),
        "code-executor" => executor_pairings::code_executor_pairing(t),
        "model-writes" => model_pairings::model_writes_pairing(t),
        "model-manager" => model_pairings::model_manager_pairing(t),
        "embedding-admin" => model_pairings::embedding_admin_pairing(t),
        "document-pages" => guard::namespace_pairing(t, &guard::PROJECT_DOCUMENT_PAGES_OWNERSHIP),
        "conversation-import" => guard::conversation_import_pairing(t, v.lifecycle_rs_owner),
        "project-documents" => guard::project_documents_pairing(t),
        "public-pages" => guard::namespace_pairing(t, &guard::PUBLIC_PAGES_OWNERSHIP),
        "plugin-directory" => guard::namespace_pairing(t, &guard::PLUGIN_DIRECTORY_OWNERSHIP),
        "auto-roles-write" => {
            v.auto_roles_write = marker_pairings::auto_roles_write_pairing(t)?;
            Ok(())
        }
        "retention-put" => account_pairings::retention_pairing(t),
        "account-deletion" => account_pairings::account_deletion_pairing(t),
        "reranker" => capability_pairings::reranker_pairing(t),
        "inference-machines" => capability_pairings::machines_pairing(t),
        "web-address-no-routes" => web_address_pairings::web_address_no_routes_pairing(t),
        "web-address" => web_address_pairings::web_address_pairing(t),
        "large-document-lock" => source_pairings::large_lock_pairing(t),
        "source-work" => source_pairings::source_work_pairing(t),
        "source-jobs" => source_pairings::source_jobs_pairing(t),
        "model-downloads" => downloads_pairing::model_downloads_pairing(t),
        "autotune" => autotune_pairing::autotune_pairing(t),
        "budget-watch" => worker_pairings::budget_watch_pairing(t),
        "chat-turn" => chat_turn_pairing::chat_turn_pairing(t),
        "calibration-worker" => worker_pairings::calibration_worker_pairing(t),
        "chat-move" => chat_move_pairing::chat_move_pairing(t, v.chat_mirror_paired),
        "chat-mirror" => {
            v.chat_mirror_paired = marker_pairings::chat_mirror_pairing(t)?;
            Ok(())
        }
        other => {
            if let Some(p) = marker_pairings::by_name(other) {
                marker_pairings::pairing(t, &p)
            } else if let Some(p) = facts::by_name(other) {
                facts::facts_pairing(t, p)
            } else {
                route(t, other, v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_every_cli_pairing_is_a_step() {
        for (i, a) in ORDER.iter().enumerate() {
            assert!(
                ORDER.iter().skip(i + 1).all(|b| b.name != a.name),
                "{} twice",
                a.name
            );
            assert!(by_name(a.name).is_some());
        }
        for n in route_pairings::NAMES {
            assert!(by_name(n).is_some(), "route pairing {n} is not in ORDER");
        }
        for (n, _) in facts::ALL {
            assert!(by_name(n).is_some(), "facts pairing {n} is not in ORDER");
        }
        for p in marker_pairings::ALL {
            assert!(by_name(p.name).is_some(), "marker pairing {} is not in ORDER", p.name);
        }
        assert!(by_name("retention-put").is_some());
        assert!(by_name("account-deletion").is_some());
        for n in capability_pairings::NAMES {
            assert!(by_name(n).is_some(), "capability pairing {n} is not in ORDER");
        }
        assert!(by_name("mcp-discovery-deferred").is_some());
    }

    #[test]
    fn verdict_producers_run_before_their_consumers() {
        let at = |n: &str| ORDER.iter().position(|s| s.name == n).unwrap_or(usize::MAX);
        assert!(at("project-lifecycle") < at("project-storage"));
        assert!(at("project-storage") < at("project-files"));
        assert!(at("project-lifecycle") < at("conversation-import"));
        assert!(at("mcp-discovery") < at("toolbox-picker"));
        assert!(at("mcp-discovery") < at("mcp-views"));
        assert!(at("auto-roles-write") < at("close-out"));
        assert!(at("dav-listener") < at("mcp-discovery-deferred"));
        // The deferred discovery refusal, then inference machines (after every other pairing guard but the
        // index outbox and media readers), then the index outbox.
        assert_eq!(at("mcp-discovery-deferred").checked_add(1), Some(at("inference-machines")));
        assert_eq!(at("inference-machines").checked_add(1), Some(at("index-outbox")));
        assert!(at("admission") < at("reranker") && at("reranker") < at("chat-mirror"));
    }

    #[test]
    fn labels_and_not_ported_do_not_overlap() {
        for s in ORDER {
            for l in s.labels {
                assert!(!NOT_PORTED.contains(l), "{l} is ported by {} and listed as not ported", s.name);
            }
            if !s.anchor.starts_with('@') {
                assert!(s.labels.contains(&s.anchor), "{}: the anchor is not one of its labels", s.name);
            }
        }
    }
}
