//! Hand-worked answers for the extraction policy (no Python needed): each expectation is read off
//! docling/extract.py by hand. The Python-driven differential is tests/python_oracle.rs.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use docling_extract::{
    extract, worker, ConvertCall, Converted, Engine, ExtractError, Method, Picture, Settings,
    Status, FIGURE_CAP,
};
use std::collections::BTreeMap;

/// One picture row of a fake converted document.
type PictureRow = (i64, Option<usize>, &'static str, &'static str);

#[derive(Default)]
struct Doc {
    page_count: Option<i64>,
    converted: Vec<i64>,
    grouped: BTreeMap<i64, Vec<String>>,
    native: Option<BTreeMap<i64, String>>,
    pictures: Option<Vec<PictureRow>>,
    png: Vec<Option<Vec<u8>>>,
    fail_convert: bool,
    calls: Vec<String>,
}

impl Engine for Doc {
    type Document = ();
    type Image = usize;
    type Error = &'static str;

    fn convert(&mut self, path: &str, call: &ConvertCall) -> Result<Converted<()>, &'static str> {
        self.calls
            .push(format!("convert {path} {} {:?}", call.figures, call.pages));
        if self.fail_convert {
            return Err("engine");
        }
        Ok(Converted {
            document: (),
            page_count: self.page_count,
        })
    }
    fn pages_from(&mut self, _: &()) -> Result<BTreeMap<i64, Vec<String>>, &'static str> {
        self.calls.push("pages_from".into());
        Ok(self.grouped.clone())
    }
    fn converted_pages(&mut self, _: &()) -> Vec<i64> {
        self.converted.clone()
    }
    fn native_text(
        &mut self,
        _: &str,
        numbers: &[i64],
    ) -> Result<BTreeMap<i64, String>, &'static str> {
        self.calls.push(format!("native_text {numbers:?}"));
        let native = self.native.as_ref().ok_or("engine")?;
        Ok(native
            .iter()
            .filter(|(n, _)| numbers.contains(n))
            .map(|(n, t)| (*n, t.clone()))
            .collect())
    }
    fn pictures_from(&mut self, _: &()) -> Result<Vec<Picture<usize>>, &'static str> {
        self.calls.push("pictures_from".into());
        let pictures = self.pictures.clone().ok_or("engine")?;
        Ok(pictures
            .into_iter()
            .map(|(page, image, caption, text)| Picture {
                page,
                image,
                caption: caption.into(),
                text: text.into(),
            })
            .collect())
    }
    fn encode_png(&mut self, image: &usize) -> Result<Option<Vec<u8>>, &'static str> {
        self.calls.push(format!("encode_png {image}"));
        self.png.get(*image).cloned().ok_or("engine")
    }
}

fn pages(entries: &[(i64, &[&str])]) -> BTreeMap<i64, Vec<String>> {
    entries
        .iter()
        .map(|(n, pieces)| (*n, pieces.iter().map(|p| (*p).to_owned()).collect()))
        .collect()
}

fn run(
    doc: &mut Doc,
    name: &str,
    figures: bool,
    range: Option<(i64, i64)>,
) -> docling_extract::Extracted {
    extract(
        doc,
        &Settings::default(),
        "/tmp/in/input.pdf",
        name,
        figures,
        range,
    )
    .unwrap()
}

#[test]
fn refusals_come_before_the_engine() {
    let mut doc = Doc::default();
    for name in ["notes.md", "noext", "a.pdf.exe", "trailing."] {
        assert_eq!(
            extract(&mut doc, &Settings::default(), "/p", name, false, None),
            Err(ExtractError::Unsupported)
        );
    }
    assert_eq!(
        extract(
            &mut doc,
            &Settings::default(),
            "/p",
            "a.docx",
            false,
            Some((1, 2))
        ),
        Err(ExtractError::RangeNotPdf)
    );
    assert!(doc.calls.is_empty());
    assert_eq!(
        ExtractError::<()>::Unsupported.message(),
        Some("unsupported format")
    );
    let mut failing = Doc {
        fail_convert: true,
        ..Doc::default()
    };
    assert_eq!(
        extract(
            &mut failing,
            &Settings::default(),
            "/p",
            "A.PDF",
            false,
            None
        ),
        Err(ExtractError::Engine("engine"))
    );
}

