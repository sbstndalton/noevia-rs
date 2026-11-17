//! Differential against the Python itself: noevia-services docling/extract.py and isolated_worker.py,
//! driven by tests/oracle/driver.py with the same fake engine as [`Fake`] here. Set
//! DOCLING_EXTRACT_ORACLE to a services `docling/` directory (python3 on PATH, standard library only);
//! with DOCLING_EXTRACT_ORACLE_REQUIRED=1 a missing oracle fails instead of skipping.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use docling_extract::raw::{extract_raw, RawConversion, RawPicture};
use docling_extract::{extract, pystr, worker, ConvertCall, Converted, Engine, Picture, Settings};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

fn oracle() -> Option<String> {
    match std::env::var("DOCLING_EXTRACT_ORACLE") {
        Ok(dir) if !dir.is_empty() => Some(dir),
        _ => {
            assert!(
                std::env::var("DOCLING_EXTRACT_ORACLE_REQUIRED").as_deref() != Ok("1"),
                "DOCLING_EXTRACT_ORACLE_REQUIRED=1 but DOCLING_EXTRACT_ORACLE is not set"
            );
            eprintln!("skipped: DOCLING_EXTRACT_ORACLE is not set");
            None
        }
    }
}

fn python(dir: &str, family: &str, input: &Value) -> Value {
    let driver = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/driver.py");
    let mut child = Command::new("python3")
        .args(["-I", driver, family, dir])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3");
    let body = serde_json::to_vec(input).unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&body));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(out.status.success(), "driver {family} failed");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// xorshift64*: the same cases on every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

const TOKENS: [&str; 18] = [
    "a", "Wort", " ", "  ", "\t", "\n", "\r\n", "\r", "\u{1c}", "\u{a0}", "\u{3000}", "ä", "😀",
    "|", "\u{7f}", "\u{1f}", "\u{2028}", "\"\\",
];

fn short_text(rng: &mut Rng) -> Value {
    let n = rng.below(8);
    Value::String((0..n).map(|_| *rng.pick(&TOKENS)).collect())
}

fn text_spec(rng: &mut Rng) -> Value {
    match rng.below(10) {
        0..=5 => short_text(rng),
        6..=8 => {
            json!({"repeat": rng.pick(&["word ", "x", " \n", "äb\r\n"]), "times": rng.below(400)})
        }
        _ => Value::Null,
    }
}

fn extract_case(rng: &mut Rng) -> Value {
    let names = [
        "a.pdf",
        "A.PDF",
        "b.docx",
        "c.png",
        "d.JPEG",
        "e.md",
        "noext",
        "trailing.",
        "x.y.Tif",
        "k.\u{212a}",
        "s.csv",
        "f.html",
        "g.pdf.exe",
    ];
    let name = *rng.pick(&names);
    let path = if rng.chance(80) {
        format!("/tmp/in/input{}", docling_extract::suffix_of(name))
    } else {
        "/tmp/in/raw".into()
    };
    let pages = match rng.below(5) {
        0 => json!([1 + rng.below(4), 2 + rng.below(8)]),
        1 => json!([rng.below(3), rng.below(3)]),
        _ => Value::Null,
    };
    let count = rng.below(9) as i64;
    let convert = match rng.below(12) {
        0 => json!({"raise": true}),
        1 => json!({"bare": true, "converted_pages": [1, 2, 3]}),
        2 => json!({"page_count": "bool", "converted_pages": (1..=count).collect::<Vec<_>>()}),
        3 => json!({"page_count": 0, "converted_pages": [count, count + 2]}),
        4 => json!({"page_count": -2, "converted_pages": null}),
        5 => json!({"page_count": null, "converted_pages": [-3]}),
        _ => {
            json!({"page_count": count, "converted_pages": (1..=count.min(3)).collect::<Vec<_>>()})
        }
    };
    let mut grouped = serde_json::Map::new();
    if rng.chance(5) {
        grouped.insert("raise".into(), Value::Bool(true));
    } else {
        for _ in 0..rng.below(7) {
            let page = rng.below(10) as i64 - 1;
            let pieces: Vec<Value> = (0..1 + rng.below(3))
                .map(|_| text_spec(rng))
                .filter(|v| !v.is_null())
                .collect();
            grouped.insert(page.to_string(), Value::Array(pieces));
        }
    }
    let mut native = serde_json::Map::new();
    if rng.chance(8) {
        native.insert("raise".into(), Value::Bool(true));
    } else {
        for _ in 0..rng.below(8) {
            native.insert((rng.below(10) as i64).to_string(), text_spec(rng));
        }
    }
    let pictures = if rng.chance(8) {
        json!({"raise": true})
    } else {
        Value::Array(
            (0..rng.below(6))
                .map(|_| {
                    let image = if rng.chance(85) { json!(format!("img{}", rng.below(5))) } else { Value::Null };
                    json!({"page": rng.below(9) as i64 - 1, "image": image, "caption": short_text(rng), "text": short_text(rng)})
                })
                .collect(),
        )
    };
    let mut png = serde_json::Map::new();
    for token in 0..5 {
        let spec = match rng.below(6) {
            0 => continue,
            1 => json!({"raise": true}),
            2 => json!({"len": 0, "seed": token}),
            _ => json!({"len": 1 + rng.below(700), "seed": token}),
        };
        png.insert(format!("img{token}"), spec);
    }
    let min_chars = *rng.pick(&[200, 200, 5, 1, 30]);
    json!({
        "path": path, "name": name, "figures": rng.chance(50), "pages": pages, "min_chars": min_chars,
        "convert": convert, "grouped": grouped, "native": native, "native_all": rng.chance(15),
        "pictures": pictures, "png": png,
    })
}

