//! The native preparation in shadow (slice P7a) replayed on recorded Node output
//! (`fixtures/node-shadow.v1.json`, written by `record_shadow.cjs`): whole free-chat turns
//! through core's `createChatHandler` with the native hand-off asked for. For every turn core
//! handed off, `shadow::compare` with the recorded inputs (the request, the account's files as
//! written, the free chat list, the zone, the toolbox catalogue) must say `match`, or skip with
//! the reason the turn is not covered; never `diff` or `failed`. Without the catalogue (the front
//! has none yet) a history that needs it is skipped and the rest still match.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use chat_prepare::shadow::{compare, Catalogue, Settings, ShadowTurn, Verdict};
use chat_prepare::toolboxes::Toolbox;
use chat_prepare::tools_mode::{is_public_tool_name, PRIVATE_CORE_TOOLS};
use js_json::{wtf16, JValue};

const FIXTURE: &str = include_str!("fixtures/node-shadow.v1.json");

fn fixture() -> JValue {
    wtf16::parse(FIXTURE).expect("the fixture is JSON")
}

fn items<'a>(v: &'a JValue, key: &str) -> &'a [JValue] {
    match v.get(key) {
        JValue::Arr(a) => a,
        _ => &[],
    }
}

/// The bytes Node's `fs.writeFileSync(path, text)` writes: UTF-8, a lone surrogate as U+FFFD.
fn file_bytes(v: &JValue) -> Option<Vec<u8>> {
    let text = v.as_str()?;
    let mut out = String::new();
    for c in text.chars() {
        out.push(if wtf16::lone_unit(c).is_some() {
            '\u{FFFD}'
        } else {
            c
        });
    }
    Some(out.into_bytes())
}

fn toolbox(v: &JValue) -> Toolbox {
    Toolbox {
        id: v.get("id").as_str().unwrap().to_string(),
        label: String::new(),
        source: String::new(),
        in_app: false,
        server: None,
        // Recorded as names; a box holds `{ type: 'function', function: { name } }`.
        tools: items(v, "tools")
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
        reads: Vec::new(),
    }
}

struct Replayed {
    name: String,
    /// Core's system message holds a chat frame block.
    framed: bool,
    verdict: Verdict,
    without_catalogue: Verdict,
}

fn replay(f: &JValue) -> Vec<Replayed> {
    let cap = f.get("historyCap").as_num().unwrap() as usize;
    let mut out = Vec::new();
    for t in items(f, "turns") {
        let frame = t.get("prepared");
        if !frame.is_object() {
            continue;
        }
        let input = t.get("input");
        // getProject(body.projectId): the recorded projects.
        let pid = input.get("body").get("projectId");
        let project = items(input, "projects")
            .iter()
            .find(|p| !pid.is_nullish() && p.get("id") == pid);
        let boxes: Vec<Toolbox> = items(input, "toolboxes").iter().map(toolbox).collect();
        // isWriteTool as core answered it per box (a name no box offers is a write, as in Node).
        let writes: Vec<&str> = items(input, "toolboxes")
            .iter()
            .flat_map(|b| items(b, "writes").iter().filter_map(|n| n.as_str()))
            .collect();
        let is_write = |name: &str| {
            chat_prepare::toolboxes::never_standing(name)
                || writes.contains(&name)
                || !boxes.iter().any(|b| b.offers(name))
        };
        // The names the recorded in-process MCP server holds (projectEditTool's server check).
        let held: Vec<&str> = items(input, "inApp")
            .iter()
            .filter_map(|n| n.as_str())
            .collect();
        let in_app = |name: &str| held.contains(&name);
        let known =
            |name: &str| PRIVATE_CORE_TOOLS.contains(&name) || boxes.iter().any(|b| b.offers(name));
        let carry = |name: &str| is_public_tool_name(Some(name), &boxes);
        let instructions = file_bytes(input.get("instructions"));
        let memory = file_bytes(input.get("memory"));
        let empty = JValue::Arr(Vec::new());
        let free = match input.get("freeChats") {
            JValue::Null | JValue::Undefined => &empty,
            list => list,
        };
        let run = |catalogue: Option<Catalogue<'_>>| {
            compare(&ShadowTurn {
                body: input.get("body"),
                frame,
                instructions: instructions.as_deref(),
                memory: memory.as_deref(),
                free_chats: Some(free),
                project,
                roles: Some(input.get("roles")),
                last_loaded: input.get("lastLoaded").as_str(),
                time_zone: input.get("tz").as_str().unwrap(),
                chat_framing: input.get("chatFraming").as_bool(),
                history_cap: cap,
                titles: true,
                workspace: true,
                // No settings database is the same as no rows: both read `undefined`.
                settings: Some(Settings {
                    effort_default: input.get("settings").get("reasoning_effort_default"),
                    sampling_presets: input.get("settings").get("auto_sampling_presets_enabled"),
                }),
                catalogue,
            })
        };
        let system = items(frame, "messages")
            .first()
            .map(|m| m.get("content").as_str().unwrap_or_default().to_string())
            .unwrap_or_default();
        out.push(Replayed {
            name: t.get("name").as_str().unwrap_or_default().to_string(),
            framed: system.contains("Chat frame (set by the user)"),
            verdict: run(Some(Catalogue {
                known_tool: &known,
                carry_orphan_tool: &carry,
                boxes: &boxes,
                is_write: &is_write,
                in_app: &in_app,
            })),
            without_catalogue: run(None),
        });
    }
    out
}

