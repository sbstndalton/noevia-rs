//! `framing-reasoner.cjs` `admitReasoner`: budget admission for the reasoner model, decided before any call
//! (#697, the inference budget: one chat model at a time).
//!
//! Admitted when the reasoner IS the answer model already on the local engine, or when it is on the
//! keep-alongside list (it can sit beside the chat model) AND the manager's load guard says it fits the
//! budget. Anything else would load a second chat model or swap the answer model out, so it is skipped.

use std::future::Future;

/// The one refusal reason.
pub const BUDGET: &str = "budget";

/// `admitReasoner({ model, answerModel, answerIsLocal, keep, loadRefusal })`: `None` admits, `Some("budget")`
/// refuses.
///
/// * `keep`: the keep-alongside list; `None` is core's "not an array" (refused).
/// * `load_refusal`: the manager's load guard for `model`; `None` is core's "not a function" (refused).
///   `Ok(true)` is a truthy refusal, `Err` a rejected promise (both refused).
pub async fn admit_reasoner<F, Fut>(
    model: &str,
    answer_model: Option<&str>,
    answer_is_local: bool,
    keep: Option<&[String]>,
    load_refusal: Option<F>,
) -> Option<&'static str>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    if answer_is_local && answer_model.is_some_and(|a| !a.is_empty() && a == model) {
        return None;
    }
    if !keep.is_some_and(|k| k.iter().any(|m| m == model)) {
        return Some(BUDGET);
    }
    let Some(load_refusal) = load_refusal else {
        return Some(BUDGET);
    };
    match load_refusal(model.to_string()).await {
        Ok(false) => None,
        Ok(true) | Err(_) => Some(BUDGET),
    }
}