/// Cases at the caps: page and total text budgets, the fallback ratio edge, the figure count and size caps.
fn cap_cases() -> Vec<Value> {
    let big = json!({"repeat": "ab", "times": 120_000});
    let mut grouped = serde_json::Map::new();
    for n in 1..=11 {
        grouped.insert(n.to_string(), json!([big.clone()]));
    }
    let many: Vec<Value> = (0..70)
        .map(|i| json!({"page": 1, "image": format!("img{}", i % 2), "caption": " c ", "text": ""}))
        .collect();
    let huge: Vec<Value> = (0..4).map(|_| json!({"page": 1, "image": "big", "caption": {"repeat": "é", "times": 400}, "text": {"repeat": "t", "times": 5000}})).collect();
    vec![
        json!({"path": "/tmp/in/input.pdf", "name": "a.pdf", "figures": false, "pages": null, "min_chars": 200,
               "convert": {"page_count": 12}, "grouped": grouped, "native": {}, "pictures": [], "png": {}}),
        // Ratio edge: 20 visible of 200 native is not under 10%; 19 is.
        json!({"path": "/tmp/in/input.pdf", "name": "a.pdf", "figures": true, "pages": null, "min_chars": 200,
               "convert": {"page_count": 2}, "grouped": {"1": [{"repeat": "x", "times": 20}], "2": [{"repeat": "y", "times": 19}]},
               "native": {"1": {"repeat": "n ", "times": 200}, "2": {"repeat": "n\r\n\r\n", "times": 200}},
               "pictures": [], "png": {}}),
        json!({"path": "/tmp/in/input.pdf", "name": "a.pdf", "figures": true, "pages": null, "min_chars": 200,
               "convert": {"page_count": 2}, "grouped": {"1": ["text"], "2": ["more"]},
               "native": {"1": {"repeat": "layer ", "times": 10}},
               "pictures": huge.into_iter().chain(many).collect::<Vec<_>>(),
               "png": {"img0": {"len": 100, "seed": 1}, "img1": {"len": 3, "seed": 2}, "big": {"len": 4_000_000, "seed": 3}}}),
        json!({"path": "/tmp/in/input.png", "name": "scan.png", "figures": true, "pages": null, "min_chars": 200,
               "convert": {"page_count": null, "converted_pages": [1]}, "grouped": {"1": [" read "]},
               "native": {}, "pictures": [{"page": 1, "image": "img0", "caption": "", "text": ""}], "png": {"img0": {"len": 9, "seed": 0}}}),
    ]
}

fn spec_text(spec: &Value) -> String {
    match spec {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other["repeat"]
            .as_str()
            .unwrap()
            .repeat(other["times"].as_u64().unwrap() as usize),
    }
}

fn png_bytes(spec: &Value) -> Vec<u8> {
    let (n, k) = (
        spec["len"].as_u64().unwrap() as usize,
        spec["seed"].as_u64().unwrap() as usize,
    );
    (0..n).map(|i| ((i * 31 + k) % 256) as u8).collect()
}

/// The fake engine of driver.py, in Rust: answers from the case and logs every call the same way.
struct Fake<'a> {
    case: &'a Value,
    calls: Vec<Value>,
}

