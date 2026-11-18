//! In-app calendar, to-do and contact tools over CalDAV/CardDAV (noevia#2767, slice L): the
//! `calendar` box definition, strict argument parsing, the request bodies, a bounded multistatus
//! reader, and a bounded iCalendar/vCard reader and writer, with the model-facing summaries.
//!
//! Inert and pure: nothing depends on this crate yet; there is no transport, no clock and no
//! randomness here (a new object's UID and DTSTAMP, and a completed to-do's time, come from the
//! caller). The writes (`write: true`) are the host's to put behind the person's approval;
//! nothing here asks for it. Hrefs are relative to the account's calendar or address-book home,
//! so no output names the server, the home address or any credential.
#![forbid(unsafe_code)]

pub mod dav;
pub mod href;
pub mod ical;
pub mod objects;
pub mod summary;
pub mod time;

use js_json::JValue;
use std::fmt;

pub use objects::{EventChanges, EventFields, Timing, TodoFields};
pub use time::{Date, Moment, Utc};

/// The box id in the tool-box manifest.
pub const BOX_ID: &str = "calendar";
/// The tool server the box belongs to (noevia's own, in-app tools).
pub const SERVER: &str = "noevia";

/// The longest string argument (href, summary, location, time), in UTF-8 bytes.
pub const MAX_ARGUMENT_BYTES: usize = 500;
/// The longest `description` argument, in UTF-8 bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 8 * 1024;
/// The longest arguments object text accepted (a description at its worst JSON escaping, and
/// the other fields).
pub const MAX_ARGUMENTS_TEXT: usize = 6 * MAX_DESCRIPTION_BYTES + 8 * 1024;
/// `contacts_search`: the query's length, in characters.
pub const MIN_QUERY_CHARS: usize = 1;
pub const MAX_QUERY_CHARS: usize = 100;
/// `calendar_events`: the widest range, in days.
pub const MAX_RANGE_DAYS: i64 = 31;
/// The longest event created or changed, in days.
pub const MAX_EVENT_DAYS: i64 = 366;

/// One tool of the box: its name, its model-facing description, its JSON Schema (object text),
/// and whether it changes the person's data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: &'static str,
    pub write: bool,
}

pub const LIST: &str = "calendar_list";
pub const EVENTS: &str = "calendar_events";
pub const TODOS: &str = "calendar_todos";
pub const GET: &str = "calendar_get";
pub const CONTACTS_SEARCH: &str = "contacts_search";
pub const CREATE_EVENT: &str = "calendar_create_event";
pub const UPDATE_EVENT: &str = "calendar_update_event";
pub const DELETE_EVENT: &str = "calendar_delete_event";
pub const CREATE_TODO: &str = "calendar_create_todo";
pub const COMPLETE_TODO: &str = "calendar_complete_todo";

