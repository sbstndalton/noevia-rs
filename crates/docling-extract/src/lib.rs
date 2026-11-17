//! The Docling service's extraction policy in Rust: a port of noevia-services docling/extract.py
//! `extract()`, `_figures()`, `_clean_native()`, `_visible()`, `_env_int()` and the non-engine half of
//! `_convert()` (page range and admission limits). Port of the behaviour, checked against the Python
//! module itself (`tests/python_oracle.rs` drives `extract.extract` with the same fake engine).
//!
//! Everything that needs the document engine stays behind [`Engine`]: converting, flattening the
//! converted document into per-page pieces, the PDF text layer, the pictures and PNG encoding. That is
//! exactly the set extract.py itself injects (`convert`, `pages_from`, `native_text`, `pictures_from`,
//! `encode_png`), so a later worker can hand the engine's raw results to this crate and keep only the
//! engine in Python. crates/docling-service uses it only with NOEVIA_DOCLING_POLICY=rust (off by
//! default); production runs extract.py in the worker.
//!
//! Output contract (the page list core's documents reader builds):
//! `{"number", "text", "status", "method", "truncated", "reason"?, "ocr"?}` per page, then `total`,
//! `truncatedPages` and, when figures were asked for, `figures`. Field order follows extract.py's
//! dictionaries, so the JSON text is the same too.
#![forbid(unsafe_code)]

pub mod pystr;
pub mod raw;
pub mod worker;

use base64::Engine as _;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Most characters of one page's text.
pub const PAGE_TEXT_CAP: usize = 200_000;
/// Most characters of all pages' text together.
pub const TOTAL_TEXT_CAP: usize = 2_000_000;
/// Pages converted when no range is asked for (`page_range=(1, PAGE_CAP)`).
pub const PAGE_CAP: i64 = 300;
/// The engine's own admission limit on the input file (defence in depth behind the server's 25 MiB).
pub const FILE_SIZE_CAP: i64 = 25 * 1024 * 1024;
/// Page admission limit for inputs that are not PDFs (sheets, slides and frames count as pages there).
pub const NON_PDF_MAX_PAGES: i64 = 1000;
/// File limit of a page-range conversion (#1864); `DOCLING_RANGED_MAX_BYTES` overrides it.
pub const RANGED_FILE_SIZE_CAP: i64 = 96 * 1024 * 1024;
/// Visible characters of a page's own text layer that forbid the page coming back empty (#700);
/// `DOCLING_NATIVE_FALLBACK_MIN_CHARS` overrides it.
pub const NATIVE_FALLBACK_MIN_CHARS: i64 = 200;
/// "Near-empty": the engine kept less than this share of the text layer.
pub const NATIVE_FALLBACK_RATIO: f64 = 0.10;
/// Suffixes accepted; anything else is refused by name. `.md` is deliberately absent (#1711).
pub const SUPPORTED: [&str; 17] = [
    ".pdf", ".docx", ".pptx", ".xlsx", ".odt", ".odp", ".ods", ".html", ".htm", ".epub", ".csv",
    ".png", ".jpg", ".jpeg", ".tiff", ".tif", ".bmp",
];
/// Most figures per document (#1726).
pub const FIGURE_CAP: usize = 64;
/// Most base64 characters of all figures together.
pub const FIGURE_TOTAL_CAP: usize = 12 * 1024 * 1024;
/// Longer side of a returned figure, in pixels (the engine's PNG encoder applies it).
pub const FIGURE_MAX_SIDE: u32 = 1024;
/// Figures smaller than this on either side are skipped (the engine's PNG encoder applies it).
pub const FIGURE_MIN_SIDE: u32 = 64;
/// The engine's render scale for PDF picture crops when figures are asked for.
pub const FIGURE_IMAGES_SCALE: f64 = 2.0;
/// A PDF page with fewer visible text-layer characters than this, yet with engine text, was read by OCR.
pub const OCR_TEXT_LAYER_MIN: usize = 20;
/// An image input is itself the image: it has no figures to return.
pub const IMAGE_SUFFIXES: [&str; 6] = [".png", ".jpg", ".jpeg", ".tiff", ".tif", ".bmp"];
/// Characters kept of a figure's caption.
pub const CAPTION_CAP: usize = 300;
/// Characters kept of the text read inside a figure.
pub const FIGURE_TEXT_CAP: usize = 4000;

