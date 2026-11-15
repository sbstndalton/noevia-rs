//! Port of noevia `deploy/preflight/check.php` (the writable boot-storage, model-loader boundary and
//! native egress profile preflight that `up.sh` pipes the resolved Compose JSON through). Unused: the
//! released `up.sh` still runs the PHP file; this binary is for a later switch-over.

pub mod json;
pub mod php;
