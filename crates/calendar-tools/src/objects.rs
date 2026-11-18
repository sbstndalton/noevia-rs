//! Events, to-dos and contacts on top of the content-line reader: what the summaries show, new
//! objects for the writes, and the two in-place changes (update an event, complete a to-do).
//!
//! No recurrence expansion: a repeating event or to-do is its master component, marked as
//! repeating. Times are shown as written (a date, a floating time, a UTC time, or a time with
//! its `TZID`); no time zone data lives here.

use crate::ical::{self, Component, Property};
use crate::time::{shown_ical, Date, Moment, Utc};
use crate::ToolError;

/// `PRODID` of every object built here.
pub const PRODID: &str = "-//noevia//calendar-tools//EN";
/// The longest UID accepted for a new object (it is also its file name).
pub const MAX_UID_BYTES: usize = 128;

/// When a new or changed event happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    /// From `start` to `end` (UTC; `end` after `start`).
    Timed { start: Utc, end: Utc },
    /// All day, from `first` to `last` inclusive (`last` not before `first`).
    AllDay { first: Date, last: Date },
}

/// A new event's fields (validated by [`crate::parse`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventFields {
    pub summary: String,
    pub timing: Timing,
    pub location: Option<String>,
    pub description: Option<String>,
}

/// The fields an update changes; `None` leaves a field as it is. An empty `location` or
/// `description` removes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventChanges {
    pub summary: Option<String>,
    pub timing: Option<Timing>,
    pub location: Option<String>,
    pub description: Option<String>,
}

impl EventChanges {
    pub fn is_empty(&self) -> bool {
        self.summary.is_none()
            && self.timing.is_none()
            && self.location.is_none()
            && self.description.is_none()
    }
}

/// A new to-do's fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoFields {
    pub summary: String,
    pub due: Option<Moment>,
}

/// Whether `uid` can name a new object: 1 to [`MAX_UID_BYTES`] ASCII letters, digits, `-`, `_`,
/// `.` or `@`, not starting with `.`. It is also the object's file name (`<uid>.ics`).
pub fn uid_ok(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= MAX_UID_BYTES
        && !uid.starts_with('.')
        && uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
}

fn bad_uid() -> ToolError {
    ToolError::new("The new object's UID is not usable.")
}

/// The href of a new object `uid` in `calendar` (a calendar href as [`crate::parse`] gives it):
/// `<calendar>/<uid>.ics`.
pub fn new_object_href(calendar: &str, uid: &str) -> Result<String, ToolError> {
    if !uid_ok(uid) {
        return Err(bad_uid());
    }
    let calendar = crate::calendar_href(calendar)?;
    Ok(format!("{calendar}{uid}.ics"))
}

fn calendar_shell() -> Component {
    let mut calendar = Component::new("VCALENDAR");
    calendar.properties.push(Property::new("VERSION", "2.0"));
    calendar.properties.push(Property::text("PRODID", PRODID));
    calendar
}

fn set_timing(component: &mut Component, timing: Timing) -> Result<(), ToolError> {
    component.remove("DURATION");
    match timing {
        Timing::Timed { start, end } => {
            component.set(Property::new("DTSTART", start.ical()));
            component.set(Property::new("DTEND", end.ical()));
        }
        Timing::AllDay { first, last } => {
            let end = last
                .following()
                .ok_or_else(|| ToolError::new("The event ends too late."))?;
            component.set(Property::new("DTSTART", first.ical()).with_param("VALUE", "DATE"));
            component.set(Property::new("DTEND", end.ical()).with_param("VALUE", "DATE"));
        }
    }
    Ok(())
}

fn set_or_remove(component: &mut Component, name: &str, text: Option<&str>) {
    match text {
        Some(text) if !text.is_empty() => component.set(Property::text(name, text)),
        Some(_) => component.remove(name),
        None => {}
    }
}

/// A new event object: `VCALENDAR` (`VERSION` 2.0, [`PRODID`]) holding one `VEVENT` with the
/// caller's `uid` and `dtstamp` (nothing here reads a clock or makes random numbers).
pub fn new_event(fields: &EventFields, uid: &str, dtstamp: Utc) -> Result<String, ToolError> {
    if !uid_ok(uid) {
        return Err(bad_uid());
    }
    let mut event = Component::new("VEVENT");
    event.properties.push(Property::text("UID", uid));
    event
        .properties
        .push(Property::new("DTSTAMP", dtstamp.ical()));
    set_timing(&mut event, fields.timing)?;
    event
        .properties
        .push(Property::text("SUMMARY", &fields.summary));
    set_or_remove(&mut event, "LOCATION", fields.location.as_deref());
    set_or_remove(&mut event, "DESCRIPTION", fields.description.as_deref());
    let mut calendar = calendar_shell();
    calendar.components.push(event);
    Ok(calendar.write())
}

