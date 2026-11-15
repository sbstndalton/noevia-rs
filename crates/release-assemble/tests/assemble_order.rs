//! The ordered pairings driver (`order::ORDER`, noevia#2836 item 2) against the script: each step's anchor
//! at a later line than the one before, each step's labels between its anchor and the next step's, every
//! pairing label of the script either answered by a step or listed in `NOT_PORTED`, and no stale entry.
//! Checked on the recorded extract (tests/fixtures/assemble-order, noevia main df816a8a) always, and on the
//! real script when `ASSEMBLE_RELEASE_SH` names it (skipped otherwise, failed under
//! `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`). Then the driver itself on trees: a refusal is labelled by the
//! step it stopped at, the earlier of two refusals wins, and the verdicts are handed forward.
#![cfg(unix)]

mod common;

use release_assemble::order::{self, NOT_PORTED, ORDER};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const EXTRACT: &str = include_str!("fixtures/assemble-order/script-pairings.v1.txt");

/// The fixture's rule over the script: for each line, the anchors `@close-out` (first
/// `get_only_pair rust-health.cjs` line) and `@mcp-discovery-deferred` (first `md_rs_deferred` check), then
/// each `die "` on the line: the label is the text up to the first quote, colon or dollar, trailing spaces
/// dropped; kept when it says `pairing` and was not seen before. Lines count from 1.
fn extract(script: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let (mut close_out, mut deferred) = (false, false);
    for (i, line) in script.split('\n').enumerate() {
        let n = i.saturating_add(1);
        if !close_out && line.contains("get_only_pair rust-health.cjs") {
            close_out = true;
            out.push((n, "@close-out".to_string()));
        }
        if !deferred && line.contains("[ \"$md_rs_deferred\" != invalid ]") {
            deferred = true;
            out.push((n, "@mcp-discovery-deferred".to_string()));
        }
        let mut rest = line;
        while let Some(at) = rest.find("die \"") {
            let after = rest.get(at.saturating_add(5)..).unwrap_or("");
            let end = after.find(['"', ':', '$']).unwrap_or(after.len());
            let label = after.get(..end).unwrap_or("").trim_end_matches(' ');
            if label.contains("pairing") && seen.insert(label.to_string()) {
                out.push((n, label.to_string()));
            }
            rest = after.get(end..).unwrap_or("");
        }
    }
    out
}

fn parse_fixture() -> Vec<(usize, String)> {
    EXTRACT
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .filter_map(|l| {
            let (n, label) = l.split_once('\t')?;
            Some((n.parse().ok()?, label.to_string()))
        })
        .collect()
}

/// The checks; returns the problems found (empty = the table agrees with this script).
fn check(found: &[(usize, String)]) -> Vec<String> {
    let mut bad = Vec::new();
    let line: BTreeMap<&str, usize> = found.iter().map(|(n, l)| (l.as_str(), *n)).collect();
    // Anchors strictly increasing along ORDER; each step's labels in [anchor, next anchor).
    let mut anchors = Vec::new();
    for s in ORDER {
        match line.get(s.anchor) {
            Some(n) => anchors.push((s, *n)),
            None => bad.push(format!("{}: anchor {:?} not in the script", s.name, s.anchor)),
        }
    }
    for (k, (s, n)) in anchors.iter().enumerate() {
        let next = anchors.get(k.saturating_add(1)).map_or(usize::MAX, |(_, m)| *m);
        if next <= *n {
            bad.push(format!("{} (line {n}) does not run before the next step (line {next})", s.name));
        }
        for l in s.labels {
            match line.get(l) {
                Some(m) if *m >= *n && *m < next => {}
                Some(m) => bad.push(format!("{}: label {l:?} at line {m}, outside [{n}, {next})", s.name)),
                None => bad.push(format!("{}: label {l:?} not in the script", s.name)),
            }
        }
    }
    // Every label of the script is answered or listed; nothing listed is stale.
    for (n, l) in found {
        if l.starts_with('@') {
            continue;
        }
        let ported = ORDER.iter().any(|s| s.labels.contains(&l.as_str()));
        let listed = NOT_PORTED.contains(&l.as_str());
        if ported == listed {
            bad.push(format!("line {n}: {l:?} is {}", if ported { "both ported and listed" } else { "neither ported nor listed in NOT_PORTED" }));
        }
    }
    for l in NOT_PORTED {
        if !line.contains_key(l) {
            bad.push(format!("NOT_PORTED {l:?} is not in the script (stale)"));
        }
    }
    bad
}

