//! The budget watch and calibration worker pairings (council p25) on assembled trees, and against the shell
//! they port: the script's block from `bw_core_owner=""; bw_rs_owner=""` to the auto-tune settings comment, with
//! its own `move_capability` and the two lines that set `cc_rs_owner` / `cr_rs_owner`, run by bash over
//! generated trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH` or bash the comparison is skipped (a failure under
//! `WORKER_PAIRINGS_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use release_assemble::order;
use release_assemble::worker_pairings::{
    budget_watch_pairing, calibration_worker_pairing, BUDGET_WATCH, CALIBRATION_WORKER,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

const LIB: &str = "rs/bins/noevia-server/src/lib.rs";
const SUP: &str = "noevia/build/web-supervisor.sh";

fn features(items: &[&str]) -> String {
    let body: String = items.iter().map(|l| format!("    \"{l}\",\n")).collect();
    format!("pub const FEATURES: &[&str] = &[\n{body}];\n")
}

fn js(file: &str, name: &str, value: &str) -> (String, String) {
    (
        file.to_string(),
        format!("'use strict';\nconst {name} = '{value}';\nmodule.exports = {{ {name} }};\n"),
    )
}

#[test]
fn the_budget_watch_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(budget_watch_pairing(t), Ok(()));
    let (f, src) = js("core/server/rust-budget-watch.cjs", "BUDGET_WATCH_OWNER", "noevia-budget-watch-rust/2");
    put(t, &f, &src);
    put(t, LIB, &features(&["rust-budget-watch"]));
    assert_eq!(
        budget_watch_pairing(t),
        Err(format!("{BUDGET_WATCH}: Core and Rust must move the watchdog together"))
    );
    // Both v1 and v2 listed: the later (v2) wins, as the script's assignments do.
    put(t, LIB, &features(&["rust-budget-watch", "rust-budget-watch-v2"]));
    assert_eq!(
        budget_watch_pairing(t),
        Err(format!("{BUDGET_WATCH}: web supervisor lacks a prelaunch capability comparison"))
    );
    put(t, SUP, "want=BUDGET_WATCH_OWNER\nhave=rust-budget-watch-v2\n");
    assert_eq!(budget_watch_pairing(t), Ok(()));
}

#[test]
fn the_calibration_worker_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(calibration_worker_pairing(t), Ok(()));
    let (f, src) = js("core/server/rust-calibration-routes.cjs", "CALIBRATION_WORKER_OWNER", "noevia-calibration-worker-rust/2");
    put(t, &f, &src);
    assert_eq!(
        calibration_worker_pairing(t),
        Err(format!("{CALIBRATION_WORKER}: Core (generation 2) and Rust (generation none) must move the calibration job together, at one generation"))
    );
    put(t, LIB, &features(&["rust-calibration-worker-v2"]));
    assert_eq!(
        calibration_worker_pairing(t),
        Err(format!("{CALIBRATION_WORKER}: the native worker needs the native start/read and cancellation routes"))
    );
    put(t, LIB, &features(&["rust-calibration-worker-v2", "rust-calibration-routes", "rust-calibration-cancel"]));
    assert_eq!(
        calibration_worker_pairing(t),
        Err(format!("{CALIBRATION_WORKER}: web supervisor lacks a prelaunch capability comparison"))
    );
    put(t, SUP, "noevia-calibration-worker-rust/2 rust-calibration-worker-v2\n");
    assert_eq!(calibration_worker_pairing(t), Ok(()));
    // Generation 1 on both sides is refused outright.
    let (f, src) = js("core/server/rust-calibration-routes.cjs", "CALIBRATION_WORKER_OWNER", "noevia-calibration-worker-rust/1");
    put(t, &f, &src);
    put(t, LIB, &features(&["rust-calibration-worker", "rust-calibration-routes", "rust-calibration-cancel"]));
    assert!(calibration_worker_pairing(t).is_err_and(|m| m.contains("generation 1 sends calibration loads")));
}

#[test]
fn the_steps_sit_after_mcp_discovery() {
    let names: Vec<&str> = order::ORDER.iter().map(|s| s.name).collect();
    let at = |n: &str| names.iter().position(|s| *s == n).expect("step");
    assert_eq!(at("mcp-discovery") + 1, at("budget-watch"));
    assert_eq!(at("budget-watch") + 1, at("calibration-worker"));
    assert_eq!(at("calibration-worker") + 1, at("autotune-settings"));
}