/// A new to-do object (`STATUS:NEEDS-ACTION`), with the caller's `uid` and `dtstamp`.
pub fn new_todo(fields: &TodoFields, uid: &str, dtstamp: Utc) -> Result<String, ToolError> {
    if !uid_ok(uid) {
        return Err(bad_uid());
    }
    let mut todo = Component::new("VTODO");
    todo.properties.push(Property::text("UID", uid));
    todo.properties
        .push(Property::new("DTSTAMP", dtstamp.ical()));
    todo.properties
        .push(Property::text("SUMMARY", &fields.summary));
    match fields.due {
        Some(Moment::Date(date)) => todo
            .properties
            .push(Property::new("DUE", date.ical()).with_param("VALUE", "DATE")),
        Some(Moment::Time(time)) => todo.properties.push(Property::new("DUE", time.ical())),
        None => {}
    }
    todo.properties
        .push(Property::new("STATUS", "NEEDS-ACTION"));
    let mut calendar = calendar_shell();
    calendar.components.push(todo);
    Ok(calendar.write())
}

/// Where the one master `kind` component of the object's `VCALENDAR` is (the one without
/// `RECURRENCE-ID`; overrides of single occurrences are left alone): the `VCALENDAR`'s index
/// among the top-level components and the master's index within it.
fn master_index(top: &[Component], kind: &str) -> Result<(usize, usize), ToolError> {
    let (at, calendar) = top
        .iter()
        .enumerate()
        .find(|(_, c)| c.name == "VCALENDAR")
        .ok_or_else(|| ToolError::new("This is not a calendar object."))?;
    let masters: Vec<usize> = calendar
        .components
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name == kind && c.property("RECURRENCE-ID").is_none())
        .map(|(i, _)| i)
        .collect();
    let (what, not_one) = if kind == "VTODO" {
        ("to-do", "This is not a to-do.")
    } else {
        ("event", "This is not an event.")
    };
    match masters.as_slice() {
        [one] => Ok((at, *one)),
        [] => Err(ToolError::new(not_one)),
        _ => Err(ToolError::new(format!(
            "This object holds more than one {what}; nothing was changed."
        ))),
    }
}

fn master_mut(top: &mut [Component], at: (usize, usize)) -> Result<&mut Component, ToolError> {
    top.get_mut(at.0)
        .and_then(|calendar| calendar.components.get_mut(at.1))
        .ok_or_else(|| ToolError::new("This is not a calendar object."))
}

/// Whether the master at `at` repeats: it has `RRULE` or `RDATE`, or a component of its kind
/// with its UID overrides an occurrence (`RECURRENCE-ID`).
fn repeats_at(top: &[Component], at: (usize, usize)) -> bool {
    let Some(calendar) = top.get(at.0) else {
        return false;
    };
    let Some(master) = calendar.components.get(at.1) else {
        return false;
    };
    let uid = master.text("UID");
    repeats(master)
        || calendar.components.iter().any(|c| {
            c.name == master.name && c.property("RECURRENCE-ID").is_some() && c.text("UID") == uid
        })
}

/// What changing the time of a repeating event answers.
pub const REPEATING_EVENT_TIME: &str =
    "This event repeats; its time can't be changed here. Nothing was changed.";
/// What completing a repeating to-do answers.
pub const REPEATING_TODO: &str =
    "This to-do repeats; it can't be completed here. Nothing was changed.";

/// `existing` with the named fields changed in its event, every other property and component
/// (time zones, alarms, unknown properties, overrides) kept as it was. Changing the timing
/// replaces `DTSTART` and `DTEND` and drops `DURATION`; it is refused for a repeating event
/// (an `RRULE` or `RDATE`, or an override of one occurrence), whose occurrences and overrides
/// it would move or orphan. Its other fields may change.
pub fn update_event(existing: &str, changes: &EventChanges) -> Result<String, ToolError> {
    let mut top = ical::parse(existing)?;
    let at = master_index(&top, "VEVENT")?;
    if changes.timing.is_some() && repeats_at(&top, at) {
        return Err(ToolError::new(REPEATING_EVENT_TIME));
    }
    let event = master_mut(&mut top, at)?;
    if let Some(summary) = &changes.summary {
        event.set(Property::text("SUMMARY", summary));
    }
    if let Some(timing) = changes.timing {
        set_timing(event, timing)?;
    }
    set_or_remove(event, "LOCATION", changes.location.as_deref());
    set_or_remove(event, "DESCRIPTION", changes.description.as_deref());
    Ok(ical::write_all(&top))
}