#[test]
fn the_fixture_names_its_node_sources() {
    let f = fixture();
    assert_eq!(f.get("version").as_num(), Some(1.0));
    for file in ["server/chat.cjs", "server/rust-chat-native.cjs"] {
        let sha = f.get("sources").get(file).as_str().unwrap_or_default();
        assert_eq!(sha.len(), 64, "{file}");
    }
}

#[test]
fn every_handed_off_free_chat_turn_is_core_s_or_named_as_not_covered() {
    let f = fixture();
    let replayed = replay(&f);
    assert!(replayed.len() >= 100, "{} handed off", replayed.len());
    let wrong: Vec<String> = replayed
        .iter()
        .filter(|r| {
            matches!(
                r.verdict,
                Verdict::Diff(_) | Verdict::Failed(_) | Verdict::Skip("project-store")
            ) || matches!(r.without_catalogue, Verdict::Diff(_) | Verdict::Failed(_))
        })
        .map(|r| {
            format!(
                "{}: {} / without the catalogue {}",
                r.name,
                r.verdict.line(),
                r.without_catalogue.line()
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} differ from core:\n{}",
        wrong.len(),
        replayed.len(),
        wrong[..wrong.len().min(8)].join("\n")
    );
    // Everything built is core's: a match, or (P7d) all but a Manual turn's default model.
    let covered = |v: Verdict| matches!(v, Verdict::Match | Verdict::Skip("manual-default"));
    let matched = replayed.iter().filter(|r| covered(r.verdict)).count();
    // P7d-2: with the last-loaded model known, a Manual turn's model is compared too.
    let full = replayed
        .iter()
        .filter(|r| r.verdict == Verdict::Match)
        .count();
    assert!(
        full * 10 >= replayed.len() * 9,
        "only {full} of {} fully matched",
        replayed.len()
    );
    // The model is compared for Automatic turns and projects with their own model: they match.
    let modelled: Vec<&Replayed> = replayed
        .iter()
        .filter(|r| r.name.starts_with("auto_") || r.name.starts_with("project_own_model"))
        .collect();
    assert!(
        modelled.len() >= 30,
        "{} turns with a compared model",
        modelled.len()
    );
    for r in &modelled {
        assert_eq!(r.verdict, Verdict::Match, "{}", r.name);
    }
    // P7c: project turns are covered; the ones with what is not ported yet are skipped by name.
    let project_matched = replayed
        .iter()
        .filter(|r| r.name.contains("project") && covered(r.verdict))
        .count();
    assert!(
        project_matched >= 40,
        "{project_matched} project turns matched"
    );
    for (name, reason) in [
        ("project_files_skipped", "files"),
        ("project_shared_context_skipped", "shared-context"),
        ("project_assets_skipped", "assets"),
        ("free_chat_context_project_skipped", "context-project"),
        ("project_context_high_skipped", "context-profile"),
    ] {
        let r = replayed.iter().find(|r| r.name == name).unwrap();
        assert_eq!(r.verdict, Verdict::Skip(reason), "{name}");
    }
    let mut counts = std::collections::BTreeMap::new();
    for r in &replayed {
        *counts.entry(r.verdict.line()).or_insert(0) += 1;
        *counts
            .entry(format!(
                "without the catalogue: {}",
                r.without_catalogue.line()
            ))
            .or_insert(0) += 1;
    }
    println!("{} handed off: {counts:?}", replayed.len());
    assert!(
        matched * 10 >= replayed.len() * 8,
        "only {matched} of {} matched",
        replayed.len()
    );
    // Without the catalogue only a history that needs it is skipped; everything else is the same.
    for r in &replayed {
        if r.without_catalogue != r.verdict {
            assert!(
                matches!(
                    r.without_catalogue,
                    Verdict::Skip("tool-history" | "catalogue")
                ),
                "{}: {}",
                r.name,
                r.without_catalogue.line()
            );
            assert!(covered(r.verdict), "{}", r.name);
        }
    }
    assert!(replayed
        .iter()
        .any(|r| r.without_catalogue == Verdict::Skip("tool-history")));
    // A confirmed frame with chat framing on: its block is built and matches.
    let framed: Vec<&Replayed> = replayed.iter().filter(|r| r.framed).collect();
    assert!(framed.len() >= 5, "{} framed", framed.len());
    assert!(framed.iter().all(|r| covered(r.verdict)));
}

/// A frame whose messages are not the native ones is reported where they first differ, and a
/// frame with a message more or less too.
#[test]
fn a_difference_is_located_without_its_text() {
    let f = fixture();
    let t = items(&f, "turns")
        .iter()
        .find(|t| {
            t.get("prepared").is_object()
                && items(t.get("prepared"), "messages").len() >= 2
                && t.get("input").get("instructions").is_nullish()
        })
        .unwrap();
    let input = t.get("input");
    let free = JValue::Arr(Vec::new());
    let memory = file_bytes(input.get("memory"));
    let check = |frame: &JValue| {
        compare(&ShadowTurn {
            body: input.get("body"),
            frame,
            instructions: None,
            memory: memory.as_deref(),
            free_chats: Some(&free),
            project: None,
            roles: None,
            last_loaded: None,
            time_zone: input.get("tz").as_str().unwrap(),
            chat_framing: Some(false),
            history_cap: f.get("historyCap").as_num().unwrap() as usize,
            titles: true,
            workspace: true,
            settings: None,
            catalogue: None,
        })
    };
    let frame = t.get("prepared").clone();
    let n = items(&frame, "messages").len();
    let with = |messages: Vec<JValue>| {
        let JValue::Obj(mut items) = frame.clone() else {
            panic!()
        };
        wtf16::set(&mut items, "messages", JValue::Arr(messages));
        JValue::Obj(items)
    };
    let mut messages = items(&frame, "messages").to_vec();
    // The last message's text changed in its 5th unit.
    let last = messages.last().unwrap().clone();
    let content = last.get("content").as_str().unwrap().to_string();
    let changed: String = content
        .chars()
        .enumerate()
        .map(|(i, c)| if i == 4 { '\u{2603}' } else { c })
        .collect();
    let JValue::Obj(mut m) = last else { panic!() };
    wtf16::set(&mut m, "content", JValue::from(changed));
    *messages.last_mut().unwrap() = JValue::Obj(m);
    match check(&with(messages.clone())) {
        Verdict::Diff(d) => {
            assert_eq!((d.message, d.ours, d.core), (n - 1, n, n));
            assert!(d.unit > 4);
        }
        other => panic!("{other:?}"),
    }
    // One message fewer, one more.
    match check(&with(items(&frame, "messages")[..n - 1].to_vec())) {
        Verdict::Diff(d) => assert_eq!((d.message, d.ours, d.core), (n - 1, n, n - 1)),
        other => panic!("{other:?}"),
    }
    let mut more = items(&frame, "messages").to_vec();
    more.push(JValue::Null);
    match check(&with(more)) {
        Verdict::Diff(d) => assert_eq!((d.message, d.ours, d.core), (n, n, n + 1)),
        other => panic!("{other:?}"),
    }
    assert!(!check(&frame).line().contains(&content));
    // A `chat` or `turn` field that is not the native one is named by its field.
    for (field, key) in [("chat", "key"), ("turn", "streamIdleMs")] {
        let JValue::Obj(mut items) = frame.clone() else {
            panic!()
        };
        let JValue::Obj(mut inner) = frame.get(field).clone() else {
            panic!()
        };
        wtf16::set(&mut inner, key, JValue::from("qa-other"));
        wtf16::set(&mut items, field, JValue::Obj(inner));
        match check(&JValue::Obj(items)) {
            Verdict::Diff(d) => assert_eq!((d.field, d.message), (field, 0)),
            other => panic!("{field}: {other:?}"),
        }
    }
    // noevia-rs#681: a core that names `turn-fence` (newer than the oracle pin) puts its random token in
    // `chat.turnFence`, right after `recentWrites`. That is carried, not a diff; any other shape still is.
    let fenced = |fence: JValue| {
        let JValue::Obj(mut items) = frame.clone() else {
            panic!()
        };
        let JValue::Obj(chat) = frame.get("chat").clone() else {
            panic!()
        };
        let mut out = Vec::new();
        for (k, v) in chat {
            let after = k == "recentWrites";
            out.push((k, v));
            if after {
                out.push(("turnFence".to_string(), fence.clone()));
            }
        }
        wtf16::set(&mut items, "chat", JValue::Obj(out));
        JValue::Obj(items)
    };
    let plain = check(&frame);
    assert!(!matches!(plain, Verdict::Diff(_)), "{plain:?}");
    assert_eq!(
        check(&fenced(JValue::from("0123456789abcdef0123456789abcdef"))),
        plain
    );
    for bad in [
        JValue::from("0123456789ABCDEF0123456789ABCDEF"),
        JValue::from("qa-short"),
        JValue::Null,
    ] {
        match check(&fenced(bad)) {
            Verdict::Diff(d) => assert_eq!((d.field, d.message), ("chat", 0)),
            other => panic!("{other:?}"),
        }
    }
}

/// What the recording cannot show: an Automatic turn routed to the Code role (chat.cjs adds its route
/// note to the system message) and a free list that could not be read with chat framing on are
/// skipped, not compared.
#[test]
fn a_code_route_and_an_unreadable_free_list_are_skipped() {
    let f = fixture();
    let t = items(&f, "turns")
        .iter()
        .find(|t| t.get("prepared").is_object())
        .unwrap();
    let input = t.get("input");
    let empty = JValue::Arr(Vec::new());
    let check = |frame: &JValue, free: Option<&JValue>, framing: Option<bool>| {
        compare(&ShadowTurn {
            body: input.get("body"),
            frame,
            instructions: None,
            memory: None,
            free_chats: free,
            project: None,
            roles: None,
            last_loaded: None,
            time_zone: "UTC",
            chat_framing: framing,
            history_cap: 1000,
            titles: true,
            workspace: true,
            settings: None,
            catalogue: None,
        })
    };
    let JValue::Obj(mut items) = t.get("prepared").clone() else {
        panic!()
    };
    wtf16::set(&mut items, "role", JValue::from("code"));
    let code = JValue::Obj(items);
    assert_eq!(
        check(&code, Some(&empty), Some(false)),
        Verdict::Skip("code-route")
    );
    let frame = t.get("prepared");
    assert_eq!(check(frame, None, Some(true)), Verdict::Skip("free-list"));
    assert_eq!(check(frame, None, None), Verdict::Skip("free-list"));
    assert_ne!(check(frame, None, Some(false)), Verdict::Skip("free-list"));
}

/// The effort, Fast thinking switch and sampling presets of the recorded frames (settings rows varied)
/// are the native ones, and one that is not is named by its field.
#[test]
fn the_effort_and_sampling_follow_the_settings_rows() {
    let f = fixture();
    let frames: Vec<&JValue> = items(&f, "turns")
        .iter()
        .map(|t| t.get("prepared"))
        .filter(|p| p.is_object())
        .collect();
    assert!(frames
        .iter()
        .any(|p| p.get("effort").as_str() == Some("high")));
    assert!(frames
        .iter()
        .any(|p| p.get("effort").as_str() == Some("low")));
    assert!(frames
        .iter()
        .any(|p| matches!(p.get("sampling"), JValue::Obj(items) if !items.is_empty())));
    assert!(frames
        .iter()
        .any(|p| matches!(p.get("sampling"), JValue::Obj(items) if items.is_empty())));
    // Automatic turns (recorded with roles and a classifier verdict): a Fast route at the account
    // default effort runs with thinking off and the effort lowered.
    assert!(frames
        .iter()
        .any(|p| p.get("thinkingOff") == &JValue::Bool(true)));
    assert!(frames.iter().any(|p| p.get("auto") == &JValue::Bool(true)
        && p.get("role").as_str() == Some("fast")
        && p.get("effort").as_str() == Some("low")));
    assert!(frames
        .iter()
        .any(|p| p.get("auto") == &JValue::Bool(true) && p.get("role").as_str() == Some("smart")));
    // The same write twice, and once with its arguments in another key order: one fingerprint.
    let dedupe = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("history_applied_dedupe"))
        .unwrap();
    assert_eq!(
        items(dedupe.get("prepared").get("chat"), "recentWrites").len(),
        3
    );
    let t = items(&f, "turns")
        .iter()
        .find(|t| t.get("prepared").is_object() && t.get("input").get("settings").is_object())
        .unwrap();
    let input = t.get("input");
    let empty = JValue::Arr(Vec::new());
    let check = |frame: &JValue| {
        compare(&ShadowTurn {
            body: input.get("body"),
            frame,
            instructions: None,
            memory: None,
            free_chats: Some(&empty),
            project: None,
            roles: None,
            last_loaded: None,
            time_zone: input.get("tz").as_str().unwrap(),
            chat_framing: Some(false),
            history_cap: 1000,
            titles: true,
            workspace: true,
            settings: Some(Settings {
                effort_default: input.get("settings").get("reasoning_effort_default"),
                sampling_presets: input.get("settings").get("auto_sampling_presets_enabled"),
            }),
            catalogue: None,
        })
    };
    let JValue::Obj(mut items) = t.get("prepared").clone() else {
        panic!()
    };
    wtf16::set(&mut items, "effort", JValue::from("qa-other"));
    match check(&JValue::Obj(items)) {
        Verdict::Diff(d) => assert_eq!(d.field, "effort"),
        other => panic!("{other:?}"),
    }
}

