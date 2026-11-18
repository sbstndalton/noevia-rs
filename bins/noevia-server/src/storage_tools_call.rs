//! The in-app storage file tools in the front (noevia#2858; the tools themselves are
//! crates/storage-tools, noevia#2759): `storage_list_folder`, `storage_read_file`,
//! `storage_find_files` and the writes `storage_write_file`, `storage_create_folder`,
//! `storage_delete_file`, run over the calling account's own storage connection
//! (source_storage_io.rs: the endpoint policy, a fresh owned child per request, an admission slot per
//! request). They replace the external tool server's file tools, and work on any WebDAV server the
//! connection points at.
//!
//! Behind `NOEVIA_RUST_STORAGE_TOOLS=1` (read once; unset = today: the box is not offered and no
//! call is answered here). Only together with `NOEVIA_RUST_MCP_CALLS=1`, as the in-app project tools
//! (core sends its MCP calls to the front only then): core's in-app server lists the six tools and
//! the box is offered only when both are on ([`offered`]); core's own in-app server refuses them
//! (Node never runs them).
//!
//! - A write runs only with the call's write capability, which the approval card gives (the box lists
//!   the writes outside `reads`, so core's `isWriteTool` stops each one for the person); without it
//!   the call is refused as core's in-app server refuses an unapproved write.
//! - The Diary folder: the call path does not carry the chat's provider, so every call, whatever the
//!   provider, runs with the connection's own Diary folder as the folder never read
//!   (`storage_tools::run`'s `skip`): nothing inside it is listed, read, found or written, and a
//!   Diary folder setting that cannot be worked out refuses every call. Stricter than core's
//!   external-provider rule for the external tool server's names (provider-egress), which is
//!   unchanged.
//! - A connection the Diary folder cannot be set apart in (not WebDAV, or a Diary folder at the storage
//!   root) answers why ([`WEBDAV_ONLY`], [`DIARY_AT_ROOT`]) before any request.
//! - The front's own answers are never read as the in-process server's rate limit (mcp_call.rs): its
//!   error texts repeat the person's file names.
//! - Admission (source_storage_io.rs `run_tool`): a slot per request, the waits left out of each
//!   request's deadline and capped at one slot wait per call.
//! - An account that is gone or disabled answers `that account no longer exists`, as the in-app
//!   project tools do (inapp_writes.rs).
//! - Answers are the crate's text: JSON for a success, a short message for a refusal or failure,
//!   never the connection's address, user name or secret.
//!
//! [`answer`] is blocking (the blocking pool) and always answers once it has decided the call is its
//! own; a failure of its task is answered by mcp_call.rs (a write as outcome unknown), never left to
//! core's server.
use std::sync::{Arc, OnceLock};

use edit_target_lookup::inapp::{error_result, text_result};
use js_json::JValue;
use server_auth::{Credential, Identity, PublicUser};

use crate::source_storage_io::{self, Opened};
use crate::App;

pub const SWITCH: &str = "NOEVIA_RUST_STORAGE_TOOLS";

/// The front's MCP call switch (mcp_broker.rs reads the same key).
const MCP_CALLS: &str = "NOEVIA_RUST_MCP_CALLS";

/// An account whose storage is noevia's own folder (no connection).
pub const NO_STORAGE: &str =
    "This account has no connected storage. Connect one in Settings → Diary & storage.";

/// A connection that is not WebDAV: the Diary folder cannot be set apart in it (S3 keeps every
/// path under the Diary's root).
pub const WEBDAV_ONLY: &str = "The storage file tools work only with a WebDAV storage connection.";

/// A Diary folder at the storage root: every path would be inside it.
pub const DIARY_AT_ROOT: &str = "The storage file tools need the Diary in a folder of its own (Settings → Diary & storage); while the Diary is the whole storage, they cannot be used.";

/// The account could not be read right now.
pub const UNAVAILABLE: &str = "Storage is unavailable right now; try again shortly.";

/// A write whose task failed: it may have reached storage.
pub const OUTCOME_UNKNOWN: &str = "noevia could not finish this storage change, so it cannot tell whether it was made. Outcome unknown: look at the file or folder in storage before trying again.";

/// A read whose task failed.
pub const READ_FAILED: &str = "noevia could not finish this storage read; try again.";

/// Whether the switch is on (`1`), read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(SWITCH).as_deref() == Ok("1"))
}

/// Whether the box is offered: the switch and the front's MCP calls are both on, read once.
pub fn offered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && std::env::var(MCP_CALLS).as_deref() == Ok("1"))
}

/// Whether `name` is one of the box's tools.
pub fn is_tool(name: &str) -> bool {
    storage_tools::TOOLS.iter().any(|t| t.name == name)
}

/// Whether the tool changes storage (unknown names count as writes).
pub fn writes(name: &str) -> bool {
    storage_tools::TOOLS
        .iter()
        .find(|t| t.name == name)
        .is_none_or(|t| t.write)
}

/// The JSON text `storage_tools::parse` reads: an arguments object as it is, anything else as `{}`
/// (core's in-app server passes only an object on).
pub fn arguments_text(arguments: &JValue) -> String {
    match arguments {
        JValue::Obj(_) => js_json::stringify(arguments).unwrap_or_default(),
        _ => String::new(),
    }
}

/// What a call answers before any storage request: a refusal, or the parsed call.
pub fn prepare(name: &str, arguments: &JValue, write: bool) -> Result<storage_tools::Call, JValue> {
    if writes(name) && !write {
        return Err(error_result(&format!(
            "\"{name}\" changes data and was not approved"
        )));
    }
    storage_tools::parse(name, &arguments_text(arguments)).map_err(|e| error_result(&e.message))
}