/// The box's tools. Descriptions are terse: they are sent with every request.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: LIST,
        description: "List the person's calendars (href, name, what each holds).",
        input_schema: r#"{"type":"object","properties":{},"additionalProperties":false}"#,
        write: false,
    },
    Tool {
        name: EVENTS,
        description: "List events between start and end (at most 31 days). A repeating event shows once, marked repeats.",
        input_schema: r#"{"type":"object","properties":{"start":{"type":"string","description":"A date (YYYY-MM-DD) or an RFC 3339 time, e.g. \"2026-11-16T09:00:00Z\"."},"end":{"type":"string","description":"After start, at most 31 days later; same forms."},"calendar":{"type":"string","description":"A calendar href from calendar_list; omitted for every calendar."}},"required":["start","end"],"additionalProperties":false}"#,
        write: false,
    },
    Tool {
        name: TODOS,
        description: "List the person's to-dos; open ones only unless include_done.",
        input_schema: r#"{"type":"object","properties":{"include_done":{"type":"boolean","description":"Also list done to-dos."}},"additionalProperties":false}"#,
        write: false,
    },
    Tool {
        name: GET,
        description: "Read one event or to-do by its href.",
        input_schema: r#"{"type":"object","properties":{"href":{"type":"string","description":"An event or to-do href, e.g. from calendar_events."}},"required":["href"],"additionalProperties":false}"#,
        write: false,
    },
    Tool {
        name: CONTACTS_SEARCH,
        description: "Find contacts whose name or email contains the query.",
        input_schema: r#"{"type":"object","properties":{"query":{"type":"string","minLength":1,"maxLength":100,"description":"Part of a name or email address."}},"required":["query"],"additionalProperties":false}"#,
        write: false,
    },
    Tool {
        name: CREATE_EVENT,
        description: "Create an event. Give start and end, or date (and end_date) for an all-day event. Changes their calendar; needs their approval.",
        input_schema: r#"{"type":"object","properties":{"calendar":{"type":"string","description":"A calendar href from calendar_list."},"summary":{"type":"string","description":"The title."},"start":{"type":"string","description":"An RFC 3339 time, e.g. \"2026-11-16T09:00:00+01:00\"."},"end":{"type":"string","description":"An RFC 3339 time after start."},"date":{"type":"string","description":"All-day: the day, YYYY-MM-DD."},"end_date":{"type":"string","description":"All-day: the last day, YYYY-MM-DD; omitted for one day."},"location":{"type":"string"},"description":{"type":"string"}},"required":["calendar","summary"],"additionalProperties":false}"#,
        write: true,
    },
    Tool {
        name: UPDATE_EVENT,
        description: "Change an event: only the fields given change; an empty location or description removes it. Changes their calendar; needs their approval.",
        input_schema: r#"{"type":"object","properties":{"href":{"type":"string","description":"The event's href."},"summary":{"type":"string"},"start":{"type":"string","description":"An RFC 3339 time; give with end."},"end":{"type":"string","description":"An RFC 3339 time after start."},"date":{"type":"string","description":"Make it all-day on this day, YYYY-MM-DD."},"end_date":{"type":"string","description":"All-day: the last day, YYYY-MM-DD."},"location":{"type":"string"},"description":{"type":"string"}},"required":["href"],"additionalProperties":false}"#,
        write: true,
    },
    Tool {
        name: DELETE_EVENT,
        description: "Delete an event. Changes their calendar; needs their approval.",
        input_schema: r#"{"type":"object","properties":{"href":{"type":"string","description":"The event's href."}},"required":["href"],"additionalProperties":false}"#,
        write: true,
    },
    Tool {
        name: CREATE_TODO,
        description: "Create a to-do. Changes their calendar; needs their approval.",
        input_schema: r#"{"type":"object","properties":{"calendar":{"type":"string","description":"A calendar href from calendar_list."},"summary":{"type":"string","description":"The title."},"due":{"type":"string","description":"A date (YYYY-MM-DD) or an RFC 3339 time."}},"required":["calendar","summary"],"additionalProperties":false}"#,
        write: true,
    },
    Tool {
        name: COMPLETE_TODO,
        description: "Mark a to-do done. Changes their calendar; needs their approval.",
        input_schema: r#"{"type":"object","properties":{"href":{"type":"string","description":"The to-do's href."}},"required":["href"],"additionalProperties":false}"#,
        write: true,
    },
];

/// The box's line in the tool-box manifest: `{id, server, label, description, tools, reads}`.
pub fn manifest_line() -> String {
    let tools = TOOLS
        .iter()
        .map(|tool| JValue::from(tool.name))
        .collect::<Vec<_>>();
    let reads = TOOLS
        .iter()
        .filter(|tool| !tool.write)
        .map(|tool| JValue::from(tool.name))
        .collect::<Vec<_>>();
    let line = JValue::obj([
        ("id", JValue::from(BOX_ID)),
        ("server", JValue::from(SERVER)),
        ("label", JValue::from("Calendar")),
        (
            "description",
            JValue::from("Read your calendars, to-dos and contacts; create, change and delete events and to-dos."),
        ),
        ("tools", JValue::Arr(tools)),
        ("reads", JValue::Arr(reads)),
    ]);
    js_json::stringify(&line).unwrap_or_default()
}

/// A CalDAV time-range: `start` before `end`, at most [`MAX_RANGE_DAYS`] apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeRange {
    pub start: Utc,
    pub end: Utc,
}

