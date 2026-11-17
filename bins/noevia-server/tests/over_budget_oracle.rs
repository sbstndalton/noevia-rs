//! Replays `tests/fixtures/over-budget-node.v1.json` through the front's load decision
//! (src/model_maint/load_refusal.rs `over_budget`; council p32-1, noevia#2912). The fixture is written by
//! `tests/over-budget-oracle.cjs` from core's REAL llamacpp-manager.cjs `sizeKnobProblem`, `footprint`,
//! `quarantine`/`quarantineRefusal` and `overBudget` source over scripted facts. Every case is a sequence of
//! steps over one state (quarantine and footprint cache); each decision must give core's answer (the body as
//! the same JSON text, key order included), pass the estimator the same effective options, and leave both maps
//! the same size. Synthetic data only.
//!
//! The fixture is committed; `.github/workflows/load-refusal.yml` records it again from the pinned core
//! (`tests/fixtures/load-refusal-oracle.core-ref`) and compares the bytes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::{wtf16, JValue};
use noevia_server::model_maint::load_refusal::{
    over_budget, Decision, EstimateFault, LoadFacts, LoadState, Profile, Profiled,
};
use std::path::Path;

fn fixture() -> JValue {
    let path = std::env::var("NOEVIA_OVER_BUDGET_FIXTURE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/over-budget-node.v1.json"
        )
        .into()
    });
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    wtf16::parse(&text).unwrap()
}

fn list(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(items) => items,
        other => panic!("not a list: {other:?}"),
    }
}

fn s(v: &JValue) -> &str {
    v.as_str().unwrap()
}

/// `String(Number(x))` back to the number.
fn number(text: &str) -> f64 {
    match text {
        "NaN" => f64::NAN,
        "Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        t => t.parse().unwrap(),
    }
}

fn pairs(v: &JValue) -> Vec<(String, String)> {
    match v {
        JValue::Obj(members) => members
            .iter()
            .map(|(k, v)| (k.clone(), s(v).to_owned()))
            .collect(),
        other => panic!("not an object: {other:?}"),
    }
}

fn profiled(p: &JValue) -> Profiled {
    match s(p.get("kind")) {
        "none" => Profiled::NoPresets,
        "throws" => Profiled::Thrown,
        "profile" => Profiled::Profile(Profile {
            revision: p.get("revision").as_str().map(str::to_owned),
            defaults: pairs(p.get("defaults")),
            options: pairs(p.get("options")),
        }),
        other => panic!("profile kind {other}"),
    }
}

/// The estimate the step scripts: its JSON text, with the non-finite numbers JSON could not carry put back.
fn estimate(e: &JValue) -> Result<JValue, EstimateFault> {
    match s(e.get("kind")) {
        "value" => {
            let mut v = wtf16::parse(s(e.get("text"))).unwrap();
            for item in list(e.get("nonFinite")) {
                let pair = list(item);
                let (key, n) = (s(&pair[0]), number(s(&pair[1])));
                if let JValue::Obj(members) = &mut v {
                    for (k, slot) in members.iter_mut() {
                        if k == key {
                            *slot = JValue::Num(n);
                        }
                    }
                }
            }
            Ok(v)
        }
        "impl" => Err(EstimateFault::Impl(s(e.get("message")).to_owned())),
        "other" => Err(EstimateFault::Other),
        other => panic!("estimate kind {other}"),
    }
}

/// One step's facts, as the Node world scripted them.
struct Step<'a> {
    step: &'a JValue,
    estimates: Vec<String>,
}

impl LoadFacts for Step<'_> {
    type Read = ();
    fn profile(&mut self, _model: &str) -> Profiled {
        profiled(self.step.get("profile"))
    }
    fn budget_gib(&mut self) -> f64 {
        number(s(self.step.get("budgetNumber")))
    }
    fn watch_dir(&self) -> Option<&Path> {
        None
    }
    fn models_mount(&self) -> bool {
        self.step.get("mount") == &JValue::Bool(true)
    }
    fn read_model(&mut self, _model: &str) -> Option<()> {
        (s(self.step.get("read")) == "ok").then_some(())
    }
    fn estimate(
        &mut self,
        _read: &(),
        options: &[(String, String)],
        _model: &str,
    ) -> Result<JValue, EstimateFault> {
        let obj = JValue::Obj(
            options
                .iter()
                .map(|(k, v)| (k.clone(), JValue::Str(v.clone())))
                .collect(),
        );
        self.estimates.push(wtf16::stringify(&obj).unwrap());
        estimate(self.step.get("est"))
    }
    fn now_ms(&self) -> f64 {
        self.step.get("now").as_num().unwrap()
    }
}

#[test]
fn over_budget_answers_as_core() {
    let f = fixture();
    assert_eq!(f.get("version"), &JValue::Num(1.0));
    assert_eq!(s(f.get("source")), "server/llamacpp-manager.cjs");
    let cases = list(f.get("cases"));
    assert!(cases.len() >= 400, "{} cases", cases.len());
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    for case in cases {
        let name = s(case.get("name"));
        let mut state = LoadState::default();
        let steps = list(case.get("steps"));
        let answers = list(case.get("answers"));
        assert_eq!(steps.len(), answers.len(), "{name}");
        for (i, (step, answer)) in steps.iter().zip(answers).enumerate() {
            let at = format!("{name} step {i}");
            let mut facts = Step {
                step,
                estimates: Vec::new(),
            };
            if s(step.get("op")) == "quarantine" {
                // `quarantine(model, budgetGib)`: the revision `presets.get(model)` gives now, null otherwise.
                let revision = match facts.profile("") {
                    Profiled::Profile(p) => p.revision,
                    _ => None,
                };
                let budget = facts.budget_gib();
                let now = facts.now_ms();
                state
                    .quarantine
                    .quarantine(s(step.get("model")), revision, budget, now);
            } else {
                let got = over_budget(&mut facts, &mut state, s(step.get("model")));
                let kind = match (&got, answer.get("value"), answer.get("threw")) {
                    (Decision::Thrown, _, JValue::Str(_)) => "threw".to_owned(),
                    (Decision::Proceed, JValue::Null, JValue::Undefined) => "proceed".to_owned(),
                    (Decision::Refused(body), JValue::Str(want), JValue::Undefined) => {
                        assert_eq!(&wtf16::stringify(body).unwrap(), want, "{at}");
                        body.get("code").as_str().unwrap().to_owned()
                    }
                    (got, value, threw) => {
                        panic!("{at}: port {got:?}, core value {value:?} threw {threw:?}")
                    }
                };
                *kinds.entry(kind).or_default() += 1;
                let want: Vec<&str> = list(answer.get("estimateOptions")).iter().map(s).collect();
                assert_eq!(
                    facts.estimates, want,
                    "{at}: options given to the estimator"
                );
            }
            let sizes = answer.get("sizes");
            assert_eq!(
                state.footprints.len() as f64,
                sizes.get("footprints").as_num().unwrap(),
                "{at}: footprint cache size"
            );
            assert_eq!(
                state.quarantine.len() as f64,
                sizes.get("quarantined").as_num().unwrap(),
                "{at}: quarantine size"
            );
        }
    }
    // Every answer kind is reached (the seeded mix is not vacuous).
    for kind in [
        "proceed",
        "threw",
        "invalid_size",
        "inference_budget_pending",
        "inference_budget_unloaded",
        "autoconfig_impl",
        "inference_budget",
    ] {
        assert!(
            kinds.get(kind).copied().unwrap_or(0) >= 3,
            "{kind}: {kinds:?}"
        );
    }
}
