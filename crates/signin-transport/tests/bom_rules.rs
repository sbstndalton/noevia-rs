//! The decoder's byte-order-mark rule, case by case. Core reads the stream through
//! `new TextDecoder()` (`ignoreBOM` false): one mark at the very start of the stream is dropped,
//! also when its three bytes arrive in separate chunks; a second mark right after it, or one later
//! in the stream, is text. node_replay.rs replays the same four streams against core's recording;
//! these name the rule directly, so a merge that loses it fails here by name (council p30: a git
//! auto-merge once dropped it from both sides).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use signin_transport::events::SseDecoder;

const BOM: &[u8] = b"\xef\xbb\xbf";
const EVENT: &[u8] = b"data: {\"n\":1}\n\n";

fn events(chunks: &[&[u8]]) -> Vec<String> {
    let mut d = SseDecoder::new();
    let mut out = Vec::new();
    for c in chunks {
        out.extend(d.push(c));
    }
    out.extend(d.finish());
    out.iter().map(|e| js_json::stringify(e).unwrap()).collect()
}

#[test]
fn a_leading_mark_is_dropped() {
    let chunk = [BOM, EVENT].concat();
    assert_eq!(events(&[&chunk]), vec![r#"{"n":1}"#]);
}

#[test]
fn a_leading_mark_split_over_three_chunks_is_dropped() {
    let last = [&BOM[2..], EVENT].concat();
    assert_eq!(events(&[&BOM[..1], &BOM[1..2], &last]), vec![r#"{"n":1}"#]);
}

#[test]
fn only_one_mark_is_dropped() {
    // The second mark stays text, so the line no longer starts with `data:` and carries no event.
    let chunk = [BOM, BOM, EVENT].concat();
    assert_eq!(events(&[&chunk]), Vec::<String>::new());
}

#[test]
fn a_mark_after_the_start_is_text() {
    let later = [BOM, b"data: {\"n\":2}\n\n".as_slice()].concat();
    assert_eq!(events(&[EVENT, &later]), vec![r#"{"n":1}"#]);
}

#[test]
fn an_empty_first_chunk_does_not_end_the_start() {
    // Nothing decoded yet: the start is still ahead, so the mark in the next chunk is dropped.
    let chunk = [BOM, EVENT].concat();
    assert_eq!(events(&[b"", &chunk]), vec![r#"{"n":1}"#]);
}

#[test]
fn no_mark_no_change() {
    assert_eq!(events(&[EVENT, b"data: [DONE]\n\n"]), vec![r#"{"n":1}"#]);
}