/// A parsed tool call. Hrefs are relative to the home: a calendar's is one segment ending in
/// `/` (`personal/`), an object's is a calendar's segment and its name (`personal/x.ics`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    List,
    Events {
        range: TimeRange,
        calendar: Option<String>,
    },
    Todos {
        include_done: bool,
    },
    Get {
        href: String,
    },
    ContactsSearch {
        query: String,
    },
    CreateEvent {
        calendar: String,
        event: EventFields,
    },
    UpdateEvent {
        href: String,
        changes: EventChanges,
    },
    DeleteEvent {
        href: String,
    },
    CreateTodo {
        calendar: String,
        todo: TodoFields,
    },
    CompleteTodo {
        href: String,
    },
}

impl Call {
    /// Whether the call changes the person's data (its tool's `write`).
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            Self::CreateEvent { .. }
                | Self::UpdateEvent { .. }
                | Self::DeleteEvent { .. }
                | Self::CreateTodo { .. }
                | Self::CompleteTodo { .. }
        )
    }
}

/// A model-facing refusal or failure: short, and never naming the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError {
    pub message: String,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

const HREF_HELP: &str =
    "href must be an href from the calendar tools' answers, e.g. \"personal/qa-standup.ics\".";
const CALENDAR_HELP: &str =
    "calendar must be a calendar href from calendar_list, e.g. \"personal/\".";

/// A calendar href, canonical (one segment ending in `/`), or the model-facing refusal.
pub fn calendar_href(raw: &str) -> Result<String, ToolError> {
    href::calendar(raw).ok_or_else(|| ToolError::new(CALENDAR_HELP))
}

/// An object href, or the model-facing refusal.
pub fn object_href(raw: &str) -> Result<String, ToolError> {
    href::object(raw).ok_or_else(|| ToolError::new(HREF_HELP))
}