/// The two values extract.py reads from the environment when it is imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub native_fallback_min_chars: i64,
    pub ranged_file_size_cap: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            native_fallback_min_chars: NATIVE_FALLBACK_MIN_CHARS,
            ranged_file_size_cap: RANGED_FILE_SIZE_CAP,
        }
    }
}

impl Settings {
    /// `DOCLING_NATIVE_FALLBACK_MIN_CHARS` and `DOCLING_RANGED_MAX_BYTES` through `lookup`.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            native_fallback_min_chars: env_int(
                lookup("DOCLING_NATIVE_FALLBACK_MIN_CHARS").as_deref(),
                NATIVE_FALLBACK_MIN_CHARS,
            ),
            ranged_file_size_cap: env_int(
                lookup("DOCLING_RANGED_MAX_BYTES").as_deref(),
                RANGED_FILE_SIZE_CAP,
            ),
        }
    }

    /// The process environment (a value that is not UTF-8 is absent, as Python's `int()` refuses it).
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
}

/// extract.py `_env_int`: the value when Python's `int()` reads it and it is positive, else `default`.
pub fn env_int(value: Option<&str>, default: i64) -> i64 {
    match pystr::int(value.unwrap_or("")) {
        Some(parsed) if parsed > 0 => parsed,
        _ => default,
    }
}

/// The suffix extract.py decides by: `"." + name.rsplit(".", 1)[-1].lower()` when the name has a dot.
pub fn suffix_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, tail)) => format!(".{}", pystr::lower(tail)),
        None => String::new(),
    }
}

/// What `_convert` asks the engine for: `page_range`, `max_file_size` and, for inputs that are not
/// PDFs, `max_num_pages`; plus the caller's `figures` and `pages` as extract.py passes them on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertCall {
    pub figures: bool,
    pub pages: Option<(i64, i64)>,
    pub page_range: (i64, i64),
    pub max_file_size: i64,
    pub max_num_pages: Option<i64>,
}

impl ConvertCall {
    /// `_convert`'s limits. The PDF test reads the path (`str(path).lower().endswith(".pdf")`), not the
    /// name; the server's generated input file carries the name's suffix.
    pub fn new(settings: &Settings, path: &str, figures: bool, pages: Option<(i64, i64)>) -> Self {
        Self {
            figures,
            pages,
            page_range: pages.unwrap_or((1, PAGE_CAP)),
            max_file_size: if pages.is_some() {
                settings.ranged_file_size_cap
            } else {
                FILE_SIZE_CAP
            },
            max_num_pages: (!pystr::lower(path).ends_with(".pdf")).then_some(NON_PDF_MAX_PAGES),
        }
    }
}

/// What the engine's conversion hands back: the document and, when the input reports one, its own
/// page count (`Converted(document, page_count)`; `None` for an absent, non-positive or boolean count).
pub struct Converted<D> {
    pub document: D,
    pub page_count: Option<i64>,
}

/// One picture the engine found, in document order: its page (1 when the engine knows none), its image
/// (`None` when the engine kept none), its caption and the text read inside its region.
pub struct Picture<I> {
    pub page: i64,
    pub image: Option<I>,
    pub caption: String,
    pub text: String,
}

/// The document engine: the five calls extract.py injects. Errors are opaque to the policy; which ones
/// fail the whole extraction and which ones are absorbed is the policy's (and extract.py's) choice.
pub trait Engine {
    type Document;
    type Image;
    type Error;
    /// `convert(path, **kwargs)`.
    fn convert(
        &mut self,
        path: &str,
        call: &ConvertCall,
    ) -> Result<Converted<Self::Document>, Self::Error>;
    /// `pages_from(document)`: per-page pieces in reading order (tables as Markdown).
    fn pages_from(
        &mut self,
        document: &Self::Document,
    ) -> Result<BTreeMap<i64, Vec<String>>, Self::Error>;
    /// The numbers of the pages the engine converted (the keys of `document.pages`; empty when it has
    /// none). Duplicates count once, as dictionary keys do.
    fn converted_pages(&mut self, document: &Self::Document) -> Vec<i64>;
    /// `native_text(path, numbers)`: the PDF's own text layer of those pages (absent ones left out).
    fn native_text(
        &mut self,
        path: &str,
        numbers: &[i64],
    ) -> Result<BTreeMap<i64, String>, Self::Error>;
    /// `pictures_from(document)`.
    fn pictures_from(
        &mut self,
        document: &Self::Document,
    ) -> Result<Vec<Picture<Self::Image>>, Self::Error>;
    /// `encode_png(image)`: PNG bytes, `None` (or empty) when the image is too small to return.
    fn encode_png(&mut self, image: &Self::Image) -> Result<Option<Vec<u8>>, Self::Error>;
}

