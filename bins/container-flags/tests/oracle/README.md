The oracle `flags.sh` is a verbatim copy of noevia `deploy/tools/flags.sh` at noevia 40976956 (main, 2026-11-17;
last changed there in f197db2e), sha256 997244bdf24ce8e6a682d407b81477ddcc9c4beaf095633ede5bc08fc7a1c77f.
`tests/differential.rs` runs it with bash + jq beside the crate (FLAGS_ORACLE_REQUIRED=1 makes a missing tool a
failure). Re-copy it and re-run the differential whenever the script changes.
