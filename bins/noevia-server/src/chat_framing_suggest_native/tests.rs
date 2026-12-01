//! The suggestion's rules against a scripted engine (synthetic lists, no network, paused time).
use super::*;
use std::collections::HashMap;
use tokio::time::Instant;

/// A decision answer: the selected id (or none), after a delay.
#[derive(Clone)]
struct Scripted {
    pick: Result<Option<&'static str>, &'static str>,
    after_ms: u64,
}

/// One decision asked: purpose, option ids, deadline, state text.
type Asked = (String, Vec<String>, f64, String);

#[derive(Default)]
struct Fake {
    answers: HashMap<&'static str, Scripted>,
    /// `None`: the embedding never answers.
    vectors: Option<Option<Vec<Vec<f32>>>>,
    embed_after_ms: u64,
    asked: Mutex<Vec<Asked>>,
    embedded: Mutex<Vec<(Kind, String)>>,
}

impl Engine for Fake {
    async fn decide(&self, ask: Ask) -> Result<Option<String>, &'static str> {
        self.asked.lock().unwrap().push((
            ask.purpose.to_owned(),
            ask.options.iter().map(|o| o.0.clone()).collect(),
            ask.deadline_ms,
            ask.state_text.clone(),
        ));
        let s = self.answers.get(ask.purpose).cloned().unwrap_or(Scripted {
            pick: Ok(None),
            after_ms: 0,
        });
        tokio::time::sleep(Duration::from_millis(s.after_ms)).await;
        s.pick.map(|p| p.map(str::to_owned))
    }

    async fn embed(&self, texts: Vec<(Kind, String)>) -> Option<Vec<Vec<f32>>> {
        self.embedded.lock().unwrap().extend(texts);
        match &self.vectors {
            Some(v) => {
                tokio::time::sleep(Duration::from_millis(self.embed_after_ms)).await;
                v.clone()
            }
            None => std::future::pending().await,
        }
    }
}

fn pick(id: &'static str, after_ms: u64) -> Scripted {
    Scripted {
        pick: Ok(Some(id)),
        after_ms,
    }
}

fn chat(id: &str, title: &str, updated: f64, tags: &[&str]) -> JValue {
    JValue::obj([
        ("id", JValue::from(id)),
        ("title", JValue::from(title)),
        ("updatedAt", JValue::Num(updated)),
        (
            "frame",
            JValue::obj([
                ("kind", JValue::from("idea")),
                (
                    "tags",
                    JValue::Arr(tags.iter().map(|t| JValue::from(*t)).collect()),
                ),
            ]),
        ),
    ])
}

async fn run_with(
    fake: &Fake,
    message: &str,
    chat_id: Option<&str>,
    lists: &Lists,
    budget: f64,
) -> Answer {
    let base = Instant::now();
    let clock = move || base.elapsed().as_secs_f64() * 1000.0;
    suggest(fake, message, chat_id, lists, budget, &clock)
        .await
        .unwrap()
}

fn json(a: &Answer) -> String {
    js::stringify(&a.to_value())
}

#[test]
fn the_lists_are_core_workspace_lists() {
    let projects = vec![
        JValue::obj([
            ("id", JValue::from("p1")),
            ("name", JValue::from("Garden")),
            ("chats", JValue::Arr(vec![chat("c1", "Roses", 1.0, &[])])),
        ]),
        // Archived: not a destination, but its chats still count.
        JValue::obj([
            ("id", JValue::from("p2")),
            ("name", JValue::from("Old")),
            ("archived", JValue::Bool(true)),
            ("chats", JValue::Arr(vec![chat("c2", "Past", 1.0, &[])])),
        ]),
        // Internal projects are neither offered nor matched.
        JValue::obj([
            ("id", JValue::from("cowork-diary-extras")),
            ("name", JValue::from("Diary")),
            ("chats", JValue::Arr(vec![chat("cx", "Hidden", 1.0, &[])])),
        ]),
        JValue::obj([
            ("id", JValue::from("cowork-chat-context-1")),
            ("name", JValue::from("Ctx")),
        ]),
        // N1: no string id (core threw for the whole workspace): skipped.
        JValue::obj([("name", JValue::from("No id"))]),
        // A name that is not a string is no destination; a truthy non-list `chats` is one item.
        JValue::obj([
            ("id", JValue::from("p3")),
            ("name", JValue::Num(3.0)),
            ("chats", JValue::from("odd")),
        ]),
    ];
    let free = vec![chat("f1", "Free", 1.0, &[])];
    let l = lists(&projects, &free);
    assert_eq!(l.projects, vec![("p1".to_owned(), "Garden".to_owned())]);
    let ids: Vec<String> = l
        .chats
        .iter()
        .map(|c| c.get("id").as_str().unwrap_or("-").to_owned())
        .collect();
    assert_eq!(ids, ["f1", "c1", "c2", "-"]);
}