/// `existing` with its to-do completed at `completed` (the caller's time): `STATUS:COMPLETED`,
/// `COMPLETED`, `PERCENT-COMPLETE:100`; everything else kept as it was. A repeating to-do is
/// refused (completing its master would complete every occurrence).
pub fn complete_todo(existing: &str, completed: Utc) -> Result<String, ToolError> {
    let mut top = ical::parse(existing)?;
    let at = master_index(&top, "VTODO")?;
    if repeats_at(&top, at) {
        return Err(ToolError::new(REPEATING_TODO));
    }
    let todo = master_mut(&mut top, at)?;
    todo.set(Property::new("STATUS", "COMPLETED"));
    todo.set(Property::new("COMPLETED", completed.ical()));
    todo.set(Property::new("PERCENT-COMPLETE", "100"));
    Ok(ical::write_all(&top))
}

/// Before `calendar_delete_event` deletes an object: it must be an event, that is one
/// `VCALENDAR` holding exactly one `VEVENT` master (overrides of its occurrences and time zones
/// allowed) and nothing else, so a to-do, a journal entry or a contact is never deleted by it.
///
/// The transport slice runs this on the body of its `GET` of the object, and sends that same
/// response's ETag in the DELETE's `If-Match`, so what was checked is what is deleted.
pub fn check_event_for_delete(existing: &str) -> Result<(), ToolError> {
    let not_event = || ToolError::new("This is not an event; nothing was deleted.");
    let top = ical::parse(existing).map_err(|_| not_event())?;
    if top.len() != 1 {
        return Err(not_event());
    }
    let at = master_index(&top, "VEVENT").map_err(|error| {
        if error.message.starts_with("This object holds more than one") {
            ToolError::new("This object holds more than one event; nothing was deleted.")
        } else {
            not_event()
        }
    })?;
    let uid = top
        .get(at.0)
        .and_then(|calendar| calendar.components.get(at.1))
        .and_then(|master| master.text("UID"));
    let calendar = top.get(at.0).ok_or_else(not_event)?;
    let only_the_event = calendar.components.iter().all(|c| match c.name.as_str() {
        "VTIMEZONE" => true,
        "VEVENT" => c.text("UID") == uid,
        _ => false,
    });
    if only_the_event {
        Ok(())
    } else {
        Err(not_event())
    }
}

/// A date or time as written in an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct When {
    /// `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS` (floating or with `tz`) or `…Z` (UTC); the raw value
    /// when it is none of these.
    pub shown: String,
    /// The `TZID` parameter, as written.
    pub tz: Option<String>,
    /// A date without a time.
    pub date_only: bool,
}

fn when(component: &Component, name: &str) -> Option<When> {
    let property = component.property(name)?;
    let value = property.value.trim();
    let shown = shown_ical(value).unwrap_or_else(|| value.to_owned());
    Some(When {
        date_only: property
            .param("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
            || (value.len() == 8 && shown.len() == 10),
        tz: property.param("TZID").map(str::to_owned),
        shown,
    })
}

fn repeats(component: &Component) -> bool {
    component.property("RRULE").is_some() || component.property("RDATE").is_some()
}

/// One event as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventView {
    pub uid: Option<String>,
    pub summary: Option<String>,
    pub start: Option<When>,
    pub end: Option<When>,
    /// A `DURATION` (raw) when there is no `DTEND`.
    pub duration: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub repeats: bool,
}

/// One to-do as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoView {
    pub uid: Option<String>,
    pub summary: Option<String>,
    pub start: Option<When>,
    pub due: Option<When>,
    pub status: Option<String>,
    pub completed: Option<When>,
    pub percent: Option<u8>,
    pub description: Option<String>,
    pub repeats: bool,
}

impl TodoView {
    /// Done: `STATUS:COMPLETED` or a `COMPLETED` time.
    pub fn done(&self) -> bool {
        self.completed.is_some()
            || self
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("COMPLETED"))
    }
}