#[test]
fn extract_rule_reads_die_labels_and_anchors() {
    let script = "a\n  [ \"$x\" ] || die \"feature ownership pairing: Core and Rust\"\nb || die \"other: x\"\n\
                  c && die \"feature ownership pairing: again\"\nd || die \"$label ownership pairing: y\"\n\
                  get_only_pair rust-health.cjs rust-health \"health check\" /api/health\n\
                  e || die \"x pairing\" || die \"y pairing $z\"\n[ \"$md_rs_deferred\" != invalid ] || die \"MCP discovery ownership pairing: late\"\n";
    let got = extract(script);
    let want: Vec<(usize, String)> = [
        (2, "feature ownership pairing"),
        (6, "@close-out"),
        (7, "x pairing"),
        (7, "y pairing"),
        (8, "@mcp-discovery-deferred"),
        (8, "MCP discovery ownership pairing"),
    ]
    .iter()
    .map(|(n, l)| (*n, (*l).to_string()))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn order_matches_the_recorded_script() {
    let found = parse_fixture();
    assert!(found.len() > 90, "fixture has {} entries", found.len());
    let bad = check(&found);
    assert!(bad.is_empty(), "ORDER disagrees with the recorded script:\n{}", bad.join("\n"));
    let ported = found.iter().filter(|(_, l)| ORDER.iter().any(|s| s.labels.contains(&l.as_str()))).count();
    println!("COUNTS assemble_order: steps {}, script labels {}, ported {ported}, not ported {}", ORDER.len(), found.len(), NOT_PORTED.len());
}

#[test]
fn order_matches_the_real_script() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        common::skip("order_matches_the_real_script: ASSEMBLE_RELEASE_SH not set");
        return;
    };
    let Ok(script) = fs::read_to_string(&path) else {
        common::skip("order_matches_the_real_script: ASSEMBLE_RELEASE_SH unreadable");
        return;
    };
    let found = extract(&script);
    let bad = check(&found);
    assert!(bad.is_empty(), "ORDER disagrees with {path}:\n{}", bad.join("\n"));
    let labels = |v: &[(usize, String)]| v.iter().map(|(_, l)| l.clone()).collect::<Vec<_>>();
    assert_eq!(
        labels(&found),
        labels(&parse_fixture()),
        "the script's pairing labels moved: re-record tests/fixtures/assemble-order (see its first line)"
    );
}

/// Each step's labels are refusal texts of the crate (so a label that no pairing gives cannot be listed).
#[test]
fn every_step_label_is_a_refusal_of_the_crate() {
    let src = [
        include_str!("../src/guard.rs"),
        include_str!("../src/bridged.rs"),
        include_str!("../src/facts.rs"),
        include_str!("../src/features_reader.rs"),
        include_str!("../src/marker_pairings.rs"),
        include_str!("../src/model_pairings.rs"),
        include_str!("../src/route_pairings.rs"),
        // council p22's four steps (missing from this list until p23) and p23's two.
        include_str!("../src/account_pairings.rs"),
        include_str!("../src/capability_pairings.rs"),
        include_str!("../src/web_address_pairings.rs"),
        // council p25's eight.
        include_str!("../src/source_pairings.rs"),
        include_str!("../src/downloads_pairing.rs"),
        include_str!("../src/chat_move_pairing.rs"),
        include_str!("../src/autotune_pairing.rs"),
        include_str!("../src/worker_pairings.rs"),
        include_str!("../src/chat_turn_pairing.rs"),
        // council p26's two.
        include_str!("../src/executor_pairings.rs"),
    ]
    .concat();
    for s in ORDER {
        for l in s.labels {
            assert!(src.contains(l), "{}: {l:?} is not in the crate's sources", s.name);
        }
    }
}

