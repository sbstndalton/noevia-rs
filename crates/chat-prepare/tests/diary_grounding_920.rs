//! noevia-rs#920 (review round 1): a local turn that carries the Diary (#894) gets one system line,
//! [`offer::DIARY_GROUNDING`], unless a Diary tool runs on it; never on a cloud route. The forced read covers
//! only the follow-ups the tool gate recognises; this line covers the rest ("And the one after that?").
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chat_prepare::offer::{self, OfferInput, ToolTurn, DIARY_GROUNDING};
use chat_prepare::toolboxes::{Toolbox, Writes};
use chat_prepare::Entry;
use js_json::JValue;

const Q1: &str = "What did I write in my diary most recently? Give the date and one detail.";

fn mk_box(id: &str, tool: &str) -> Toolbox {
    Toolbox {
        id: id.to_string(),
        label: id.to_string(),
        source: "builtin".to_string(),
        in_app: true,
        server: None,
        tools: vec![JValue::obj([(
            "function",
            JValue::obj([("name", JValue::Str(tool.to_string()))]),
        )])],
        reads: vec![tool.to_string()],
    }
}

fn entry(role: &str, content: &str) -> Entry {
    Entry {
        role: role.to_string(),
        content: content.to_string(),
        ..Entry::default()
    }
}

/// The history the web client sends for Q2: Q1 and its answer, no tool entries (#1700).
fn live_history() -> Vec<Entry> {
    vec![
        entry("user", Q1),
        entry(
            "assistant",
            "Your recent diary entries (synthetic QA): November 16 - Chat memory 9% full.",
        ),
    ]
}

/// Whether the turn needs the grounding line, and whether it offers the Diary at all.
fn turn(message: &str, history: &[Entry], local: bool, cloud_ungranted: bool) -> (bool, bool) {
    let boxes = vec![
        mk_box("core", "current_time"),
        mk_box("web-search", "web_search"),
        mk_box("diary", "diary_read_month"),
    ];
    let project = JValue::obj([
        ("id", JValue::Str("qa-894".to_string())),
        ("toolsMode", JValue::Str("auto".to_string())),
        (
            "toolboxes",
            JValue::Arr(vec![JValue::Str("core".to_string())]),
        ),
    ]);
    let writes = Writes::new(&boxes, &|_| false);
    let ready = |_: &Toolbox| true;
    let account_ready = |_: &str| true;
    let connected: Vec<String> = Vec::new();
    let oauth_ids: Vec<String> = Vec::new();
    let turn = ToolTurn {
        project: &project,
        diary_extras_id: None,
        message,
        history,
        turn_toolboxes: &JValue::Null,
        web_chip: None,
        compact_only: false,
        boxes: &boxes,
        connected: &connected,
        diary_enabled: true,
        oauth_ids: &oauth_ids,
        account_ready: &account_ready,
        automatic_ready: &ready,
        writes: &writes,
        local,
        strip_private: false,
        cloud_ungranted,
    };
    let sel = offer::select(&turn);
    let policy_blocks = |_: &str, _: bool| false;
    let prefill = |_: &str, _: Option<&str>| Some(100_000.0);
    let offered = offer::offer(
        &turn,
        &sel,
        OfferInput {
            ranked: Some(vec!["core".to_string()]),
            model: if local { "local-model" } else { "cloud-model" },
            prefill: &prefill,
            machine_scope: None,
            policy_blocks: &policy_blocks,
            template_gate: false,
        },
    )
    .unwrap();
    (
        offered.diary_grounding(&turn),
        sel.selected.iter().any(|id| id == "diary"),
    )
}

fn grounding(message: &str, history: &[Entry], local: bool, cloud_ungranted: bool) -> bool {
    turn(message, history, local, cloud_ungranted).0
}

