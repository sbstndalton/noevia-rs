//! A bounded reader and writer for the content-line format iCalendar (RFC 5545) and vCard
//! (RFC 2426 / RFC 6350) share: line unfolding, `NAME;PARAM=value:VALUE` lines, nested
//! `BEGIN`/`END` components, TEXT escaping, and writing with CRLF and 75-octet folding that never
//! splits a UTF-8 character.
//!
//! A property read from text keeps its unfolded line: writing an object back writes every
//! property nobody changed exactly as it was read (only its folding and line ends may differ).

use crate::ToolError;

/// The longest object text read, in bytes.
pub const MAX_OBJECT_BYTES: usize = 1024 * 1024;
/// The most content lines (after unfolding) in one object.
pub const MAX_LINES: usize = 20_000;
/// The longest content line after unfolding, in bytes.
pub const MAX_LINE_BYTES: usize = 64 * 1024;
/// The deepest component nesting (`VCALENDAR` > `VEVENT` > `VALARM` is 3).
pub const MAX_DEPTH: usize = 8;
/// The most components in one object, nested ones included.
pub const MAX_COMPONENTS: usize = 2_000;
/// The most parameters on one property.
pub const MAX_PARAMS: usize = 32;
/// The longest physical line written, in octets, its line break not counted (RFC 5545 3.1).
pub const FOLD_OCTETS: usize = 75;

const UNREADABLE: &str = "The calendar object could not be read.";

fn unreadable() -> ToolError {
    ToolError::new(UNREADABLE)
}

/// One parameter: its name (uppercase) and its values (quotes removed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub values: Vec<String>,
}

/// One property. `name` is uppercase and may carry a vCard group (`ITEM1.EMAIL`); `value` is the
/// raw value as written (TEXT values still escaped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    pub params: Vec<Param>,
    pub value: String,
    /// The unfolded line it was read from; `None` for a property built here.
    raw: Option<String>,
}

impl Property {
    /// A new property with a raw value (the caller escapes TEXT; see [`Property::text`]).
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.into(),
            raw: None,
        }
    }

    /// A new TEXT property: `text` is escaped.
    pub fn text(name: &str, text: &str) -> Self {
        Self::new(name, escape_text(text))
    }

    /// The same property with one more parameter.
    pub fn with_param(mut self, name: &str, value: &str) -> Self {
        self.params.push(Param {
            name: name.to_ascii_uppercase(),
            values: vec![value.to_owned()],
        });
        self.raw = None;
        self
    }

    /// The name without a vCard group (`ITEM1.EMAIL` is `EMAIL`).
    pub fn base_name(&self) -> &str {
        self.name.rsplit('.').next().unwrap_or(&self.name)
    }

    /// Whether this is the property `name` (case-insensitive, group ignored).
    pub fn is(&self, name: &str) -> bool {
        self.base_name().eq_ignore_ascii_case(name)
    }

    /// The first value of parameter `name`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .and_then(|p| p.values.first())
            .map(String::as_str)
    }

    /// The value as TEXT, unescaped.
    pub fn text_value(&self) -> String {
        unescape_text(&self.value)
    }

    /// Whether this property was read from text and is written back exactly as read.
    pub fn is_as_read(&self) -> bool {
        self.raw.is_some()
    }

    /// The unfolded content line.
    pub fn line(&self) -> String {
        if let Some(raw) = &self.raw {
            return raw.clone();
        }
        let mut line = self.name.clone();
        for param in &self.params {
            line.push(';');
            line.push_str(&param.name);
            line.push('=');
            for (i, value) in param.values.iter().enumerate() {
                if i > 0 {
                    line.push(',');
                }
                let clean: String = value
                    .chars()
                    .filter(|c| *c != '"' && !c.is_control())
                    .collect();
                if clean.contains([';', ':', ',']) {
                    line.push('"');
                    line.push_str(&clean);
                    line.push('"');
                } else {
                    line.push_str(&clean);
                }
            }
        }
        line.push(':');
        line.extend(self.value.chars().filter(|c| *c == '\t' || !c.is_control()));
        line
    }
}

