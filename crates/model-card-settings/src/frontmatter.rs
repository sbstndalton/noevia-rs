//! The README's YAML front matter, read by a small block-mapping reader rather than a YAML
//! library: no anchors, aliases, tags, flow collections or multi-line scalars are followed, so
//! there is nothing to expand and nothing to recurse. Only `inference.parameters.<knob>` is used
//! (the hub's own place for default generation parameters); every other key is skipped.

use crate::{
    prov, structured::SAMPLING_KEYS, CardSettings, Confidence, Locator, Mode, RejectReason,
    SkipReason, SourceKind,
};

/// Deeper nesting than this abandons the front matter (the body is still read).
const MAX_DEPTH: usize = 16;

/// Split the README into (body, 1-based line the body starts at), reading the front matter.
pub(crate) fn read<'a>(
    out: &mut CardSettings,
    text: &'a str,
    kind: SourceKind,
    rev: &str,
) -> (&'a str, u32) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (text, 1);
    };
    let mut fm_lines = Vec::new();
    let mut offset = text.len() - rest.len();
    let mut end = None;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare == "---" || bare == "..." {
            end = Some(offset);
            break;
        }
        fm_lines.push(bare);
    }
    let Some(end) = end else {
        out.skip(kind, SkipReason::FrontMatterUnterminated);
        return (text, 1);
    };
    let body_line = u32::try_from(fm_lines.len() + 3).unwrap_or(u32::MAX);
    mapping(out, &fm_lines, kind, rev);
    (text.get(end..).unwrap_or(""), body_line)
}

fn mapping(out: &mut CardSettings, lines: &[&str], kind: SourceKind, rev: &str) {
    // (indent, key) of the open parents.
    let mut stack: Vec<(usize, &str)> = Vec::new();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start_matches(' ');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        while stack.last().is_some_and(|(ind, _)| *ind >= indent) {
            stack.pop();
        }
        if trimmed.starts_with("- ") || trimmed == "-" || trimmed.starts_with('\t') {
            continue; // list items and tab-indented lines carry nothing read here
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches(['"', '\'']);
        let value = value.trim();
        if value.is_empty() {
            if stack.len() >= MAX_DEPTH {
                out.skip(kind, SkipReason::FrontMatterTooDeep);
                return;
            }
            stack.push((indent, key));
            continue;
        }
        let parents: Vec<&str> = stack.iter().map(|(_, k)| *k).collect();
        if parents == ["inference", "parameters"] {
            if let Some((_, knob)) = SAMPLING_KEYS.iter().find(|(n, _)| *n == key) {
                // The line number in the whole file: the opening `---` is line 1.
                let line = u32::try_from(i + 2).unwrap_or(u32::MAX);
                found.push((*knob, value, line));
            }
        }
    }
    for (knob, value, line) in found {
        let p = prov(kind, rev, Locator::Line(line));
        let v = value
            .split(" #")
            .next()
            .unwrap_or(value)
            .trim()
            .trim_matches(['"', '\'']);
        match v.parse::<f64>() {
            Ok(n)
                if v.bytes()
                    .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b)) =>
            {
                out.offer_knob(Mode::DEFAULT, knob, n, p, Confidence::FrontMatter);
            }
            _ => out.reject(
                &format!("default/{}", knob.name()),
                p,
                RejectReason::WrongType,
            ),
        }
    }
}
