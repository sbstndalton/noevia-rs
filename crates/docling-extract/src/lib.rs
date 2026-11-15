//! Document extraction policy of the Docling service, in Rust (port of noevia-services
//! docling/extract.py `extract()` and `_figures()`). Work in progress; unused by any binary.
#![forbid(unsafe_code)]

/// Most characters of one page's text.
pub const PAGE_TEXT_CAP: usize = 200_000;
/// Most characters of all pages' text together.
pub const TOTAL_TEXT_CAP: usize = 2_000_000;
/// Pages converted when no range is asked for.
pub const PAGE_CAP: i64 = 300;