const FOLLOW_UPS: [&str; 5] = [
    "And the one after that?",
    "Anything else that month?",
    "How was my mood then?",
    "Summarise that in two sentences.",
    // noevia-rs#978: dropped from the forced-read tables in #967 (it may ask about the chat), so on a carried
    // turn only this line keeps it grounded.
    "Did I mention anything about testing?",
];

#[test]
fn a_carried_diary_follow_up_gets_the_grounding_line_when_no_diary_tool_runs() {
    for q in FOLLOW_UPS {
        assert!(grounding(q, &live_history(), true, false), "{q}");
        // The gate picked nothing, or a tool that is not a Diary read: the line is in the route note.
        for gate_tool in [None, Some("get_current_time")] {
            let note = offer::grounded_route_note(String::new(), true, gate_tool);
            assert_eq!(note, DIARY_GROUNDING, "{q}");
        }
        let note = offer::grounded_route_note("Other note.".into(), true, None);
        assert_eq!(note, format!("Other note. {DIARY_GROUNDING}"));
    }
}

#[test]
fn the_line_is_absent_once_a_diary_tool_runs_on_the_turn() {
    // The gate prefetches (the result is in the turn before the model) or requires a Diary read.
    for tool in ["diary_read_month", "diary_list_months", "diary_read_today"] {
        assert_eq!(
            offer::grounded_route_note("Other note.".into(), true, Some(tool)),
            "Other note."
        );
    }
}

#[test]
fn the_line_never_appears_on_a_cloud_route() {
    for q in FOLLOW_UPS {
        for cloud_ungranted in [false, true] {
            assert!(
                !grounding(q, &live_history(), false, cloud_ungranted),
                "{q}"
            );
        }
    }
    assert_eq!(
        offer::grounded_route_note(String::new(), false, None),
        String::new()
    );
}

#[test]
fn no_line_without_any_diary_turn() {
    // A chat with no Diary turn, and a turn that is not local.
    assert!(!grounding("And the one after that?", &[], true, false));
    assert!(!grounding(Q1, &[], false, false));
}

/// noevia-rs#978 item 4: a turn whose own message routes the Diary gets the line too, so the model never answers it
/// ungrounded when the gate picks no Diary read (its decision service is down, or it picks another tool). When the
/// gate does run a Diary read, the line is dropped as on a carried turn.
#[test]
fn a_turn_that_routes_the_diary_itself_gets_the_line_unless_a_diary_tool_runs() {
    for history in [Vec::new(), live_history()] {
        assert!(grounding(Q1, &history, true, false));
        assert_eq!(
            offer::grounded_route_note(String::new(), true, None),
            DIARY_GROUNDING
        );
        assert_eq!(
            offer::grounded_route_note(String::new(), true, Some("diary_read_month")),
            ""
        );
    }
}

/// noevia-rs#978, PB48 live round 1: a request for new writing after Diary turns offered the Diary only by
/// carry-over ("Using: Core, Diary" on a poem). It neither carries the Diary nor gets the line, as in a fresh chat.
#[test]
fn a_creative_request_does_not_carry_the_diary() {
    let history = vec![
        entry("user", "What did I write most recently?"),
        entry(
            "assistant",
            "Your newest entry is Tue Nov 24 (synthetic QA).",
        ),
        entry("user", "And the time before that?"),
        entry("assistant", "The entry before is Nov 16 (synthetic QA)."),
        entry("user", "Summarise my diary entries from last week."),
        entry(
            "assistant",
            "Last week you wrote about QA runs (synthetic QA).",
        ),
    ];
    // The follow-ups in that chat do carry it.
    assert_eq!(
        turn("And the one after that?", &history, true, false),
        (true, true)
    );
    for q in [
        "Write a short poem about autumn.",
        "Tell me a story about a lighthouse keeper.",
    ] {
        assert_eq!(turn(q, &history, true, false), (false, false), "{q}");
        assert_eq!(turn(q, &[], true, false), (false, false), "{q}");
    }
}