#[test]
fn tags_are_most_used_first_and_normalized() {
    let chats = vec![
        chat("a", "A", 1.0, &["#b", "Two Words"]),
        chat("b", "B", 1.0, &["b", "a"]),
        chat("c", "C", 1.0, &["a"]),
        JValue::from("not a chat"),
        JValue::obj([("frame", JValue::obj([("kind", JValue::from("nope"))]))]),
    ];
    assert_eq!(existing_tags(&chats), ["a", "b", "Two-Words"]);
}

#[test]
fn budget_and_cosine_follow_core() {
    assert_eq!(budget_ms(&JValue::Num(800.0)), 800.0);
    assert_eq!(budget_ms(&JValue::from("2500")), 2500.0);
    for v in [
        JValue::Num(0.0),
        JValue::Num(-1.0),
        JValue::Null,
        JValue::from("x"),
        JValue::obj::<&str>([]),
    ] {
        assert_eq!(budget_ms(&v), 1500.0);
    }
    assert_eq!(budget_ms(&JValue::Bool(true)), 1.0);
    assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-12);
    assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    // Only the shared length counts, as in core.
    assert!((cosine(&[1.0], &[1.0, 5.0]) - 1.0).abs() < 1e-12);
}

#[tokio::test(start_paused = true)]
async fn kind_project_tag_and_related_chats_from_one_embedding() {
    let lists = Lists {
        projects: vec![
            ("p-a".into(), "Alpha".into()),
            ("p-b".into(), "Beta".into()),
        ],
        chats: vec![
            chat("c-near", "near", 5.0, &["roses"]),
            chat("c-far", "far", 9.0, &["taxes"]),
            chat("c-self", "self", 10.0, &[]),
            JValue::obj([
                ("id", JValue::from("c-untitled")),
                ("title", JValue::from("  ")),
            ]),
        ],
    };
    // Texts: message, pool (c-far, c-near: newest first; c-self is this chat), projects, tags.
    let q = vec![1.0, 0.0];
    let vectors = vec![
        q.clone(),
        vec![0.0, 1.0],   // c-far: unrelated
        vec![0.9, 0.1],   // c-near: related
        vec![0.1, 0.9],   // Alpha
        vec![1.0, 0.0],   // Beta (ranked first)
        vec![0.2, 0.8],   // roses
        vec![0.95, 0.05], // taxes (ranked first)
    ];
    let fake = Fake {
        answers: HashMap::from([
            ("chat.frame.kind", pick("idea", 10)),
            ("chat.frame.project", pick("p-b", 10)),
            ("chat.frame.tag", pick(NONE, 10)),
        ]),
        vectors: Some(Some(vectors)),
        ..Fake::default()
    };
    let a = run_with(&fake, "Plan the garden", Some("c-self"), &lists, 1500.0).await;
    assert_eq!(
        json(&a),
        r#"{"frame":{"projectId":"p-b","kind":"idea","tags":[],"links":["c-near"],"confirmed":false,"source":"suggested"},"reason":null}"#
    );
    let embedded = fake.embedded.lock().unwrap().clone();
    let texts: Vec<&str> = embedded.iter().map(|t| t.1.as_str()).collect();
    assert_eq!(
        texts,
        [
            "Plan the garden",
            "far",
            "near",
            "Alpha",
            "Beta",
            "roses",
            "taxes"
        ]
    );
    assert!(
        matches!(embedded[0].0, Kind::Query)
            && embedded[1..].iter().all(|t| matches!(t.0, Kind::Document))
    );
    let asked = fake.asked.lock().unwrap().clone();
    assert_eq!(asked[0].0, "chat.frame.kind");
    assert_eq!(asked[0].1, ["search", "action", "idea", "question", "code"]);
    assert_eq!(asked[0].2, 1500.0);
    let project = asked.iter().find(|a| a.0 == "chat.frame.project").unwrap();
    assert_eq!(project.1, ["p-b", "p-a", NONE]);
    let tag = asked.iter().find(|a| a.0 == "chat.frame.tag").unwrap();
    assert_eq!(tag.1, ["taxes", "roses", NONE]);
    // The budget left after the kind's 10 ms.
    assert_eq!(project.2, 1490.0);
    assert_eq!(a.log_entry(20.0).get("fellBack"), &JValue::Null);
}

