//! The recorded Node answers (`fixtures/node-document-read.v1.json`, written by
//! `record_document_read.cjs` from noevia-core's document-sources.cjs): every notice, problem,
//! note list, note text, problemNotes and readPages answer must be the one core gave.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use document_read::{
    documents_dir, note_text, notes, notice, pair_safe_end, problem, problem_notes, read_pages,
    read_pages_with, stored_result, ReadError, Thrown, Unreadable, READ_CAP,
};
use js_json::{wtf16, JValue};
use std::path::PathBuf;

const FIXTURE: &str = include_str!("fixtures/node-document-read.v1.json");

fn fixture() -> JValue {
    wtf16::parse(FIXTURE).expect("the fixture is JSON")
}

fn items<'a>(v: &'a JValue, key: &str) -> &'a [JValue] {
    match v.get(key) {
        JValue::Arr(items) => items,
        other => panic!("{key} is not an array: {other:?}"),
    }
}

fn show(v: &JValue) -> String {
    wtf16::stringify(v).unwrap_or_else(|| "undefined".into())
}

/// What the port answered, in the recorder's shape.
fn recorded<T>(r: Result<T, Thrown>, ok: impl FnOnce(T) -> JValue) -> JValue {
    match r {
        Ok(v) => JValue::obj([("ok", ok(v))]),
        Err(Thrown) => JValue::obj([("error", JValue::Str("thrown".into()))]),
    }
}

fn read_recorded(r: Result<document_read::Pages, ReadError>) -> JValue {
    match r {
        Ok(p) => JValue::obj([("ok", p.to_json())]),
        Err(ReadError::Status(status, message)) => JValue::obj([
            ("status", JValue::Num(f64::from(status))),
            ("message", JValue::Str(message.into())),
        ]),
        Err(e) => JValue::obj([(
            "error",
            JValue::Str(
                match e {
                    ReadError::InvalidVersion => "invalid",
                    ReadError::Unreadable => "unreadable",
                    _ => "thrown",
                }
                .into(),
            ),
        )]),
    }
}

struct Failures(Vec<String>);

impl Failures {
    fn check(&mut self, what: &str, input: &JValue, want: &JValue, got: &JValue) {
        // Compared as JSON text: what Node's JSON.stringify of the answer wrote.
        if show(want) != show(got) {
            self.0.push(format!(
                "{what} of {}\n  node: {}\n  port: {}",
                show(input),
                show(want),
                show(got)
            ));
        }
    }

