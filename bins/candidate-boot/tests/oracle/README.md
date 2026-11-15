`candidate-boot.sh` is a verbatim copy of noevia `deploy/tools/candidate-boot.sh` at noevia ad9329a6 (main,
2026-11-15). `tests/differential.rs` runs it with bash beside the crate. Re-copy it (and re-run the differential)
whenever the script changes; a change on one side only is a parity break.