/// One storage tool call as the account `uid` (blocking): the in-app server's result, or `None` when
/// the switch is off or `name` is not a storage tool.
pub fn answer(
    app: &Arc<App>,
    uid: &str,
    name: &str,
    arguments: &JValue,
    write: bool,
) -> Option<JValue> {
    if !enabled() || !is_tool(name) {
        return None;
    }
    let call = match prepare(name, arguments, write) {
        Ok(call) => call,
        Err(refusal) => return Some(refusal),
    };
    let role = match crate::text_write_op::account_role(app, uid) {
        Ok(Some(role)) => role,
        Ok(None) => return Some(error_result("that account no longer exists")),
        Err(()) => return Some(error_result(UNAVAILABLE)),
    };
    let identity = Identity {
        user: PublicUser {
            id: uid.to_owned(),
            username: String::new(),
            display_name: String::new(),
            role,
            disabled: false,
            diary_enabled: false,
            onboarded: true,
        },
        account_role: role,
        // A placeholder: storage reads only the id and the role (text_write_op.rs `write_as`).
        credential: Credential::Legacy,
    };
    let opened = source_storage_io::open(app, &identity);
    let session = match &opened {
        Opened::None => return Some(error_result(NO_STORAGE)),
        Opened::Refused(_, message) => return Some(error_result(message)),
        Opened::Remote(session) => session,
    };
    Some(match session.run_tool(&call) {
        Ok(text) => text_result(&text, false),
        Err(e) => error_result(&e.message),
    })
}

/// The front's hook for one in-app tool call (mcp_call.rs `AppBackend::inapp_write`, first): `None`
/// when the call is not this front's to answer (switch off, or not a storage tool name), else its
/// answer from `run` on a blocking thread. A task that fails answers [`OUTCOME_UNKNOWN`] for a
/// write (it may have begun) and [`READ_FAILED`] for a read: a storage tool never falls through to
/// core's server once claimed.
pub async fn claim<F>(enabled: bool, name: &str, run: F) -> Option<Option<JValue>>
where
    F: FnOnce() -> Option<JValue> + Send + 'static,
{
    if !enabled || !is_tool(name) {
        return None;
    }
    let failed = if writes(name) {
        OUTCOME_UNKNOWN
    } else {
        READ_FAILED
    };
    Some(match tokio::task::spawn_blocking(run).await {
        Ok(answer) => answer,
        Err(_) => {
            eprintln!("noevia-server: an in-app storage tool task failed");
            Some(error_result(failed))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> JValue {
        js_json::parse(text).unwrap_or(JValue::Undefined)
    }

    fn text_of(result: &JValue) -> String {
        match result.get("content") {
            JValue::Arr(parts) => parts
                .first()
                .and_then(|p| p.get("text").as_str().map(str::to_owned))
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    #[test]
    fn the_box_names_its_six_tools_and_its_writes() {
        for name in [
            "storage_list_folder",
            "storage_read_file",
            "storage_find_files",
        ] {
            assert!(is_tool(name) && !writes(name), "{name}");
        }
        for name in [
            "storage_write_file",
            "storage_create_folder",
            "storage_delete_file",
        ] {
            assert!(is_tool(name) && writes(name), "{name}");
        }
        for name in ["nc_webdav_read_file", "project_read_file", "storage_", ""] {
            assert!(!is_tool(name) && writes(name), "{name}");
        }
    }

    #[test]
    fn a_write_without_the_write_capability_is_refused_before_anything() {
        let refused = prepare(
            "storage_create_folder",
            &args(r#"{"path":"QA/new"}"#),
            false,
        )
        .err()
        .map(|r| text_of(&r));
        assert_eq!(
            refused.as_deref(),
            Some("ERROR: \"storage_create_folder\" changes data and was not approved")
        );
        assert!(prepare("storage_create_folder", &args(r#"{"path":"QA/new"}"#), true).is_ok());
        // A read needs no write capability.
        assert!(prepare("storage_read_file", &args(r#"{"path":"QA/a.md"}"#), false).is_ok());
    }

    #[test]
    fn arguments_reach_the_crate_as_an_object_or_as_nothing() {
        assert_eq!(arguments_text(&JValue::Undefined), "");
        assert_eq!(arguments_text(&JValue::Null), "");
        assert_eq!(arguments_text(&args("[1]")), "");
        assert_eq!(
            arguments_text(&args(r#"{"path":"QA"}"#)),
            r#"{"path":"QA"}"#
        );
        // A list with no arguments is the storage root.
        assert_eq!(
            prepare("storage_list_folder", &JValue::Undefined, false).ok(),
            Some(storage_tools::Call::List {
                path: String::new()
            })
        );
        // The crate's strict parsing answers the model.
        let unknown = prepare("storage_read_file", &args(r#"{"file":"QA/a.md"}"#), false)
            .err()
            .map(|r| text_of(&r));
        assert_eq!(
            unknown.as_deref(),
            Some("ERROR: Unknown argument; this tool takes: path.")
        );
        let missing = prepare("storage_read_file", &JValue::Undefined, false)
            .err()
            .map(|r| (text_of(&r), r.get("isError").as_bool()));
        assert_eq!(
            missing,
            Some(("ERROR: path is required.".to_owned(), Some(true)))
        );
    }
}