/// A new project chat's id is core's (its random part cannot be made again), but only one of the
/// shape chat.cjs makes during the turn is taken: another shows as a diff in `chat`.
#[test]
fn a_new_project_chat_takes_only_an_id_chat_cjs_makes() {
    let f = fixture();
    let t = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("project_no_chat_id"))
        .unwrap();
    let input = t.get("input");
    let project = items(input, "projects").first().unwrap();
    let empty = JValue::Arr(Vec::new());
    let check = |frame: &JValue| {
        compare(&ShadowTurn {
            body: input.get("body"),
            frame,
            instructions: None,
            memory: None,
            free_chats: Some(&empty),
            project: Some(project),
            roles: None,
            last_loaded: None,
            time_zone: input.get("tz").as_str().unwrap(),
            chat_framing: Some(false),
            history_cap: 1000,
            titles: true,
            workspace: true,
            settings: Some(Settings {
                effort_default: &JValue::Undefined,
                sampling_presets: &JValue::Undefined,
            }),
            catalogue: None,
        })
    };
    // A Manual project turn with no project model: everything but the model is compared.
    assert_eq!(check(t.get("prepared")), Verdict::Skip("manual-default"));
    let started = t.get("prepared").get("startedAt").as_num().unwrap();
    for bad in [
        "qa-chat".to_string(),
        format!("p-{}-ABC", started as i64),
        format!("p-{}-qa", started as i64 - 1),
        format!("p-{}-qa", started as i64 + 700_000),
        format!("p-{}-toolong", started as i64),
    ] {
        let JValue::Obj(mut items) = t.get("prepared").clone() else {
            panic!()
        };
        let JValue::Obj(mut chat) = t.get("prepared").get("chat").clone() else {
            panic!()
        };
        for key in ["id", "contextId", "key"] {
            wtf16::set(&mut chat, key, JValue::from(bad.as_str()));
        }
        wtf16::set(&mut items, "chat", JValue::Obj(chat));
        match check(&JValue::Obj(items)) {
            Verdict::Diff(d) => assert_eq!(d.field, "chat", "{bad}"),
            other => panic!("{bad}: {other:?}"),
        }
    }
}