#[tokio::test(start_paused = true)]
async fn no_kind_deadline_and_kind_only_frames() {
    let lists = Lists {
        projects: vec![("p".into(), "P".into())],
        chats: vec![chat("c1", "one", 1.0, &["t"])],
    };
    // A fallback for the kind: no frame, and nothing else is asked.
    let fake = Fake {
        vectors: Some(None),
        ..Fake::default()
    };
    let a = run_with(&fake, "hi", None, &lists, 1500.0).await;
    assert_eq!(json(&a), r#"{"frame":null,"reason":"no-kind"}"#);
    assert_eq!(fake.asked.lock().unwrap().len(), 1);

    // The kind arrives after the budget: deadline.
    let fake = Fake {
        answers: HashMap::from([("chat.frame.kind", pick("code", 2000))]),
        vectors: Some(None),
        ..Fake::default()
    };
    let a = run_with(&fake, "hi", None, &lists, 1500.0).await;
    assert_eq!(json(&a), r#"{"frame":null,"reason":"deadline"}"#);
    assert_eq!(a.log_entry(1500.0).get("framed"), &JValue::Bool(false));

    // The embedding hangs: once the kind answered, 250 ms later the frame is the kind alone.
    let fake = Fake {
        answers: HashMap::from([("chat.frame.kind", pick("code", 5))]),
        vectors: None,
        ..Fake::default()
    };
    let started = Instant::now();
    let a = run_with(&fake, "hi", None, &lists, 1500.0).await;
    assert_eq!(
        json(&a),
        r#"{"frame":{"projectId":null,"kind":"code","tags":[],"links":[],"confirmed":false,"source":"suggested"},"reason":null}"#
    );
    assert_eq!(started.elapsed(), Duration::from_millis(255));

    // No vectors at all: options in list order, no related chats; a project decision past the
    // deadline keeps the kind.
    let fake = Fake {
        answers: HashMap::from([
            ("chat.frame.kind", pick("search", 5)),
            ("chat.frame.project", pick("p", 5000)),
        ]),
        vectors: Some(None),
        ..Fake::default()
    };
    let a = run_with(&fake, "hi", None, &lists, 1500.0).await;
    assert_eq!(
        json(&a),
        r#"{"frame":{"projectId":null,"kind":"search","tags":[],"links":[],"confirmed":false,"source":"suggested"},"reason":null}"#
    );
}

#[tokio::test(start_paused = true)]
async fn a_defer_anywhere_defers_and_a_wrong_count_of_vectors_is_none() {
    let lists = Lists {
        projects: vec![("p".into(), "P".into())],
        chats: vec![],
    };
    let fake = Fake {
        answers: HashMap::from([(
            "chat.frame.kind",
            Scripted {
                pick: Err("decision-typesafe"),
                after_ms: 0,
            },
        )]),
        vectors: Some(None),
        ..Fake::default()
    };
    let base = Instant::now();
    let clock = move || base.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        suggest(&fake, "hi", None, &lists, 1500.0, &clock).await,
        Err("decision-typesafe")
    );
    let fake = Fake {
        answers: HashMap::from([
            ("chat.frame.kind", pick("idea", 0)),
            (
                "chat.frame.project",
                Scripted {
                    pick: Err("decision-deadline"),
                    after_ms: 0,
                },
            ),
        ]),
        // One vector for two texts: ignored (core's embedAll length check).
        vectors: Some(Some(vec![vec![1.0]])),
        ..Fake::default()
    };
    assert_eq!(
        suggest(&fake, "hi", None, &lists, 1500.0, &clock).await,
        Err("decision-deadline")
    );
}

#[tokio::test(start_paused = true)]
async fn the_message_is_cut_to_1000_units_and_a_tiny_budget_still_runs() {
    let fake = Fake {
        answers: HashMap::from([("chat.frame.kind", pick("idea", 0))]),
        vectors: Some(None),
        ..Fake::default()
    };
    let long = "x".repeat(1200);
    let a = run_with(&fake, &long, None, &Lists::default(), 0.5).await;
    assert!(a.frame.is_some());
    let asked = fake.asked.lock().unwrap().clone();
    assert_eq!(asked[0].3.len(), 1000);
    // left() never goes below 1 ms.
    assert_eq!(asked[0].2, 1.0);
}