/// Parse one call: `tool` is the tool name, `arguments` the JSON text of its arguments object
/// (empty text counts as `{}`).
pub fn parse(tool: &str, arguments: &str) -> Result<Call, ToolError> {
    let allowed: &[&str] = match tool {
        LIST => &[],
        EVENTS => &["start", "end", "calendar"],
        TODOS => &["include_done"],
        GET | DELETE_EVENT | COMPLETE_TODO => &["href"],
        CONTACTS_SEARCH => &["query"],
        CREATE_EVENT => &[
            "calendar",
            "summary",
            "start",
            "end",
            "date",
            "end_date",
            "location",
            "description",
        ],
        UPDATE_EVENT => &[
            "href",
            "summary",
            "start",
            "end",
            "date",
            "end_date",
            "location",
            "description",
        ],
        CREATE_TODO => &["calendar", "summary", "due"],
        _ => return Err(ToolError::new("Unknown calendar tool.")),
    };
    if arguments.len() > MAX_ARGUMENTS_TEXT {
        return Err(ToolError::new("The arguments are too long."));
    }
    let value = if arguments.trim().is_empty() {
        JValue::Obj(Vec::new())
    } else {
        js_json::parse(arguments)
            .map_err(|_| ToolError::new("The arguments must be a JSON object."))?
    };
    let JValue::Obj(pairs) = &value else {
        return Err(ToolError::new("The arguments must be a JSON object."));
    };
    if pairs
        .iter()
        .any(|(key, _)| !allowed.contains(&key.as_str()))
    {
        return Err(ToolError::new(if allowed.is_empty() {
            "This tool takes no arguments.".to_owned()
        } else {
            format!("Unknown argument; this tool takes: {}.", allowed.join(", "))
        }));
    }
    let a = Args(&value);
    match tool {
        LIST => Ok(Call::List),
        EVENTS => {
            let start = a.moment("start")?.ok_or_else(|| required("start"))?;
            let end = a.moment("end")?.ok_or_else(|| required("end"))?;
            let range = TimeRange {
                start: start.start(),
                end: end.start(),
            };
            if range.end <= range.start {
                return Err(ToolError::new("end must be after start."));
            }
            if range.end.unix() - range.start.unix() > MAX_RANGE_DAYS * 86_400 {
                return Err(ToolError::new(format!(
                    "The range can be at most {MAX_RANGE_DAYS} days."
                )));
            }
            let calendar = match a.string("calendar")? {
                Some(raw) if !raw.trim().is_empty() => Some(calendar_href(&raw)?),
                _ => None,
            };
            Ok(Call::Events { range, calendar })
        }
        TODOS => Ok(Call::Todos {
            include_done: a.boolean("include_done")?.unwrap_or(false),
        }),
        GET => Ok(Call::Get { href: a.href()? }),
        DELETE_EVENT => Ok(Call::DeleteEvent { href: a.href()? }),
        COMPLETE_TODO => Ok(Call::CompleteTodo { href: a.href()? }),
        CONTACTS_SEARCH => {
            let query = a.string("query")?.unwrap_or_default();
            let query = query.trim();
            let chars = query.chars().count();
            if !(MIN_QUERY_CHARS..=MAX_QUERY_CHARS).contains(&chars) {
                return Err(ToolError::new(format!(
                    "query must be {MIN_QUERY_CHARS} to {MAX_QUERY_CHARS} characters."
                )));
            }
            if query.chars().any(char::is_control) {
                return Err(ToolError::new("query must be one line."));
            }
            Ok(Call::ContactsSearch {
                query: query.to_owned(),
            })
        }
        CREATE_EVENT => {
            let calendar = a.calendar()?;
            let summary = a.required_line("summary")?;
            let timing = a.timing()?.ok_or_else(|| {
                ToolError::new("Give start and end, or date for an all-day event.")
            })?;
            Ok(Call::CreateEvent {
                calendar,
                event: EventFields {
                    summary,
                    timing,
                    location: a.line("location")?.filter(|l| !l.is_empty()),
                    description: a.description()?.filter(|d| !d.is_empty()),
                },
            })
        }
        UPDATE_EVENT => {
            let href = a.href()?;
            let changes = EventChanges {
                summary: a.line("summary")?,
                timing: a.timing()?,
                location: a.line("location")?,
                description: a.description()?,
            };
            if changes.summary.as_deref() == Some("") {
                return Err(ToolError::new("summary cannot be empty."));
            }
            if changes.is_empty() {
                return Err(ToolError::new("Give at least one field to change."));
            }
            Ok(Call::UpdateEvent { href, changes })
        }
        _ => {
            let calendar = a.calendar()?;
            let summary = a.required_line("summary")?;
            Ok(Call::CreateTodo {
                calendar,
                todo: TodoFields {
                    summary,
                    due: a.moment("due")?,
                },
            })
        }
    }
}

fn required(key: &str) -> ToolError {
    ToolError::new(format!("{key} is required."))
}

fn moment_help(key: &str) -> ToolError {
    ToolError::new(format!(
        "{key} must be a date (YYYY-MM-DD) or an RFC 3339 time with a zone, e.g. 2026-11-16T09:00:00Z."
    ))
}

/// The arguments object, read field by field.
struct Args<'a>(&'a JValue);