#[test]
fn pages_statuses_and_totals() {
    // Three-page DOCX: the count comes from the converted pages, page 2 is blank, pieces join with a blank line.
    let mut doc = Doc {
        converted: vec![1, 2, 3],
        grouped: pages(&[(1, &["Title", "Body"]), (3, &[" \u{a0} "])]),
        ..Doc::default()
    };
    let out = run(&mut doc, "a.docx", false, None);
    assert_eq!(out.total, 3);
    assert!(!out.truncated_pages);
    let summary: Vec<(i64, &str, Status)> = out
        .pages
        .iter()
        .map(|p| (p.number, p.text.as_str(), p.status))
        .collect();
    assert_eq!(
        summary,
        [
            (1, "Title\n\nBody", Status::Native),
            (2, "", Status::Blank),
            (3, " \u{a0} ", Status::Blank)
        ]
    );
    assert!(out
        .pages
        .iter()
        .all(|p| p.method == Method::Docling && p.reason.is_none() && p.ocr.is_none()));
    // No count at all: the highest page seen; nothing seen: one page.
    let mut doc = Doc {
        grouped: pages(&[(4, &["x"])]),
        ..Doc::default()
    };
    assert_eq!(run(&mut doc, "a.docx", false, None).total, 4);
    let mut doc = Doc::default();
    let out = run(&mut doc, "a.docx", false, None);
    assert_eq!((out.total, out.pages.len()), (1, 1));
    // A 334-page book: 300 pages returned, truncatedPages.
    let mut doc = Doc {
        page_count: Some(334),
        ..Doc::default()
    };
    let out = run(&mut doc, "book.pdf", false, None);
    assert_eq!(
        (out.total, out.pages.len(), out.truncated_pages),
        (334, 300, true)
    );
}

#[test]
fn page_ranges_number_absolutely() {
    let mut doc = Doc {
        converted: vec![5, 6, 7],
        grouped: pages(&[(6, &["six"])]),
        native: Some(BTreeMap::new()),
        ..Doc::default()
    };
    let out = run(&mut doc, "a.pdf", false, Some((5, 6)));
    // No input count: the highest converted page is the most known.
    assert_eq!(out.total, 7);
    assert_eq!(
        out.pages.iter().map(|p| p.number).collect::<Vec<_>>(),
        [5, 6]
    );
    assert!(out.truncated_pages);
    assert_eq!(doc.calls[0], "convert /tmp/in/input.pdf false Some((5, 6))");
}

#[test]
fn caps_truncate_by_code_point() {
    let long = "é".repeat(250_000);
    let grouped: BTreeMap<i64, Vec<String>> = (1..=11).map(|n| (n, vec![long.clone()])).collect();
    let mut doc = Doc {
        page_count: Some(11),
        grouped,
        ..Doc::default()
    };
    let out = run(&mut doc, "a.docx", false, None);
    for page in &out.pages[..10] {
        assert_eq!(
            (page.text.chars().count(), page.status, page.truncated),
            (200_000, Status::Truncated, true)
        );
    }
    assert_eq!(
        (out.pages[10].text.as_str(), out.pages[10].status),
        ("", Status::Truncated)
    );
}

#[test]
fn native_fallback_replaces_near_empty_pdf_pages() {
    let layer = format!("\r\n  {}  \r\n\r\n\r\nend\r", "word ".repeat(60));
    let mut doc = Doc {
        page_count: Some(3),
        grouped: pages(&[(1, &["kept"]), (3, &[&"y".repeat(300)])]),
        native: Some(
            [(1, layer.clone()), (2, "short".into()), (3, layer)]
                .into_iter()
                .collect(),
        ),
        ..Doc::default()
    };
    let out = run(&mut doc, "a.pdf", false, None);
    // Only pages under 200 visible characters are asked for.
    assert!(doc.calls.contains(&"native_text [1, 2]".to_owned()));
    let p1 = &out.pages[0];
    assert_eq!(
        (p1.status, p1.method, p1.reason),
        (Status::Degraded, Method::Pdfium, Some("native-fallback"))
    );
    assert_eq!(p1.text, format!("{}\n\nend", "word ".repeat(60).trim_end()));
    // Too short to be a witness: stays blank.
    assert_eq!(out.pages[1].status, Status::Blank);
    assert_eq!(out.pages[2].status, Status::Native);
    // A failing text layer changes nothing.
    let mut doc = Doc {
        page_count: Some(1),
        ..Doc::default()
    };
    assert_eq!(
        run(&mut doc, "a.pdf", false, None).pages[0].status,
        Status::Blank
    );
    // Not a PDF: never asked.
    let mut doc = Doc {
        page_count: Some(1),
        native: Some(BTreeMap::new()),
        ..Doc::default()
    };
    run(&mut doc, "a.docx", false, None);
    assert!(!doc.calls.iter().any(|c| c.starts_with("native_text")));
}

