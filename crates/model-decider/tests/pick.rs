//! The pick's safety rules, one by one: what always wins, what is never picked, and that the
//! answer holds nothing of the message.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use model_decider::{
    decide, Candidate, Decision, Hint, Latency, Request, RoleHint, Source, Table, TableError,
    TableState,
};

const FAST: [&str; 1] = ["gemma-4-E4B-it-qat-UD-Q4_K_XL"];
const SMART: [&str; 1] = ["Qwen3.8-27B-V3.1-UD-Q4_K_XL"];
const TINY: [&str; 1] = ["LFM3-1.7B-Q4_K_M"];
const CLOUD: [&str; 1] = ["provider-large-model"];
const HARD: &str =
    "Prove that the sum of two odd numbers is even and derive the rule step by step.";

fn cand<'a>(id: &'a str, names: &'a [&'a str], role: RoleHint, loaded: bool) -> Candidate<'a> {
    Candidate {
        id,
        names,
        role: Some(role),
        served: true,
        loaded,
        cloud: false,
        context: None,
        vision: None,
        tools: None,
    }
}

fn request(message: &str) -> Request<'_> {
    Request {
        message,
        hint: None,
        has_images: false,
        needs_tools: false,
        prompt_tokens: 800,
        latency: Latency::Interactive,
        private: true,
        pinned: None,
        memory_budget_mb: None,
    }
}

fn pair(fast_loaded: bool, smart_loaded: bool) -> [Candidate<'static>; 2] {
    [
        cand("fast", &FAST, RoleHint::Fast, fast_loaded),
        cand("smart", &SMART, RoleHint::Smart, smart_loaded),
    ]
}

fn run(req: &Request<'_>, candidates: &[Candidate<'_>]) -> Decision {
    let table = Table::built_in().unwrap();
    decide(TableState::Ready(&table), req, candidates)
}

#[test]
fn a_pin_wins_before_anything_is_read() {
    let pinned = Request {
        pinned: Some("manual"),
        has_images: true,
        ..request(HARD)
    };
    for state in [
        TableState::Missing,
        TableState::Malformed(TableError::NotJson),
    ] {
        let d = decide(state, &pinned, &[]);
        assert_eq!(
            (d.pick.as_deref(), d.source, d.reason),
            (Some("manual"), Source::Override, "override")
        );
        assert!(d.class.is_none());
    }
}

#[test]
fn no_usable_table_is_no_pick() {
    let c = pair(true, false);
    for (state, reason) in [
        (TableState::Missing, "table-missing"),
        (TableState::Malformed(TableError::Policy), "table-malformed"),
    ] {
        let d = decide(state, &request(HARD), &c);
        assert_eq!(
            (d.pick, d.source, d.reason),
            (None, Source::Fallback, reason)
        );
        assert!(d.scores.is_empty());
    }
}

#[test]
fn a_cloud_candidate_never_answers_a_private_turn() {
    // The cloud model is the only one that could answer the hard request well; it is still dropped.
    let mut cloud = cand("smart", &CLOUD, RoleHint::Smart, true);
    cloud.cloud = true;
    let d = run(&request(HARD), &[cloud]);
    assert_eq!((d.pick, d.reason), (None, "no-local-candidate"));
    let d = run(
        &request(HARD),
        &[cand("fast", &FAST, RoleHint::Fast, false), cloud],
    );
    assert_eq!(d.pick.as_deref(), Some("fast"));
    // Even named like a measured local model, a cloud candidate is out.
    let mut disguised = cand("smart", &SMART, RoleHint::Smart, true);
    disguised.cloud = true;
    let d = run(
        &request(HARD),
        &[cand("fast", &FAST, RoleHint::Fast, false), disguised],
    );
    assert_eq!(d.pick.as_deref(), Some("fast"));
    assert!(d.scores.iter().all(|s| s.id != "smart"));
}