fn required() -> bool {
    ["WORKER_PAIRINGS_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

fn skip(what: &str) {
    assert!(!required(), "{what} (required by the environment)");
    common::skip(what);
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn the_worker_pairings_match_the_shell() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("worker pairings oracle: ASSEMBLE_RELEASE_SH not set");
    };
    if !Command::new("bash").arg("-c").arg("true").status().is_ok_and(|s| s.success()) {
        return skip("worker pairings oracle: bash missing");
    }
    let script = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    let start = script.find("\nbw_core_owner=\"\"; bw_rs_owner=\"\"\n").expect("budget watch block") + 1;
    let len = script[start..].find("# #2287: auto-tune settings policy").expect("block end");
    let blk = &script[start..start + len];
    let owner_line = |feature: &str| {
        script
            .lines()
            .find(|l| l.starts_with("if move_capability ") && l.contains(&format!("FEATURES {feature} features; then")))
            .unwrap_or_else(|| panic!("{feature} line"))
            .to_string()
    };
    let mc_at = script.find("\nmove_capability() {").expect("move_capability") + 1;
    let mc_len = script[mc_at..].find("\n}\n").expect("end") + 3;
    let dir = tempfile::tempdir().expect("tempdir");
    let prims = dir.path().join("prims.sh");
    fs::write(&prims, &script[mc_at..mc_at + mc_len]).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\ncc_rs_owner=\"\"; cr_rs_owner=\"\"\n{}\n{}\n{blk}echo PASS\n",
        owner_line("rust-calibration-cancel"),
        owner_line("rust-calibration-routes")
    );
    let bw = ["", "noevia-budget-watch-rust/1", "noevia-budget-watch-rust/2", "noevia-budget-watch-rust/3", "noevia-budget-watch-rust/4"];
    let cw = ["", "noevia-calibration-worker-rust/1", "noevia-calibration-worker-rust/2"];
    let caps = [
        "rust-budget-watch",
        "rust-budget-watch-v2",
        "rust-budget-watch-v3",
        "rust-calibration-worker",
        "rust-calibration-worker-v2",
        "rust-calibration-routes",
        "rust-calibration-cancel",
    ];
    let sups = [
        "",
        "BUDGET_WATCH_OWNER rust-budget-watch\n",
        "noevia-calibration-worker-rust/2 rust-calibration-worker-v2\n",
        "BUDGET_WATCH_OWNER rust-budget-watch-v3 noevia-calibration-worker-rust/2 rust-calibration-worker-v2\n",
    ];
    let mut rng = Rng(0x9b05_688c_2b3e_6c1f);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..400 {
        let root = dir.path().join(format!("w{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        let bi = rng.below(bw.len());
        if bi > 0 {
            let (f, s) = js("core/server/rust-budget-watch.cjs", "BUDGET_WATCH_OWNER", bw[bi]);
            put(&root, &f, &s);
        }
        let ci = rng.below(cw.len());
        if ci > 0 {
            let (f, s) = js("core/server/rust-calibration-routes.cjs", "CALIBRATION_WORKER_OWNER", cw[ci]);
            put(&root, &f, &s);
        }
        // The front mostly matches Core's generation, sometimes not.
        let mut picked: Vec<&str> = Vec::new();
        let bfront = if rng.below(4) == 0 { rng.below(4) } else { bi.min(3) };
        if bfront > 0 {
            picked.push(caps[bfront - 1]);
        }
        if rng.below(6) == 0 {
            picked.push(caps[rng.below(3)]);
        }
        let cfront = if rng.below(4) == 0 { rng.below(3) } else { ci };
        if cfront > 0 {
            picked.push(caps[2 + cfront]);
        }
        for extra in [caps[5], caps[6]] {
            if rng.below(4) != 0 {
                picked.push(extra);
            }
        }
        put(&root, LIB, &features(&picked));
        let s = if rng.below(2) == 0 { sups[3] } else { sups[rng.below(sups.len())] };
        if !s.is_empty() {
            put(&root, SUP, s);
        }
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims)
            .arg(&root)
            .output()
            .expect("bash runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else {
            stderr.lines().last().unwrap_or_default().to_string()
        };
        let rust = match budget_watch_pairing(&root).and_then(|()| calibration_worker_pairing(&root)) {
            Ok(()) => "PASS".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS worker_pairings {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 5, "verdicts reached: {seen:?}");
}
