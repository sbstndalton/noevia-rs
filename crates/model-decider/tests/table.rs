//! The capability table: the built-in copy reads, names resolve to the narrowest row, and any
//! fault refuses the whole table.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use model_decider::table::{Table, TableError, Task, MAX_TABLE_BYTES};

const BUILT_IN: &str = include_str!("../table/capabilities.v1.json");

fn edited(from: &str, to: &str) -> Result<Table, TableError> {
    assert!(BUILT_IN.contains(from), "the built-in table has no {from}");
    Table::parse(BUILT_IN.replacen(from, to, 1).as_bytes())
}

#[test]
fn the_built_in_table_reads_and_every_row_is_usable() {
    let t = Table::built_in().unwrap();
    assert_eq!(t.revision, "2026-11-18.1");
    assert_eq!(t.rows.len(), 14);
    for row in &t.rows {
        assert!(row.suites.quality(Task::Chat).is_some(), "{}", row.id);
        assert!(row.proven_context <= row.native_context, "{}", row.id);
        assert!(row.decode_tps(1000) >= 100, "{}", row.id);
    }
}

#[test]
fn a_name_resolves_to_the_narrowest_row() {
    let t = Table::built_in().unwrap();
    let id = |name: &str| t.row(&[name]).map(|r| r.id.as_str());
    assert_eq!(
        id("gemma-4-E4B-it-qat-UD-Q4_K_XL"),
        Some("gemma-4-e4b.qat-q4")
    );
    assert_eq!(id("gemma-4-E4B-it-UD-Q4_K_XL"), Some("gemma-4-e4b.q4"));
    assert_eq!(id("gemma-4-E4B-it-UD-Q8_K_XL"), Some("gemma-4-e4b.q8"));
    assert_eq!(id("Qwen3.8-27B-V3.1-UD-Q4_K_XL"), Some("qwen3.8-27b.q4"));
    // A quant or a model the table has not measured is no row, never the nearest one.
    assert_eq!(id("Qwen3.8-27B-V3.1-UD-Q6_K_XL"), None);
    assert_eq!(id("gemma-4-E4B"), None);
    assert_eq!(id(""), None);
    // Any of the names may match: the model's name or its file name.
    assert_eq!(
        t.row(&["Fast", "LFM3-1.7B-Q4_K_M.gguf"])
            .map(|r| r.id.as_str()),
        Some("lfm3-1.7b.q4")
    );
}

#[test]
fn two_rows_that_name_a_model_equally_narrowly_are_no_answer() {
    // The same match tokens on a second row: the name is ambiguous, so it is not measured.
    let t = edited(
        "\"match\": [\n    \"lfm3-1.7b\",\n    \"q8\"\n   ]",
        "\"match\": [\n    \"lfm3-1.7b\",\n    \"q4\"\n   ]",
    )
    .unwrap();
    assert!(t.row(&["LFM3-1.7B-Q4_K_M"]).is_none());
}

#[test]
fn the_wait_for_the_first_token_follows_the_timings() {
    let t = Table::built_in().unwrap();
    let fast = t.row(&["gemma-4-E4B-it-qat-UD-Q4_K_XL"]).unwrap();
    assert_eq!(fast.first_token_ms(0), 0);
    assert_eq!(fast.first_token_ms(500), 180);
    assert_eq!(fast.first_token_ms(1000), 360);
    assert_eq!(fast.first_token_ms(4000), 1320);
    assert_eq!(fast.first_token_ms(9000), 3040);
    // Past the last timing: its slope goes on.
    assert_eq!(fast.first_token_ms(24_000), 8200);
    assert_eq!(fast.decode_tps(800), 520);
    assert_eq!(fast.decode_tps(4001), 460);
    assert_eq!(fast.decode_tps(100_000), 460);
    // One timing: through the origin.
    let large = t.row(&["Qwen3.8-27B-V3.1-UD-Q4_K_XL"]).unwrap();
    assert_eq!(large.first_token_ms(1850), 4450);
    assert_eq!(large.first_token_ms(7400), 17_800);
    // No proven context given: the largest prompt timed counts.
    assert_eq!(
        t.row(&["Qwen3.5-9B-UD-Q4_K_XL"]).unwrap().proven_context,
        14_000
    );
}