fn write(path: &Path, data: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).ok();
    }
    assert!(fs::write(path, data).is_ok());
}

/// The step names `run_with` reached and its answer.
fn traced(tree: &Path) -> (Vec<String>, Result<order::Verdicts, String>) {
    let mut steps = Vec::new();
    let r = order::run_with(tree, |n| steps.push(n.to_string()));
    (steps, r)
}

/// A refusal starts with a label of the step it stopped at (the deferred discovery refusal with the
/// discovery label); a pass ran every step.
fn labelled(steps: &[String], r: &Result<order::Verdicts, String>) -> bool {
    match r {
        Ok(_) => steps.len() == ORDER.len(),
        Err(msg) => {
            let Some(last) = steps.last().and_then(|n| order::by_name(n)) else {
                return false;
            };
            if last.name == "mcp-discovery-deferred" {
                return msg.starts_with("MCP discovery ownership pairing");
            }
            // close-out's first three refusals are built from "$label" in get_only_pair (not in its labels).
            let built: &[&str] = if last.name == "close-out" { CLOSE_OUT_BUILT } else { &[] };
            last.labels.iter().chain(built).any(|l| msg.starts_with(l))
        }
    }
}

/// The labels get_only_pair builds for the close-out step (script lines 2803-2805).
const CLOSE_OUT_BUILT: &[&str] = &[
    "health check ownership pairing",
    "auto-roles read ownership pairing",
    "workspace list ownership pairing",
];

#[test]
fn an_empty_tree_is_answered_by_the_step_it_stops_at() {
    let Ok(d) = tempfile::tempdir() else { return };
    let (steps, r) = traced(d.path());
    assert!(labelled(&steps, &r), "steps {steps:?}, answer {r:?}");
    println!("COUNTS assemble_order empty tree: {} of {} steps, {}", steps.len(), ORDER.len(), if r.is_ok() { "pass" } else { "refused" });
}

#[test]
fn the_first_step_refuses_first() {
    // Core reads features natively but the front does not declare it: the feature pair refuses, and no
    // later step runs, whatever else is wrong in the tree.
    let Ok(d) = tempfile::tempdir() else { return };
    write(&d.path().join("core/server/index.cjs"), "const f = x.createReadOnlyFeatures({});\nrequire('./rust-chat-mirror.cjs');\n");
    write(&d.path().join("core/server/rust-chat-mirror.cjs"), "module.exports = {};\n");
    let (steps, r) = traced(d.path());
    assert_eq!(steps, vec!["feature".to_string()]);
    let msg = r.err().unwrap_or_default();
    assert!(msg.starts_with("feature ownership pairing: Core and Rust must move together"), "{msg}");
}

#[test]
fn single_pairings_agree_with_the_driver_on_where_it_stops() {
    // For each prefix the driver passed, the same pairing run alone (CLI semantics, `pairing NAME TREE`)
    // passes too where it takes no verdict; the step it stopped at refuses alone with the same text.
    let Ok(d) = tempfile::tempdir() else { return };
    write(&d.path().join("core/server/index.cjs"), "require('./rust-chat-mirror.cjs');\n");
    write(&d.path().join("core/server/rust-chat-mirror.cjs"), "module.exports = {};\n");
    let (steps, r) = traced(d.path());
    assert!(labelled(&steps, &r), "steps {steps:?}, answer {r:?}");
    if let Err(msg) = &r {
        let last = steps.last().cloned().unwrap_or_default();
        let alone = bin(&["pairing", &last, &d.path().to_string_lossy()]);
        if last != "mcp-discovery-deferred" && !VERDICT_TAKERS.contains(&last.as_str()) {
            assert_eq!(alone.status.code(), Some(1), "{last} alone");
            assert_eq!(text(&alone.stderr), format!("assemble-release: {msg}\n"));
        }
    }
}

/// Steps whose single CLI run takes a verdict the driver computes (so alone they may answer differently).
const VERDICT_TAKERS: &[&str] = &["project-storage", "project-files", "conversation-import", "toolbox-picker", "close-out", "mcp-views"];

fn bin(args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_release-assemble")).args(args).output();
    out.unwrap_or_else(|e| unreachable(&e.to_string()))
}