impl Engine for Fake<'_> {
    type Document = ();
    type Image = String;
    type Error = ();

    fn convert(&mut self, path: &str, call: &ConvertCall) -> Result<Converted<()>, ()> {
        let pages = call.pages.map_or(Value::Null, |(a, b)| json!([a, b]));
        self.calls
            .push(json!(["convert", path, call.figures, pages]));
        let convert = &self.case["convert"];
        if convert.get("raise").is_some() {
            return Err(());
        }
        let page_count = if convert.get("bare").is_some() {
            None
        } else {
            convert["page_count"].as_i64()
        };
        Ok(Converted {
            document: (),
            page_count,
        })
    }

    fn pages_from(&mut self, _: &()) -> Result<BTreeMap<i64, Vec<String>>, ()> {
        self.calls.push(json!(["pages_from"]));
        let grouped = self.case["grouped"].as_object().unwrap();
        if grouped.contains_key("raise") {
            return Err(());
        }
        Ok(grouped
            .iter()
            .map(|(n, pieces)| {
                (
                    n.parse().unwrap(),
                    pieces.as_array().unwrap().iter().map(spec_text).collect(),
                )
            })
            .collect())
    }

    fn converted_pages(&mut self, _: &()) -> Vec<i64> {
        self.case["convert"]["converted_pages"]
            .as_array()
            .map_or_else(Vec::new, |pages| {
                pages.iter().map(|n| n.as_i64().unwrap()).collect()
            })
    }

    fn native_text(&mut self, _: &str, numbers: &[i64]) -> Result<BTreeMap<i64, String>, ()> {
        self.calls.push(json!(["native_text", numbers]));
        let native = self.case["native"].as_object().unwrap();
        if native.contains_key("raise") {
            return Err(());
        }
        let all = self.case["native_all"].as_bool().unwrap_or(false);
        Ok(native
            .iter()
            .map(|(n, spec)| (n.parse::<i64>().unwrap(), spec))
            .filter(|(n, _)| all || numbers.contains(n))
            .map(|(n, spec)| (n, spec_text(spec)))
            .collect())
    }

    fn pictures_from(&mut self, _: &()) -> Result<Vec<Picture<String>>, ()> {
        self.calls.push(json!(["pictures_from"]));
        let Some(pictures) = self.case["pictures"].as_array() else {
            return Err(());
        };
        Ok(pictures
            .iter()
            .map(|p| Picture {
                page: p["page"].as_i64().unwrap(),
                image: p["image"].as_str().map(str::to_owned),
                caption: spec_text(&p["caption"]),
                text: spec_text(&p["text"]),
            })
            .collect())
    }

    fn encode_png(&mut self, image: &String) -> Result<Option<Vec<u8>>, ()> {
        self.calls.push(json!(["encode_png", image]));
        match self.case["png"].get(image.as_str()) {
            None => Ok(None),
            Some(spec) if spec.get("raise").is_some() => Err(()),
            Some(spec) => Ok(Some(png_bytes(spec))),
        }
    }
}

fn rust_answer(case: &Value) -> (Value, Option<String>) {
    let mut fake = Fake {
        case,
        calls: Vec::new(),
    };
    let settings = Settings {
        native_fallback_min_chars: case["min_chars"].as_i64().unwrap(),
        ..Settings::default()
    };
    let pages = case["pages"]
        .as_array()
        .map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap()));
    let outcome = extract(
        &mut fake,
        &settings,
        case["path"].as_str().unwrap(),
        case["name"].as_str().unwrap(),
        case["figures"].as_bool().unwrap(),
        pages,
    );
    let (result, error, dumps) = match outcome {
        Ok(result) => {
            let framed = worker::ok(&result);
            (
                serde_json::to_value(&result).unwrap(),
                Value::Null,
                Some(String::from_utf8(framed[4..].to_vec()).unwrap()),
            )
        }
        Err(err) => (Value::Null, json!(err.message().unwrap_or("engine")), None),
    };
    (
        json!({"result": result, "error": error, "calls": fake.calls}),
        dumps,
    )
}

