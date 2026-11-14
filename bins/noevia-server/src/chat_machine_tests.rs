//! chat_machine.rs: the plan's checks in order, the switch's locks, the error texts' cases and the machine-scoped
//! template tools gate (chat-template-caps.cjs `createToolsGate`'s machine map: TTLs, bound, single flight, marks).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use super::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const NOW: f64 = 1_794_571_200_000.0;
const ROW: &str = r#"{"version":1,"machines":[{"id":"qa-m1","name":"QA box","address":"http://10.0.0.7"},{"id":"qa-m2","name":"QA other","address":"http://10.0.0.8"}],"assignments":{"chatSmart":{"machine":"qa-m1","port":8080,"model":"qa-model"},"chatFast":{"machine":"qa-m2","port":9090,"model":"qa-fast"}}}"#;
const QA_LABEL: &str = "Smart model\u{2019}s machine (QA box)";
const URL: &str = "http://10.0.0.7:8080/v1/chat/completions";

/// A machine frame as a core naming `machines` writes it; `edit` changes the JSON text before it is read.
fn frame_with(edit: impl Fn(String) -> String) -> Prepared {
    let text = format!(
        r#"{{"type":"prepared","v":1,"startedAt":{NOW},"model":"qa-model","role":"smart","auto":true,"effort":"default",
"provider":{{"id":"machine:qa-m1","label":"{QA_LABEL}","localEngine":false,"capabilities":null}},
"upstreamUrl":"{URL}","limitScope":"qa","messages":[],"tools":[],"routes":[],
"writes":[],"public":[],"automaticOnlyWrites":[],"managerEnabled":false,"modelLease":false,
"runtimeLimit":{{"tokens":32768,"source":"{source}"}},
"machine":{{"id":"qa-m1","name":"QA box","role":"smart","port":8080,"model":"qa-model","baseUrl":"http://10.0.0.7:8080","contextTokens":32768}},
"chat":{{"id":"qa-chat","grantScope":"chat","grantHolder":null,"recentWrites":[],
"title":{{"chatId":"qa-chat","firstMessage":"QA","enabled":false}}}},
"turn":{{"message":"QA","streamIdleMs":0}}}}"#,
        source = chat_upstream::limit::hosted_limit(
            &js_json::parse(r#"{"contextTokens":32768}"#).unwrap()
        )
        .1
    );
    let edited = edit(text);
    Prepared::read(&js_json::parse(&edited).unwrap()).unwrap_or_else(|e| panic!("{e:?}: {edited}"))
}

fn frame() -> Prepared {
    frame_with(|t| t)
}

fn bound(p: &Prepared, row: Option<&str>) -> Bound {
    match plan(p, true, row, NOW) {
        Plan::Machine(b) => *b,
        other => panic!("not bound: {other:?}"),
    }
}

#[test]
fn a_frame_on_the_machine_it_names_is_bound() {
    let b = bound(&frame(), Some(ROW));
    assert_eq!(
        b.binding,
        MachineBinding {
            machine_id: "qa-m1".into(),
            role: "smart".into(),
            base_url: "http://10.0.0.7:8080".into(),
            url: URL.into(),
            model: "qa-model".into(),
            expires_ms: NOW + BINDING_MS,
        }
    );
    assert_eq!(b.target.model, "qa-model");
    assert_eq!(b.target.port, 8080);
}