/// One component (`VCALENDAR`, `VEVENT`, `VCARD`, …) with its properties and subcomponents in
/// the order they were read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    /// Uppercase.
    pub name: String,
    pub properties: Vec<Property>,
    pub components: Vec<Component>,
}

impl Component {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_ascii_uppercase(),
            properties: Vec::new(),
            components: Vec::new(),
        }
    }

    /// The first property `name`.
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|p| p.is(name))
    }

    /// Every property `name`, in order.
    pub fn properties_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Property> {
        self.properties.iter().filter(move |p| p.is(name))
    }

    /// The first property `name` as TEXT, unescaped.
    pub fn text(&self, name: &str) -> Option<String> {
        self.property(name).map(Property::text_value)
    }

    /// Put `property` in place of the first property of its name (keeping its position), and
    /// drop any other of that name; append it when there is none.
    pub fn set(&mut self, property: Property) {
        let name = property.base_name().to_owned();
        let mut slot = Some(property);
        let mut kept = Vec::with_capacity(self.properties.len() + 1);
        for existing in self.properties.drain(..) {
            if existing.is(&name) {
                if let Some(new) = slot.take() {
                    kept.push(new);
                }
            } else {
                kept.push(existing);
            }
        }
        if let Some(new) = slot {
            kept.push(new);
        }
        self.properties = kept;
    }

    /// Drop every property `name`.
    pub fn remove(&mut self, name: &str) {
        self.properties.retain(|p| !p.is(name));
    }

    /// The component as text: CRLF line ends, folded at [`FOLD_OCTETS`].
    pub fn write(&self) -> String {
        let mut out = String::new();
        self.write_into(&mut out);
        out
    }

    fn write_into(&self, out: &mut String) {
        fold_into(&format!("BEGIN:{}", self.name), out);
        for property in &self.properties {
            fold_into(&property.line(), out);
        }
        for component in &self.components {
            component.write_into(out);
        }
        fold_into(&format!("END:{}", self.name), out);
    }
}

/// Write `components` one after another (an object usually has one).
pub fn write_all(components: &[Component]) -> String {
    let mut out = String::new();
    for component in components {
        component.write_into(&mut out);
    }
    out
}

/// Append `line` folded: physical lines of at most [`FOLD_OCTETS`] octets, each continuation
/// starting with one space, every cut on a UTF-8 character boundary, every line ending in CRLF.
pub fn fold_into(line: &str, out: &mut String) {
    let mut rest = line;
    let mut limit = FOLD_OCTETS;
    loop {
        if rest.len() <= limit {
            out.push_str(rest);
            out.push_str("\r\n");
            return;
        }
        let mut cut = limit;
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let Some((head, tail)) = rest.split_at_checked(cut) else {
            out.push_str(rest);
            out.push_str("\r\n");
            return;
        };
        out.push_str(head);
        out.push_str("\r\n ");
        rest = tail;
        // The continuation's leading space counts toward its octets.
        limit = FOLD_OCTETS - 1;
    }
}

/// Fold one line on its own (see [`fold_into`]).
pub fn fold(line: &str) -> String {
    let mut out = String::new();
    fold_into(line, &mut out);
    out
}

/// TEXT escaping (RFC 5545 3.3.11): `\` `;` `,` escaped, a line break (CRLF, CR or LF) as `\n`,
/// other control characters except tab dropped.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\t' => out.push('\t'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// TEXT unescaping: `\\` `\;` `\,` and `\n`/`\N` (a line break); any other escaped character
/// stands for itself, and a lone trailing backslash is kept.
pub fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// A structured value (vCard `N`, `ORG`) split at every unescaped `separator`, each part
/// unescaped.
pub fn split_structured(value: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            current.push(c);
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if c == separator {
            parts.push(unescape_text(&current));
            current.clear();
        } else {
            current.push(c);
        }
    }
    parts.push(unescape_text(&current));
    parts
}