/// P7d-2: a Manual turn without a project model is compared with the front's own last-loaded model;
/// another name than core's is a `model` diff, none known is not compared.
#[test]
fn a_manual_default_model_is_the_front_s_last_loaded_one() {
    let f = fixture();
    let t = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("project_minimal"))
        .unwrap();
    let input = t.get("input");
    let project = items(input, "projects").first().unwrap();
    let empty = JValue::Arr(Vec::new());
    let boxes: Vec<Toolbox> = items(input, "toolboxes").iter().map(toolbox).collect();
    let writes: Vec<&str> = items(input, "toolboxes")
        .iter()
        .flat_map(|b| items(b, "writes").iter().filter_map(|n| n.as_str()))
        .collect();
    let is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || writes.contains(&name)
            || !boxes.iter().any(|b| b.offers(name))
    };
    let held: Vec<&str> = items(input, "inApp")
        .iter()
        .filter_map(|n| n.as_str())
        .collect();
    let in_app = |name: &str| held.contains(&name);
    let known = |name: &str| boxes.iter().any(|b| b.offers(name));
    let carry = |name: &str| is_public_tool_name(Some(name), &boxes);
    let check = |last_loaded: Option<&str>| {
        compare(&ShadowTurn {
            body: input.get("body"),
            frame: t.get("prepared"),
            instructions: None,
            memory: None,
            free_chats: Some(&empty),
            project: Some(project),
            roles: None,
            last_loaded,
            time_zone: input.get("tz").as_str().unwrap(),
            chat_framing: Some(false),
            history_cap: 1000,
            titles: true,
            workspace: true,
            settings: Some(Settings {
                effort_default: &JValue::Undefined,
                sampling_presets: &JValue::Undefined,
            }),
            catalogue: Some(Catalogue {
                known_tool: &known,
                carry_orphan_tool: &carry,
                boxes: &boxes,
                is_write: &is_write,
                in_app: &in_app,
            }),
        })
    };
    assert_eq!(check(input.get("lastLoaded").as_str()), Verdict::Match);
    match check(Some("qa-other-model")) {
        Verdict::Diff(d) => assert_eq!(d.field, "model"),
        other => panic!("{other:?}"),
    }
    assert_eq!(check(None), Verdict::Skip("manual-default"));
}