    fn finish(self, total: usize) {
        assert!(
            self.0.is_empty(),
            "{} of {total} answers differ; first ones:\n{}",
            self.0.len(),
            self.0
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[test]
fn file_answers_match_node() {
    let f = fixture();
    let mut fails = Failures(Vec::new());
    let cases = items(&f, "files");
    assert!(cases.len() > 250, "the recording has its random records");
    for case in cases {
        let file = case.get("file");
        let str_ok = |s: String| JValue::Str(s);
        let arr_ok = |v: Vec<JValue>| JValue::Arr(v);
        fails.check(
            "notice",
            file,
            case.get("notice"),
            &recorded(notice(file), str_ok),
        );
        fails.check(
            "problem",
            file,
            case.get("problem"),
            &recorded(problem(file, true), str_ok),
        );
        fails.check(
            "problem without notes",
            file,
            case.get("problemBase"),
            &recorded(problem(file, false), str_ok),
        );
        fails.check(
            "notes",
            file,
            case.get("notes"),
            &recorded(notes(file), arr_ok),
        );
        fails.check(
            "problemNotes",
            file,
            case.get("problemNotes"),
            &recorded(problem_notes(file), |v| v),
        );
    }
    fails.finish(cases.len() * 5);
}

#[test]
fn note_texts_match_node() {
    let f = fixture();
    let mut fails = Failures(Vec::new());
    let cases = items(&f, "notes");
    for case in cases {
        let note = case.get("note");
        fails.check(
            "noteText",
            note,
            case.get("text"),
            &recorded(note_text(note), JValue::Str),
        );
    }
    fails.finish(cases.len());
}

/// The recorded stored results, written where document-sources.cjs keeps them.
fn data_dir(f: &JValue) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qa-document-read-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let project = f.get("project").as_str().unwrap();
    let docs = documents_dir(&dir, project);
    std::fs::create_dir_all(&docs).unwrap();
    let JValue::Obj(stored) = f.get("stored") else {
        panic!("stored is an object")
    };
    for (name, body) in stored {
        let version = f.get("versions").get(name).as_str().unwrap();
        // The body as Node wrote it (fs.writeFileSync of a JS string: UTF-8, lone surrogates as U+FFFD).
        let text: String = body
            .as_str()
            .unwrap()
            .chars()
            .map(|c| {
                if wtf16::lone_unit(c).is_some() {
                    '\u{fffd}'
                } else {
                    c
                }
            })
            .collect();
        std::fs::write(docs.join(format!("{version}.json")), text).unwrap();
    }
    dir
}

#[test]
fn read_pages_matches_node() {
    let f = fixture();
    let dir = data_dir(&f);
    let project = f.get("project").as_str().unwrap();
    let mut fails = Failures(Vec::new());
    let cases = items(&f, "pages");
    for case in cases {
        let file = case.get("file");
        let args = case.get("args");
        let cap = args.get("cap").as_num().map_or(READ_CAP, |c| c as usize);
        let got = read_pages(
            file,
            args.get("start"),
            args.get("end"),
            args.get("offset"),
            cap,
            |version| stored_result(&dir, project, version),
        );
        let input = JValue::obj([("file", file.clone()), ("args", args.clone())]);
        fails.check("readPages", &input, case.get("result"), &read_recorded(got));
    }
    let _ = std::fs::remove_dir_all(&dir);
    fails.finish(cases.len());
}

#[test]
fn stored_result_refuses_a_symlink_and_a_bad_version() {
    let dir = std::env::temp_dir().join(format!("qa-document-read-link-{}", std::process::id()));
    let docs = documents_dir(&dir, "qa-p");
    std::fs::create_dir_all(&docs).unwrap();
    let real = docs.join("real.json");
    std::fs::write(&real, "{\"pages\":1}").unwrap();
    let v = "c".repeat(64);
    std::os::unix::fs::symlink(&real, docs.join(format!("{v}.json"))).unwrap();
    assert_eq!(stored_result(&dir, "qa-p", &v), Err(Unreadable));
    assert_eq!(stored_result(&dir, "qa-p", "../real"), Err(Unreadable));
    let w = "d".repeat(64);
    std::fs::write(docs.join(format!("{w}.json")), "{\"pages\":1}").unwrap();
    assert_eq!(
        stored_result(&dir, "qa-p", &w),
        Ok(JValue::obj([("pages", JValue::Num(1.0))]))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The UTF-16 units of a recorded string (a lone surrogate is kept as its unit).
fn units16(s: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for c in s.chars() {
        match wtf16::lone_unit(c) {
            Some(u) => out.push(u),
            None => {
                let mut b = [0u16; 2];
                out.extend_from_slice(c.encode_utf16(&mut b));
            }
        }
    }
    out
}

/// A string from UTF-16 units, a lone half as the port maps it.
fn from16(u: &[u16]) -> String {
    char::decode_utf16(u.iter().copied())
        .map(|r| r.unwrap_or_else(|e| wtf16::lone_char(e.unpaired_surrogate()).unwrap()))
        .collect()
}

/// noevia#2907: the pair-safe cut answers every recorded readPages case as core did, except a
/// piece that core ended on the first half of a pair before the end: that one is one unit shorter
/// and its nextOffset one less (the pair is read whole on the next page of the read).
#[test]
fn the_safe_page_cut_is_cores_answer_except_at_a_halved_pair() {
    let f = fixture();
    let dir = data_dir(&f);
    let project = f.get("project").as_str().unwrap();
    let mut fails = Failures(Vec::new());
    let cases = items(&f, "pages");
    let mut halved = 0;
    for case in cases {
        let file = case.get("file");
        let args = case.get("args");
        let cap = args.get("cap").as_num().map_or(READ_CAP, |c| c as usize);
        let got = read_pages_with(
            file,
            args.get("start"),
            args.get("end"),
            args.get("offset"),
            cap,
            true,
            |version| stored_result(&dir, project, version),
        );
        let mut want = case.get("result").clone();
        let ok = want.get("ok").clone();
        if let (JValue::Str(text), JValue::Num(next)) = (ok.get("text"), ok.get("nextOffset")) {
            let u = units16(text);
            if u.len() >= 2 && matches!(u.last().copied(), Some(0xD800..=0xDBFF)) {
                halved += 1;
                let shorter = JValue::Str(from16(&u[..u.len() - 1]));
                let mut pages = ok.clone();
                if let JValue::Obj(fields) = &mut pages {
                    for (k, v) in fields.iter_mut() {
                        match k.as_str() {
                            "text" => *v = shorter.clone(),
                            "nextOffset" => *v = JValue::Num(next - 1.0),
                            _ => {}
                        }
                    }
                }
                want = JValue::obj([("ok", pages)]);
            }
        }
        let input = JValue::obj([("file", file.clone()), ("args", args.clone())]);
        fails.check("readPages (safe)", &input, &want, &read_recorded(got));
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "{halved} of {} recorded pieces end on a halved pair",
        cases.len()
    );
    fails.finish(cases.len());
}

/// One stored page with an astral character across the cut: today's read ends on its high half and
/// the next read (core's nextOffset) starts on its low half; the safe read ends before the pair and
/// the next read starts with it, so the two pieces join to the page text.
#[test]
fn the_safe_page_cut_pages_through_a_pair_whole() {
    let f = fixture();
    let file = items(&f, "pages")
        .iter()
        .find(|c| c.get("result").get("ok").truthy())
        .map(|c| c.get("file").clone())
        .expect("a recorded readable document");
    let page = JValue::obj([
        ("pages", JValue::Num(1.0)),
        (
            "pageTexts",
            JValue::Arr(vec![JValue::obj([
                ("number", JValue::Num(1.0)),
                ("status", JValue::Str("ok".into())),
                ("text", JValue::Str("ab\u{1F600}cd".into())),
            ])]),
        ),
    ]);
    let block = "[Page 1; ok]\nab\u{1F600}cd";
    let one = JValue::Num(1.0);
    // "[Page 1; ok]\n" is 13 units, "ab" 2: unit 15 is the high half.
    let read = |offset: f64, safe: bool| {
        read_pages_with(&file, &one, &one, &JValue::Num(offset), 16, safe, |_| {
            Ok(page.clone())
        })
        .unwrap()
    };
    let today = read(0.0, false);
    assert_eq!(today.next_offset, Some(16.0));
    assert_eq!(
        units16(&today.text).last(),
        Some(&0xD83D),
        "today's lone high half"
    );
    assert_eq!(
        read(16.0, false).text.chars().count(),
        3,
        "lone low half + cd"
    );
    let first = read(0.0, true);
    assert_eq!(first.text, "[Page 1; ok]\nab");
    assert_eq!(first.next_offset, Some(15.0));
    let second = read(15.0, true);
    assert_eq!(second.text, "\u{1F600}cd");
    assert_eq!(second.next_offset, None);
    assert_eq!(format!("{}{}", first.text, second.text), block);
    // The same read without the switch is read_pages, byte for byte.
    assert_eq!(
        read_pages(&file, &one, &one, &JValue::Num(0.0), 16, |_| Ok(
            page.clone()
        ))
        .unwrap(),
        today
    );
}

#[test]
fn the_pair_safe_end_rule() {
    let s: Vec<u16> = "a\u{1F600}b".encode_utf16().collect(); // a, high, low, b
    assert_eq!(pair_safe_end(&s, 0, 2, true), 1, "ends before the pair");
    assert_eq!(pair_safe_end(&s, 0, 2, false), 2, "off: today's cut");
    assert_eq!(pair_safe_end(&s, 0, 3, true), 3, "after the pair");
    assert_eq!(pair_safe_end(&s, 1, 2, true), 2, "never an empty piece");
    assert_eq!(pair_safe_end(&s, 0, 4, true), 4, "the end of the text");
    let lone: Vec<u16> = vec![0x61, 0xD83D];
    assert_eq!(
        pair_safe_end(&lone, 0, 2, true),
        2,
        "a text ending on a lone half is kept"
    );
    let early: Vec<u16> = vec![0x61, 0xD83D, 0x62];
    assert_eq!(
        pair_safe_end(&early, 0, 2, true),
        1,
        "core's rule: any high half, as charCodeAt"
    );
    assert_eq!(pair_safe_end(&s, 0, 0, true), 0);
}