/// The components of `kind` to show for one object: per UID its master (the one without
/// `RECURRENCE-ID`), else its first override.
fn shown_components<'a>(top: &'a [Component], kind: &str) -> Vec<&'a Component> {
    let mut picked: Vec<&Component> = Vec::new();
    for calendar in top.iter().filter(|c| c.name == "VCALENDAR") {
        for component in calendar.components.iter().filter(|c| c.name == kind) {
            let uid = component.text("UID");
            let master = component.property("RECURRENCE-ID").is_none();
            let found = picked.iter().position(|p| p.text("UID") == uid);
            match found.and_then(|i| picked.get_mut(i)) {
                // A master read after an override of its own replaces it.
                Some(slot) => {
                    if master && slot.property("RECURRENCE-ID").is_some() {
                        *slot = component;
                    }
                }
                None => picked.push(component),
            }
        }
    }
    picked
}

fn nonempty(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.trim().is_empty())
}

fn event_view(component: &Component) -> EventView {
    EventView {
        uid: nonempty(component.text("UID")),
        summary: nonempty(component.text("SUMMARY")),
        start: when(component, "DTSTART"),
        end: when(component, "DTEND"),
        duration: component
            .property("DURATION")
            .map(|p| p.value.trim().to_owned()),
        location: nonempty(component.text("LOCATION")),
        description: nonempty(component.text("DESCRIPTION")),
        status: nonempty(component.text("STATUS")),
        repeats: repeats(component),
    }
}

fn todo_view(component: &Component) -> TodoView {
    TodoView {
        uid: nonempty(component.text("UID")),
        summary: nonempty(component.text("SUMMARY")),
        start: when(component, "DTSTART"),
        due: when(component, "DUE"),
        status: nonempty(component.text("STATUS")),
        completed: when(component, "COMPLETED"),
        percent: component
            .property("PERCENT-COMPLETE")
            .and_then(|p| p.value.trim().parse::<u8>().ok())
            .filter(|p| *p <= 100),
        description: nonempty(component.text("DESCRIPTION")),
        repeats: repeats(component),
    }
}

/// The events of one calendar object (one per UID).
pub fn events_of(text: &str) -> Result<Vec<EventView>, ToolError> {
    let top = ical::parse(text)?;
    Ok(shown_components(&top, "VEVENT")
        .into_iter()
        .map(event_view)
        .collect())
}

/// The to-dos of one calendar object (one per UID).
pub fn todos_of(text: &str) -> Result<Vec<TodoView>, ToolError> {
    let top = ical::parse(text)?;
    Ok(shown_components(&top, "VTODO")
        .into_iter()
        .map(todo_view)
        .collect())
}

/// One contact as read (vCard 3.0 or 4.0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContactView {
    /// `FN`, else the `N` parts put together.
    pub name: Option<String>,
    pub emails: Vec<String>,
    pub phones: Vec<String>,
    /// `ORG` units joined with `, `.
    pub org: Option<String>,
}

/// The most email addresses and phone numbers kept per contact.
pub const MAX_CONTACT_VALUES: usize = 5;

/// The first contact of a vCard object.
pub fn contact_of(text: &str) -> Result<ContactView, ToolError> {
    let top = ical::parse(text)?;
    let card = top
        .iter()
        .find(|c| c.name == "VCARD")
        .ok_or_else(|| ToolError::new("This is not a contact."))?;
    let name = nonempty(card.text("FN")).or_else(|| {
        // N: family; given; additional; prefixes; suffixes.
        let parts = ical::split_structured(&card.property("N")?.value, ';');
        let order = [3usize, 1, 2, 0, 4];
        let joined = order
            .iter()
            .filter_map(|i| parts.get(*i))
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        nonempty(Some(joined))
    });
    let values = |name: &str, strip: &str| -> Vec<String> {
        card.properties_named(name)
            .map(|p| {
                let v = p.text_value();
                let v = v.trim();
                let lower = v.to_ascii_lowercase();
                if lower.starts_with(strip) {
                    v.get(strip.len()..).unwrap_or(v).trim().to_owned()
                } else {
                    v.to_owned()
                }
            })
            .filter(|v| !v.is_empty())
            .take(MAX_CONTACT_VALUES)
            .collect()
    };
    let org = card.property("ORG").and_then(|p| {
        let units = ical::split_structured(&p.value, ';')
            .into_iter()
            .map(|u| u.trim().to_owned())
            .filter(|u| !u.is_empty())
            .collect::<Vec<_>>();
        nonempty(Some(units.join(", ")))
    });
    Ok(ContactView {
        name,
        emails: values("EMAIL", "mailto:"),
        phones: values("TEL", "tel:"),
        org,
    })
}