/// P7f: the frame's per-tool facts for core's tool list are the native ones; one that is not is
/// named by its field, and without the catalogue they are not compared (`skip catalogue`).
#[test]
fn the_tool_facts_are_core_s() {
    let f = fixture();
    let frames: Vec<&JValue> = items(&f, "turns")
        .iter()
        .map(|t| t.get("prepared"))
        .filter(|p| p.is_object())
        .collect();
    for field in ["writes", "public", "editTools", "onceTools"] {
        assert!(
            frames.iter().any(|p| !items(p, field).is_empty()),
            "{field}"
        );
    }
    let r = replay(&f);
    assert!(r
        .iter()
        .any(|r| r.without_catalogue == Verdict::Skip("catalogue")));
    // A fact that is not core's is named by its field: the outside holder's append tool counted as an
    // edit tool, and the page save's once card dropped.
    for (turn, field, value) in [
        (
            "tools_project_docs_outside_holder",
            "editTools",
            JValue::Arr(vec![
                JValue::from("project_append_file"),
                JValue::from("project_replace_text"),
            ]),
        ),
        ("tools_coworker_page_save", "onceTools", JValue::Undefined),
    ] {
        let mut changed = f.clone();
        let JValue::Obj(top) = &mut changed else {
            panic!("fixture")
        };
        let (_, JValue::Arr(turns)) = top.iter_mut().find(|(k, _)| k == "turns").unwrap() else {
            panic!("turns")
        };
        let t = turns
            .iter_mut()
            .find(|t| t.get("name").as_str() == Some(turn))
            .unwrap();
        let JValue::Obj(t) = t else { panic!("turn") };
        let (_, JValue::Obj(frame)) = t.iter_mut().find(|(k, _)| k == "prepared").unwrap() else {
            panic!("frame")
        };
        match frame.iter_mut().find(|(k, _)| k == field) {
            Some((_, v)) => *v = value,
            None => frame.push((field.to_string(), value)),
        }
        let r = replay(&changed);
        let got = r.iter().find(|r| r.name == turn).unwrap();
        assert!(
            matches!(got.verdict, Verdict::Diff(d) if d.field == field),
            "{turn}: {}",
            got.verdict.line()
        );
        let same = replay(&f);
        assert!(matches!(
            same.iter().find(|r| r.name == turn).unwrap().verdict,
            Verdict::Match | Verdict::Skip("manual-default")
        ));
    }
}

