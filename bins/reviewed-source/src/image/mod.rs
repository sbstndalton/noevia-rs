//! Native replacements for the Node one-liners still in noevia-core's code-sandbox image recipe and its
//! sandbox selector, used by the `code-sandbox-image-check` binary. Nothing selects them yet.
//!
//! - [`archive`]: the recipe's two Node-fetched source stages (archive pin, then bounded extraction);
//! - [`capabilities`]: the recipe's check of `code-verify-native --capabilities` output;
//! - [`wasm`]: the selector's bridge preflight (`sandbox-bridge-wasm.cjs` `ensure()`).

pub mod archive;
pub mod capabilities;
pub mod json;
pub mod wasm;