/// Why an extraction failed. The worker answers every one of them with the same `{"error": true}`.
#[derive(Debug, PartialEq, Eq)]
pub enum ExtractError<E> {
    /// The name's suffix is not in [`SUPPORTED`] (`ValueError("unsupported format")`).
    Unsupported,
    /// A page range for anything but a PDF (`ValueError("page ranges are for PDFs only")`).
    RangeNotPdf,
    /// The engine's conversion or page flattening failed.
    Engine(E),
}

impl<E> ExtractError<E> {
    /// extract.py's message for its own refusals; `None` for an engine failure.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            Self::Unsupported => Some("unsupported format"),
            Self::RangeNotPdf => Some("page ranges are for PDFs only"),
            Self::Engine(_) => None,
        }
    }
}

/// A page's status: `native | blank | truncated | degraded` (never ocr/unreadable/failed: the engine
/// runs OCR inline and cannot tell an unreadable page from an empty one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Native,
    Blank,
    Truncated,
    Degraded,
}

/// Where a page's text came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Docling,
    Pdfium,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Page {
    pub number: i64,
    pub text: String,
    pub status: Status,
    pub method: Method,
    pub truncated: bool,
    /// `native-fallback` on a degraded page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Present on every page when figures were asked for: the page was read by OCR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Figure {
    pub page: i64,
    /// Position among all the engine's pictures (skipped ones included).
    pub index: usize,
    pub mime: &'static str,
    pub data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Extracted {
    pub pages: Vec<Page>,
    pub total: i64,
    #[serde(rename = "truncatedPages")]
    pub truncated_pages: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub figures: Option<Vec<Figure>>,
}

/// Python's `range(first, end + 1)` as a vector (empty when `end < first`).
fn page_numbers(first: i64, end: i64) -> Vec<i64> {
    if end < first {
        return Vec::new();
    }
    (first..=end).collect()
}

/// extract.py `extract(path, name, figures=..., pages=...)`.
pub fn extract<G: Engine>(
    engine: &mut G,
    settings: &Settings,
    path: &str,
    name: &str,
    figures: bool,
    pages: Option<(i64, i64)>,
) -> Result<Extracted, ExtractError<G::Error>> {
    let suffix = suffix_of(name);
    if !SUPPORTED.contains(&suffix.as_str()) {
        return Err(ExtractError::Unsupported);
    }
    if pages.is_some() && suffix != ".pdf" {
        return Err(ExtractError::RangeNotPdf);
    }

    let call = ConvertCall::new(settings, path, figures, pages);
    let converted = engine.convert(path, &call).map_err(ExtractError::Engine)?;
    let document = converted.document;
    let grouped = engine.pages_from(&document).map_err(ExtractError::Engine)?;
    // The input's own page count first: the converted pages stop at the range (PAGE_CAP by default).
    let declared = match converted.page_count {
        Some(count) if count > 0 => count,
        _ => {
            let converted_pages = engine.converted_pages(&document);
            if pages.is_some() {
                // A range's converted pages are numbered absolutely (#1864): the highest is the most known.
                converted_pages.iter().copied().max().unwrap_or(0)
            } else {
                let distinct: BTreeSet<i64> = converted_pages.into_iter().collect();
                i64::try_from(distinct.len()).unwrap_or(i64::MAX)
            }
        }
    };
    // Python's `declared or (max(grouped) if grouped else 1)`: zero is the only falsy count.
    let total = if declared != 0 {
        declared
    } else {
        grouped.keys().next_back().copied().unwrap_or(1)
    };

    let (first, last) = pages.unwrap_or((1, PAGE_CAP));
    let numbers = page_numbers(first, total.min(last));
    let docling_text: BTreeMap<i64, String> = numbers
        .iter()
        .map(|&n| {
            (
                n,
                grouped
                    .get(&n)
                    .map(|pieces| pieces.join("\n\n"))
                    .unwrap_or_default(),
            )
        })
        .collect();
    let docling_visible = |n: i64| docling_text.get(&n).map_or(0, |text| pystr::visible(text));

    // Native-text fallback (#700), PDFs only: a page the engine left (near-)empty whose text layer has
    // real text gets that text instead, marked degraded. The safety net never fails a conversion.
    let mut fallback: BTreeMap<i64, String> = BTreeMap::new();
    if suffix == ".pdf" {
        let min = settings.native_fallback_min_chars;
        let below_min = |count: usize| i64::try_from(count).is_ok_and(|count| count < min);
        let candidates: Vec<i64> = numbers
            .iter()
            .copied()
            .filter(|&n| below_min(docling_visible(n)))
            .collect();
        if !candidates.is_empty() {
            let native = engine.native_text(path, &candidates).unwrap_or_default();
            for (n, raw) in native {
                let text = clean_native(&raw);
                let seen = pystr::visible(&text);
                if docling_text.contains_key(&n)
                    && !below_min(seen)
                    && (docling_visible(n) as f64) < (seen as f64) * NATIVE_FALLBACK_RATIO
                {
                    fallback.insert(n, text);
                }
            }
        }
    }

    let mut results = Vec::with_capacity(numbers.len());
    let mut remaining = TOTAL_TEXT_CAP;
    for &number in &numbers {
        let full = fallback
            .get(&number)
            .or_else(|| docling_text.get(&number))
            .map_or("", String::as_str);
        let budget = PAGE_TEXT_CAP.min(remaining);
        let truncated = pystr::len(full) > budget;
        let text = pystr::head(full, budget).to_owned();
        remaining = remaining.saturating_sub(pystr::len(&text));
        let degraded = fallback.contains_key(&number);
        let status = if degraded {
            // The words are right, but their order is the text layer's, not the engine's layout.
            Status::Degraded
        } else if truncated {
            Status::Truncated
        } else if !pystr::strip(&text).is_empty() {
            Status::Native
        } else {
            // "No text recovered", not "no content present": a handwritten scan arrives the same way.
            Status::Blank
        };
        results.push(Page {
            number,
            text,
            status,
            method: if degraded {
                Method::Pdfium
            } else {
                Method::Docling
            },
            truncated,
            reason: degraded.then_some("native-fallback"),
            ocr: None,
        });
    }
    let figures = if figures {
        Some(figures_of(
            engine,
            path,
            &suffix,
            &document,
            &mut results,
            &docling_text,
            &fallback,
        ))
    } else {
        None
    };
    Ok(Extracted {
        pages: results,
        total,
        truncated_pages: total > last,
        figures,
    })
}

/// extract.py `_figures`: mark the pages read by OCR, then return the figures of every other page.
fn figures_of<G: Engine>(
    engine: &mut G,
    path: &str,
    suffix: &str,
    document: &G::Document,
    results: &mut [Page],
    docling_text: &BTreeMap<i64, String>,
    fallback: &BTreeMap<i64, String>,
) -> Vec<Figure> {
    let image_input = IMAGE_SUFFIXES.contains(&suffix);
    let mut scanned: BTreeSet<i64> = BTreeSet::new();
    if image_input {
        scanned.extend(
            results
                .iter()
                .filter(|p| !pystr::strip(&p.text).is_empty())
                .map(|p| p.number),
        );
    } else if suffix == ".pdf" {
        let all: Vec<i64> = results.iter().map(|p| p.number).collect();
        let layer = engine.native_text(path, &all).unwrap_or_default();
        for p in results.iter() {
            let n = p.number;
            let engine_text = docling_text.get(&n).map_or(0, |text| pystr::visible(text));
            let layer_text = layer.get(&n).map_or(0, |text| pystr::visible(text));
            if !fallback.contains_key(&n) && engine_text > 0 && layer_text < OCR_TEXT_LAYER_MIN {
                scanned.insert(n);
            }
        }
    }
    for p in results.iter_mut() {
        p.ocr = Some(scanned.contains(&p.number));
    }
    if image_input {
        return Vec::new();
    }
    let known: BTreeSet<i64> = results.iter().map(|p| p.number).collect();
    let pictures = engine.pictures_from(document).unwrap_or_default();
    let mut found = Vec::new();
    let mut spent = 0usize;
    for (index, picture) in pictures.into_iter().enumerate() {
        if found.len() >= FIGURE_CAP {
            break;
        }
        let Some(image) = picture.image.as_ref() else {
            continue;
        };
        if !known.contains(&picture.page) || scanned.contains(&picture.page) {
            continue;
        }
        let data = match engine.encode_png(image) {
            Ok(Some(data)) if !data.is_empty() => data,
            _ => continue,
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        if spent + encoded.len() > FIGURE_TOTAL_CAP {
            continue;
        }
        spent += encoded.len();
        let caption = pystr::strip(&picture.caption);
        let text = pystr::strip(&picture.text);
        found.push(Figure {
            page: picture.page,
            index,
            mime: "image/png",
            data: encoded,
            caption: (!caption.is_empty()).then(|| pystr::head(caption, CAPTION_CAP).to_owned()),
            text: (!text.is_empty()).then(|| pystr::head(text, FIGURE_TEXT_CAP).to_owned()),
        });
    }
    found
}

/// extract.py `_clean_native`: CRLF and CR to LF, trailing whitespace off every line, runs of blank
/// lines to one, no leading blank lines, and the whole stripped.
pub fn clean_native(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<&str> = Vec::new();
    let mut gap = false;
    for line in unified.split('\n').map(pystr::rstrip) {
        if line.is_empty() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push("");
        }
        out.push(line);
        gap = false;
    }
    pystr::strip(&out.join("\n")).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_follows_the_last_dot() {
        assert_eq!(suffix_of("Report.Final.PDF"), ".pdf");
        assert_eq!(suffix_of("noext"), "");
        assert_eq!(suffix_of("trailing."), ".");
        assert_eq!(suffix_of(".pdf"), ".pdf");
    }

    #[test]
    fn env_values_follow_python_int() {
        assert_eq!(env_int(None, 200), 200);
        assert_eq!(env_int(Some(" 50 "), 200), 50);
        assert_eq!(env_int(Some("0"), 200), 200);
        assert_eq!(env_int(Some("-5"), 200), 200);
        assert_eq!(env_int(Some("5k"), 200), 200);
        assert_eq!(env_int(Some("1_0"), 200), 10);
        let settings = Settings::from_lookup(|name| {
            (name == "DOCLING_RANGED_MAX_BYTES").then(|| "1024".to_owned())
        });
        assert_eq!(
            settings,
            Settings {
                native_fallback_min_chars: 200,
                ranged_file_size_cap: 1024
            }
        );
    }

    #[test]
    fn convert_limits_follow_convert() {
        let settings = Settings {
            native_fallback_min_chars: 200,
            ranged_file_size_cap: 7,
        };
        let plain = ConvertCall::new(&settings, "/tmp/x/input.PDF", false, None);
        assert_eq!(plain.page_range, (1, 300));
        assert_eq!(plain.max_file_size, FILE_SIZE_CAP);
        assert_eq!(plain.max_num_pages, None);
        let ranged = ConvertCall::new(&settings, "/tmp/x/input.pdf", true, Some((4, 9)));
        assert_eq!(
            (ranged.page_range, ranged.max_file_size, ranged.figures),
            ((4, 9), 7, true)
        );
        assert_eq!(
            ConvertCall::new(&settings, "/tmp/x/input.docx", false, None).max_num_pages,
            Some(1000)
        );
    }

    #[test]
    fn clean_native_folds_blank_runs() {
        assert_eq!(
            clean_native("\r\n\r\n  a  \r\n\r\n\r\nb\t\rc \u{1c}\n\n"),
            "a\n\nb\nc"
        );
        assert_eq!(clean_native("   "), "");
        assert_eq!(clean_native("  lead"), "lead");
        assert_eq!(clean_native("x\u{2028}y"), "x\u{2028}y");
    }
}