impl Args<'_> {
    /// An optional string at most `max` bytes: absent or `null` is `None`; any other non-string
    /// is refused.
    fn string_max(&self, key: &str, max: usize) -> Result<Option<String>, ToolError> {
        match self.0.get(key) {
            JValue::Undefined | JValue::Null => Ok(None),
            JValue::Str(s) if s.len() > max => Err(ToolError::new(format!(
                "{key} is too long (at most {max} bytes)."
            ))),
            JValue::Str(s) => Ok(Some(s.clone())),
            _ => Err(ToolError::new(format!("{key} must be a string."))),
        }
    }

    fn string(&self, key: &str) -> Result<Option<String>, ToolError> {
        self.string_max(key, MAX_ARGUMENT_BYTES)
    }

    fn boolean(&self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.0.get(key) {
            JValue::Undefined | JValue::Null => Ok(None),
            JValue::Bool(b) => Ok(Some(*b)),
            _ => Err(ToolError::new(format!("{key} must be true or false."))),
        }
    }

    /// A one-line text (summary, location), trimmed: no control characters.
    fn line(&self, key: &str) -> Result<Option<String>, ToolError> {
        let Some(text) = self.string(key)? else {
            return Ok(None);
        };
        if text.chars().any(char::is_control) {
            return Err(ToolError::new(format!("{key} must be one line.")));
        }
        Ok(Some(text.trim().to_owned()))
    }

    /// A one-line text that must be there and not blank.
    fn required_line(&self, key: &str) -> Result<String, ToolError> {
        self.line(key)?
            .filter(|text| !text.is_empty())
            .ok_or_else(|| required(key))
    }

    /// The description: line breaks and tabs allowed, no other control characters.
    fn description(&self) -> Result<Option<String>, ToolError> {
        let Some(text) = self.string_max("description", MAX_DESCRIPTION_BYTES)? else {
            return Ok(None);
        };
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(ToolError::new(
                "description must be plain text (line breaks allowed).",
            ));
        }
        Ok(Some(text.trim().to_owned()))
    }

    fn moment(&self, key: &str) -> Result<Option<Moment>, ToolError> {
        match self.string(key)? {
            None => Ok(None),
            Some(text) => Moment::parse(&text)
                .map(Some)
                .ok_or_else(|| moment_help(key)),
        }
    }

    fn time(&self, key: &str) -> Result<Option<Utc>, ToolError> {
        match self.string(key)? {
            None => Ok(None),
            Some(text) => match Moment::parse(&text) {
                Some(Moment::Time(time)) => Ok(Some(time)),
                Some(Moment::Date(_)) => Err(ToolError::new(format!(
                    "{key} must be an RFC 3339 time; use date and end_date for an all-day event."
                ))),
                None => Err(moment_help(key)),
            },
        }
    }

    fn date(&self, key: &str) -> Result<Option<Date>, ToolError> {
        match self.string(key)? {
            None => Ok(None),
            Some(text) => Date::parse(text.trim())
                .map(Some)
                .ok_or_else(|| ToolError::new(format!("{key} must be a date, YYYY-MM-DD."))),
        }
    }

    /// An event's timing: `start` and `end` together, or `date` (with `end_date`); never both;
    /// `None` when none is given.
    fn timing(&self) -> Result<Option<Timing>, ToolError> {
        let start = self.time("start")?;
        let end = self.time("end")?;
        let date = self.date("date")?;
        let end_date = self.date("end_date")?;
        if (start.is_some() || end.is_some()) && (date.is_some() || end_date.is_some()) {
            return Err(ToolError::new(
                "Give start and end, or date (with end_date), not both.",
            ));
        }
        match (start, end, date, end_date) {
            (Some(start), Some(end), _, _) => {
                if end <= start {
                    return Err(ToolError::new("end must be after start."));
                }
                if end.unix() - start.unix() > MAX_EVENT_DAYS * 86_400 {
                    return Err(ToolError::new(format!(
                        "An event can last at most {MAX_EVENT_DAYS} days."
                    )));
                }
                Ok(Some(Timing::Timed { start, end }))
            }
            (Some(_), None, _, _) | (None, Some(_), _, _) => {
                Err(ToolError::new("Give start and end together."))
            }
            (None, None, Some(first), last) => {
                let last = last.unwrap_or(first);
                let days = first.days_until(last);
                if days < 0 {
                    return Err(ToolError::new("end_date must not be before date."));
                }
                if days >= MAX_EVENT_DAYS {
                    return Err(ToolError::new(format!(
                        "An event can last at most {MAX_EVENT_DAYS} days."
                    )));
                }
                Ok(Some(Timing::AllDay { first, last }))
            }
            (None, None, None, Some(_)) => Err(ToolError::new("end_date needs date.")),
            (None, None, None, None) => Ok(None),
        }
    }

    fn href(&self) -> Result<String, ToolError> {
        match self.string("href")? {
            Some(raw) if !raw.trim().is_empty() => object_href(&raw),
            _ => Err(required("href")),
        }
    }

    fn calendar(&self) -> Result<String, ToolError> {
        match self.string("calendar")? {
            Some(raw) if !raw.trim().is_empty() => calendar_href(&raw),
            _ => Err(required("calendar")),
        }
    }
}