/// Port worker 6: `compare_with` lifts `code-route`, `shared-context`, `context-project`,
/// `files` (with retrieval sources), and `context-profile` when `ShadowExtras` supplies them,
/// while `compare` keeps the legacy skip behavior intact.
#[test]
fn compare_with_lifts_extended_shadow_skips() {
    use chat_prepare::shadow::{compare_with, ShadowExtras, ShadowRetrieval, CODE_ROUTE_NOTE};

    let f = fixture();
    let t = items(&f, "turns")
        .iter()
        .find(|t| {
            t.get("prepared").is_object()
                && t.get("input").get("body").get("projectId").is_nullish()
                && t.get("prepared").get("auto") == &JValue::Bool(true)
        })
        .unwrap();
    let input = t.get("input");
    let empty = JValue::Arr(Vec::new());
    let boxes: Vec<Toolbox> = items(input, "toolboxes").iter().map(toolbox).collect();
    let writes: Vec<&str> = items(input, "toolboxes")
        .iter()
        .flat_map(|b| items(b, "writes").iter().filter_map(|n| n.as_str()))
        .collect();
    let is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || writes.contains(&name)
            || !boxes.iter().any(|b| b.offers(name))
    };
    let held: Vec<&str> = items(input, "inApp")
        .iter()
        .filter_map(|n| n.as_str())
        .collect();
    let in_app = |name: &str| held.contains(&name);
    let known = |name: &str| boxes.iter().any(|b| b.offers(name));
    let carry = |name: &str| is_public_tool_name(Some(name), &boxes);

    // 1. code-route: frame routed to `code` with CODE_ROUTE_NOTE appended to system message.
    let mut code_frame = t.get("prepared").clone();
    let JValue::Obj(ref mut items_f) = code_frame else {
        panic!()
    };
    wtf16::set(items_f, "role", JValue::from("code"));
    // Update model to match code role if present, else set roles.code = frame.model
    let frame_model = t.get("prepared").get("model").clone();
    let mut roles = input.get("roles").clone();
    if let JValue::Obj(ref mut ritems) = roles {
        wtf16::set(ritems, "code", frame_model);
    }
    // Update sampling & effort for code role on this frame.
    let sampling_code = chat_prepare::sampling::select(
        Some("code"),
        input
            .get("body")
            .get("message")
            .as_str()
            .unwrap_or_default(),
        &JValue::Undefined,
        chat_prepare::route::sampling_auto_enabled(
            input.get("settings").get("auto_sampling_presets_enabled"),
        ),
    );
    wtf16::set(items_f, "sampling", sampling_code.params_value());
    let effort_resolved = chat_prepare::effort::resolve_effort(
        &JValue::Null,
        input.get("settings").get("reasoning_effort_default"),
    );
    let effort_code = chat_prepare::effort::effort_for_route(effort_resolved, Some("code"));
    wtf16::set(items_f, "effort", JValue::from(effort_code.as_str()));
    wtf16::set(items_f, "thinkingOff", JValue::Bool(false));
    if let Some((_, JValue::Arr(msgs))) = items_f.iter_mut().find(|(k, _)| k == "messages") {
        if let Some(JValue::Obj(sys_obj)) = msgs.first_mut() {
            if let Some((_, JValue::Str(content))) =
                sys_obj.iter_mut().find(|(k, _)| k == "content")
            {
                content.push_str("\n\n");
                content.push_str(CODE_ROUTE_NOTE);
            }
        }
    }
    let st = ShadowTurn {
        body: input.get("body"),
        frame: &code_frame,
        instructions: input.get("instructions").as_str().map(str::as_bytes),
        memory: input.get("memory").as_str().map(str::as_bytes),
        free_chats: Some(if input.get("freeChats").is_nullish() {
            &empty
        } else {
            input.get("freeChats")
        }),
        project: None,
        roles: Some(&roles),
        last_loaded: input.get("lastLoaded").as_str(),
        time_zone: input.get("tz").as_str().unwrap(),
        chat_framing: input.get("chatFraming").as_bool(),
        history_cap: 1000,
        titles: true,
        workspace: true,
        settings: Some(Settings {
            effort_default: input.get("settings").get("reasoning_effort_default"),
            sampling_presets: input.get("settings").get("auto_sampling_presets_enabled"),
        }),
        catalogue: Some(Catalogue {
            known_tool: &known,
            carry_orphan_tool: &carry,
            boxes: &boxes,
            is_write: &is_write,
            in_app: &in_app,
        }),
    };
    assert_eq!(compare(&st), Verdict::Skip("code-route"));
    assert_eq!(
        compare_with(
            &st,
            &ShadowExtras {
                code_route: true,
                ..ShadowExtras::default()
            }
        ),
        Verdict::Match
    );

    // 2. context-profile: project_context_high_skipped matched when long_pairs is supplied.
    let high_t = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("project_context_high_skipped"))
        .unwrap();
    let hi_in = high_t.get("input");
    let hi_proj = items(hi_in, "projects").first().unwrap();
    let hi_boxes: Vec<Toolbox> = items(hi_in, "toolboxes").iter().map(toolbox).collect();
    let hi_writes: Vec<&str> = items(hi_in, "toolboxes")
        .iter()
        .flat_map(|b| items(b, "writes").iter().filter_map(|n| n.as_str()))
        .collect();
    let hi_is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || hi_writes.contains(&name)
            || !hi_boxes.iter().any(|b| b.offers(name))
    };
    let hi_held: Vec<&str> = items(hi_in, "inApp")
        .iter()
        .filter_map(|n| n.as_str())
        .collect();
    let hi_in_app = |name: &str| hi_held.contains(&name);
    let hi_known = |name: &str| hi_boxes.iter().any(|b| b.offers(name));
    let hi_carry = |name: &str| is_public_tool_name(Some(name), &hi_boxes);
    let hi_st = ShadowTurn {
        body: hi_in.get("body"),
        frame: high_t.get("prepared"),
        instructions: None,
        memory: None,
        free_chats: Some(&empty),
        project: Some(hi_proj),
        roles: Some(hi_in.get("roles")),
        last_loaded: hi_in.get("lastLoaded").as_str(),
        time_zone: hi_in.get("tz").as_str().unwrap(),
        chat_framing: Some(false),
        history_cap: 1000,
        titles: true,
        workspace: true,
        settings: Some(Settings {
            effort_default: hi_in.get("settings").get("reasoning_effort_default"),
            sampling_presets: hi_in.get("settings").get("auto_sampling_presets_enabled"),
        }),
        catalogue: Some(Catalogue {
            known_tool: &hi_known,
            carry_orphan_tool: &hi_carry,
            boxes: &hi_boxes,
            is_write: &hi_is_write,
            in_app: &hi_in_app,
        }),
    };
    assert_eq!(compare(&hi_st), Verdict::Skip("context-profile"));
    let base_m = hi_proj
        .get("model")
        .as_str()
        .or_else(|| hi_in.get("lastLoaded").as_str())
        .unwrap();
    let frame_m = high_t.get("prepared").get("model").as_str().unwrap();
    let pairs = if base_m != frame_m {
        vec![(base_m.to_owned(), frame_m.to_owned())]
    } else {
        Vec::new()
    };
    assert_eq!(
        compare_with(
            &hi_st,
            &ShadowExtras {
                long_pairs: Some(&pairs),
                ..ShadowExtras::default()
            }
        ),
        Verdict::Match
    );

    // 3. shared-context: project_shared_context_skipped matched when code_tasks is supplied.
    let sc_t = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("project_shared_context_skipped"))
        .unwrap();
    let sc_in = sc_t.get("input");
    let sc_proj = items(sc_in, "projects").first().unwrap();
    let sc_boxes: Vec<Toolbox> = items(sc_in, "toolboxes").iter().map(toolbox).collect();
    let sc_writes: Vec<&str> = items(sc_in, "toolboxes")
        .iter()
        .flat_map(|b| items(b, "writes").iter().filter_map(|n| n.as_str()))
        .collect();
    let sc_is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || sc_writes.contains(&name)
            || !sc_boxes.iter().any(|b| b.offers(name))
    };
    let sc_held: Vec<&str> = items(sc_in, "inApp")
        .iter()
        .filter_map(|n| n.as_str())
        .collect();
    let sc_in_app = |name: &str| sc_held.contains(&name);
    let sc_known = |name: &str| sc_boxes.iter().any(|b| b.offers(name));
    let sc_carry = |name: &str| is_public_tool_name(Some(name), &sc_boxes);
    let sc_st = ShadowTurn {
        body: sc_in.get("body"),
        frame: sc_t.get("prepared"),
        instructions: None,
        memory: None,
        free_chats: Some(&empty),
        project: Some(sc_proj),
        roles: Some(sc_in.get("roles")),
        last_loaded: sc_in.get("lastLoaded").as_str(),
        time_zone: sc_in.get("tz").as_str().unwrap(),
        chat_framing: Some(false),
        history_cap: 1000,
        titles: true,
        workspace: true,
        settings: Some(Settings {
            effort_default: sc_in.get("settings").get("reasoning_effort_default"),
            sampling_presets: sc_in.get("settings").get("auto_sampling_presets_enabled"),
        }),
        catalogue: Some(Catalogue {
            known_tool: &sc_known,
            carry_orphan_tool: &sc_carry,
            boxes: &sc_boxes,
            is_write: &sc_is_write,
            in_app: &sc_in_app,
        }),
    };
    assert_eq!(compare(&sc_st), Verdict::Skip("shared-context"));
    let empty_tasks: [JValue; 0] = [];
    // If the recorded turn had tasks, match or diff on messages (never Skip("shared-context")).
    let sc_v = compare_with(
        &sc_st,
        &ShadowExtras {
            code_tasks: Some(&empty_tasks),
            ..ShadowExtras::default()
        },
    );
    assert_ne!(sc_v, Verdict::Skip("shared-context"));

    // 4. files + context-project: ensure retrieval extra lifts `files` skip.
    let fl_t = items(&f, "turns")
        .iter()
        .find(|t| t.get("name").as_str() == Some("project_files_skipped"))
        .unwrap();
    let fl_in = fl_t.get("input");
    let fl_proj = items(fl_in, "projects").first().unwrap();
    let fl_st = ShadowTurn {
        body: fl_in.get("body"),
        frame: fl_t.get("prepared"),
        instructions: None,
        memory: None,
        free_chats: Some(&empty),
        project: Some(fl_proj),
        roles: Some(fl_in.get("roles")),
        last_loaded: fl_in.get("lastLoaded").as_str(),
        time_zone: fl_in.get("tz").as_str().unwrap(),
        chat_framing: Some(false),
        history_cap: 1000,
        titles: true,
        workspace: true,
        settings: None,
        catalogue: None,
    };
    assert_eq!(compare(&fl_st), Verdict::Skip("files"));
    let fl_v = compare_with(
        &fl_st,
        &ShadowExtras {
            retrieval: Some(ShadowRetrieval {
                files_block: None,
                not_ready: &[],
                partial_reads: &[],
                reply_sources: &[],
                injected_sources: &[],
            }),
            ..ShadowExtras::default()
        },
    );
    assert_ne!(fl_v, Verdict::Skip("files"));
}