/// Council p18-3: the frame noevia-core's half writes (rust-chat-native.cjs machineFact + preparedTurn with
/// `machineRow`, its test "a turn on an Inference machine hands off only to a front naming machines"): templateGate
/// true, the title kept, the hosted limit of the row as built, and a Manual pick's fact (no measured context, the
/// thinking switch, `manual`).
#[test]
fn the_frame_cores_machine_row_writes_is_bound() {
    let hosted = |row: &str| chat_upstream::limit::hosted_limit(&js_json::parse(row).unwrap());
    let (_, measured) = hosted(r#"{"contextTokens":32768}"#);
    let (tokens, source) = hosted("{}");
    let p = frame_with(|t| {
        t.replace(
            r#""model":"qa-model","role":"smart","auto":true"#,
            r#""model":"qa-other","role":"smart","auto":false"#,
        )
        .replace(
            r#""managerEnabled":false"#,
            r#""templateGate":true,"managerEnabled":false"#,
        )
        .replace(
            &format!(r#""runtimeLimit":{{"tokens":32768,"source":"{measured}"}}"#),
            &format!(r#""runtimeLimit":{{"tokens":{tokens},"source":"{source}"}}"#),
        )
        .replace(
            r#""contextTokens":32768}"#,
            r#""thinkingSwitch":true,"manual":true}"#,
        )
        .replace(
            r#""model":"qa-model","baseUrl""#,
            r#""model":"qa-other","baseUrl""#,
        )
        .replace(r#""enabled":false"#, r#""enabled":true"#)
    });
    assert!(p.template_gate);
    let m = p.machine.as_ref().unwrap();
    assert!(m.manual && m.thinking_switch && m.context_tokens.is_none());
    let b = bound(&p, Some(ROW));
    assert_eq!(b.binding.model, "qa-other");
    assert_eq!(
        b.target.model, "qa-other",
        "the Manual pick, not the role's assignment"
    );
    // The same fact without `manual` is a role whose assignment moved: refused.
    let automatic = frame_with(|t| {
        t.replace(
            r#""model":"qa-model","role""#,
            r#""model":"qa-other","role""#,
        )
        .replace(
            r#""model":"qa-model","baseUrl""#,
            r#""model":"qa-other","baseUrl""#,
        )
    });
    assert_eq!(plan(&automatic, true, Some(ROW), NOW), Plan::Refuse(MOVED));
}

#[test]
fn every_other_frame_is_not_a_machines() {
    // The QA provider row and the default one: the provider plan decides, nothing is read.
    let p = frame_with(|t| {
        t.replace("machine:qa-m1", "qa-provider")
            .replace(r#""machine":{"id":"qa-m1","name":"QA box","role":"smart","port":8080,"model":"qa-model","baseUrl":"http://10.0.0.7:8080","contextTokens":32768},"#, "")
    });
    assert_eq!(plan(&p, true, Some(ROW), NOW), Plan::NotMachine);
    assert_eq!(plan(&p, false, None, NOW), Plan::NotMachine);
}

#[test]
fn a_machine_frame_for_a_front_that_did_not_offer_is_refused() {
    assert_eq!(
        plan(&frame(), false, Some(ROW), NOW),
        Plan::Refuse(NOT_OFFERED)
    );
    // A machine row without the fact, or the fact on another row, is a machine frame too.
    let no_fact = frame_with(|t| {
        t.replace(r#""machine":{"id":"qa-m1","name":"QA box","role":"smart","port":8080,"model":"qa-model","baseUrl":"http://10.0.0.7:8080","contextTokens":32768},"#, "")
    });
    assert_eq!(
        plan(&no_fact, false, Some(ROW), NOW),
        Plan::Refuse(NOT_OFFERED)
    );
    assert_eq!(
        plan(&no_fact, true, Some(ROW), NOW),
        Plan::Refuse(NO_MACHINE_FACT)
    );
    let other_row = frame_with(|t| t.replace(r#""id":"machine:qa-m1""#, r#""id":"qa-provider""#));
    assert_eq!(
        plan(&other_row, true, Some(ROW), NOW),
        Plan::Refuse(NOT_MACHINE_ROW)
    );
    let other_machine =
        frame_with(|t| t.replace(r#""id":"machine:qa-m1""#, r#""id":"machine:qa-m2""#));
    assert_eq!(
        plan(&other_machine, true, Some(ROW), NOW),
        Plan::Refuse(NOT_MACHINE_ROW)
    );
}

#[test]
fn the_local_engine_is_never_asked_for_on_a_machine() {
    let lease = frame_with(|t| t.replace(r#""modelLease":false"#, r#""modelLease":true"#));
    assert_eq!(
        plan(&lease, true, Some(ROW), NOW),
        Plan::Refuse(LOCAL_ENGINE)
    );
    // managerEnabled with a runtimeLimit is not even a readable frame; without one it is the local engine.
    let manager = frame_with(|t| {
        t.replace(r#""managerEnabled":false"#, r#""managerEnabled":true"#)
            .replace(
                &format!(
                    r#""runtimeLimit":{{"tokens":32768,"source":"{}"}},"#,
                    chat_upstream::limit::PROVIDER_SETTING
                ),
                "",
            )
    });
    assert_eq!(
        plan(&manager, true, Some(ROW), NOW),
        Plan::Refuse(LOCAL_ENGINE)
    );
}

#[test]
fn the_model_and_the_assignment_must_agree_now() {
    let model = frame_with(|t| {
        t.replacen(
            r#""model":"qa-model","role""#,
            r#""model":"qa-other","role""#,
            1,
        )
    });
    assert_eq!(plan(&model, true, Some(ROW), NOW), Plan::Refuse(MODEL));
    for (name, row) in [
        ("no row", None),
        ("damaged", Some("{")),
        (
            "moved back",
            Some(r#"{"version":1,"machines":[],"assignments":{}}"#),
        ),
        ("renamed", Some(&*ROW.replace("QA box", "QA renamed"))),
        (
            "readdressed",
            Some(&*ROW.replace("http://10.0.0.7", "http://10.0.0.9")),
        ),
        (
            "new port",
            Some(&*ROW.replace(r#""port":8080"#, r#""port":8081"#)),
        ),
        (
            "another model",
            Some(&*ROW.replace(r#""model":"qa-model""#, r#""model":"qa-next""#)),
        ),
        (
            "another machine",
            Some(&*ROW.replace(
                r#""chatSmart":{"machine":"qa-m1""#,
                r#""chatSmart":{"machine":"qa-m2""#,
            )),
        ),
    ] {
        assert_eq!(
            plan(&frame(), true, row, NOW),
            Plan::Refuse(MOVED),
            "{name}"
        );
    }
    // #1849: a Manual pick may name a model the machine serves that is not the role's assignment.
    let manual = frame_with(|t| {
        t.replace(
            r#""contextTokens":32768}"#,
            r#""contextTokens":32768,"manual":true}"#,
        )
    });
    let next = ROW.replace(r#""model":"qa-model""#, r#""model":"qa-next""#);
    assert_eq!(bound(&manual, Some(&next)).binding.model, "qa-model");
}

#[test]
fn the_rebuilt_row_must_give_the_frames_label_address_and_limit() {
    let label = frame_with(|t| t.replace(QA_LABEL, "QA box"));
    assert_eq!(plan(&label, true, Some(ROW), NOW), Plan::Refuse(LABEL));
    let address = frame_with(|t| t.replace(URL, "http://10.0.0.7:8080/v1/completions"));
    assert_eq!(plan(&address, true, Some(ROW), NOW), Plan::Refuse(ADDRESS));
    let limit = frame_with(|t| t.replace(r#""tokens":32768"#, r#""tokens":8192"#));
    assert_eq!(plan(&limit, true, Some(ROW), NOW), Plan::Refuse(LIMIT));
    let none = frame_with(|t| {
        t.replace(
            &format!(
                r#""runtimeLimit":{{"tokens":32768,"source":"{}"}},"#,
                chat_upstream::limit::PROVIDER_SETTING
            ),
            "",
        )
    });
    assert_eq!(plan(&none, true, Some(ROW), NOW), Plan::Refuse(LIMIT));
    // The limit follows the measured context the row was built with.
    let measured = frame_with(|t| {
        t.replace(r#""tokens":32768"#, r#""tokens":65536"#)
            .replace(r#""contextTokens":32768"#, r#""contextTokens":65536"#)
    });
    assert!(matches!(
        plan(&measured, true, Some(ROW), NOW),
        Plan::Machine(_)
    ));
}

#[test]
fn the_switch_needs_the_hold_and_cores_half() {
    assert!(
        !offered_by(false, true, Some("1")),
        "never without the hold"
    );
    assert!(
        !offered_by(true, false, Some("1")),
        "never before core's half is paired"
    );
    assert!(offered_by(true, true, Some("1")));
    assert!(offered_by(true, true, Some(" 1 ")));
    for v in [None, Some(""), Some("0"), Some("true"), Some("native")] {
        assert!(!offered_by(true, true, v), "{v:?}");
    }
    // Council p18-3 wired the hold; core's half is the lock left.
    const { assert!(HOLD_WIRED) };
    const { assert!(!CORE_HALF) };
    assert!(!offered());
}

#[test]
fn the_caps_header_names_machines_only_when_offered() {
    let base = chat_turn::handoff::HANDOFF_CAPS.to_string();
    assert_eq!(with_caps(base.clone(), false), base);
    assert_eq!(with_caps(base.clone(), true), format!("{base},machines"));
    // Beside the provider rows' tokens, last; core splits the header on commas (handoffCaps.has('machines')).
    let rows = crate::chat_provider::front_caps(true, false);
    let named = with_caps(rows.clone(), true);
    assert!(named.starts_with(&rows));
    assert_eq!(named.split(',').filter(|t| *t == CAPS_TOKEN).count(), 1);
    // This build: never named (CORE_HALF), so the header is exactly the provider rows' as before.
    assert_eq!(with_caps(rows.clone(), offered()), rows);
}

#[test]
fn machine_turns_are_claimed_only_by_a_build_that_can_name_the_token() {
    let listed = crate::FEATURES
        .iter()
        .filter(|&&f| f == MACHINES_FEATURE)
        .count();
    assert_eq!(listed, usize::from(HOLD_WIRED && CORE_HALF));
    assert_eq!(MACHINES_FEATURE, "chat-machines-v1");
    // FEATURES says what the build can do; the caps say what this start offers core per turn.
    assert_ne!(MACHINES_FEATURE, CAPS_TOKEN);
}

async fn native_turn(service: &Arc<crate::machine_service::Service>, machine: &str) -> TurnHold {
    TurnHold::new(service.begin_native_turn(machine).await.unwrap())
}

#[tokio::test]
async fn a_turn_hold_counts_its_machine_until_it_is_released_once() {
    let service = Arc::new(crate::machine_service::Service::default());
    let hold = native_turn(&service, "qa-m1").await;
    let watcher = hold.clone();
    assert!(hold.held() && watcher.held());
    assert!(service.busy("qa-m1") && !service.busy("qa-m2"));
    // A second count on the same machine is its own.
    let other = service.begin_native_turn("qa-m1").await.unwrap();
    hold.release();
    assert!(!hold.held() && !watcher.held(), "clones share one count");
    watcher.release();
    hold.release();
    assert_eq!(
        other.machine().as_deref(),
        Some("qa-m1"),
        "the other count is untouched"
    );
    assert!(service.busy("qa-m1"));
    drop(other);
    assert!(!service.busy("qa-m1"));
}

#[tokio::test]
async fn the_client_leaving_gives_the_count_back_before_the_run_ends() {
    // chat_native.rs's watcher holds a clone: whichever releases first gives the count back; the run's release
    // after it does nothing.
    let service = Arc::new(crate::machine_service::Service::default());
    let run = native_turn(&service, "qa-m1").await;
    let watcher = run.clone();
    let task = tokio::spawn(async move { watcher.release() });
    task.await.unwrap();
    assert!(!run.held());
    assert!(!service.busy("qa-m1"), "free the moment the client left");
    run.release();
    assert!(!run.held());
    assert!(!service.busy("qa-m1"));
}

#[tokio::test]
async fn dropping_every_handle_gives_the_count_back() {
    // A turn that never reaches its run (chat_native.rs returns early) still frees its machine.
    let service = Arc::new(crate::machine_service::Service::default());
    let probe = service.begin_native_turn("qa-m2").await.unwrap();
    let hold = native_turn(&service, "qa-m2").await;
    let copy = hold.clone();
    drop(hold);
    assert!(copy.held(), "one handle left");
    drop(copy);
    // Only `probe` is counted now.
    assert_eq!(probe.machine().as_deref(), Some("qa-m2"));
    assert!(service.busy("qa-m2"));
    drop(probe);
    assert!(!service.busy("qa-m2"));
}

#[test]
fn the_error_texts_carry_connect_errors_cases() {
    assert_eq!(why_of(TIMED_OUT), Why::Timeout);
    assert_eq!(why_of(OFF_NETWORK), Why::NotOnThisNetwork);
    assert_eq!(why_of("error sending request"), Why::Other);
    assert_eq!(why_of(""), Why::Other);
    assert!(is_machine_row("machine:qa-m1"));
    assert!(!is_machine_row("qa-provider"));
}

// ---- the prefill sample (council p18-3) ----

#[test]
fn a_machine_sample_goes_to_cores_bridge_with_its_scope() {
    // rust-chat-native.cjs PREFILL_PATH reads exactly these keys (its test "a machine turn's prefill sample is
    // kept in that machine's scope").
    let body = prefill_body("qa-user", "qa-model", 52.0, 310.0, "machine:qa-m1");
    assert_eq!(
        js_json::stringify(&body).unwrap(),
        r#"{"user":"qa-user","model":"qa-model","promptTokens":52,"firstTokenMs":310,"measureScope":"machine:qa-m1"}"#
    );
}

type Seen = Arc<Mutex<Vec<(String, f64, f64, String)>>>;

fn recording() -> (PrefillSink, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&seen);
    let sink: PrefillSink = Arc::new(move |model: &str, prompt: f64, ms: f64, scope: &str| {
        into.lock()
            .unwrap()
            .push((model.to_string(), prompt, ms, scope.to_string()));
    });
    (sink, seen)
}

#[test]
fn the_front_machine_records_its_samples_in_its_own_scope() {
    let target = bound(&frame(), Some(ROW)).target;
    let (sink, seen) = recording();
    let m = FrontMachine::new(
        || Some(ROW.to_string()),
        target.clone(),
        NetFetch::new().unwrap(),
        ToolsGate::shared(),
    )
    .with_prefill(sink);
    Machine::prefill_sample(&m, "qa-model", 52.0, 310.0);
    Machine::prefill_sample(&m, "qa-other", 9000.0, 1200.5);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (
                "qa-model".to_string(),
                52.0,
                310.0,
                "machine:qa-m1".to_string()
            ),
            (
                "qa-other".to_string(),
                9000.0,
                1200.5,
                "machine:qa-m1".to_string()
            ),
        ]
    );
    // Without a sink nothing is recorded (and nothing unscoped either).
    let bare = FrontMachine::new(
        || Some(ROW.to_string()),
        target,
        NetFetch::new().unwrap(),
        ToolsGate::shared(),
    );
    Machine::prefill_sample(&bare, "qa-model", 52.0, 310.0);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

// ---- the gate ----

/// The TTL test's own clock (tests run in parallel; the others use [`frozen`]).
static CLOCK: AtomicU64 = AtomicU64::new(0);

#[allow(clippy::cast_precision_loss)]
fn clock() -> f64 {
    CLOCK.load(Ordering::SeqCst) as f64
}

/// A template the analysis says takes tools natively, and one it says must not get them.
const TAKES_TOOLS: &str = "{% for m in messages %}{{ m.content }}{% endfor %}{% if tools %}{{ tools | tojson }}{% endif %}";
const RAISES: &str = "{% for m in messages %}{% if m.role == 'tool' %}{{ raise_exception('no tools') }}{% endif %}{{ m.content }}{% endfor %}";

fn verdict_of(template: &str) -> bool {
    match chat_template_caps::analyze(template) {
        Ok(c) => c.send_tools,
        Err(_) => true,
    }
}

/// A clock that never moves (the TTL test has its own).
fn frozen() -> f64 {
    0.0
}

#[tokio::test]
async fn verdicts_are_cached_per_scope_and_model() {
    let gate = ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, GATE_MAX, frozen);
    let asked = AtomicUsize::new(0);
    let ask = |t: &'static str| {
        asked.fetch_add(1, Ordering::SeqCst);
        async move { Some(t.to_string()) }
    };
    let raises = verdict_of(RAISES);
    assert_eq!(
        gate.allows("machine:qa-m1", "qa-model", || ask(RAISES))
            .await,
        raises
    );
    assert_eq!(
        gate.allows("machine:qa-m1", "qa-model", || ask(TAKES_TOOLS))
            .await,
        raises,
        "cached"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // Another machine, another model: their own keys.
    assert_eq!(
        gate.allows("machine:qa-m2", "qa-model", || ask(TAKES_TOOLS))
            .await,
        verdict_of(TAKES_TOOLS)
    );
    assert_eq!(
        gate.allows("machine:qa-m1", "qa-other", || ask(TAKES_TOOLS))
            .await,
        verdict_of(TAKES_TOOLS)
    );
    assert_eq!(asked.load(Ordering::SeqCst), 3);
    assert_eq!(gate.len(), 3);
}

#[tokio::test]
async fn unknown_is_yes_for_the_short_ttl_and_a_verdict_for_the_long_one() {
    CLOCK.store(1_000_000, Ordering::SeqCst);
    let gate = ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, GATE_MAX, clock);
    assert!(
        gate.allows("machine:qa-m1", "qa-model", || async { None })
            .await
    );
    // Within 30 s the unknown verdict holds, even if the machine would now answer.
    CLOCK.fetch_add(29_999, Ordering::SeqCst);
    assert!(
        gate.allows("machine:qa-m1", "qa-model", || async {
            Some(RAISES.to_string())
        })
        .await
    );
    CLOCK.fetch_add(1, Ordering::SeqCst);
    let raises = verdict_of(RAISES);
    assert_eq!(
        gate.allows("machine:qa-m1", "qa-model", || async {
            Some(RAISES.to_string())
        })
        .await,
        raises
    );
    // The verdict holds 10 min, then is looked up again.
    CLOCK.fetch_add(599_999, Ordering::SeqCst);
    assert_eq!(
        gate.allows("machine:qa-m1", "qa-model", || async { None })
            .await,
        raises
    );
    CLOCK.fetch_add(1, Ordering::SeqCst);
    assert!(
        gate.allows("machine:qa-m1", "qa-model", || async { None })
            .await
    );
    // A blank template is known-nothing: tools allowed (and not an analysis failure).
    assert!(
        gate.allows("machine:qa-m1", "qa-blank", || async {
            Some(String::new())
        })
        .await
    );
}

#[tokio::test]
async fn the_oldest_written_key_leaves_first() {
    let gate = ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, 3, frozen);
    for m in ["a", "b", "c"] {
        gate.allows("machine:qa-m1", m, || async { Some(RAISES.to_string()) })
            .await;
    }
    // Re-writing "a" (a #1015 mark) moves it last, so "b" is the oldest now.
    gate.mark_unsupported("machine:qa-m1", "a");
    gate.allows("machine:qa-m1", "d", || async { Some(RAISES.to_string()) })
        .await;
    assert_eq!(gate.len(), 3);
    let asked = AtomicUsize::new(0);
    let ask = || {
        asked.fetch_add(1, Ordering::SeqCst);
        async { Some(TAKES_TOOLS.to_string()) }
    };
    assert!(
        !gate.allows("machine:qa-m1", "a", ask).await,
        "the mark holds"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    gate.allows("machine:qa-m1", "b", ask).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "b was evicted");
}

#[tokio::test]
async fn a_mark_makes_the_model_toolless_on_that_machine_only() {
    let gate = ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, GATE_MAX, frozen);
    gate.mark_unsupported("machine:qa-m1", "qa-model");
    assert!(
        !gate
            .allows("machine:qa-m1", "qa-model", || async {
                Some(TAKES_TOOLS.to_string())
            })
            .await
    );
    assert_eq!(
        gate.allows("machine:qa-m2", "qa-model", || async {
            Some(TAKES_TOOLS.to_string())
        })
        .await,
        verdict_of(TAKES_TOOLS)
    );
}

#[tokio::test]
async fn concurrent_misses_share_one_lookup() {
    let gate = ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, GATE_MAX, frozen);
    let asked = AtomicUsize::new(0);
    let (tx, rx) = tokio::sync::watch::channel(false);
    let slow = || {
        asked.fetch_add(1, Ordering::SeqCst);
        let mut rx = rx.clone();
        async move {
            let _ = rx.wait_for(|go| *go).await;
            Some(RAISES.to_string())
        }
    };
    let first = gate.allows("machine:qa-m1", "qa-model", slow);
    let second = gate.allows("machine:qa-m1", "qa-model", slow);
    let release = async {
        tokio::task::yield_now().await;
        let _ = tx.send(true);
    };
    let (a, b, ()) = tokio::join!(first, second, release);
    assert_eq!((a, b), (verdict_of(RAISES), verdict_of(RAISES)));
    assert_eq!(asked.load(Ordering::SeqCst), 1, "one lookup for both");
    assert!(
        gate.inflight.lock().unwrap().is_empty(),
        "the shared lookup is forgotten when done"
    );
}

#[test]
fn the_props_answer_gives_the_template_only_when_ok_and_text() {
    let ok = |body: &str| {
        Ok(Props::Ok {
            status: 200,
            body: js_json::parse(body).unwrap(),
        })
    };
    assert_eq!(
        template_of(ok(r#"{"chat_template":"T"}"#)),
        Some("T".into())
    );
    assert_eq!(
        template_of(ok(r#"{"chat_template":""}"#)),
        Some(String::new())
    );
    assert_eq!(template_of(ok(r#"{"chat_template":1}"#)), None);
    assert_eq!(template_of(ok(r#"{}"#)), None);
    assert_eq!(template_of(Ok(Props::NotOk { status: 404 })), None);
    assert_eq!(
        template_of(Err(machine_calls::PropsFailure::Unparsable)),
        None
    );
}
