//! Rust ports of noevia's release and CI check scripts (pool 9, tooling), one module per script, each with the
//! script's own answers (texts, exit codes) and its shell test as the oracle (`tests/`). Nothing calls this crate
//! yet: CI and the release kit keep running the scripts until a workflow is switched over.
//!
//! - [`services_pins`]: `deploy/tools/check-services-rs-pins.sh`, the lock against the sidecar Dockerfiles' Rust pins;
//! - [`egress_ref`]: `deploy/tools/check-egress-ref.sh`, whether a release must rebuild the egress image;
//! - [`egress_profile`]: `deploy/tools/check-egress-native-profile.py`, the rendered Compose native-egress profile;
//! - [`mains`]: the pure half of `deploy/tools/check-mains-assemble.sh` (the lock it writes, the Services
//!   Dockerfile pin rewrite and its notice);
//! - [`text`]: the shell text rules they share (sed's lines, `$(…)`, `val KEY FILE`).
#![forbid(unsafe_code)]

pub mod egress_profile;
pub mod egress_ref;
pub mod mains;
pub mod services_pins;
pub mod text;