#[test]
fn extract_matches_python() {
    let Some(dir) = oracle() else { return };
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut cases: Vec<Value> = (0..600).map(|_| extract_case(&mut rng)).collect();
    cases.extend(cap_cases());
    let answers = python(&dir, "extract", &Value::Array(cases.clone()));
    let answers = answers.as_array().unwrap();
    assert_eq!(answers.len(), cases.len());
    let (mut ok, mut refused) = (0, 0);
    for (i, (case, want)) in cases.iter().zip(answers).enumerate() {
        let (got, dumps) = rust_answer(case);
        assert_eq!(got["error"], want["error"], "case {i}: {case}");
        assert_eq!(got["calls"], want["calls"], "case {i}: calls");
        assert_eq!(got["result"], want["result"], "case {i}: result");
        // Same JSON text, key order and Python's escaping included.
        assert_eq!(
            dumps.as_deref(),
            want.get("dumps").and_then(Value::as_str),
            "case {i}: frame text"
        );
        if want["error"].is_null() {
            ok += 1
        } else {
            refused += 1
        }
    }
    assert!(
        ok > 150 && refused > 30,
        "case mix too thin: {ok} answered, {refused} refused"
    );
    eprintln!(
        "{} extract cases equal to Python's ({ok} answered, {refused} refused)",
        cases.len()
    );
}

#[test]
fn convert_limits_match_python() {
    let Some(dir) = oracle() else { return };
    let mut cases = Vec::new();
    for path in [
        "/t/input.pdf",
        "/t/input.PDF",
        "/t/input.docx",
        "/t/raw",
        "/t/a.pdf.png",
    ] {
        for figures in [false, true] {
            for pages in [Value::Null, json!([3, 9]), json!([0, 0])] {
                for ranged in [96 * 1024 * 1024, 1000] {
                    cases.push(
                        json!({"path": path, "figures": figures, "pages": pages, "ranged": ranged}),
                    );
                }
            }
        }
    }
    let answers = python(&dir, "convert", &Value::Array(cases.clone()));
    for (case, want) in cases.iter().zip(answers.as_array().unwrap()) {
        let settings = Settings {
            ranged_file_size_cap: case["ranged"].as_i64().unwrap(),
            ..Settings::default()
        };
        let pages = case["pages"]
            .as_array()
            .map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap()));
        let call = ConvertCall::new(
            &settings,
            case["path"].as_str().unwrap(),
            case["figures"].as_bool().unwrap(),
            pages,
        );
        let mut got = json!({
            "converter": if call.figures { "figures" } else { "plain" }, "path": case["path"],
            "page_range": [call.page_range.0, call.page_range.1], "max_file_size": call.max_file_size,
        });
        if let Some(max) = call.max_num_pages {
            got["max_num_pages"] = json!(max);
        }
        assert_eq!(&got, want, "{case}");
    }
}

#[test]
fn env_ints_match_python() {
    let Some(dir) = oracle() else { return };
    let mut values: Vec<Value> = [
        "",
        " ",
        "12",
        " +12\n",
        "-3",
        "0",
        "007",
        "1_000",
        "1__0",
        "_1",
        "1_",
        "+_1",
        "- 1",
        "+",
        "1.5",
        "0x10",
        "\u{663}\u{660}",
        "\u{ff11}\u{ff12}",
        "\u{1d7ce}9",
        "\u{b2}",
        "9223372036854775807",
        "\u{1c}5\u{3000}",
        "\u{a0}7",
        "5\u{200b}",
        "1e3",
        "٣_٣",
        "\u{1fbf5}",
    ]
    .iter()
    .map(|s| json!(s))
    .collect();
    values.push(Value::Null);
    let answers = python(&dir, "env", &Value::Array(values.clone()));
    for (value, want) in values.iter().zip(answers.as_array().unwrap()) {
        let got = docling_extract::env_int(value.as_str(), 200);
        assert_eq!(json!(got), *want, "{value}");
    }
}

#[test]
fn character_tables_match_python() {
    let Some(dir) = oracle() else { return };
    let tables = python(&dir, "chars", &json!([]));
    let space: Vec<u32> = tables["space"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_u64().unwrap() as u32)
        .collect();
    let decimal: Vec<(u32, u32)> = tables["decimal"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            (
                pair[0].as_u64().unwrap() as u32,
                pair[1].as_u64().unwrap() as u32,
            )
        })
        .collect();
    let chars = (0..0x11_0000u32).filter_map(char::from_u32);
    let rust_space: Vec<u32> = chars
        .clone()
        .filter(|&c| pystr::is_space(c))
        .map(u32::from)
        .collect();
    let rust_decimal: Vec<(u32, u32)> = chars
        .filter_map(|c| pystr::decimal(c).map(|d| (u32::from(c), d)))
        .collect();
    assert_eq!(rust_space, space, "str.isspace");
    assert_eq!(rust_decimal, decimal, "int() of one character");
    // Unicode 15.0/15.1 = Python 3.12/3.13, the production docling image's interpreter is 3.12.
    assert_eq!(
        decimal.len(),
        680,
        "oracle python has Unicode {}; DECIMAL_ZEROS follows 15.0",
        tables["unicode"]
    );
}