#[test]
fn any_fault_refuses_the_whole_table() {
    assert_eq!(Table::parse(b"").unwrap_err(), TableError::NotJson);
    assert_eq!(Table::parse(b"[]").unwrap_err(), TableError::NotJson);
    assert_eq!(
        Table::parse(&vec![b' '; MAX_TABLE_BYTES + 1]).unwrap_err(),
        TableError::TooLarge
    );
    for (from, to, want) in [
        ("\"schema\": 1", "\"schema\": 2", TableError::Schema),
        (
            "\"schema\": 1",
            "\"schema\": 1, \"extra\": 0",
            TableError::NotJson,
        ),
        ("\"2026-11-18.1\"", "\"rev 1\"", TableError::Revision),
        ("\"2026-11-18.1\"", "\"\"", TableError::Revision),
        (
            "\"noise_points\": 5",
            "\"noise_points\": -1",
            TableError::Policy,
        ),
        (
            "\"noise_points\": 5",
            "\"noise_points\": 1e9",
            TableError::Policy,
        ),
        ("\"hard\": 25", "\"hard\": 0", TableError::Policy),
        ("\"hard\": 25", "\"hard\": 2.5", TableError::Policy),
        ("\"chat\": 120", "\"chat\": 0", TableError::Policy),
        (
            "\"loaded_margin_points\": 6",
            "\"loaded_margin_points\": 101",
            TableError::Policy,
        ),
        (
            "\"id\": \"gemma-4-e4b.q4\"",
            "\"id\": \"gemma-4-e4b.qat-q4\"",
            TableError::DuplicateId,
        ),
        (
            "\"id\": \"gemma-4-e4b.q4\"",
            "\"id\": \"Has Space\"",
            TableError::ModelId,
        ),
        ("\"lfm3-1.7b\",", "\"LFM3\",", TableError::Match),
        (
            "\"mmlu_pro\": 70,",
            "\"mmlu_pro\": 101,",
            TableError::Suites,
        ),
        ("\"mmlu_pro\": 70,", "\"mmlu_pro\": -1,", TableError::Suites),
        (
            "\"mmlu_pro\": 70,",
            "\"mmlu_pro\": 70, \"other\": 1,",
            TableError::NotJson,
        ),
        (
            "\"decode_tps\": 52,",
            "\"decode_tps\": 0,",
            TableError::Speed,
        ),
        (
            "\"prompt_tokens\": 4000,",
            "\"prompt_tokens\": 1000,",
            TableError::Speed,
        ),
        (
            "\"first_token_ms\": 360",
            "\"first_token_ms\": -5",
            TableError::Speed,
        ),
        (
            "\"native\": 131072,",
            "\"native\": 12,",
            TableError::Context,
        ),
        (
            "\"proven\": 131072",
            "\"proven\": 262144",
            TableError::Context,
        ),
        (
            "\"weights_mb\": 4200",
            "\"weights_mb\": 0",
            TableError::Weights,
        ),
        (
            "\"thinking\": \"none\"",
            "\"thinking\": \"sometimes\"",
            TableError::Text,
        ),
        (
            "\"quant\": \"Q4_K_M\"",
            "\"quant\": \"Q4\\u0007\"",
            TableError::Text,
        ),
    ] {
        assert_eq!(edited(from, to).unwrap_err(), want, "{from} -> {to}");
    }
    // A row without speed timings, and a table with no rows at all (which then measures nothing).
    assert_eq!(
        Table::parse(br#"{"schema":1,"revision":"r","measured":"","policy":null,"models":[]}"#)
            .unwrap_err(),
        TableError::NotJson
    );
}

#[test]
fn an_error_code_is_a_fixed_word() {
    for e in [
        TableError::TooLarge,
        TableError::NotJson,
        TableError::Schema,
        TableError::Revision,
        TableError::Policy,
        TableError::TooManyModels,
        TableError::ModelId,
        TableError::DuplicateId,
        TableError::Match,
        TableError::Suites,
        TableError::Speed,
        TableError::Context,
        TableError::Weights,
        TableError::Text,
    ] {
        assert!(e
            .code()
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'-'));
    }
}