#[test]
fn a_model_the_table_has_not_measured_is_never_scored() {
    let unknown = ["some-other-model-Q5"];
    let d = run(
        &request(HARD),
        &[
            cand("fast", &FAST, RoleHint::Fast, true),
            cand("smart", &unknown, RoleHint::Smart, false),
        ],
    );
    assert_eq!(
        (d.pick, d.source, d.reason),
        (None, Source::Fallback, "unmeasured-model")
    );
    assert!(d.scores.is_empty());
}

#[test]
fn a_model_that_is_not_served_or_does_not_fit_is_dropped() {
    let mut c = pair(true, false);
    c[1].served = false;
    let d = run(&request(HARD), &c);
    assert_eq!((d.pick.as_deref(), d.reason), (Some("fast"), "only-fit"));

    let mut c = pair(true, false);
    c[1].context = Some(8192);
    let long = Request {
        prompt_tokens: 7000,
        ..request(HARD)
    };
    let d = run(&long, &c);
    assert_eq!((d.pick.as_deref(), d.reason), (Some("fast"), "only-fit"));
    // The served context can only narrow the table's native size, never widen it.
    c[0].context = Some(10_000_000);
    let huge = Request {
        prompt_tokens: 200_000,
        ..request(HARD)
    };
    let d = run(&huge, &c);
    assert_eq!((d.pick, d.reason), (None, "too-long-for-context"));

    let budget = Request {
        memory_budget_mb: Some(1000),
        ..request(HARD)
    };
    let d = run(&budget, &pair(true, false));
    assert_eq!((d.pick, d.reason), (None, "over-memory-budget"));
}

#[test]
fn images_need_vision_and_a_required_tool_needs_a_model_that_takes_tools() {
    let seeing = Request {
        has_images: true,
        ..request("What is in this picture?")
    };
    let d = run(&seeing, &pair(true, false));
    assert_eq!((d.pick, d.reason), (None, "no-vision-model"));
    // What the caller knows of the served model counts over the table.
    let mut c = pair(true, false);
    c[1].vision = Some(true);
    let d = run(&seeing, &c);
    assert_eq!((d.pick.as_deref(), d.reason), (Some("smart"), "only-fit"));

    let acting = Request {
        needs_tools: true,
        ..request("Add a reminder for my next meeting.")
    };
    let mut c = pair(true, false);
    c[0].tools = Some(false);
    let d = run(&acting, &c);
    assert_eq!((d.pick.as_deref(), d.reason), (Some("smart"), "only-fit"));
    c[1].tools = Some(false);
    let d = run(&acting, &c);
    assert_eq!((d.pick, d.reason), (None, "no-tool-model"));

    // A model that failed every measured tool task is out, whatever its template takes.
    let zero = include_str!("../table/capabilities.v1.json")
        .replacen("\"math_tools\": 70,", "\"math_tools\": 0,", 1)
        .replacen("\"humaneval_tools\": 100,", "\"humaneval_tools\": 0,", 1);
    let table = Table::parse(zero.as_bytes()).unwrap();
    let c = [
        cand("fast", &TINY, RoleHint::Fast, true),
        cand("smart", &FAST, RoleHint::Smart, false),
    ];
    let d = decide(TableState::Ready(&table), &acting, &c);
    assert_eq!((d.pick.as_deref(), d.reason), (Some("smart"), "only-fit"));
}

#[test]
fn a_loaded_model_keeps_the_turn_unless_another_is_clearly_better() {
    let easy = request("Thanks, that helped!");
    assert_eq!(run(&easy, &pair(false, true)).reason, "kept-loaded");
    assert_eq!(
        run(&easy, &pair(false, true)).pick.as_deref(),
        Some("smart")
    );
    assert_eq!(run(&easy, &pair(true, false)).pick.as_deref(), Some("fast"));
    assert_eq!(
        run(&easy, &pair(false, false)).pick.as_deref(),
        Some("fast")
    );
    // Both loaded: no swap either way, the better fit answers.
    assert_eq!(run(&easy, &pair(true, true)).pick.as_deref(), Some("fast"));
    // Hard work is worth the swap.
    let d = run(&request(HARD), &pair(true, false));
    assert_eq!(d.pick.as_deref(), Some("smart"));
    assert_ne!(d.reason, "kept-loaded");
}