/// The content lines of `text`, unfolded: CRLF or LF line ends, a line starting with a space or
/// tab continuing the one before (that one character removed). Blank lines are skipped.
pub fn unfold(text: &str) -> Result<Vec<String>, ToolError> {
    if text.len() > MAX_OBJECT_BYTES {
        return Err(ToolError::new("The calendar object is too large."));
    }
    let mut lines: Vec<String> = Vec::new();
    for physical in text.split('\n') {
        let physical = physical.strip_suffix('\r').unwrap_or(physical);
        if let Some(continued) = physical.strip_prefix([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push_str(continued);
                if last.len() > MAX_LINE_BYTES {
                    return Err(unreadable());
                }
            }
            continue;
        }
        if physical.is_empty() {
            continue;
        }
        if lines.len() >= MAX_LINES || physical.len() > MAX_LINE_BYTES {
            return Err(unreadable());
        }
        lines.push(physical.to_owned());
    }
    Ok(lines)
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '.'
}

/// One unfolded content line: `name *(";" param) ":" value`. Parameter values may be quoted
/// (`"…"`, holding `;`, `:` and `,`); a parameter without `=` (vCard 2.1 style `TEL;HOME:`) is
/// kept with no values. `None` for anything else.
pub fn parse_line(line: &str) -> Option<Property> {
    let name_end = line.find([';', ':'])?;
    let (name, mut rest) = line.split_at_checked(name_end)?;
    if name.is_empty() || !name.chars().all(is_name_char) {
        return None;
    }
    let mut params = Vec::new();
    let value = loop {
        if let Some(value) = rest.strip_prefix(':') {
            break value;
        }
        rest = rest.strip_prefix(';')?;
        if params.len() >= MAX_PARAMS {
            return None;
        }
        let end = rest.find(['=', ';', ':'])?;
        let (pname, after) = rest.split_at_checked(end)?;
        if pname.is_empty() || !pname.chars().all(is_name_char) {
            return None;
        }
        let mut values = Vec::new();
        rest = after;
        if let Some(mut after_eq) = rest.strip_prefix('=') {
            loop {
                if let Some(quoted) = after_eq.strip_prefix('"') {
                    let close = quoted.find('"')?;
                    let (inner, tail) = quoted.split_at_checked(close)?;
                    values.push(inner.to_owned());
                    after_eq = tail.strip_prefix('"')?;
                } else {
                    let end = after_eq
                        .find([',', ';', ':', '"'])
                        .unwrap_or(after_eq.len());
                    let (plain, tail) = after_eq.split_at_checked(end)?;
                    values.push(plain.to_owned());
                    after_eq = tail;
                }
                match after_eq.strip_prefix(',') {
                    Some(next) => after_eq = next,
                    None => break,
                }
            }
            rest = after_eq;
        }
        params.push(Param {
            name: pname.to_ascii_uppercase(),
            values,
        });
    };
    Some(Property {
        name: name.to_ascii_uppercase(),
        params,
        value: value.to_owned(),
        raw: Some(line.to_owned()),
    })
}

/// Read an object: its top-level components (at least one), each with its properties and nested
/// components. Unbalanced `BEGIN`/`END`, a property outside any component, a malformed line, or
/// any bound passed refuses the whole object.
pub fn parse(text: &str) -> Result<Vec<Component>, ToolError> {
    let lines = unfold(text)?;
    let mut stack: Vec<Component> = Vec::new();
    let mut top: Vec<Component> = Vec::new();
    let mut count = 0usize;
    for line in &lines {
        let property = parse_line(line).ok_or_else(unreadable)?;
        if property.is("BEGIN") && property.params.is_empty() {
            let name = property.value.trim();
            if name.is_empty() || !name.chars().all(is_name_char) {
                return Err(unreadable());
            }
            count += 1;
            if stack.len() >= MAX_DEPTH || count > MAX_COMPONENTS {
                return Err(unreadable());
            }
            stack.push(Component::new(name));
        } else if property.is("END") && property.params.is_empty() {
            let done = stack.pop().ok_or_else(unreadable)?;
            if !done.name.eq_ignore_ascii_case(property.value.trim()) {
                return Err(unreadable());
            }
            match stack.last_mut() {
                Some(parent) => parent.components.push(done),
                None => top.push(done),
            }
        } else {
            stack
                .last_mut()
                .ok_or_else(unreadable)?
                .properties
                .push(property);
        }
    }
    if !stack.is_empty() || top.is_empty() {
        return Err(unreadable());
    }
    Ok(top)
}