#[derive(Serialize)]
struct Echo<'a> {
    path: &'a str,
    name: &'a str,
    figures: bool,
    pages: Option<[i64; 2]>,
}

#[test]
fn worker_frames_match_python() {
    let Some(dir) = oracle() else { return };
    let mut lines: Vec<String> = [
        r#"{"path":"/t/a.pdf","name":"a.pdf"}"#,
        r#"{"path":"p","name":"n.pdf","figures":true,"pages":[2,5]}"#,
        r#"{"path":"p","name":"n.pdf","pages":[5,2]}"#,
        r#"{"path":"p","name":"n.pdf","pages":[0,3]}"#,
        r#"{"path":"p","name":"n.pdf","pages":[1.0,3]}"#,
        r#"{"path":"p","name":"n.pdf","pages":[true,3]}"#,
        r#"{"path":"p","name":"n.pdf","pages":[1,2,3]}"#,
        r#"{"path":"p","name":"n.pdf","figures":1}"#,
        r#"{"path":"p","name":"n.pdf","figures":"true"}"#,
        r#"{"path":"a","path":"b","name":"n"}"#,
        r#"{"path":"pé😀","name":"\u007f\u001f.pdf"}"#,
        r#"{"path":1,"name":"n.pdf"}"#,
        r#"{"path":"p","name":null}"#,
        r#"{"path":"p"}"#,
        "[]",
        "{}",
        "",
        "not json",
        r#"  {"name":"n.pdf","path":"p"}  "#,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let mut rng = Rng(7);
    for _ in 0..200 {
        let mut object = serde_json::Map::new();
        object.insert(
            "path".into(),
            json!(format!("/t/{}", rng.pick(&["x", "ü", "😀", "a b"]))),
        );
        if rng.chance(90) {
            object.insert(
                "name".into(),
                json!(*rng.pick(&["a.pdf", "b.png", "c", "\"q\".pdf"])),
            );
        }
        if rng.chance(50) {
            object.insert(
                "figures".into(),
                rng.pick(&[json!(true), json!(false), json!(1), Value::Null])
                    .clone(),
            );
        }
        if rng.chance(60) {
            let a = rng.below(5) as i64 - 1;
            let b = rng.below(7) as i64 - 1;
            object.insert(
                "pages".into(),
                rng.pick(&[
                    json!([a, b]),
                    json!([a]),
                    json!([a, b, 1]),
                    json!([a as f64 + 0.5, b]),
                ])
                .clone(),
            );
        }
        lines.push(Value::Object(object).to_string());
    }
    let want = python(&dir, "request", &json!(lines));
    use base64::Engine as _;
    let want = base64::engine::general_purpose::STANDARD
        .decode(want.as_str().unwrap())
        .unwrap();
    let mut got = worker::ready();
    for line in &lines {
        got.extend(match worker::parse_request(line.as_bytes()) {
            Some(r) => worker::ok(&Echo {
                path: &r.path,
                name: &r.name,
                figures: r.figures,
                pages: r.pages.map(|(a, b)| [a, b]),
            }),
            None => worker::error(),
        });
    }
    assert_eq!(
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(&want)
    );
    assert_eq!(got, want);
}

/// The raw reply a worker keeping only the engine would send for the same fake engine.
fn raw_of(case: &Value) -> RawConversion {
    use base64::Engine as _;
    let convert = &case["convert"];
    let texts = |map: &serde_json::Map<String, Value>| -> BTreeMap<i64, String> {
        map.iter()
            .map(|(n, spec)| (n.parse().unwrap(), spec_text(spec)))
            .collect()
    };
    let native = case["native"].as_object().unwrap();
    let pictures = case["pictures"].as_array().map(|pictures| {
        pictures
            .iter()
            .map(|p| RawPicture {
                page: p["page"].as_i64().unwrap(),
                png: p["image"]
                    .as_str()
                    .and_then(|token| case["png"].get(token))
                    .filter(|spec| spec.get("raise").is_none())
                    .map(png_bytes)
                    .filter(|bytes| !bytes.is_empty())
                    .map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
                caption: spec_text(&p["caption"]),
                text: spec_text(&p["text"]),
            })
            .collect()
    });
    RawConversion {
        page_count: if convert.get("bare").is_some() {
            None
        } else {
            convert["page_count"].as_i64()
        },
        converted_pages: convert["converted_pages"]
            .as_array()
            .map_or_else(Vec::new, |pages| {
                pages.iter().map(|n| n.as_i64().unwrap()).collect()
            }),
        grouped: case["grouped"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(n, pieces)| {
                (
                    n.parse().unwrap(),
                    pieces.as_array().unwrap().iter().map(spec_text).collect(),
                )
            })
            .collect(),
        native: (!native.contains_key("raise")).then(|| texts(native)),
        pictures,
    }
}

/// No Python needed: the policy over a raw reply answers exactly what it answers over the engine calls
/// (cases whose fake answers pages it was not asked for are left out: a real text layer never does).
#[test]
fn raw_replies_give_the_same_answer() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut cases: Vec<Value> = (0..600).map(|_| extract_case(&mut rng)).collect();
    cases.extend(cap_cases());
    let mut compared = 0;
    for (i, case) in cases.iter().enumerate() {
        let failing_engine =
            case["convert"].get("raise").is_some() || case["grouped"].get("raise").is_some();
        if case["native_all"].as_bool() == Some(true) || failing_engine {
            continue;
        }
        let (direct, _) = rust_answer(case);
        if !direct["error"].is_null() {
            continue;
        }
        let settings = Settings {
            native_fallback_min_chars: case["min_chars"].as_i64().unwrap(),
            ..Settings::default()
        };
        let pages = case["pages"]
            .as_array()
            .map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap()));
        let raw = extract_raw(
            raw_of(case),
            &settings,
            case["path"].as_str().unwrap(),
            case["name"].as_str().unwrap(),
            case["figures"].as_bool().unwrap(),
            pages,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&raw).unwrap(),
            direct["result"],
            "case {i}: {case}"
        );
        compared += 1;
    }
    assert!(compared > 100, "only {compared} cases compared");
    eprintln!("{compared} raw replies give the engine-call answer");
}