#[test]
fn the_code_and_creative_roles_only_get_their_own_kind_of_request() {
    const NINE: [&str; 1] = ["Qwen3.5-9B-UD-Q4_K_XL"];
    let with = |role: RoleHint, id: &'static str, loaded: [bool; 3]| {
        let [fast, smart, third] = loaded;
        [
            cand("fast", &FAST, RoleHint::Fast, fast),
            cand("smart", &SMART, RoleHint::Smart, smart),
            cand(id, &NINE, role, third),
        ]
    };
    let code = with(RoleHint::Code, "code", [true, false, false]);
    let d = run(
        &request("Fix this python function, it raises a type error."),
        &code,
    );
    assert_eq!((d.pick.as_deref(), d.reason), (Some("code"), "role-pin"));
    let d = run(&request(HARD), &code);
    assert!(d.scores.iter().all(|s| s.id != "code"));

    let poem = request("Write a poem about the sea in winter.");
    let free = with(RoleHint::Creative, "creative", [false, false, false]);
    assert_eq!(run(&poem, &free).pick.as_deref(), Some("creative"));
    let resident = with(RoleHint::Creative, "creative", [false, false, true]);
    assert_eq!(run(&poem, &resident).pick.as_deref(), Some("creative"));
    // Another model is loaded: Creative would cost a swap, so it is not offered.
    let busy = with(RoleHint::Creative, "creative", [true, false, false]);
    let d = run(&poem, &busy);
    assert_ne!(d.pick.as_deref(), Some("creative"));
    assert!(d.scores.iter().all(|s| s.id != "creative"));
}

#[test]
fn the_verdict_of_the_decision_model_counts_only_where_the_rules_cannot_tell() {
    let unreadable = "Ich brauche heute etwas Unterstützung bei einer längeren Angelegenheit.";
    let c = pair(true, false);
    let plain = run(&request(unreadable), &c);
    let hinted = run(
        &Request {
            hint: Some(Hint::Smart),
            ..request(unreadable)
        },
        &c,
    );
    assert_eq!(plain.pick.as_deref(), Some("fast"));
    assert_eq!(hinted.pick.as_deref(), Some("smart"));
    let readable = Request {
        hint: Some(Hint::Smart),
        ..request("Thanks, that helped!")
    };
    assert_eq!(run(&readable, &c).pick.as_deref(), Some("fast"));
}

#[test]
fn nothing_of_the_message_or_of_a_model_name_is_in_the_answer() {
    let secret = "zebracanary password=hunter2-swordfish explain step by step why 4111111111111111";
    let weird = ["gemma-4-E4B-it-qat-UD-Q4_K_XL"];
    let c = [
        cand("fast", &weird, RoleHint::Fast, true),
        cand("smart", &SMART, RoleHint::Smart, false),
        // An id the line cannot print as it is.
        cand("Role With Spaces\nand a line", &TINY, RoleHint::Code, false),
    ];
    let d = run(&request(secret), &c);
    let shown = format!("{} {d:?}", d.line());
    for part in [
        "zebracanary",
        "hunter2",
        "swordfish",
        "4111",
        "password",
        "gemma",
        "Qwen",
        "27B",
    ] {
        assert!(!shown.contains(part), "{part} in {shown}");
    }
    assert!(!d.line().contains('\n'));
    let pinned = Request {
        pinned: Some("has\nnewline and spaces"),
        ..request(secret)
    };
    let d = decide(TableState::Missing, &pinned, &[]);
    assert!(
        d.line().starts_with("pick=? source=override "),
        "{}",
        d.line()
    );
}

#[test]
fn a_background_turn_weighs_the_wait_less() {
    let ask = "Explain how a transformer network works and compare it to a recurrent network.";
    let c = pair(true, false);
    let now = run(&request(ask), &c);
    let later = run(
        &Request {
            latency: Latency::Background,
            ..request(ask)
        },
        &c,
    );
    let gap = |d: &Decision| {
        let of = |id: &str| d.scores.iter().find(|s| s.id == id).unwrap().total;
        of("smart") - of("fast")
    };
    assert!(gap(&later) > gap(&now));
}
