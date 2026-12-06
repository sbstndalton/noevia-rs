//! noevia-rs#972 (privacy): the composer's Web chip OFF also keeps a user-connected or directory MCP
//! server's own web tools (`web_search`, `fetch_url`, ...) off the turn, not only the curated web
//! search and crawl boxes. A web tool is known by its own name (the maintained list in
//! `web_egress_tools.json`), never by its server's or box's name. Synthetic, QA-named inputs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chat_prepare::offer::{self, OfferInput, ToolTurn};
use chat_prepare::toolboxes::{Toolbox, Writes};
use js_json::JValue;

fn tool(name: &str) -> JValue {
    JValue::obj([(
        "function",
        JValue::obj([("name", JValue::Str(name.to_string()))]),
    )])
}

/// A synthetic user-connected MCP server's box: two web tools and one that is not.
fn qa_user_box() -> Toolbox {
    Toolbox {
        id: "dir-qa-972-search".to_string(),
        label: "QA 972 search server".to_string(),
        source: "mcp".to_string(),
        in_app: true,
        server: Some("dir-qa-972-search".to_string()),
        tools: vec![tool("web_search"), tool("fetch_url"), tool("qa_972_notes")],
        reads: Vec::new(),
    }
}

fn core_box() -> Toolbox {
    Toolbox {
        id: "core".to_string(),
        label: "Core".to_string(),
        source: "builtin".to_string(),
        in_app: true,
        server: None,
        tools: vec![tool("get_current_time")],
        reads: vec!["get_current_time".to_string()],
    }
}

/// The tool names a turn offers: a project (`mode`) whose saved list carries the user's server, also
/// connected for the account, through `select` and `offer` as chat_prepare_native.rs runs them.
fn offered(mode: &str, message: &str, web_chip: Option<bool>) -> Vec<String> {
    let boxes = vec![core_box(), qa_user_box()];
    let project = JValue::obj([
        ("id", JValue::Str("qa-972-project".to_string())),
        ("toolsMode", JValue::Str(mode.to_string())),
        (
            "toolboxes",
            JValue::Arr(vec![
                JValue::Str("core".to_string()),
                JValue::Str("dir-qa-972-search".to_string()),
            ]),
        ),
    ]);
    let connected = vec!["dir-qa-972-search".to_string()];
    let writes = Writes::new(&boxes, &|_| false);
    let ready = |_: &Toolbox| true;
    let account_ready = |_: &str| true;
    let turn = ToolTurn {
        project: &project,
        diary_extras_id: Some("qa-972-diary-extras"),
        message,
        history: &[],
        turn_toolboxes: &JValue::Undefined,
        web_chip,
        compact_only: false,
        boxes: &boxes,
        connected: &connected,
        diary_enabled: false,
        oauth_ids: &[],
        account_ready: &account_ready,
        automatic_ready: &ready,
        writes: &writes,
        local: true,
        strip_private: false,
        cloud_ungranted: false,
    };
    let sel = offer::select(&turn);
    let policy_blocks = |_: &str, _: bool| false;
    let prefill = |_: &str, _: Option<&str>| Some(100_000.0);
    let o = offer::offer(
        &turn,
        &sel,
        OfferInput {
            ranked: None,
            model: "qa-local-model",
            prefill: &prefill,
            machine_scope: None,
            policy_blocks: &policy_blocks,
            template_gate: false,
        },
    )
    .unwrap();
    o.active_tools
        .iter()
        .filter_map(|t| t.get("function").get("name").as_str().map(str::to_string))
        .collect()
}

const WEB_Q: &str = "QA 972: search the web for the latest Go release and fetch its notes page";

fn has(v: &[String], name: &str) -> bool {
    v.iter().any(|x| x == name)
}

#[test]
fn chip_off_never_offers_a_user_servers_web_tools() {
    for mode in ["manual", "auto"] {
        let t = offered(mode, WEB_Q, Some(false));
        assert!(!has(&t, "web_search"), "{mode}: web_search offered: {t:?}");
        assert!(!has(&t, "fetch_url"), "{mode}: fetch_url offered: {t:?}");
        // The server's other tool, and the core box, stay.
        assert!(has(&t, "qa_972_notes"), "{mode}: {t:?}");
        assert!(has(&t, "get_current_time"), "{mode}: {t:?}");
    }
}

#[test]
fn a_missing_chip_keeps_todays_behaviour() {
    // An older client that sends no `webChip`: the native offer keeps the #924 reading (unchanged).
    let t = offered("manual", WEB_Q, None);
    assert!(has(&t, "web_search") && has(&t, "fetch_url"), "{t:?}");
}

#[test]
fn chip_on_still_offers_a_user_servers_web_tools() {
    for mode in ["manual", "auto"] {
        let t = offered(mode, WEB_Q, Some(true));
        assert!(has(&t, "web_search"), "{mode}: {t:?}");
        assert!(has(&t, "fetch_url"), "{mode}: {t:?}");
    }
}

#[test]
fn an_explicit_mention_of_the_tool_still_offers_it_with_the_chip_off() {
    let t = offered(
        "manual",
        "QA 972 please use @fetch_url on the page",
        Some(false),
    );
    assert!(has(&t, "fetch_url"), "{t:?}");
    assert!(!has(&t, "web_search"), "only the mentioned tool: {t:?}");
}

#[test]
fn the_list_matches_the_tool_not_its_spelling_or_server() {
    use chat_prepare::tools_mode::is_web_egress_tool;
    for name in [
        "web_search",
        "Web-Search",
        "webSearch",
        "fetch_url",
        "fetchUrl",
        "fetch",
        "browse",
        "brave_web_search",
        "firecrawl_scrape",
    ] {
        assert!(is_web_egress_tool(name), "{name}");
    }
    for name in [
        "qa_972_notes",
        "get_current_time",
        "project_search",
        "fetcher_stats",
    ] {
        assert!(!is_web_egress_tool(name), "{name}");
    }
}