/// The whole chain: services docling/engine_raw.py's `raw` (engine results only) read by `extract_raw`
/// answers what extract.py's `extract` answers for the same fake engine, text of the frame included.
/// Needs an oracle directory that has engine_raw.py (services branch council/p25-4-docling-engine-raw).
#[test]
fn python_raw_target_matches_python_extract() {
    let Some(dir) = oracle() else { return };
    if !std::path::Path::new(&dir).join("engine_raw.py").exists() {
        assert!(
            std::env::var("DOCLING_EXTRACT_ORACLE_REQUIRED").as_deref() != Ok("1"),
            "{dir} has no engine_raw.py"
        );
        eprintln!("skipped: {dir} has no engine_raw.py");
        return;
    }
    let mut rng = Rng(0x51_7cc1_b727_220a);
    let mut cases: Vec<Value> = (0..600).map(|_| extract_case(&mut rng)).collect();
    cases.extend(cap_cases());
    cases.retain(|case| case["native_all"].as_bool() != Some(true));
    let raw_cases: Vec<Value> = cases
        .iter()
        .map(|case| {
            let mut case = case.clone();
            case["target"] = json!("raw");
            case
        })
        .collect();
    let direct = python(&dir, "extract", &Value::Array(cases.clone()));
    let raw = python(&dir, "extract", &Value::Array(raw_cases));
    let mut compared = 0;
    for (i, ((case, want), reply)) in cases
        .iter()
        .zip(direct.as_array().unwrap())
        .zip(raw.as_array().unwrap())
        .enumerate()
    {
        assert_eq!(reply["error"], want["error"], "case {i}: {case}");
        if !want["error"].is_null() {
            continue;
        }
        let parsed: RawConversion = serde_json::from_value(reply["result"].clone()).unwrap();
        let settings = Settings {
            native_fallback_min_chars: case["min_chars"].as_i64().unwrap(),
            ..Settings::default()
        };
        let pages = case["pages"]
            .as_array()
            .map(|p| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap()));
        let got = extract_raw(
            parsed,
            &settings,
            case["path"].as_str().unwrap(),
            case["name"].as_str().unwrap(),
            case["figures"].as_bool().unwrap(),
            pages,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            want["result"],
            "case {i}: {case}"
        );
        let framed = worker::ok(&got);
        assert_eq!(
            std::str::from_utf8(&framed[4..]).ok(),
            want["dumps"].as_str(),
            "case {i}: frame text"
        );
        compared += 1;
    }
    assert!(compared > 100, "only {compared} cases compared");
    eprintln!("{compared} engine_raw.py replies through extract_raw equal to extract.py");
}
