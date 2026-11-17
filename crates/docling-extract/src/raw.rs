//! The engine's raw results as one JSON reply, for a worker that keeps only the engine in Python.
//!
//! Instead of running extract.py's whole `extract()`, such a worker answers with what the five engine
//! calls produced and this crate applies the policy. Shape (every key as written by `json.dumps`):
//!
//! ```text
//! {"page_count": int | null,            # the input's own page count (None when it reports none)
//!  "converted_pages": [int],            # document.pages
//!  "grouped": {"<page>": [str]},        # pages_from(document)
//!  "native": {"<page>": str} | null,    # PDFs: the text layer of every page of the range; null = failed
//!  "pictures": [{"page": int, "png": base64 | null, "caption": str, "text": str}] | null}
//! ```
//!
//! `native` covers every page of the range rather than only the pages the policy asks for; [`RawEngine`]
//! answers each ask with the asked pages only, which is what the text layer reader returns. A picture's
//! `png` is null whenever extract.py would skip it before the caps (no image, too small, encoding
//! failed): all three are the same `continue` there. Conversion failures never reach this type: the
//! worker answers `{"error": true}` for them as it does today.

use crate::{extract, ConvertCall, Converted, Engine, ExtractError, Extracted, Picture, Settings};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RawConversion {
    pub page_count: Option<i64>,
    #[serde(default)]
    pub converted_pages: Vec<i64>,
    pub grouped: BTreeMap<i64, Vec<String>>,
    #[serde(default)]
    pub native: Option<BTreeMap<i64, String>>,
    #[serde(default)]
    pub pictures: Option<Vec<RawPicture>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RawPicture {
    pub page: i64,
    pub png: Option<String>,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub text: String,
}

/// A raw part the worker marked as failed (or a picture whose PNG is not base64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Missing;

/// [`Engine`] over one [`RawConversion`].
pub struct RawEngine {
    raw: RawConversion,
}

impl RawEngine {
    pub fn new(raw: RawConversion) -> Self {
        Self { raw }
    }
}

impl Engine for RawEngine {
    type Document = ();
    type Image = String;
    type Error = Missing;

    fn convert(&mut self, _: &str, _: &ConvertCall) -> Result<Converted<()>, Missing> {
        Ok(Converted {
            document: (),
            page_count: self.raw.page_count.filter(|&count| count > 0),
        })
    }

    fn pages_from(&mut self, _: &()) -> Result<BTreeMap<i64, Vec<String>>, Missing> {
        Ok(self.raw.grouped.clone())
    }

    fn converted_pages(&mut self, _: &()) -> Vec<i64> {
        self.raw.converted_pages.clone()
    }

    fn native_text(&mut self, _: &str, numbers: &[i64]) -> Result<BTreeMap<i64, String>, Missing> {
        let native = self.raw.native.as_ref().ok_or(Missing)?;
        Ok(numbers
            .iter()
            .filter_map(|n| native.get(n).map(|text| (*n, text.clone())))
            .collect())
    }

    fn pictures_from(&mut self, _: &()) -> Result<Vec<Picture<String>>, Missing> {
        let pictures = self.raw.pictures.as_ref().ok_or(Missing)?;
        Ok(pictures
            .iter()
            .map(|p| Picture {
                page: p.page,
                image: p.png.clone(),
                caption: p.caption.clone(),
                text: p.text.clone(),
            })
            .collect())
    }

    fn encode_png(&mut self, image: &String) -> Result<Option<Vec<u8>>, Missing> {
        base64::engine::general_purpose::STANDARD
            .decode(image)
            .map(Some)
            .map_err(|_| Missing)
    }
}

/// The policy over a raw reply: the same answer extract.py's `extract()` gives for the same engine.
pub fn extract_raw(
    raw: RawConversion,
    settings: &Settings,
    path: &str,
    name: &str,
    figures: bool,
    pages: Option<(i64, i64)>,
) -> Result<Extracted, ExtractError<Missing>> {
    extract(
        &mut RawEngine::new(raw),
        settings,
        path,
        name,
        figures,
        pages,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_worker_shape() {
        let raw: RawConversion = serde_json::from_str(
            r#"{"page_count": null, "converted_pages": [1, 2], "grouped": {"1": ["a"], "2": ["b"]},
                "native": {"1": "layer text that is long enough"}, "pictures": [{"page": 1, "png": "AQID", "caption": "c", "text": ""}]}"#,
        )
        .unwrap_or_default();
        assert_eq!(raw.converted_pages, [1, 2]);
        assert_eq!(raw.grouped.get(&2).map(Vec::len), Some(1));
        let out = extract_raw(
            raw,
            &Settings::default(),
            "/t/input.pdf",
            "a.pdf",
            true,
            None,
        );
        let figures = out.ok().and_then(|out| out.figures).unwrap_or_default();
        assert_eq!(figures.len(), 1);
        assert_eq!(figures.first().map(|f| f.data.as_str()), Some("AQID"));
        assert!(serde_json::from_str::<RawConversion>(r#"{"grouped": {}, "extra": 1}"#).is_err());
        assert!(serde_json::from_str::<RawConversion>(r#"{"page_count": 1}"#).is_err());
    }
}
