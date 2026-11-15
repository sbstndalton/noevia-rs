The oracle `flags.sh` is a verbatim copy of noevia `deploy/tools/flags.sh` at noevia 843fbaab (main, 2026-11-15).
`tests/differential.rs` runs it with bash + jq beside the crate (FLAGS_ORACLE_REQUIRED=1 makes a missing tool a
failure). Re-copy it and re-run the differential whenever the script changes.