#[allow(clippy::panic)]
fn unreachable(e: &str) -> Output {
    panic!("binary did not run: {e}")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn cli_pairings_usage_trace_and_refusal() {
    let Ok(d) = tempfile::tempdir() else { return };
    let t = d.path().to_string_lossy().into_owned();
    assert_eq!(bin(&["pairings"]).status.code(), Some(2));
    assert_eq!(bin(&["pairings", &t, "--bogus"]).status.code(), Some(2));
    assert_eq!(bin(&["pairings", &t, "--trace", "x"]).status.code(), Some(2));
    write(&d.path().join("core/server/index.cjs"), "const f = x.createReadOnlyFeatures({});\n");
    let out = bin(&["pairings", &t, "--trace"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.starts_with("pairing feature\nassemble-release: feature ownership pairing: Core and Rust must move together"), "{err}");
    assert!(out.stdout.is_empty());
    let quiet = bin(&["pairings", &t]);
    assert!(text(&quiet.stderr).starts_with("assemble-release: feature ownership pairing"));
}

#[test]
fn cli_pairings_prints_the_verdicts_on_a_pass() {
    // Whatever the empty tree answers, a pass prints the five verdict lines and nothing else.
    let Ok(d) = tempfile::tempdir() else { return };
    let t = d.path().to_string_lossy().into_owned();
    let out = bin(&["pairings", &t]);
    match out.status.code() {
        Some(0) => {
            let lines: Vec<String> = text(&out.stdout).lines().map(|l| l.split('=').next().unwrap_or("").to_string()).collect();
            assert_eq!(lines, ["project_lifecycle_rs_owner", "project_storage_rs_owner", "md_rs_owner", "auto_roles_write_owner", "chat_mirror_paired"]);
            assert!(text(&out.stdout).lines().all(|l| l.ends_with("=rust") || l.ends_with('=')));
        }
        Some(1) => assert!(text(&out.stderr).starts_with("assemble-release: ")),
        other => assert_eq!(other, Some(0), "{}", text(&out.stderr)),
    }
}

#[test]
fn through_stops_after_the_named_step() {
    let Ok(d) = tempfile::tempdir() else { return };
    // An empty tree: Core and the front both lack the feature marker, so the feature pair passes (old/old).
    let mut steps = Vec::new();
    let r = order::run_through_with(d.path(), Some("feature"), |n| steps.push(n.to_string()));
    assert_eq!(steps, vec!["feature".to_string()]);
    assert_eq!(r, Ok(order::Verdicts::default()));
    // An unknown step is refused before anything runs.
    let mut none = Vec::new();
    let r = order::run_through_with(d.path(), Some("no-such-step"), |n| none.push(n.to_string()));
    assert!(none.is_empty());
    assert_eq!(r, Err("ordered pairings: no step named no-such-step".to_string()));
    // A refusal before the named step is still the answer.
    write(&d.path().join("core/server/index.cjs"), "const f = x.createReadOnlyFeatures({});\n");
    let r = order::run_through_with(d.path(), Some("media"), |_| {});
    assert!(r.err().unwrap_or_default().starts_with("feature ownership pairing"));
}

#[test]
fn cli_pairings_through() {
    let Ok(d) = tempfile::tempdir() else { return };
    let t = d.path().to_string_lossy().into_owned();
    assert_eq!(bin(&["pairings", &t, "--through"]).status.code(), Some(2));
    assert_eq!(bin(&["pairings", &t, "--through", "no-such-step"]).status.code(), Some(2));
    assert_eq!(bin(&["pairings", &t, "--through", "feature", "--through", "feature"]).status.code(), Some(2));
    assert_eq!(bin(&["pairings", &t, "--trace", "--trace"]).status.code(), Some(2));
    let out = bin(&["pairings", &t, "--through", "feature", "--trace"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "pairing feature\n");
    assert_eq!(
        text(&out.stdout),
        "project_lifecycle_rs_owner=\nproject_storage_rs_owner=\nmd_rs_owner=\nauto_roles_write_owner=\nchat_mirror_paired=\n"
    );
}
