//! The replay table: synthetic requests (`replay.v1.json`), each with the pick and the reason it
//! has to give, beside what today's rules answer for the same message (`chat-prepare`'s port of
//! `auto-router.cjs` and `system-one-router.cjs`: `fast-rule`, `smart`, `code`, or `ask` for the
//! model call that follows when no rule fires, which falls open to Fast).
//!
//! `cargo test -p model-decider --test replay -- --nocapture` prints the before and after table.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use chat_prepare::router::{rules, Rules};
use chat_prepare::system_one::clearly_simple;
use js_json::JValue;
use model_decider::{
    decide, estimate_tokens, Candidate, Hint, Latency, Request, RoleHint, Table, TableState,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    model: String,
    context: Option<u32>,
    #[serde(default = "yes")]
    served: bool,
    #[serde(default)]
    cloud: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    message: String,
    roster: String,
    loaded: Vec<String>,
    #[serde(default)]
    history_tokens: Option<u32>,
    #[serde(default)]
    images: bool,
    #[serde(default)]
    tools: bool,
    #[serde(default)]
    background: bool,
    #[serde(default)]
    private: bool,
    pinned: Option<String>,
    hint: Option<String>,
    table: Option<String>,
    memory_budget_mb: Option<u32>,
    why: String,
    before: String,
    pick: Option<String>,
    source: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    version: u32,
    rosters: BTreeMap<String, BTreeMap<String, Model>>,
    cases: Vec<Case>,
}

/// The roles in the order the front lists them.
const ORDER: [(&str, RoleHint); 4] = [
    ("fast", RoleHint::Fast),
    ("smart", RoleHint::Smart),
    ("code", RoleHint::Code),
    ("creative", RoleHint::Creative),
];

/// Today's answer for the message: the short-task rule, the router's rules, or the model call.
fn before(roster: &BTreeMap<String, Model>, message: &str) -> &'static str {
    if clearly_simple(message) {
        return "fast-rule";
    }
    let roles = JValue::obj(
        roster
            .iter()
            .map(|(role, m)| (role.as_str(), JValue::from(m.model.as_str()))),
    );
    match rules(&roles, message) {
        Rules::Role(role) => match role.as_str() {
            "smart" => "smart",
            "code" => "code",
            _ => "fast",
        },
        Rules::Ask { .. } => "ask",
    }
}

#[test]
fn replay_gives_the_expected_pick_and_reason() {
    let replay: Replay = serde_json::from_str(include_str!("replay.v1.json")).unwrap();
    assert_eq!(replay.version, 1);
    let table = Table::built_in().unwrap();
    let malformed = Table::parse(b"{\"schema\":1}").unwrap_err();
    let mut failures = Vec::new();
    println!("| Case | What it shows | Before (today's rules) | After | Reason |");
    println!("|---|---|---|---|---|");
    for case in &replay.cases {
        let roster = replay.rosters.get(&case.roster).expect("roster");
        let names: Vec<(&str, RoleHint, &Model, [&str; 1])> = ORDER
            .iter()
            .filter_map(|(role, hint)| {
                roster
                    .get(*role)
                    .map(|m| (*role, *hint, m, [m.model.as_str()]))
            })
            .collect();
        let candidates: Vec<Candidate<'_>> = names
            .iter()
            .map(|(role, hint, m, names)| Candidate {
                id: role,
                names,
                role: Some(*hint),
                served: m.served,
                loaded: case.loaded.iter().any(|l| l == role),
                cloud: m.cloud,
                context: m.context,
                vision: None,
                tools: None,
            })
            .collect();
        let request = Request {
            message: &case.message,
            hint: case.hint.as_deref().map(|h| match h {
                "fast" => Hint::Fast,
                "smart" => Hint::Smart,
                "code" => Hint::Code,
                other => panic!("hint {other}"),
            }),
            has_images: case.images,
            needs_tools: case.tools,
            prompt_tokens: case.history_tokens.unwrap_or(600) + estimate_tokens(case.message.len()),
            latency: if case.background {
                Latency::Background
            } else {
                Latency::Interactive
            },
            private: case.private,
            pinned: case.pinned.as_deref(),
            memory_budget_mb: case.memory_budget_mb,
        };
        let state = match case.table.as_deref() {
            None => TableState::Ready(&table),
            Some("missing") => TableState::Missing,
            Some("malformed") => TableState::Malformed(malformed),
            Some(other) => panic!("table {other}"),
        };
        let was = before(roster, &case.message);
        let d = decide(state, &request, &candidates);
        let line = d.line();
        println!(
            "| {} | {} | {} | {} | {} |",
            case.id,
            case.why,
            was,
            d.pick.as_deref().unwrap_or("no pick (current default)"),
            d.reason
        );
        if was != case.before
            || d.pick != case.pick
            || d.source.as_str() != case.source
            || d.reason != case.reason
        {
            failures.push(format!(
                "{}: before={was} {line} (expected before={} pick={:?} source={} reason={})",
                case.id, case.before, case.pick, case.source, case.reason
            ));
        }
        // The same request again gives the same answer.
        assert_eq!(decide(state, &request, &candidates), d, "{}", case.id);
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn every_case_has_its_own_id_and_the_edge_cases_are_there() {
    let replay: Replay = serde_json::from_str(include_str!("replay.v1.json")).unwrap();
    let mut ids: Vec<&str> = replay.cases.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), replay.cases.len());
    for reason in [
        "override",
        "table-missing",
        "table-malformed",
        "unmeasured-model",
        "too-long-for-context",
        "no-vision-model",
        "kept-loaded",
        "only-fit",
        "role-pin",
    ] {
        assert!(
            replay.cases.iter().any(|c| c.reason == reason),
            "no case for {reason}"
        );
    }
}