#[test]
fn ratio_edge_is_strictly_below_ten_percent() {
    let native: BTreeMap<i64, String> = [(1, "n".repeat(200)), (2, "n".repeat(200))]
        .into_iter()
        .collect();
    let mut doc = Doc {
        page_count: Some(2),
        grouped: pages(&[(1, &[&"x".repeat(20)]), (2, &[&"x".repeat(19)])]),
        native: Some(native),
        ..Doc::default()
    };
    let out = run(&mut doc, "a.pdf", false, None);
    assert_eq!(
        (out.pages[0].status, out.pages[1].status),
        (Status::Native, Status::Degraded)
    );
}

#[test]
fn figures_skip_scanned_pages_small_images_and_cap() {
    let mut pictures = vec![
        (1, Some(0), "  Chart  ", " a\nb "),
        (2, Some(0), "", ""),
        (9, Some(0), "", ""),
        (1, None, "", ""),
        (1, Some(1), "", ""),
    ];
    pictures.extend((0..70).map(|_| (1, Some(0), "", "")));
    let mut doc = Doc {
        page_count: Some(2),
        grouped: pages(&[(1, &["engine text"]), (2, &["ocr words"])]),
        // Page 1 has a text layer; page 2 has none, so it was read by OCR.
        native: Some(
            [(1, "layer text with more than twenty characters".to_owned())]
                .into_iter()
                .collect(),
        ),
        pictures: Some(pictures),
        png: vec![Some(vec![1, 2, 3]), None],
        ..Doc::default()
    };
    let out = run(&mut doc, "a.pdf", true, None);
    assert_eq!(
        out.pages.iter().map(|p| p.ocr).collect::<Vec<_>>(),
        [Some(false), Some(true)]
    );
    let figures = out.figures.unwrap();
    assert_eq!(figures.len(), FIGURE_CAP);
    let first = &figures[0];
    assert_eq!(
        (first.page, first.index, first.data.as_str()),
        (1, 0, "AQID")
    );
    assert_eq!(
        (first.caption.as_deref(), first.text.as_deref()),
        (Some("Chart"), Some("a\nb"))
    );
    // Index counts every picture, the skipped ones included.
    assert_eq!(figures[1].index, 5);
    assert!(figures[1].caption.is_none() && figures[1].text.is_none());
    // Engine call order: conversion, pages, the fallback's layer, the OCR layer, pictures, encodes.
    assert_eq!(
        doc.calls[1..4],
        ["pages_from", "native_text [1, 2]", "native_text [1, 2]"]
    );
    assert_eq!(doc.calls[4], "pictures_from");
}

#[test]
fn image_inputs_have_no_figures_and_ocr_by_text() {
    let mut doc = Doc {
        converted: vec![1],
        grouped: pages(&[(1, &["read"])]),
        pictures: Some(vec![(1, Some(0), "", "")]),
        png: vec![Some(vec![0])],
        ..Doc::default()
    };
    let out = run(&mut doc, "scan.PNG", true, None);
    assert_eq!(out.pages[0].ocr, Some(true));
    assert_eq!(out.figures, Some(Vec::new()));
    assert!(!doc.calls.iter().any(|c| c == "pictures_from"));
    // A failing picture list is no figures, not a failure.
    let mut doc = Doc {
        converted: vec![1],
        native: Some(BTreeMap::new()),
        ..Doc::default()
    };
    assert_eq!(run(&mut doc, "a.pdf", true, None).figures, Some(Vec::new()));
}

#[test]
fn json_text_is_the_python_workers() {
    let mut doc = Doc {
        converted: vec![1],
        grouped: pages(&[(1, &["Grüße"])]),
        ..Doc::default()
    };
    let out = run(&mut doc, "a.docx", false, None);
    let frame = worker::ok(&out);
    let text = std::str::from_utf8(&frame[4..]).unwrap();
    assert_eq!(
        text,
        r#"{"ok": {"pages": [{"number": 1, "text": "Grüße", "status": "native", "method": "docling", "truncated": false}], "total": 1, "truncatedPages": false}}"#
    );
    assert_eq!(
        u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize,
        text.len()
    );
}
