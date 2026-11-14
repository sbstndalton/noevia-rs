//! Native replacements for the Node one-liners still in noevia-core's code-sandbox image recipe and its
//! sandbox selector, used by the `code-sandbox-image-check` binary. Nothing selects them yet.
//!
//! - [`capabilities`]: the recipe's check of `code-verify-native --capabilities` output.

pub mod capabilities;
pub mod json;
