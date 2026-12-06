#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::cast_possible_wrap
)]
//! #3491 (live QA): a new chat with no sources and one ~45K-token message on a 32K-context model was refused with
//! "Context is still too full after compaction. Reduce attached sources or start a new chat." Nothing was compacted
//! (a fresh chat has no older messages) and there were no sources: the message itself was larger than the model's
//! context. The refusal now says so, with the sizes, and gives no advice about sources. This is the native
//! executor's own fit (production runs it); core's chat-context.cjs words the refusal the same way
//! (core/server/chat-context-3491.test.cjs). Synthetic messages only.

use context_fit::{prepare, tokens, Refused, Saved, MESSAGE_TOO_LONG, STILL_TOO_FULL};
use js_json::JValue;

const LIMIT: u64 = 32768;
const MODEL: &str = "synthetic-32k";

fn msg(role: &str, content: &str) -> JValue {
    JValue::Obj(vec![
        ("role".to_owned(), JValue::Str(role.to_owned())),
        ("content".to_owned(), JValue::Str(content.to_owned())),
    ])
}

fn tools() -> JValue {
    JValue::Arr(vec![JValue::Obj(vec![
        ("type".to_owned(), JValue::Str("function".to_owned())),
        (
            "function".to_owned(),
            JValue::Obj(vec![
                ("name".to_owned(), JValue::Str("synthetic_time".to_owned())),
                (
                    "description".to_owned(),
                    JValue::Str("Synthetic tool.".to_owned()),
                ),
                (
                    "parameters".to_owned(),
                    JValue::Obj(vec![
                        ("type".to_owned(), JValue::Str("object".to_owned())),
                        ("properties".to_owned(), JValue::Obj(Vec::new())),
                    ]),
                ),
            ]),
        ),
    ])])
}

/// The fit of a turn that asks for no summary, as core's `summarize: noSummary`.
async fn fit(messages: &[JValue]) -> Result<context_fit::Prepared, Refused> {
    prepare(
        messages,
        &tools(),
        LIMIT,
        MODEL,
        false,
        &Saved::default(),
        1,
        |_, _, _| std::future::ready(Err(Refused("no summary is asked for".into()))),
        &mut |_, _| {},
    )
    .await
}

fn refusal(r: Result<context_fit::Prepared, Refused>) -> String {
    r.expect_err("the turn is refused").0
}

#[tokio::test]
async fn a_fresh_chat_whose_one_message_is_larger_than_the_context_names_the_message() {
    let system = msg("system", "Synthetic instructions for a QA chat.");
    let huge = msg(
        "user",
        &"QA public-domain filler sentence about a synthetic estate. ".repeat(3200),
    );
    let text = refusal(fit(&[system, huge.clone()]).await);
    assert!(text.starts_with(MESSAGE_TOO_LONG), "{text}");
    assert!(text.contains(MODEL), "{text}");
    assert!(text.contains("32,768-token context"), "{text}");
    let own: u64 = text
        .split("about ")
        .nth(1)
        .and_then(|rest| rest.split(" tokens").next())
        .map(|n| n.replace(',', ""))
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no size in: {text}"));
    assert_eq!(
        own,
        tokens(&huge),
        "the size it names is the message's estimate"
    );
    assert!(text.contains("Shorten or split the message"), "{text}");
    let lower = text.to_lowercase();
    assert!(
        !lower.contains("sources") && !lower.contains("compaction"),
        "no advice about sources that do not exist: {text}"
    );
    assert!(text.ends_with("No inference call was made."), "{text}");
}

#[tokio::test]
async fn the_same_message_after_earlier_turns_is_still_named() {
    let huge = msg("user", &"QA filler. ".repeat(16000));
    let messages = [
        msg("system", "Synthetic instructions for a QA chat."),
        msg("user", "QA hello"),
        msg("assistant", "QA hi"),
        huge,
    ];
    let text = refusal(fit(&messages).await);
    assert!(
        text.starts_with(MESSAGE_TOO_LONG) || text.contains("alone"),
        "{text}"
    );
    assert!(!text.contains("Reduce attached sources"), "{text}");
}

#[tokio::test]
async fn when_the_sources_not_the_message_fill_a_fresh_chat_the_old_advice_stays() {
    let sources = msg(
        "system",
        &"Synthetic attached source paragraph. ".repeat(4000),
    );
    let text = refusal(fit(&[sources, msg("user", "QA summarise the source")]).await);
    assert_eq!(text, STILL_TOO_FULL);
    assert!(text.contains("Reduce attached sources"), "{text}");
    assert!(!text.contains("This message is too long"), "{text}");
}

#[tokio::test]
async fn when_the_sources_and_the_message_are_both_too_big_the_message_is_named_and_so_are_the_sources(
) {
    // The sources are the bigger part, as in the old refusal; the message is over the limit by itself too.
    let sources = msg(
        "system",
        &"Synthetic attached source paragraph. ".repeat(9000),
    );
    let huge = msg("user", &"QA filler. ".repeat(16000));
    let text = refusal(fit(&[sources, huge.clone()]).await);
    assert!(text.starts_with(MESSAGE_TOO_LONG), "message named: {text}");
    assert!(
        text.contains(&format!("about {} tokens", fmt(tokens(&huge)))),
        "the message size: {text}"
    );
    assert!(
        text.contains("reduce the attached sources too"),
        "the sources are named as well: {text}"
    );
    assert!(text.ends_with("No inference call was made."), "{text}");
}

#[tokio::test]
async fn a_message_that_fits_is_not_refused() {
    let out = fit(&[
        msg("system", "Synthetic instructions for a QA chat."),
        msg("user", &"QA filler. ".repeat(3000)),
    ])
    .await
    .expect("fits");
    assert!(out.meter.used as i64 <= out.meter.threshold);
}

#[test]
fn the_meter_is_saved_for_either_still_too_full_wording_and_no_other() {
    assert!(Refused(STILL_TOO_FULL.to_owned()).is_still_too_full());
    assert!(Refused(format!("{MESSAGE_TOO_LONG}: it is about 9 tokens.")).is_still_too_full());
    assert!(!Refused("Compaction did not reduce the context.".to_owned()).is_still_too_full());
    assert!(!Refused(
        "Even with older messages compacted, Messages & summary alone (5 tokens) will not fit."
            .to_owned()
    )
    .is_still_too_full());
}

/// `toLocaleString('en-US')` of a whole number, to compare with the text.
fn fmt(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
